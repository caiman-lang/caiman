//! Milestone 2 (`B-2385`): `std/mltrees/` package integration tests.
//!
//! Covers:
//! - Size/complexity/privacy lints under `CAIMAN_LINT=deny` / `--lint-deny`
//! - 2nd-order Newton GBDT (binary log-loss & OvR multiclass, `n_trees * K <= 64`, `max_depth <= 4`)
//! - Pairwise LambdaMART (`|delta NDCG|` weighted) + `lambdamart_ndcg_at_k`
//! - Explicit `NaN` direction routing (`l` vs `r`) and `caiman-model 1` + `std.mlscore` `max_diff == 0`
//! - Seeded CART Random Forest with `OOB >= 0.70` denoising filter & `caiman-model 1` `max_diff == 0`
//! - Grouped 5-Fold split (zero group leakage) + OOF stacking
//! - DBSCAN clustering + medoid extraction
//! - Exact output parity across interpreter, `--run-c`, and `--run-c --from-mir` under ASan+UBSan+LSan

mod common;

use common::{output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn proto_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    proto_dir().parent().expect("repo root").to_path_buf()
}

fn scratch_dir(name: &str) -> PathBuf {
    let d = repo_root().join("scratch").join("mltrees_pkg").join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch dir");
    d
}

fn sanitizer_env() -> (String, String, bool) {
    let base_path = std::env::var("PATH").unwrap_or_default();
    let macos_bin = repo_root().join("tools/macos/bin");
    let brew_clang = Path::new("/opt/homebrew/opt/llvm/bin/clang");
    let intel_clang = Path::new("/usr/local/opt/llvm/bin/clang");
    let has_lsan = cfg!(target_os = "linux")
        || (macos_bin.join("cc").is_file() && (brew_clang.is_file() || intel_clang.is_file()));
    let path = if macos_bin.is_dir() && (brew_clang.is_file() || intel_clang.is_file()) {
        format!("{}:{}", macos_bin.display(), base_path)
    } else {
        base_path
    };
    let asan_opts = if has_lsan { "detect_leaks=1".to_string() } else { "detect_leaks=0".to_string() };
    (path, asan_opts, has_lsan)
}

fn assert_clean_run(out: &Output, label: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !stderr.contains("AddressSanitizer")
            && !stderr.contains("LeakSanitizer")
            && !stderr.contains("runtime error:")
            && !stderr.contains("detect_leaks is not supported"),
        "[{label}] sanitizer/lsan error:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        out.status.success(),
        "[{label}] exited {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    stdout
}

fn run_parity_all_engines(name: &str, src_body: &str) -> String {
    let dir = scratch_dir(name);
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, src_body).expect("write test program");

    let mut cmd_i = Command::new(BIN);
    cmd_i.arg(&src).current_dir(repo_root());
    let out_i = output_within(&mut cmd_i, scaled(300), &format!("{name} interp")).expect("run interp");
    let s_i = assert_clean_run(&out_i, &format!("{name} interp"));

    let (path_env, asan_opts, _) = sanitizer_env();
    let cflags = "-O0 -fsanitize=undefined,address -Wall -Werror";

    let mut cmd_c = Command::new(BIN);
    cmd_c
        .arg("--run-c")
        .arg(&src)
        .current_dir(repo_root())
        .env("PATH", &path_env)
        .env("CAIMAN_CFLAGS", cflags)
        .env("ASAN_OPTIONS", &asan_opts);
    let out_c = output_within(&mut cmd_c, scaled(300), &format!("{name} run-c")).expect("run-c");
    let s_c = assert_clean_run(&out_c, &format!("{name} run-c"));

    let mut cmd_m = Command::new(BIN);
    cmd_m
        .arg("--run-c")
        .arg("--from-mir")
        .arg(&src)
        .current_dir(repo_root())
        .env("PATH", &path_env)
        .env("CAIMAN_CFLAGS", cflags)
        .env("ASAN_OPTIONS", &asan_opts);
    let out_m = output_within(&mut cmd_m, scaled(300), &format!("{name} run-c --from-mir")).expect("run-c --from-mir");
    let s_m = assert_clean_run(&out_m, &format!("{name} run-c --from-mir"));

    assert_eq!(s_i, s_c, "[{name}] interpreter vs --run-c output mismatch");
    assert_eq!(s_i, s_m, "[{name}] interpreter vs --run-c --from-mir output mismatch");

    let _ = fs::remove_dir_all(&dir);
    s_i
}

#[test]
fn mltrees_lint_test_and_bench_gate() {
    let dir = scratch_dir("lint_wrapper");
    let wrapper = dir.join("wrap.cm");
    fs::write(
        &wrapper,
        "import std.mltrees.tree_fmt;\nimport std.mltrees.gbdt_lambdamart;\nimport std.mltrees.rf_stack_dbscan;\npub fn main() { print(tf_rng_seed(7)); }\n",
    )
    .expect("write wrapper");
    let mut emit_cmd = Command::new(BIN);
    emit_cmd
        .args(["--emit-c", "--lint-deny"])
        .arg(&wrapper)
        .arg("-o")
        .arg(dir.join("wrap.c"))
        .current_dir(repo_root());
    let emit_out = output_within(&mut emit_cmd, scaled(180), "emit-c --lint-deny").expect("emit-c");
    let emit_err = String::from_utf8_lossy(&emit_out.stderr);
    assert!(emit_out.status.success(), "--emit-c --lint-deny failed: {emit_err}");
    assert!(!emit_err.contains("warning["), "unexpected warnings: {emit_err}");

    for file in [
        "std/mltrees/tree_fmt.cm",
        "std/mltrees/gbdt_lambdamart.cm",
        "std/mltrees/rf_stack_dbscan.cm",
    ] {
        let mut tcmd = Command::new(BIN);
        tcmd.arg("test").arg(file).current_dir(repo_root()).env("CAIMAN_LINT", "deny");
        let tout = output_within(&mut tcmd, scaled(300), &format!("test {file}")).expect("caiman test");
        assert!(
            tout.status.success(),
            "caiman test {file} failed:\n{}\n{}",
            String::from_utf8_lossy(&tout.stdout),
            String::from_utf8_lossy(&tout.stderr)
        );

        let mut bcmd = Command::new(BIN);
        bcmd.arg("bench").arg(file).current_dir(repo_root()).env("CAIMAN_LINT", "deny");
        let bout = output_within(&mut bcmd, scaled(300), &format!("bench {file}")).expect("caiman bench");
        assert!(
            bout.status.success(),
            "caiman bench {file} failed:\n{}\n{}",
            String::from_utf8_lossy(&bout.stdout),
            String::from_utf8_lossy(&bout.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gbdt_binary_multiclass_nan_routing_and_mlscore_parity() {
    let prog = r#"
import std.mlscore;
import std.mltrees.tree_fmt;
import std.mltrees.gbdt_lambdamart;

fn check_mlscore_parity(ens: borrow TreeEnsemble, rows: borrow Vec[Float], n_rows: Int, nf: Int, label: Str) {
    match trees_to_caiman_model(ens) {
        Err(_) => print(label, "serialize_err"),
        Ok(text) => {
            match ml_parse(text) {
                Err(_) => print(label, "parse_err"),
                Ok(m) => {
                    var out_a: Vec[Float] = [];
                    var out_b: Vec[Float] = [];
                    var max_diff = 0.0;
                    var r = 0;
                    while r < n_rows {
                        let st_a = trees_score_row(ens, rows, r * nf, out_a);
                        var row_x: Vec[Float] = [];
                        var f = 0;
                        while f < nf { vec_push(row_x, rows[r * nf + f]); f = f + 1; }
                        let st_b = ml_score(m, row_x, out_b);
                        if st_a != 0 || st_b != 0 || vec_len(out_a) != vec_len(out_b) {
                            max_diff = 1.0 / 0.0;
                        } else {
                            var k = 0;
                            while k < vec_len(out_a) {
                                let d = abs(out_a[k] - out_b[k]);
                                if d > max_diff { max_diff = d; }
                                k = k + 1;
                            }
                        }
                        r = r + 1;
                    }
                    print(label, "max_diff", max_diff == 0.0);
                }
            }
        }
    }
}

fn contains_bytes(hay: borrow Bytes, needle: Str): Bool {
    let nb = bytes_from_str(needle);
    let hl = bytes_len(hay);
    let nl = bytes_len(nb);
    if nl > hl { return false; }
    var i = 0;
    while i <= hl - nl {
        if bytes_eq(hay, i, nb, 0, nl) { return true; }
        i = i + 1;
    }
    false
}

pub fn main() {
    let nan = 0.0 / 0.0;

    // 1. Binary GBDT with NaN routing left vs right
    let x_left: Vec[Float] = [
        0.1, 0.2,  0.15, 0.1,  nan, 0.1,  nan, 0.9,
        0.9, 0.8,  0.85, 0.9,  0.95, 0.85, 0.82, 0.92
    ];
    let y_bin: Vec[Float] = [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    let y_bin2: Vec[Float] = [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    let d_left = TreeData { x: x_left, y: y_bin, n_rows: 8, n_features: 2 };
    let cfg_b = GbdtCfg { n_trees: 8, max_depth: 4, lr: 0.4, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: false };
    match gbdt_train(d_left, cfg_b) {
        Ok(ens_l) => {
            check_mlscore_parity(ens_l, d_left.x, 8, 2, "gbdt_bin_left");
            let txt_l = match trees_to_caiman_model(ens_l) { Ok(b) => b, Err(_) => bytes_new(0) };
            print("nan_l_token", contains_bytes(txt_l, " l\n"));
            var out: Vec[Float] = [];
            let _ = trees_score_row(ens_l, [nan, 0.9], 0, out);
            print("nan_l_pred_low", out[0] < 0.2);
        }
        Err(_) => print("gbdt_bin_left_err"),
    }

    let x_right: Vec[Float] = [
        0.1, 0.2,  0.15, 0.1,  0.12, 0.22, 0.08, 0.18,
        0.9, 0.8,  0.85, 0.9,  nan, 0.1,   nan, 0.2
    ];
    let d_right = TreeData { x: x_right, y: y_bin2, n_rows: 8, n_features: 2 };
    match gbdt_train(d_right, cfg_b) {
        Ok(ens_r) => {
            check_mlscore_parity(ens_r, d_right.x, 8, 2, "gbdt_bin_right");
            let txt_r = match trees_to_caiman_model(ens_r) { Ok(b) => b, Err(_) => bytes_new(0) };
            print("nan_r_token", contains_bytes(txt_r, " r\n"));
            var out: Vec[Float] = [];
            let _ = trees_score_row(ens_r, [nan, 0.1], 0, out);
            print("nan_r_pred_high", out[0] > 0.8);
        }
        Err(_) => print("gbdt_bin_right_err"),
    }

    // 2. Limits enforcement: n_trees <= 64, max_depth <= 4, n_trees * K <= 64
    let cfg_65 = GbdtCfg { n_trees: 65, max_depth: 2, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: false };
    let cfg_d5 = GbdtCfg { n_trees: 4, max_depth: 5, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: false };
    let cfg_64 = GbdtCfg { n_trees: 64, max_depth: 2, lr: 0.1, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: false };
    print("bin_65_lim", gbdt_train(d_left, cfg_65) is Err(LimitExceeded));
    print("bin_d5_lim", gbdt_train(d_left, cfg_d5) is Err(LimitExceeded));
    print("bin_64_ok", gbdt_train(d_left, cfg_64) is Ok(_));

    // 3. OvR Multiclass (K = 3)
    let x_m: Vec[Float] = [
        0.1, 0.1,  0.15, 0.12, 0.08, 0.14,
        0.5, 0.5,  0.52, 0.48, 0.46, 0.55,
        0.9, 0.9,  0.92, 0.88, 0.86, 0.95
    ];
    let y_m: Vec[Float] = [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0];
    let d_m = TreeData { x: x_m, y: y_m, n_rows: 9, n_features: 2 };
    let cfg_m_ok = GbdtCfg { n_trees: 6, max_depth: 3, lr: 0.5, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: true };
    let cfg_m_21 = GbdtCfg { n_trees: 21, max_depth: 2, lr: 0.2, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: true };
    let cfg_m_22 = GbdtCfg { n_trees: 22, max_depth: 2, lr: 0.2, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: true };
    print("ovr_21x3_ok", gbdt_train(d_m, cfg_m_21) is Ok(_));
    print("ovr_22x3_lim", gbdt_train(d_m, cfg_m_22) is Err(LimitExceeded));
    match gbdt_train(d_m, cfg_m_ok) {
        Ok(ens_m) => {
            check_mlscore_parity(ens_m, d_m.x, 9, 2, "gbdt_ovr");
            let txt_m = match trees_to_caiman_model(ens_m) { Ok(b) => b, Err(_) => bytes_new(0) };
            match ml_parse(txt_m) {
                Ok(m) => {
                    print("ovr_classes", ml_class(m, [0.1, 0.1]), ml_class(m, [0.5, 0.5]), ml_class(m, [0.9, 0.9]));
                }
                Err(_) => print("ovr_parse_err"),
            }
        }
        Err(_) => print("ovr_err"),
    }
}
"#;
    let out = run_parity_all_engines("gbdt_parity", prog);
    assert!(out.contains("gbdt_bin_left max_diff true"), "{out}");
    assert!(out.contains("nan_l_token true"), "{out}");
    assert!(out.contains("nan_l_pred_low true"), "{out}");
    assert!(out.contains("gbdt_bin_right max_diff true"), "{out}");
    assert!(out.contains("nan_r_token true"), "{out}");
    assert!(out.contains("nan_r_pred_high true"), "{out}");
    assert!(out.contains("bin_65_lim true"), "{out}");
    assert!(out.contains("bin_d5_lim true"), "{out}");
    assert!(out.contains("bin_64_ok true"), "{out}");
    assert!(out.contains("ovr_21x3_ok true"), "{out}");
    assert!(out.contains("ovr_22x3_lim true"), "{out}");
    assert!(out.contains("gbdt_ovr max_diff true"), "{out}");
    assert!(out.contains("ovr_classes 0 1 2"), "{out}");
}

#[test]
fn lambdamart_ndcg_and_mlscore_parity() {
    let prog = r#"
import std.mlscore;
import std.mltrees.tree_fmt;
import std.mltrees.gbdt_lambdamart;

pub fn main() {
    let nan = 0.0 / 0.0;
    let x: Vec[Float] = [
        0.1, 0.1,  0.4, 0.3,  0.7, 0.6,  0.95, 0.9,
        0.2, nan,  0.5, 0.5,  0.8, 0.7,  0.9, 0.95,
        0.05, 0.2, 0.35, 0.4, 0.65, 0.7, 0.92, 0.88
    ];
    let rel: Vec[Float] = [
        0.0, 1.0, 2.0, 3.0,
        0.0, 1.0, 2.0, 3.0,
        0.0, 1.0, 2.0, 3.0
    ];
    let qid: Vec[Int] = [100, 100, 100, 100, 200, 200, 200, 200, 300, 300, 300, 300];
    let rd = RankTreeData { x: x, rel: rel, qid: qid, n_rows: 12, n_features: 2 };
    let bad_n = LambdaMartCfg { n_trees: 65, max_depth: 3, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, ndcg_k: 3 };
    let bad_d = LambdaMartCfg { n_trees: 5, max_depth: 5, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, ndcg_k: 3 };
    print("lm_n65", lambdamart_train(rd, bad_n) is Err(LimitExceeded));
    print("lm_d5", lambdamart_train(rd, bad_d) is Err(LimitExceeded));

    let cfg = LambdaMartCfg { n_trees: 10, max_depth: 3, lr: 0.4, reg_lambda: 1.0, min_child_hess: 0.0, ndcg_k: 4 };
    match lambdamart_train(rd, cfg) {
        Err(_) => print("lm_err"),
        Ok(ens) => {
            var scores: Vec[Float] = [];
            var out_a: Vec[Float] = [];
            let txt = match trees_to_caiman_model(ens) { Ok(b) => b, Err(_) => bytes_new(0) };
            match ml_parse(txt) {
                Err(_) => print("lm_parse_err"),
                Ok(m) => {
                    var max_diff = 0.0;
                    var out_b: Vec[Float] = [];
                    var r = 0;
                    while r < 12 {
                        let st_a = trees_score_row(ens, rd.x, r * 2, out_a);
                        let st_b = ml_score(m, [rd.x[r * 2], rd.x[r * 2 + 1]], out_b);
                        if st_a != 0 || st_b != 0 { max_diff = 1.0 / 0.0; }
                        else {
                            let d = abs(out_a[0] - out_b[0]);
                            if d > max_diff { max_diff = d; }
                        }
                        vec_push(scores, out_a[0]);
                        r = r + 1;
                    }
                    let ndcg = lambdamart_ndcg_at_k(scores, rd.rel, rd.qid, 4);
                    print("lm_max_diff", max_diff == 0.0);
                    print("lm_ndcg_ok", ndcg > 0.95);
                }
            }
        }
    }
}
"#;
    let out = run_parity_all_engines("lambdamart_parity", prog);
    assert!(out.contains("lm_n65 true"), "{out}");
    assert!(out.contains("lm_d5 true"), "{out}");
    assert!(out.contains("lm_max_diff true"), "{out}");
    assert!(out.contains("lm_ndcg_ok true"), "{out}");
}

#[test]
fn rf_oob_grouped_oof_and_dbscan_medoids_parity() {
    let prog = r#"
import std.mlscore;
import std.mltrees.tree_fmt;
import std.mltrees.rf_stack_dbscan;

pub fn main() {
    // 1. RF with OOB >= 0.70 and noisy-row denoising filter
    var x: Vec[Float] = [];
    var y: Vec[Float] = [];
    var gids: Vec[Int] = [];
    var i = 0;
    while i < 30 {
        let cls = if i < 15 { 0.0 } else { 1.0 };
        let base = if i < 15 { 0.1 } else { 0.9 };
        let jitter = float(i % 5) * 0.015;
        vec_push(x, base + jitter);
        vec_push(x, base - jitter * 0.5);
        vec_push(y, cls);
        vec_push(gids, (i % 10) * 17 - 50);
        i = i + 1;
    }
    // Inject 2 clear label-noise rows that OOB should filter out
    var y_noisy: Vec[Float] = [];
    i = 0;
    while i < 30 { vec_push(y_noisy, y[i]); i = i + 1; }
    y_noisy[2] = 1.0;
    y_noisy[22] = 0.0;

    var y_clean_copy: Vec[Float] = [];
    i = 0;
    while i < 30 { vec_push(y_clean_copy, y[i]); i = i + 1; }

    let d_noisy = TreeData { x: x, y: y_noisy, n_rows: 30, n_features: 2 };
    let cfg = RfCfg { n_trees: 24, max_depth: 3, max_features: 2, min_samples_leaf: 1, oob_threshold: 0.70, seed: 123 };
    match rf_train_oob(d_noisy, cfg) {
        Err(_) => print("rf_err"),
        Ok(rf) => {
            print("rf_oob_pass", rf.oob_passed && rf.oob_accuracy >= 0.70);
            print("rf_noise_filtered", rf.clean_mask[2] == 0 && rf.clean_mask[22] == 0);
            let cleaned = rf_filter_clean_rows(d_noisy, rf);
            print("rf_clean_count_ok", cleaned.n_rows >= 20 && cleaned.n_rows <= 28);
            match rf_to_caiman_model(rf) {
                Err(_) => print("rf_ser_err"),
                Ok(txt) => {
                    match ml_parse(txt) {
                        Err(_) => print("rf_parse_err"),
                        Ok(m) => {
                            var out_a: Vec[Float] = [];
                            var out_b: Vec[Float] = [];
                            var max_diff = 0.0;
                            var r = 0;
                            while r < 30 {
                                let _ = tf_score_row(rf.ensemble, d_noisy.x, r * 2, out_a);
                                let _ = ml_score(m, [d_noisy.x[r * 2], d_noisy.x[r * 2 + 1]], out_b);
                                let diff = abs(out_a[0] - out_b[0]);
                                if diff > max_diff { max_diff = diff; }
                                r = r + 1;
                            }
                            print("rf_max_diff", max_diff == 0.0);
                        }
                    }
                }
            }
        }
    }

    // 2. Grouped 5-fold split (zero group leakage across all pairs) + OOF stacking
    print("bad_groups", grouped_kfold_assign([1, 1, 2, 2, 1], 5, 9) is Err(InvalidParam));
    let TreeData { x, .. } = d_noisy;
    let d_clean = TreeData { x: x, y: y, n_rows: 30, n_features: 2 };
    match grouped_kfold_assign(gids, 5, 99) {
        Err(_) => print("gkf_err"),
        Ok(folds) => {
            var leak = false;
            var a = 0;
            while a < 30 {
                var b = a + 1;
                while b < 30 {
                    if gids[a] == gids[b] && folds.fold_of_row[a] != folds.fold_of_row[b] { leak = true; }
                    b = b + 1;
                }
                a = a + 1;
            }
            var counts = vec_fill(5, 0);
            a = 0;
            while a < 30 { counts[folds.fold_of_row[a]] = counts[folds.fold_of_row[a]] + 1; a = a + 1; }
            var all_nonempty = true;
            a = 0;
            while a < 5 { if counts[a] == 0 { all_nonempty = false; } a = a + 1; }
            print("gkf_zero_leak", !leak && all_nonempty);

            match grouped_oof_rf_stack(d_clean, folds, cfg) {
                Err(_) => print("oof_err"),
                Ok(oof) => {
                    var correct = 0;
                    var r = 0;
                    while r < 30 {
                        let pred = if oof[r] >= 0.5 { 1.0 } else { 0.0 };
                        if pred == y_clean_copy[r] { correct = correct + 1; }
                        r = r + 1;
                    }
                    print("oof_acc_ok", vec_len(oof) == 30 && correct >= 28);
                }
            }
        }
    }

    // 3. DBSCAN + medoids + non-finite guard
    let dx_bad: Vec[Float] = [0.0, 0.0, 0.0 / 0.0, 1.0];
    print("db_nan_err", dbscan_cluster_medoids(dx_bad, 2, 2, DbscanCfg { eps: 0.5, min_pts: 2 }) is Err(NonFinite));

    let dx: Vec[Float] = [
        0.0, 0.0,  0.1, 0.0,  0.2, 0.0,  0.1, 0.1,   // cluster 0: medoid is row 1 (0.1, 0.0) or 3; check exact sum
        10.0, 0.0, 10.1, 0.0, 10.2, 0.0,             // cluster 1: medoid is row 5 (10.1, 0.0)
        20.0, 5.0, 20.1, 5.0, 20.2, 5.0,             // cluster 2: medoid is row 8 (20.1, 5.0)
        99.0, 99.0, -50.0, -50.0                     // 2 noise points (-1)
    ];
    match dbscan_cluster_medoids(dx, 12, 2, DbscanCfg { eps: 0.25, min_pts: 3 }) {
        Err(_) => print("db_err"),
        Ok(res) => {
            let c0_ok = res.labels[0] == 0 && res.labels[1] == 0 && res.labels[2] == 0 && res.labels[3] == 0;
            let c1_ok = res.labels[4] == 1 && res.labels[5] == 1 && res.labels[6] == 1;
            let c2_ok = res.labels[7] == 2 && res.labels[8] == 2 && res.labels[9] == 2;
            let noise_ok = res.labels[10] == -1 && res.labels[11] == -1;
            print("db_clusters", res.n_clusters == 3 && c0_ok && c1_ok && c2_ok && noise_ok);
            print("db_medoids", res.medoids[0] == 1 && res.medoids[1] == 5 && res.medoids[2] == 8);
        }
    }
}
"#;
    let out = run_parity_all_engines("rf_oof_dbscan_parity", prog);
    assert!(out.contains("rf_oob_pass true"), "{out}");
    assert!(out.contains("rf_noise_filtered true"), "{out}");
    assert!(out.contains("rf_clean_count_ok true"), "{out}");
    assert!(out.contains("rf_max_diff true"), "{out}");
    assert!(out.contains("bad_groups true"), "{out}");
    assert!(out.contains("gkf_zero_leak true"), "{out}");
    assert!(out.contains("oof_acc_ok true"), "{out}");
    assert!(out.contains("db_nan_err true"), "{out}");
    assert!(out.contains("db_clusters true"), "{out}");
    assert!(out.contains("db_medoids true"), "{out}");
}
