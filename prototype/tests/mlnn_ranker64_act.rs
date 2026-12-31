//! B-2488 (`std/mlnn/{ranker64,ranker64_train,cmnn_v2}.cm`):
//! - Lint-deny + dual-engine sanitized package tests & zero `// core:` hygiene
//! - Central finite-difference gradient check (`< 1e-5` at `eps = 1e-5`) across all 3 `MlnnAct`
//!   variants (`Gelu`, `LeakyRelu64`, `Relu`) for `MlnnResRanker64` (`d_feat in {16, 17, 24, 64}`)
//!   and configurable-activation Bi-Encoder (`interp == C -O2 == C ASan+UBSan+LSan`)
//! - `CMNN` v1 backward-compat upgrade + `CMNN` v2 `< 65,536` B (`65,008` B at `d_feat = 64`),
//!   SHA-256 1-bit tamper -> `BadHash`, shape/tag/version/size/non-finite guards, and `AUD-ML03`
//! - Standalone AOT v2 (`mlnn_emit_aot_cm_v2`) `--from-mir --emit-c-lib` static archive (`lib*.a`),
//!   `nm` symbol visibility, bit-exact parity across all 3 activations at `d_feat = 64`,
//!   `ASan+UBSan+LSan` (`detect_leaks=1`), `AUD-ML03` untouched `out_probs_be`, and `CAIMAN_STATS=1`
//!   `alloc_grow == 0` for both `MlnnRanker64Ws` and AOT v2 steady-state inference.

mod common;

use common::{output_within, private_dir, sanitizer_setup_error, scaled};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = private_dir(&repo().join("scratch"), "mlnn_ranker64_act").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("UTF-8 path")
}

fn path_with_macos_llvm() -> String {
    let cur = std::env::var("PATH").unwrap_or_default();
    let macos_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_bin.is_dir() {
        format!("{}:{cur}", macos_bin.display())
    } else {
        cur
    }
}

fn san_cc() -> PathBuf {
    if cfg!(target_os = "macos") {
        let p = repo().join("tools/macos/bin/cc");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cc")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(stderr: &str) {
    if let Some(err) = sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in SAN_MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn run_proto(args: &[&str], env: &[(&str, &str)], macos_llvm: bool, secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo()).args(args);
    cmd.env("CAIMAN_STD_ROOT", repo().join("std"));
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_cmd(mut cmd: Command, what: &str, secs: u64) -> Output {
    output_within(&mut cmd, scaled(secs), what).unwrap_or_else(|e| panic!("{e}"))
}

fn emit_from_mir(src: &Path, c_out: &Path, mir_opt: &str) {
    let out = run_proto(
        &["--emit-c", "--from-mir", path_str(src), "-o", path_str(c_out)],
        &[("CAIMAN_MIR_OPT", mir_opt)],
        false,
        180,
    );
    assert!(out.status.success(), "--emit-c --from-mir (MIR-O{mir_opt}) failed:\n{}", report(&out));
}

fn compile_c(c_path: &Path, exe_path: &Path, flags: &[&str], macos_llvm: bool) {
    let mut cmd = if macos_llvm { Command::new(san_cc()) } else { Command::new("cc") };
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    cmd.args(flags).arg("-o").arg(exe_path).arg(c_path).arg("-lm");
    let out = run_cmd(cmd, "cc", 180);
    assert!(out.status.success(), "cc {:?} failed:\n{}", flags, report(&out));
}

fn parse_stats(stderr: &str) -> BTreeMap<String, u64> {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line:\n{stderr}"));
    line["stats: ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad stat {kv}"));
            (k.to_string(), v.parse::<u64>().unwrap_or_else(|_| panic!("bad stat val {kv}")))
        })
        .collect()
}

fn run_parity_both_and_san(dir: &Path, src: &Path, args: &[&str]) -> String {
    let mut i_args = vec![path_str(src)];
    i_args.extend_from_slice(args);
    let interp = run_proto(&i_args, &[], false, 240);
    assert_eq!(interp.status.code(), Some(0), "interp failed:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);

    let c_file = dir.join("prog.c");
    emit_from_mir(src, &c_file, "1");

    let exe_o2 = dir.join("prog_o2");
    compile_c(&c_file, &exe_o2, &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);
    let mut cmd_o2 = Command::new(&exe_o2);
    cmd_o2.args(args);
    let out_o2 = run_cmd(cmd_o2, "C -O2", 180);
    assert_eq!(out_o2.status.code(), Some(0), "C -O2 failed:\n{}", report(&out_o2));
    assert_eq!(text(&out_o2.stdout), interp_out, "C -O2 != interp");

    let exe_san = dir.join("prog_san");
    compile_c(
        &c_file,
        &exe_san,
        &[
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Werror",
        ],
        true,
    );
    let mut cmd_san = Command::new(&exe_san);
    cmd_san.args(args).env("ASAN_OPTIONS", "detect_leaks=1");
    let out_san = run_cmd(cmd_san, "C san", 180);
    assert_eq!(out_san.status.code(), Some(0), "C san failed:\n{}", report(&out_san));
    no_findings(&text(&out_san.stderr));
    assert_eq!(text(&out_san.stdout), interp_out, "C san != interp");

    interp_out
}

// =========================================================================
// 1. Package tests (`CAIMAN_LINT=deny`, `--engine both`, `--sanitize`) & hygiene
// =========================================================================

#[test]
fn package_ranker64_and_cmnn_v2_tests_lint_deny_sanitized() {
    for rel in [
        "std/mlnn/ranker64.cm",
        "std/mlnn/ranker64_train.cm",
        "std/mlnn/cmnn_v2.cm",
    ] {
        let out = run_proto(
            &["test", rel, "--engine", "both", "--sanitize"],
            &[
                ("CAIMAN_LINT", "deny"),
                ("CAIMAN_CFLAGS", SAN_CFLAGS),
                ("ASAN_OPTIONS", "detect_leaks=1"),
            ],
            true,
            240,
        );
        let so = text(&out.stdout);
        let se = text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{rel} failed:\nstdout:\n{so}\nstderr:\n{se}");
        assert!(so.contains("0 failed;") && so.contains("0 engine diffs"), "{rel}:\n{so}");
        assert!(so.contains("ASan+UBSan"), "{rel}:\n{so}");
        no_findings(&se);
    }

    for rel in [
        "std/mlnn/layers.cm",
        "std/mlnn/transformer.cm",
        "std/mlnn/simd_scratch.cm",
        "std/mlnn/train_adamw.cm",
        "std/mlnn/export.cm",
        "std/mlnn/ranker64.cm",
        "std/mlnn/ranker64_train.cm",
        "std/mlnn/cmnn_v2.cm",
    ] {
        let src = fs::read_to_string(repo().join(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(!src.contains("// core:"), "{rel} must not contain `// core:` comments");
    }
}

// =========================================================================
// 2. Central finite-difference gradcheck (all 3 MlnnAct x d_feat {16,17,24,64})
// =========================================================================

#[test]
fn gradcheck_all_activations_and_dfeat_16_17_24_64_parity() {
    let dir = scratch("gradcheck_v2");
    let src = dir.join("gradcheck_v2.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.ranker64;
import std.mlnn.ranker64_train;

fn absf(x: Float): Float { if x < 0.0 { 0.0 - x } else { x } }

fn act_from_idx(i: Int): MlnnAct {
    if i == 0 { MlnnAct::Gelu } else if i == 1 { MlnnAct::LeakyRelu64 } else { MlnnAct::Relu }
}

fn act_name(i: Int): Str {
    if i == 0 { "Gelu" } else if i == 1 { "LeakyRelu64" } else { "Relu" }
}

fn make_rank_batch_d(d: Int): MlnnRankBatch {
    var feats = vec_fill(2 * d, 0.0);
    var j = 0;
    while j < d {
        feats[j] = (float(((j * 13 + 5) % 23) - 11)) * 0.13 + 0.37;
        feats[d + j] = (float(((j * 17 + 9) % 23) - 11)) * 0.11 - 0.29;
        j = j + 1;
    }
    MlnnRankBatch {
        feats: feats,
        labels: [1.0, 0.0],
        qids: [0, 0],
        hard_conflict: [0, 1],
        is_cal: [0, 0],
        d_feat: d,
    }
}

fn check_rk64(d: Int, act_i: Int, full: Int) {
    let act = act_from_idx(act_i);
    let n_p = mlnn_ranker64_param_count(d);
    var th = mlnn_test_ranker64_init(d, 42 + act_i * 7 + d);
    let cfg = MlnnTrainCfg {
        epochs: 1, warmup_steps: 1, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.5, dae_weight: 0.0, margin: 4.0, patience: 1,
    };
    let batch = make_rank_batch_d(d);
    var grad = vec_fill(n_p, 0.0);
    discard mlnn_test_ranker64_loss_grad(th, batch, cfg, act, 0, grad);
    var dummy = vec_fill(n_p, 0.0);
    let eps = 1e-5;
    let step = if full != 0 { 1 } else { 257 };
    var worst = 0.0;
    var active = 0;
    var i = 0;
    while i < n_p {
        let do_chk = (i % step == 0) || (i >= n_p - 6) || (i == 32 * d + 32) || (i == 32 * d + 96) || (i == 32 * d + 1216) || (i == 32 * d + 1808);
        if do_chk {
            if absf(grad[i]) > 1e-6 { active = active + 1; }
            let orig = th[i];
            th[i] = orig + eps;
            let lp = mlnn_test_ranker64_loss_grad(th, batch, cfg, act, 0, dummy);
            th[i] = orig - eps;
            let lm = mlnn_test_ranker64_loss_grad(th, batch, cfg, act, 0, dummy);
            th[i] = orig;
            let num = (lp - lm) / (2.0 * eps);
            let err = absf(grad[i] - num);
            if err > worst { worst = err; }
        }
        i = i + 1;
    }
    print("rk64", act_name(act_i), d, "lt1e5", worst < 1e-5, "active_ok", active >= 6, worst);
}

fn check_enc_range(th: var Vec[Float], pairs: borrow MlnnPairBatch, act: MlnnAct, grad: borrow Vec[Float], lo: Int, hi: Int, max_active: Int): Float {
    let eps = 1e-5;
    var dummy = vec_fill(vec_len(th), 0.0);
    var worst = 0.0;
    var checked = 0;
    var i = lo;
    while i < hi && checked < max_active {
        if absf(grad[i]) > 1e-6 {
            let orig = th[i];
            th[i] = orig + eps;
            let lp = mlnn_test_biencoder_act_nce_loss_grad(th, pairs, act, 0.25, dummy);
            th[i] = orig - eps;
            let lm = mlnn_test_biencoder_act_nce_loss_grad(th, pairs, act, 0.25, dummy);
            th[i] = orig;
            let num = (lp - lm) / (2.0 * eps);
            let err = absf(grad[i] - num);
            if err > worst { worst = err; }
            checked = checked + 1;
        }
        i = i + 1;
    }
    if checked == 0 { return 1.0; }
    worst
}

fn check_enc(act_i: Int, full: Int) {
    let act = act_from_idx(act_i);
    var th = mlnn_test_biencoder_act_init(42 + act_i * 11);
    let pairs = MlnnPairBatch {
        anchors: ["ALPHA 500MG"],
        positives: ["ALPHA 500MG TAB"],
        hard_negs: ["OMEGA 100MG"],
        is_cal: [0],
    };
    var grad = vec_fill(vec_len(th), 0.0);
    discard mlnn_test_biencoder_act_nce_loss_grad(th, pairs, act, 0.25, grad);
    let n_chk = if full != 0 { 4 } else { 1 };
    let e_cemb = check_enc_range(th, pairs, act, grad, 0, 512, n_chk);
    let e_c345 = check_enc_range(th, pairs, act, grad, 512, 2616, n_chk);
    let e_ln1 = check_enc_range(th, pairs, act, grad, 2616, 2744, n_chk);
    let e_mhsa = check_enc_range(th, pairs, act, grad, 2744, 19128, n_chk);
    let e_ln2 = check_enc_range(th, pairs, act, grad, 19128, 19256, n_chk);
    let e_ffn = check_enc_range(th, pairs, act, grad, 19256, 23448, n_chk);
    let e_ap = check_enc_range(th, pairs, act, grad, 23448, 23512, n_chk);
    let all_ok = e_cemb < 1e-5 && e_c345 < 1e-5 && e_ln1 < 1e-5 && e_mhsa < 1e-5 && e_ln2 < 1e-5 && e_ffn < 1e-5 && e_ap < 1e-5;
    print("enc", act_name(act_i), "lt1e5", all_ok, e_cemb, e_c345, e_ln1, e_mhsa, e_ln2, e_ffn, e_ap);
}

pub fn main() {
    let full = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 0 };
    let dims: Vec[Int] = [16, 17, 24, 64];
    var ai = 0;
    while ai < 3 {
        var di = 0;
        while di < 4 {
            check_rk64(dims[di], ai, full);
            di = di + 1;
        }
        check_enc(ai, full);
        ai = ai + 1;
    }
}
"#;
    fs::write(&src, prog).expect("write gradcheck_v2.cm");

    // Quick mode: interp == C (-O2 -ffp-contract=off) == C (ASan+UBSan+LSan) bit-exact parity!
    let quick_out = run_parity_both_and_san(&dir, &src, &["0"]);
    for act in ["Gelu", "LeakyRelu64", "Relu"] {
        for d in [16, 17, 24, 64] {
            let needle = format!("rk64 {act} {d} lt1e5 true active_ok true");
            assert!(quick_out.contains(&needle), "missing `{needle}` in quick:\n{quick_out}");
        }
        let enc_needle = format!("enc {act} lt1e5 true");
        assert!(quick_out.contains(&enc_needle), "missing `{enc_needle}` in quick:\n{quick_out}");
    }

    // Full mode on C -O2: 100% of ALL parameters for every (act, d_feat) + deep Bi-Encoder sweep!
    let exe_o2 = dir.join("prog_o2");
    let mut cmd_full = Command::new(&exe_o2);
    cmd_full.arg("1");
    let full_res = run_cmd(cmd_full, "gradcheck_v2 C -O2 full", 240);
    assert_eq!(full_res.status.code(), Some(0), "full failed:\n{}", report(&full_res));
    let full_out = text(&full_res.stdout);
    for act in ["Gelu", "LeakyRelu64", "Relu"] {
        for d in [16, 17, 24, 64] {
            let needle = format!("rk64 {act} {d} lt1e5 true active_ok true");
            assert!(full_out.contains(&needle), "missing `{needle}` in full:\n{full_out}");
        }
        let enc_needle = format!("enc {act} lt1e5 true");
        assert!(full_out.contains(&enc_needle), "missing `{enc_needle}` in full:\n{full_out}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 3. CMNN v1 compat, CMNN v2 < 64KB (d_feat=64), SHA-256 tamper & guards
// =========================================================================

#[test]
fn cmnn_v1_compat_and_v2_64kb_sha256_tamper_and_shape_guards() {
    let dir = scratch("cmnn_v2_guards");
    let src = dir.join("cmnn_v2_guards.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.export;
import std.mlnn.ranker64;
import std.mlnn.ranker64_train;
import std.mlnn.cmnn_v2;

fn err_tag(e: MlnnError): Str {
    match e {
        MlnnError::InvalidShape => "InvalidShape",
        MlnnError::InvalidParam => "InvalidParam",
        MlnnError::NonFinite => "NonFinite",
        MlnnError::EmptyInput => "EmptyInput",
        MlnnError::BadHash => "BadHash",
        MlnnError::SizeLimit => "SizeLimit",
        MlnnError::BufferTooSmall => "BufferTooSmall",
    }
}

fn act_from_idx(i: Int): MlnnAct {
    if i == 0 { MlnnAct::Gelu } else if i == 1 { MlnnAct::LeakyRelu64 } else { MlnnAct::Relu }
}

fn make_cands(d: Int): Vec[Float] {
    var v = vec_fill(2 * d, 0.0);
    var j = 0;
    while j < d {
        v[j] = (float(((j * 7 + 3) % 15) - 7)) * 0.15 + 0.3;
        v[d + j] = (float(((j * 11 + 2) % 15) - 7)) * 0.12 - 0.25;
        j = j + 1;
    }
    v
}

pub fn main() {
    let cfg = MlnnTrainCfg {
        epochs: 1, warmup_steps: 1, lr: 0.02, weight_decay: 0.01, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.25, dae_weight: 0.2, margin: 0.5, patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["alpha 500mg", "beta 250ml"],
        positives: ["alpha 500mg tab", "beta 250ml sol"],
        hard_negs: ["omega 100g", "theta 50mg"],
        is_cal: [0, 1],
    };
    var ws_enc = match mlnn_workspace_new(8) { Ok(w) => w, Err(_) => { exit(1); return {}; } };
    var ws_rk = match mlnn_ranker64_ws_new(8) { Ok(w) => w, Err(_) => { exit(1); return {}; } };

    // 1. CMNN v1 backward-compat upgrade through mlnn_load_cmodel_v2
    let enc_v1 = match mlnn_train_biencoder_act_adamw(cfg, pairs, MlnnAct::Gelu, 7) { Ok(m) => m, Err(_) => { exit(1); return {}; } };
    let rk_v1 = MlnnResRanker {
        d_feat: 4, w1: vec_fill(128, 0.125), b1: vec_fill(32, 0.05),
        w2: vec_fill(512, 0.05), b2: vec_fill(16, 0.0),
        w3: vec_fill(256, 0.05), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 0.1), b_deep_out: 0.02,
        w_wide: vec_fill(4, 0.25), b_wide: -0.1, null_logit: -0.5, temp: 1.0,
    };
    let v1_blob = match mlnn_export_cmodel(enc_v1, rk_v1) { Ok(b) => b, Err(_) => { exit(1); return {}; } };
    let up = match mlnn_load_cmodel_v2(v1_blob) { Ok(b) => b, Err(e) => { print("v1_err", err_tag(e)); exit(1); return {}; } };
    var up_probs: Vec[Float] = [];
    let up_n = match mlnn_ranker64_score(make_cands(4), 2, 4, up.ranker, ws_rk, up_probs) { Ok(k) => k, Err(_) => -1 };
    print("v1_compat", mlnn_act_to_tag(up.act), up.ranker.d_feat, up.ranker.w1[0] == 0.0, up.ranker.ln0_g[0] == 1.0, up_n == 2, vec_len(up_probs) == 3);

    // 2. CMNN v2 across all 3 activations and d_feat in {1, 16, 17, 24, 64}
    let dims: Vec[Int] = [1, 16, 17, 24, 64];
    var all_v2_ok = true;
    var size_d64 = 0;
    var ai = 0;
    while ai < 3 {
        let act = act_from_idx(ai);
        let enc = match mlnn_train_biencoder_act_adamw(cfg, pairs, act, 11 + ai) { Ok(m) => m, Err(_) => { exit(1); return {}; } };
        var di = 0;
        while di < 5 {
            let d = dims[di];
            let rk = if d == 17 || d == 64 {
                let rb = MlnnRankBatch {
                    feats: make_cands(d), labels: [1.0, 0.0],
                    qids: [0, 0], hard_conflict: [0, 1], is_cal: [0, 0], d_feat: d,
                };
                match mlnn_train_ranker64_adamw(cfg, rb, act, 19 + d + ai) { Ok(r) => r, Err(_) => { exit(1); return {}; } }
            } else {
                let th = mlnn_test_ranker64_init(d, 19 + d + ai);
                mlnn_pack_ranker64(th, d, act, 0.5)
            };
            let blob = match mlnn_export_cmodel_v2(enc, rk) { Ok(b) => b, Err(_) => { all_v2_ok = false; bytes_new(0) } };
            let want_len = 48000 + (33 * d + 2132) * 4 + 32;
            if bytes_len(blob) != want_len || bytes_len(blob) >= 65536 { all_v2_ok = false; }
            if d == 64 { size_d64 = bytes_len(blob); }
            let ld = match mlnn_load_cmodel_v2(blob) { Ok(b) => b, Err(_) => { all_v2_ok = false; exit(1); return {}; } };
            if ld.ranker.d_feat != d || mlnn_act_to_tag(ld.act) != ai || mlnn_act_to_tag(mlnn_ranker64_act(ld.ranker)) != ai { all_v2_ok = false; }
            // Re-exporting loaded f32 bundle must be byte-identical!
            let blob_re = match mlnn_export_cmodel_v2(ld.enc, ld.ranker) { Ok(b) => b, Err(_) => { all_v2_ok = false; bytes_new(0) } };
            if bytes_len(blob_re) != bytes_len(blob) || !bytes_eq(blob, 0, blob_re, 0, bytes_len(blob)) { all_v2_ok = false; }
            // Round-trip inference check (encoder + ranker64)
            var e_orig = bytes_new(64); var e_ld = bytes_new(64);
            let enc_ok1 = match mlnn_biencoder_act_encode(bytes_from_str("alpha 500mg"), enc, act, ws_enc, e_orig) { Ok(_) => true, Err(_) => false };
            let enc_ok2 = match mlnn_biencoder_act_encode(bytes_from_str("alpha 500mg"), ld.enc, ld.act, ws_enc, e_ld) { Ok(_) => true, Err(_) => false };
            var p_ld: Vec[Float] = [];
            let r_ok = match mlnn_ranker64_score(make_cands(d), 2, d, ld.ranker, ws_rk, p_ld) { Ok(k) => k == 2, Err(_) => false };
            let psum = if vec_len(p_ld) == 3 { p_ld[0] + p_ld[1] + p_ld[2] } else { 0.0 };
            if !enc_ok1 || !enc_ok2 || !r_ok || psum < 0.999999 || psum > 1.000001 { all_v2_ok = false; }
            // AUD-ML03 overflow guard on ranker64_score for every activation at d=64 (deep-branch overflow with w_wide=0)
            if d == 64 {
                let rk_ovf = MlnnResRanker64 {
                    d_feat: 64, act: act, w0: vec_fill(2048, 2.0), b0: vec_fill(32, 0.0),
                    ln0_g: vec_fill(32, 1.0), ln0_b: vec_fill(32, 0.0), ln1_g: vec_fill(32, 1.0), ln1_b: vec_fill(32, 0.0),
                    w1: vec_fill(1024, 0.05), b1: vec_fill(32, 0.0), ln2_g: vec_fill(32, 1.0), ln2_b: vec_fill(32, 0.0),
                    w2: vec_fill(512, 0.05), b2: vec_fill(16, 0.0), ln3_g: vec_fill(16, 1.0), ln3_b: vec_fill(16, 0.0),
                    w3: vec_fill(256, 0.05), b3: vec_fill(16, 0.0), w_deep_out: vec_fill(16, 1.0), b_deep_out: 0.0,
                    w_wide: vec_fill(64, 0.0), b_wide: 0.0, null_logit: 0.0, temp: 1.0,
                };
                let ovf = vec_fill(64, 1.0e308);
                var p_empty: Vec[Float] = [];
                let e_ovf = match mlnn_ranker64_score(ovf, 1, 64, rk_ovf, ws_rk, p_empty) { Ok(_) => "OK", Err(e) => err_tag(e) };
                var p_pre: Vec[Float] = [7.25];
                let e_ovf2 = match mlnn_ranker64_score(ovf, 1, 64, rk_ovf, ws_rk, p_pre) { Ok(_) => "OK", Err(e) => err_tag(e) };
                let clean_pre = (vec_len(p_pre) == 1 && p_pre[0] == 7.25) || vec_len(p_pre) == 0;
                if e_ovf != "NonFinite" || vec_len(p_empty) != 0 || e_ovf2 != "NonFinite" || !clean_pre { all_v2_ok = false; }
            }
            di = di + 1;
        }
        ai = ai + 1;
    }
    print("all_v2_ok", all_v2_ok, "size_d64", size_d64);

    // 3. Negative guards: 1-bit tamper, SizeLimit, act_tag=3, ver=99, d_feat=0/65, NaN/Inf/f32-overflow
    let th64 = mlnn_test_ranker64_init(64, 77);
    var rk64 = mlnn_pack_ranker64(th64, 64, MlnnAct::LeakyRelu64, 1.0);
    let good_blob = match mlnn_export_cmodel_v2(enc_v1, rk64) { Ok(b) => b, Err(_) => { exit(1); return {}; } };
    var bad = bytes_new(0); bytes_push_copy(bad, good_blob, 0, bytes_len(good_blob));
    bytes_put_be(bad, 48004, 1, (widen(bytes_get(bad, 48004)) ^ 1) & 255);
    print("tamper_bit", match mlnn_load_cmodel_v2(bad) { Ok(_) => "OK", Err(e) => err_tag(e) });
    print("size_65536", match mlnn_load_cmodel_v2(bytes_new(65536)) { Ok(_) => "OK", Err(e) => err_tag(e) });

    var b_ver = bytes_new(0); bytes_push_copy(b_ver, good_blob, 0, bytes_len(good_blob));
    bytes_put_be(b_ver, 4, 4, 99);
    print("bad_ver", match mlnn_load_cmodel_v2(b_ver) { Ok(_) => "OK", Err(e) => err_tag(e) });

    var b_act = bytes_new(0); bytes_push_copy(b_act, good_blob, 0, bytes_len(good_blob));
    bytes_put_be(b_act, 12, 4, 3);
    print("bad_act", match mlnn_load_cmodel_v2(b_act) { Ok(_) => "OK", Err(e) => err_tag(e) });

    var b_d0 = bytes_new(0); bytes_push_copy(b_d0, good_blob, 0, bytes_len(good_blob));
    bytes_put_be(b_d0, 8, 4, 0);
    print("bad_d0", match mlnn_load_cmodel_v2(b_d0) { Ok(_) => "OK", Err(e) => err_tag(e) });

    var b_d65 = bytes_new(0); bytes_push_copy(b_d65, good_blob, 0, bytes_len(good_blob));
    bytes_put_be(b_d65, 8, 4, 65);
    print("bad_d65", match mlnn_load_cmodel_v2(b_d65) { Ok(_) => "OK", Err(e) => err_tag(e) });

    // Reseal a blob with an f32 NaN payload so SHA-256 passes and loader catches NonFinite
    var b_nan = bytes_new(0); bytes_push_copy(b_nan, good_blob, 0, bytes_len(good_blob) - 32);
    bytes_put_be(b_nan, 48000, 4, 0x7fc00000);
    let h_nan = mlnn_sha256(b_nan);
    bytes_push_copy(b_nan, h_nan, 0, 32);
    print("load_f32_nan", match mlnn_load_cmodel_v2(b_nan) { Ok(_) => "OK", Err(e) => err_tag(e) });

    rk64.w0[0] = 0.0 / 0.0;
    print("exp_nan", match mlnn_export_cmodel_v2(enc_v1, rk64) { Ok(_) => "OK", Err(e) => err_tag(e) });
    rk64.w0[0] = 1.0e39;
    print("exp_f32_ovf", match mlnn_export_cmodel_v2(enc_v1, rk64) { Ok(_) => "OK", Err(e) => err_tag(e) });
    rk64.w0[0] = 0.1; rk64.temp = 0.0;
    print("exp_temp0", match mlnn_export_cmodel_v2(enc_v1, rk64) { Ok(_) => "OK", Err(e) => err_tag(e) });
}
"#;
    fs::write(&src, prog).expect("write cmnn_v2_guards.cm");

    let out = run_parity_both_and_san(&dir, &src, &[]);
    assert!(out.contains("v1_compat 0 4 true true true true"), "{out}");
    assert!(out.contains("all_v2_ok true size_d64 65008"), "{out}");
    assert!(out.contains("tamper_bit BadHash"), "{out}");
    assert!(out.contains("size_65536 SizeLimit"), "{out}");
    assert!(out.contains("bad_ver InvalidShape"), "{out}");
    assert!(out.contains("bad_act InvalidShape"), "{out}");
    assert!(out.contains("bad_d0 InvalidShape"), "{out}");
    assert!(out.contains("bad_d65 InvalidShape"), "{out}");
    assert!(out.contains("load_f32_nan NonFinite"), "{out}");
    assert!(out.contains("exp_nan NonFinite"), "{out}");
    assert!(out.contains("exp_f32_ovf NonFinite"), "{out}");
    assert!(out.contains("exp_temp0 InvalidParam"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 4. AOT v2 --emit-c-lib static archive parity, sanitizers & alloc_grow == 0
// =========================================================================

#[test]
fn aot_v2_emit_c_lib_parity_sanitizers_and_zero_alloc_grow() {
    let dir = scratch("aot_v2_e2e");

    // 4a. Emit & verify standalone AOT v2 across all 3 activations (Gelu, LeakyRelu64, Relu) at d_feat=64,
    //     including bit-exact parity vs mlnn_biencoder_act_encode + mlnn_ranker64_score,
    //     --from-mir --emit-c-lib static archive `lib*.a`, `nm` visibility, ASan+UBSan+LSan,
    //     AUD-ML03 untouched `out_probs_be`, and `CAIMAN_STATS=1` `alloc_grow == 0`.
    for (act_idx, act_label) in [(0, "gelu"), (1, "leaky"), (2, "relu")] {
        let sub = dir.join(act_label);
        fs::create_dir_all(&sub).expect("create act subdir");
        let pkg = format!("caiman_v2_{act_label}");
        let gen_cm = sub.join("gen_aot_v2.cm");
        let gen_src = format!(
            r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.ranker64;
import std.mlnn.cmnn_v2;

fn zf_var(n: Int, seed: Int, sc: Float): Vec[Float] {{
    var v = vec_fill(n, 0.0);
    var i = 0;
    while i < n {{ v[i] = (float(((i * 13 + seed) % 19) - 9)) * sc; i = i + 1; }}
    v
}}

fn zi_var(n: Int, seed: Int, sc: Int, with_min: Bool): Vec[Int] {{
    var v = vec_fill(n, 0);
    var i = 0;
    while i < n {{ v[i] = (((i * 7 + seed) % 13) - 6) * sc; i = i + 1; }}
    if with_min && n >= 4 {{ v[0] = 0; v[1] = 0; v[2] = 0; v[3] = -32768; }}
    v
}}

pub fn main() {{
    let act = if {act_idx} == 0 {{ MlnnAct::Gelu }} else if {act_idx} == 1 {{ MlnnAct::LeakyRelu64 }} else {{ MlnnAct::Relu }};
    let with_min = {act_idx} == 1;
    let cnn = MlnnCharCnn {{
        char_emb: zi_var(512, 3, 14, with_min), conv3_w: zi_var(528, 5, 9, false),
        conv4_w: zi_var(672, 7, 7, false), conv5_w: zi_var(840, 11, 5, false),
        conv_b: zi_var(64, 13, 21, false), use_gelu: {act_idx} == 0,
    }};
    let enc = MlnnBiEncoder {{
        cnn: cnn, ln1_g: vec_fill(64, 1.05), ln1_b: zf_var(64, 2, 0.01),
        wq: zi_var(4096, 17, 7, with_min), wk: zi_var(4096, 19, 7, false),
        wv: zi_var(4096, 23, 7, false), wo: zi_var(4096, 29, 6, false),
        ln2_g: vec_fill(64, 0.95), ln2_b: zf_var(64, 4, 0.01),
        ffn_w1: zi_var(2048, 31, 8, false), ffn_b1: zi_var(32, 37, 15, false),
        ffn_w2: zi_var(2048, 41, 6, false), ffn_b2: zi_var(64, 43, 15, false),
        attn_pool_w: zf_var(64, 6, 0.05),
    }};
    let neg_zero = 0.0 - 0.0;
    let rk = MlnnResRanker64 {{
        d_feat: 64, act: act,
        w0: zf_var(2048, 1, 0.02), b0: zf_var(32, 2, 0.03),
        ln0_g: vec_fill(32, 1.02), ln0_b: zf_var(32, 3, 0.01),
        ln1_g: vec_fill(32, 0.98), ln1_b: zf_var(32, 4, 0.01),
        w1: zf_var(1024, 5, 0.02), b1: zf_var(32, 6, 0.03),
        ln2_g: vec_fill(32, 1.03), ln2_b: zf_var(32, 7, 0.01),
        w2: zf_var(512, 8, 0.02), b2: zf_var(16, 9, 0.03),
        ln3_g: vec_fill(16, 0.97), ln3_b: zf_var(16, 10, 0.01),
        w3: zf_var(256, 11, 0.02), b3: zf_var(16, 12, 0.03),
        w_deep_out: zf_var(16, 13, 0.08), b_deep_out: if with_min {{ neg_zero }} else {{ 0.05 }},
        w_wide: zf_var(64, 14, 0.05), b_wide: -0.04,
        null_logit: -0.35, temp: 0.75,
    }};
    var ws_e = match mlnn_workspace_new(8) {{ Ok(w) => w, Err(_) => {{ exit(1); return {{}}; }} }};
    var ws_r = match mlnn_ranker64_ws_new(8) {{ Ok(w) => w, Err(_) => {{ exit(1); return {{}}; }} }};
    var e0 = bytes_new(64); var e1 = bytes_new(64);
    discard mlnn_biencoder_act_encode(bytes_from_str("vector search 500mg"), enc, act, ws_e, e0);
    discard mlnn_biencoder_act_encode(bytes_from_str("ALPHA beta gamma delta"), enc, act, ws_e, e1);
    print("ENC_RC", 0, 0);
    var i = 0; while i < 64 {{ print("E0", i, widen(bytes_get_i8(e0, i))); i = i + 1; }}
    i = 0; while i < 64 {{ print("E1", i, widen(bytes_get_i8(e1, i))); i = i + 1; }}

    var cands = vec_fill(2 * 64, 0.0);
    i = 0; while i < 64 {{
        cands[i] = (float(((i * 5 + 1) % 17) - 8)) * 0.12 + 0.25;
        cands[64 + i] = (float(((i * 9 + 3) % 17) - 8)) * 0.11 - 0.2;
        i = i + 1;
    }}
    var probs: Vec[Float] = [];
    discard mlnn_ranker64_score(cands, 2, 64, rk, ws_r, probs);
    print("RANK_RC", 0);
    i = 0; while i < 3 {{ print("P_BITS", i, float_bits(probs[i])); i = i + 1; }}
    print("AOT_BEGIN");
    match mlnn_emit_aot_cm_v2(enc, rk, "{pkg}") {{
        Ok(src) => print(src),
        Err(_) => {{ print("ERR_AOT"); exit(1); }},
    }}
}}
"#
        );
        fs::write(&gen_cm, gen_src).expect("write gen_aot_v2.cm");
        let gen_out = run_proto(&[path_str(&gen_cm)], &[], false, 180);
        assert_eq!(gen_out.status.code(), Some(0), "gen_aot_v2 ({act_label}):\n{}", report(&gen_out));
        let raw = text(&gen_out.stdout);
        let (ref_prefix, aot_cm_text) = raw.split_once("AOT_BEGIN\n").expect("AOT_BEGIN marker");
        assert!(!aot_cm_text.contains("ERR_"), "AOT v2 emit error:\n{aot_cm_text}");
        assert!(aot_cm_text.contains(&format!("@export(symbol: \"{pkg}_encode_i8x64\")")));
        assert!(aot_cm_text.contains(&format!("@export(symbol: \"{pkg}_rank64_score\")")));
        assert!(aot_cm_text.contains(&format!("static AOT_ACT: Int = {act_idx};")));
        assert!(aot_cm_text.contains("static AOT_DFEAT: Int = 64;"));
        assert!(!aot_cm_text.contains("@foreign"));
        assert!(!aot_cm_text.contains("Foreign["));
        assert!(!aot_cm_text.contains("vec_push"), "AOT v2 must not contain vec_push");
        assert!(!aot_cm_text.contains("-9223372036854775808"), "raw i64::MIN literal leaked");
        if act_idx == 1 {
            assert!(
                aot_cm_text.contains("(-9223372036854775807 - 1)"),
                "expected safe i64::MIN expression in leaky AOT"
            );
        }

        let aot_cm_path = sub.join("model_v2.cm");
        fs::write(&aot_cm_path, aot_cm_text).expect("write model_v2.cm");

        // Interpreter check on emitted AOT v2 module -> must match reference output bit-for-bit!
        let interp_cm_path = sub.join("model_v2_interp.cm");
        let interp_harness = format!(
            r#"{aot_cm_text}

pub fn main() {{
    var e0 = bytes_new(64); var e1 = bytes_new(64);
    let rc0 = {pkg}_encode_i8x64(bytes_from_str("vector search 500mg"), e0);
    let rc1 = {pkg}_encode_i8x64(bytes_from_str("ALPHA beta gamma delta"), e1);
    print("ENC_RC", rc0, rc1);
    var i = 0; while i < 64 {{ print("E0", i, widen(bytes_get_i8(e0, i))); i = i + 1; }}
    i = 0; while i < 64 {{ print("E1", i, widen(bytes_get_i8(e1, i))); i = i + 1; }}
    var cands_be = bytes_new(2 * 64 * 8);
    i = 0; while i < 64 {{
        let x0 = (float(((i * 5 + 1) % 17) - 8)) * 0.12 + 0.25;
        let x1 = (float(((i * 9 + 3) % 17) - 8)) * 0.11 - 0.2;
        bytes_put_be(cands_be, i * 8, 8, float_bits(x0));
        bytes_put_be(cands_be, (64 + i) * 8, 8, float_bits(x1));
        i = i + 1;
    }}
    var probs_be = bytes_new(3 * 8);
    let rcr = {pkg}_rank64_score(cands_be, 2, 64, probs_be);
    print("RANK_RC", rcr);
    i = 0; while i < 3 {{ print("P_BITS", i, bytes_get_be(probs_be, i * 8, 8)); i = i + 1; }}
}}
"#
        );
        fs::write(&interp_cm_path, interp_harness).expect("write model_v2_interp.cm");
        let interp_out = run_proto(&[path_str(&interp_cm_path)], &[], false, 180);
        assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
        let interp_stdout = text(&interp_out.stdout);
        assert_eq!(
            interp_stdout, ref_prefix,
            "AOT v2 ({act_label}) differs from mlnn_biencoder_act_encode / mlnn_ranker64_score!\n--- ref\n{ref_prefix}\n--- aot\n{interp_stdout}"
        );

        // Emit freestanding C11 `.c` + `.h` via `--from-mir --emit-c-lib`
        let clib_dir = sub.join("clib");
        let emit_out = run_proto(
            &["--from-mir", "--emit-c-lib", path_str(&clib_dir), path_str(&aot_cm_path)],
            &[],
            false,
            180,
        );
        assert_eq!(emit_out.status.code(), Some(0), "{}", report(&emit_out));
        let c_path = clib_dir.join("model_v2.c");
        let h_path = clib_dir.join("model_v2.h");
        assert!(c_path.exists() && h_path.exists(), "missing model_v2.c/.h");
        let h_text = fs::read_to_string(&h_path).expect("read model_v2.h");
        assert!(h_text.contains("void cm_runtime_init(void);"), "{h_text}");
        assert!(h_text.contains("void cm_runtime_shutdown(void);"), "{h_text}");
        assert!(h_text.contains(&format!("{pkg}_encode_i8x64(")), "{h_text}");
        assert!(h_text.contains(&format!("{pkg}_rank64_score(")), "{h_text}");
        let c_text = fs::read_to_string(&c_path).expect("read model_v2.c");
        assert!(!c_text.contains("\nint main("), "emitted library C must not define main()");
        assert!(c_text.contains("CM_EXPORT_VIS"), "missing CM_EXPORT_VIS");

        // Compile `-O2 -ffp-contract=off -fvisibility=hidden` -> `.o` -> `libmodel_v2.a`
        let obj_path = clib_dir.join("model_v2.o");
        let archive_path = clib_dir.join("libmodel_v2.a");
        let mut cc_obj = Command::new("cc");
        cc_obj.args([
            "-std=c11",
            "-O2",
            "-fPIC",
            "-ffp-contract=off",
            "-fvisibility=hidden",
            "-c",
            path_str(&c_path),
            "-o",
            path_str(&obj_path),
        ]);
        let cc_obj_out = run_cmd(cc_obj, "cc -c -O2 -fvisibility=hidden", 180);
        assert!(cc_obj_out.status.success(), "{}", report(&cc_obj_out));

        let mut ar_cmd = Command::new("ar");
        ar_cmd.args(["rcs", path_str(&archive_path), path_str(&obj_path)]);
        let ar_out = run_cmd(ar_cmd, "ar rcs", 60);
        assert!(ar_out.status.success(), "{}", report(&ar_out));

        // Symbol visibility check via `.so` + `nm`
        let vis_so = clib_dir.join("libmodel_v2_vis.so");
        let mut vis_cmd = Command::new("cc");
        if cfg!(target_os = "macos") {
            vis_cmd.args(["-shared", "-Wl,-all_load", path_str(&archive_path), "-lm", "-o", path_str(&vis_so)]);
        } else {
            vis_cmd.args([
                "-shared",
                "-Wl,--whole-archive",
                path_str(&archive_path),
                "-Wl,--no-whole-archive",
                "-lm",
                "-o",
                path_str(&vis_so),
            ]);
        }
        let vis_out = run_cmd(vis_cmd, "link .a -> .so", 120);
        assert!(vis_out.status.success(), "{}", report(&vis_out));

        let mut nm_cmd = Command::new("nm");
        if cfg!(target_os = "macos") {
            nm_cmd.args(["-gU", path_str(&vis_so)]);
        } else {
            nm_cmd.args(["-D", "--defined-only", path_str(&vis_so)]);
        }
        let nm_out = run_cmd(nm_cmd, "nm visibility", 30);
        assert!(nm_out.status.success(), "{}", report(&nm_out));
        let syms = text(&nm_out.stdout);
        for expected in [
            "cm_runtime_init".to_string(),
            "cm_runtime_shutdown".to_string(),
            format!("{pkg}_encode_i8x64"),
            format!("{pkg}_rank64_score"),
        ] {
            assert!(syms.contains(&expected), "missing exported `{expected}`:\n{syms}");
        }
        assert!(!syms.contains("__cm_impl_"), "leaked `__cm_impl_*`:\n{syms}");
        assert!(
            !syms.lines().any(|l| l.ends_with(" main") || l.ends_with(" _main")),
            "leaked `main`:\n{syms}"
        );

        // C11 host driver linked against `libmodel_v2.a` (`-O2` + `ASan+UBSan+LSan`)
        let host_c_path = sub.join("host_driver.c");
        let host_c = format!(
            r#"#include "model_v2.h"
#include <assert.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static uint64_t fbits(double x) {{ uint64_t u; memcpy(&u, &x, sizeof u); return u; }}
static void put_be64(uint8_t* p, uint64_t u) {{ for (int i = 0; i < 8; i++) p[i] = (uint8_t)(u >> (8 * (7 - i))); }}
static uint64_t get_be64(const uint8_t* p) {{ uint64_t u = 0; for (int i = 0; i < 8; i++) u = (u << 8) | (uint64_t)p[i]; return u; }}
static void print_i8(const char* tag, const uint8_t* b) {{
    for (int i = 0; i < 64; i++) {{ int8_t s; memcpy(&s, &b[i], 1); printf("%s %d %d\n", tag, i, (int)s); }}
}}

int main(void) {{
    cm_runtime_init();
    const char* s0 = "vector search 500mg";
    const char* s1 = "ALPHA beta gamma delta";
    uint8_t e0[64], e1[64];
    int64_t rc0 = {pkg}_encode_i8x64((const uint8_t*)s0, strlen(s0), e0, sizeof e0);
    int64_t rc1 = {pkg}_encode_i8x64((const uint8_t*)s1, strlen(s1), e1, sizeof e1);
    printf("ENC_RC %" PRId64 " %" PRId64 "\n", rc0, rc1);
    print_i8("E0", e0);
    print_i8("E1", e1);

    uint8_t cands_be[2 * 64 * 8];
    for (int i = 0; i < 64; i++) {{
        double x0 = (double)(((i * 5 + 1) % 17) - 8) * 0.12 + 0.25;
        double x1 = (double)(((i * 9 + 3) % 17) - 8) * 0.11 - 0.2;
        put_be64(cands_be + i * 8, fbits(x0));
        put_be64(cands_be + (64 + i) * 8, fbits(x1));
    }}
    uint8_t probs_be[3 * 8];
    int64_t rcr = {pkg}_rank64_score(cands_be, sizeof cands_be, 2, 64, probs_be, sizeof probs_be);
    printf("RANK_RC %" PRId64 "\n", rcr);
    for (int i = 0; i < 3; i++) {{
        printf("P_BITS %d %" PRId64 "\n", i, (int64_t)get_be64(probs_be + i * 8));
    }}

    // Negative boundary checks & AUD-ML03 untouched out_probs_be on overflow
    assert({pkg}_encode_i8x64((const uint8_t*)"  \t", 3, e0, sizeof e0) == -1);
    assert({pkg}_encode_i8x64((const uint8_t*)s0, strlen(s0), e0, 32) == -2);
    assert({pkg}_rank64_score(cands_be, sizeof cands_be, 2, 16, probs_be, sizeof probs_be) == -1);
    assert({pkg}_rank64_score(cands_be, sizeof cands_be, 2, 64, probs_be, 16) == -2);

    uint8_t ovf_be[64 * 8];
    for (int i = 0; i < 64; i++) {{
        int sgn = ((((i * 13 + 14) % 19) - 9) >= 0) ? 1 : -1;
        put_be64(ovf_be + i * 8, fbits((double)sgn * 1.0e308));
    }}
    uint8_t sent[2 * 8];
    put_be64(sent, 0x1122334455667788ULL);
    put_be64(sent + 8, 0x8877665544332211ULL);
    assert({pkg}_rank64_score(ovf_be, sizeof ovf_be, 1, 64, sent, sizeof sent) == -3);
    assert(get_be64(sent) == 0x1122334455667788ULL);
    assert(get_be64(sent + 8) == 0x8877665544332211ULL);
    put_be64(ovf_be + 63 * 8, 0x7ff8000000000000ULL);
    assert({pkg}_rank64_score(ovf_be, sizeof ovf_be, 1, 64, sent, sizeof sent) == -3);
    assert(get_be64(sent) == 0x1122334455667788ULL);
    assert(get_be64(sent + 8) == 0x8877665544332211ULL);

    // Repeat calls to catch any per-call leaks under LSan
    for (int k = 0; k < 5; k++) {{
        assert({pkg}_encode_i8x64((const uint8_t*)s0, strlen(s0), e0, sizeof e0) == 0);
        assert({pkg}_rank64_score(cands_be, sizeof cands_be, 2, 64, probs_be, sizeof probs_be) == 0);
    }}
    cm_runtime_shutdown();
    return 0;
}}
"#
        );
        fs::write(&host_c_path, host_c).expect("write host_driver.c");

        let host_o2 = sub.join("host_o2");
        let mut link_o2 = Command::new("cc");
        link_o2.args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-I",
            path_str(&clib_dir),
            "-o",
            path_str(&host_o2),
            path_str(&host_c_path),
            path_str(&archive_path),
            "-lm",
        ]);
        let link_o2_out = run_cmd(link_o2, "link host_o2", 120);
        assert!(link_o2_out.status.success(), "{}", report(&link_o2_out));

        let o2_out = run_cmd(Command::new(&host_o2), "run host_o2", 120);
        assert_eq!(o2_out.status.code(), Some(0), "{}", report(&o2_out));
        assert_eq!(
            text(&o2_out.stdout),
            interp_stdout,
            "C -O2 (.a/.h) ({act_label}) != interp"
        );

        let host_san = sub.join("host_san");
        let mut link_san = Command::new(san_cc());
        link_san.args([
            "-std=c11",
            "-O0",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
            "-DRT_ARENA_GUARD",
            "-DRT_ARENA_GUARD_FORCE",
            "-ffp-contract=off",
            "-I",
            path_str(&clib_dir),
            "-o",
            path_str(&host_san),
            path_str(&host_c_path),
            path_str(&c_path),
            "-lm",
        ]);
        let link_san_out = run_cmd(link_san, "compile host_san", 120);
        assert!(link_san_out.status.success(), "{}", report(&link_san_out));

        let mut run_san = Command::new(&host_san);
        run_san.env("ASAN_OPTIONS", "detect_leaks=1");
        let san_out = run_cmd(run_san, "run host_san", 120);
        assert_eq!(san_out.status.code(), Some(0), "{}", report(&san_out));
        no_findings(&text(&san_out.stderr));
        assert_eq!(
            text(&san_out.stdout),
            interp_stdout,
            "C san ({act_label}) != interp"
        );

        // 4b. On Relu (act_idx == 2), verify CAIMAN_STATS=1 alloc_grow == 0 on AOT v2 steady-state (10-tok encode + d=64 rank)
        if act_idx == 2 {
            let stripped: String = aot_cm_text
                .lines()
                .filter(|l| !l.trim_start().starts_with("@export("))
                .collect::<Vec<_>>()
                .join("\n");
            let stats_cm = sub.join("aot_v2_stats.cm");
            let stats_src = format!(
                r#"{stripped}

pub fn main() {{
    let iters = match parse_int(arg(0)) {{ Ok(v) => v, Err(_) => 1 }};
    let long_tok = bytes_from_str("t1 t2 t3 t4 t5 t6 t7 t8 t9 t10");
    var out_i8 = bytes_new(64);
    var cands_be = bytes_new(2 * 64 * 8);
    var i = 0; while i < 128 {{ bytes_put_be(cands_be, i * 8, 8, float_bits(0.05 * float((i % 9) - 4))); i = i + 1; }}
    var probs_be = bytes_new(3 * 8);
    var k = 0; var rce = 0; var rcr = 0;
    while k < iters {{
        rce = {pkg}_encode_i8x64(long_tok, out_i8);
        rcr = {pkg}_rank64_score(cands_be, 2, 64, probs_be);
        k = k + 1;
    }}
    print("aot_stats", rce, rcr);
}}
"#
            );
            fs::write(&stats_cm, stats_src).expect("write aot_v2_stats.cm");
            let c_st = sub.join("aot_v2_stats.c");
            emit_from_mir(&stats_cm, &c_st, "1");
            let exe_st = sub.join("aot_v2_stats");
            compile_c(&c_st, &exe_st, &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);
            let mut cmd_st = Command::new(&exe_st);
            cmd_st.arg("100").env("CAIMAN_STATS", "1");
            let st_out = run_cmd(cmd_st, "aot_v2_stats", 120);
            assert_eq!(st_out.status.code(), Some(0), "{}", report(&st_out));
            let stats = parse_stats(&text(&st_out.stderr));
            assert_eq!(stats["alloc_grow"], 0, "AOT v2 steady-state must have alloc_grow == 0: {stats:?}");
        }
    }

    // 4c. Verify CAIMAN_STATS=1 alloc_grow == 0 & constant allocs for MlnnRanker64Ws steady-state inference
    let ws_cm = dir.join("ranker64_ws_stats.cm");
    let ws_src = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.ranker64;

pub fn main() {
    let n = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 1 };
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
    var ws = match mlnn_ranker64_ws_new(8) { Ok(w) => w, Err(_) => { exit(1); return {}; } };
    var cands = vec_fill(2 * 64, 0.0);
    var i = 0; while i < 128 { cands[i] = 0.05 * float((i % 7) - 3); i = i + 1; }
    var out_probs = vec_fill(3, 0.0);
    // Warmup
    discard mlnn_ranker64_score(cands, 2, 64, rk, ws, out_probs);
    var acc = 0.0;
    var k = 0;
    while k < n {
        discard mlnn_ranker64_score(cands, 2, 64, rk, ws, out_probs);
        acc = acc + out_probs[0];
        k = k + 1;
    }
    print("ws_done", acc > -1e30);
}
"#;
    fs::write(&ws_cm, ws_src).expect("write ranker64_ws_stats.cm");
    let ws_c = dir.join("ranker64_ws_stats.c");
    emit_from_mir(&ws_cm, &ws_c, "1");
    let ws_exe = dir.join("ranker64_ws_stats");
    compile_c(&ws_c, &ws_exe, &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);

    let run_n = |n: &str| -> BTreeMap<String, u64> {
        let mut cmd = Command::new(&ws_exe);
        cmd.arg(n).env("CAIMAN_STATS", "1");
        let out = run_cmd(cmd, "ranker64_ws_stats", 120);
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        parse_stats(&text(&out.stderr))
    };
    let st5 = run_n("5");
    let st500 = run_n("500");
    assert_eq!(st5["allocs"], st500["allocs"], "MlnnRanker64Ws allocs grew: {st5:?} vs {st500:?}");
    assert_eq!(st5["live"], st500["live"], "MlnnRanker64Ws live grew");
    assert_eq!(st5["peak_live_bytes"], st500["peak_live_bytes"], "MlnnRanker64Ws peak grew");
    assert_eq!(st5["alloc_grow"], st500["alloc_grow"], "MlnnRanker64Ws alloc_grow grew");
    assert_eq!(st500["alloc_grow"], 0, "MlnnRanker64Ws alloc_grow must be 0: {st500:?}");

    let _ = fs::remove_dir_all(&dir);
}
