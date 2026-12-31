//! B-2435 (`std/mlnn/`): Differential verification, zero-alloc workspace stats,
//! SHA-256 `.cmodel` sealing (`< 64 KB`, DAE pruned), training (`AdamW` + `InfoNCE` + `DAE` + `ListNet`),
//! and AOT emitted `.cm` (`interp == C -O2`, `< 50 us` single-example inference, ASan+UBSan+LSan clean).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer";
const OPT_CFLAGS: &str = "-O2 -ffp-contract=off";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repository root").to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = common::private_dir(&repo().join("scratch"), "mlnn_pkg").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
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

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn no_findings(stderr: &str) {
    if let Some(err) = common::sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn run_proto(args: &[&str], env: &[(&str, &str)], macos_llvm: bool, secs: u64) -> std::process::Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo()).args(args);
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    common::output_within(&mut cmd, common::scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn emit_from_mir(src: &Path, c_out: &Path, mir_opt: &str) {
    let out = run_proto(
        &["--emit-c", "--from-mir", src.to_str().unwrap(), "-o", c_out.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", mir_opt)],
        false,
        180,
    );
    assert!(
        out.status.success(),
        "--emit-c --from-mir (MIR-O{mir_opt}) failed:\nstdout:\n{}\nstderr:\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
}

fn compile_c(c_path: &Path, exe_path: &Path, extra_c: Option<&Path>, flags: &[&str], use_macos_llvm: bool) {
    let mut cmd = Command::new("cc");
    if use_macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    cmd.args(flags).arg("-o").arg(exe_path).arg(c_path);
    if let Some(extra) = extra_c {
        cmd.arg(extra);
    }
    cmd.arg("-lm");
    let out = common::output_within(&mut cmd, common::scaled(180), "cc")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        out.status.success(),
        "cc {:?} failed:\n{}",
        flags,
        text(&out.stderr)
    );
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

#[test]
fn package_tests_and_benches_pass_both_engines_with_lint_deny_and_sanitizers() {
    for rel in [
        "std/mlnn/layers.cm",
        "std/mlnn/transformer.cm",
        "std/mlnn/simd_scratch.cm",
        "std/mlnn/train_adamw.cm",
        "std/mlnn/export.cm",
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

    // Check bench rows parse and validate cleanly, and execute C -O2 bench row
    for rel in ["std/mlnn/layers.cm", "std/mlnn/transformer.cm"] {
        let out = run_proto(&["bench", rel, "--check-only"], &[], false, 180);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{rel} bench --check-only failed:\n{}\n{}",
            text(&out.stdout),
            text(&out.stderr)
        );
    }
    let bout = run_proto(
        &["bench", "std/mlnn/transformer.cm", "--rounds", "1", "--pilot-ms", "5", "--no-resources"],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        180,
    );
    assert_eq!(bout.status.code(), Some(0), "bench failed:\n{}\n{}", text(&bout.stdout), text(&bout.stderr));
}

#[test]
fn foreign_audit_and_manifest_cleanliness() {
    for rel in ["std/mlnn/layers.cm", "std/mlnn/simd_scratch.cm"] {
        let out = run_proto(&["--foreign-audit", rel], &[], false, 60);
        let so = text(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{rel}:\n{so}\n{}", text(&out.stderr));
        assert!(so.contains("0 without stand-in"), "{rel}:\n{so}");
        assert!(so.contains("lib=MlnnSimd"), "{rel}:\n{so}");
        assert!(so.contains("stand-in=yes"), "{rel}:\n{so}");
    }

    let toml = fs::read_to_string(repo().join("std/mlnn/caiman.toml")).expect("read caiman.toml");
    assert!(!toml.contains("link"), "std/mlnn/caiman.toml must omit `link`:\n{toml}");
    assert!(toml.contains("max_fn_lines = 60"), "{toml}");
    assert!(toml.contains("max_file_lines = 500"), "{toml}");

    for rel in [
        "std/mlnn/layers.cm",
        "std/mlnn/transformer.cm",
        "std/mlnn/simd_scratch.cm",
        "std/mlnn/train_adamw.cm",
        "std/mlnn/export.cm",
    ] {
        let src = fs::read_to_string(repo().join(rel)).expect("read cm");
        assert!(!src.contains("// core:"), "{rel} must omit // core: comments");
    }
}

#[test]
fn differential_e2e_train_export_embed_conformal_parity() {
    let dir = scratch("parity");
    let src = dir.join("mlnn_parity.cm");
    let program = r#"import std.num;
import std.embed_int8.embed_int8;
import std.mlseq.conformal;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.export;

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

fn dec_tag(d: ConformalDecision): Str {
    match d {
        ConformalDecision::Singleton(i) => "S:" + int_str(i),
        ConformalDecision::MultiSet(k) => "M:" + int_str(k),
        ConformalDecision::Abstain => "Abstain",
    }
}

fn make_pair_batch(): MlnnPairBatch {
    let anchors: Vec[Str] = [
        "vector search fast",
        "neural network train",
        "conformal risk control",
        "static binary export"
    ];
    let positives: Vec[Str] = [
        "fast vector index",
        "train neural net",
        "risk conformal set",
        "export static lib"
    ];
    let hard_negs: Vec[Str] = [
        "weather forecast rain",
        "cooking pasta dinner",
        "mountain bike trail",
        "piano jazz chord"
    ];
    let is_cal: Vec[Int] = [0, 0, 1, 1];
    MlnnPairBatch { anchors: anchors, positives: positives, hard_negs: hard_negs, is_cal: is_cal }
}

fn make_rank_batch(): MlnnRankBatch {
    // 2 groups x 3 candidates x 4 features
    let feats: Vec[Float] = [
        2.0, 1.5, 0.8, 0.5,
        -0.5, 0.1, -0.2, 0.0,
        -1.5, -1.0, -0.4, -0.3,
        0.1, 0.2, 0.0, -0.1,
        2.2, 1.7, 0.9, 0.6,
        -1.0, -0.8, -0.5, -0.2
    ];
    let labels: Vec[Float] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let qids: Vec[Int] = [0, 0, 0, 1, 1, 1];
    let hard_conflict: Vec[Int] = [0, 1, 0, 1, 0, 0];
    let is_cal: Vec[Int] = [0, 0, 0, 1, 1, 1];
    MlnnRankBatch {
        feats: feats,
        labels: labels,
        qids: qids,
        hard_conflict: hard_conflict,
        is_cal: is_cal,
        d_feat: 4,
    }
}

pub fn main() {
    let cfg = MlnnTrainCfg {
        epochs: 2,
        warmup_steps: 1,
        lr: 0.01,
        weight_decay: 0.01,
        grad_clip: 1.0,
        dropout_p: 0.1,
        tau: 0.2,
        dae_weight: 0.25,
        margin: 0.5,
        patience: 2,
    };
    let pairs = make_pair_batch();
    let enc_a = match mlnn_train_biencoder_adamw(cfg, pairs, 42) {
        Ok(m) => m,
        Err(e) => { print("train_enc_err", err_tag(e)); return {}; },
    };
    let enc_b = match mlnn_train_biencoder_adamw(cfg, pairs, 42) {
        Ok(m) => m,
        Err(e) => { print("train_enc_b_err", err_tag(e)); return {}; },
    };
    let rbatch = make_rank_batch();
    let ranker = match mlnn_train_ranker_adamw(cfg, rbatch, 42) {
        Ok(r) => r,
        Err(e) => { print("train_rk_err", err_tag(e)); return {}; },
    };

    var ws = match mlnn_workspace_new(8) {
        Ok(w) => w,
        Err(e) => { print("ws_err", err_tag(e)); return {}; },
    };

    // Pure vs SIMD parity & deterministic seed training parity
    let q_bytes = bytes_from_str("vector search fast");
    let d1_bytes = bytes_from_str("fast vector index");
    let d2_bytes = bytes_from_str("piano jazz chord");
    var q_i8 = bytes_new(64);
    var q_i8_b = bytes_new(64);
    var d1_i8 = bytes_new(64);
    var d2_i8 = bytes_new(64);

    discard mlnn_char_cnn_pool(q_bytes, enc_a.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc_a, ws, q_i8);
    discard mlnn_char_cnn_pool(q_bytes, enc_b.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc_b, ws, q_i8_b);
    print("seed_eq", bytes_eq(q_i8, 0, q_i8_b, 0, 64));

    discard mlnn_char_cnn_pool(d1_bytes, enc_a.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc_a, ws, d1_i8);
    discard mlnn_char_cnn_pool(d2_bytes, enc_a.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc_a, ws, d2_i8);

    // std/embed_int8 Top-K compatibility
    var corpus = bytes_new(0);
    bytes_push_copy(corpus, d2_i8, 0, 64);
    bytes_push_copy(corpus, d1_i8, 0, 64);
    match embed_topk_pure(q_i8, corpus, 2, 2) {
        Ok(m) => {
            print("topk_len", vec_len(m));
            print("topk_0_idx", m[0].index);
            print("topk_0_score", m[0].score);
        },
        Err(_) => print("topk_err", 1),
    }

    // Export .cmodel (< 64 KB) + SHA-256 tamper check + round-trip parity
    let blob = match mlnn_export_cmodel(enc_a, ranker) {
        Ok(b) => b,
        Err(e) => { print("exp_err", err_tag(e)); return {}; },
    };
    print("cmodel_lt_64k", bytes_len(blob) < 65536);
    print("cmodel_len", bytes_len(blob));

    var tampered = bytes_new(0);
    bytes_push_copy(tampered, blob, 0, bytes_len(blob));
    let flip = (widen(bytes_get(tampered, 16)) ^ 1) & 255;
    bytes_put_be(tampered, 16, 1, flip);
    match mlnn_load_cmodel(tampered) {
        Ok(_) => print("tamper", "UNEXPECTED"),
        Err(e) => print("tamper", err_tag(e)),
    }

    let loaded = match mlnn_load_cmodel(blob) {
        Ok(b) => b,
        Err(e) => { print("load_err", err_tag(e)); return {}; },
    };
    var q_i8_loaded = bytes_new(64);
    discard mlnn_char_cnn_pool(q_bytes, loaded.enc.cnn, ws);
    discard mlnn_mhsa_1block_encode(loaded.enc, ws, q_i8_loaded);
    print("cmodel_enc_eq", bytes_eq(q_i8, 0, q_i8_loaded, 0, 64));

    // Wide & Deep Res2 + Conformal integration
    let cands: Vec[Float] = [
        2.5, 2.0, 1.0, 0.7,
        -1.0, -0.5, -0.4, -0.2
    ];
    var probs: Vec[Float] = [];
    let n_scored = match mlnn_wide_deep_res2_score(cands, 2, 4, loaded.ranker, ws, probs) {
        Ok(k) => k,
        Err(e) => { print("rank_err", err_tag(e)); return {}; },
    };
    print("rank_n", n_scored);
    print("rank_p0", probs[0]);
    print("rank_p1", probs[1]);
    print("rank_pnull", probs[2]);

    let cand_probs: Vec[Float] = [probs[0], probs[1]];
    let cf_cfg = ConformalCfg {
        null_logit: probs[2],
        temperature: 1.0,
        conformal_lambda: 0.75,
        n_bad: 100,
        is_probs: true,
    };
    var cf_ws: Vec[Float] = [];
    var cf_set: Vec[Int] = [];
    match mlseq_conformal_abstain(cf_cfg, cand_probs, cf_ws, cf_set) {
        Ok(d) => print("cf_dec", dec_tag(d)),
        Err(_) => print("cf_dec", "ERR"),
    }

    // Error paths & deterministic LeakyReLU(1/64)
    print("leaky_neg", mlnn_leaky_relu64_i32(-128));
    print("leaky_pos", mlnn_leaky_relu64_i32(256));
    print("gelu_0", mlnn_gelu(0.0));
    match mlnn_char_cnn_pool(bytes_from_str("   \t\n "), enc_a.cnn, ws) {
        Ok(_) => print("empty_in", "UNEXPECTED"),
        Err(e) => print("empty_in", err_tag(e)),
    }
    var bad_out = bytes_new(16);
    match mlnn_mhsa_1block_encode(enc_a, ws, bad_out) {
        Ok(_) => print("bad_buf", "UNEXPECTED"),
        Err(e) => print("bad_buf", err_tag(e)),
    }
}
"#;
    fs::write(&src, program).expect("write mlnn_parity.cm");

    let interp = run_proto(&[src.to_str().unwrap()], &[], false, 240);
    assert_eq!(interp.status.code(), Some(0), "interp failed:\n{}", text(&interp.stderr));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("seed_eq true"), "{interp_out}");
    assert!(interp_out.contains("cmodel_lt_64k true"), "{interp_out}");
    assert!(interp_out.contains("tamper BadHash"), "{interp_out}");
    assert!(interp_out.contains("cmodel_enc_eq true"), "{interp_out}");
    assert!(interp_out.contains("leaky_neg -2"), "{interp_out}");
    assert!(interp_out.contains("leaky_pos 256"), "{interp_out}");
    assert!(interp_out.contains("empty_in EmptyInput"), "{interp_out}");
    assert!(interp_out.contains("bad_buf BufferTooSmall"), "{interp_out}");

    for mir_opt in ["0", "1"] {
        let c_file = dir.join(format!("mlnn_parity_m{mir_opt}.c"));
        emit_from_mir(&src, &c_file, mir_opt);

        let exe_o2 = dir.join(format!("mlnn_parity_m{mir_opt}_o2"));
        compile_c(&c_file, &exe_o2, None, &["-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);
        let mut cmd_o2 = Command::new(&exe_o2);
        let out_o2 = common::output_within(&mut cmd_o2, common::scaled(180), "parity -O2")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out_o2.status.code(), Some(0), "{}", text(&out_o2.stderr));
        assert_eq!(
            text(&out_o2.stdout),
            interp_out,
            "MIR-O{mir_opt} -O2 differs from interp!\n--- interp\n{interp_out}\n--- C\n{}",
            text(&out_o2.stdout)
        );

        let exe_san = dir.join(format!("mlnn_parity_m{mir_opt}_san"));
        compile_c(
            &c_file,
            &exe_san,
            None,
            &[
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
        cmd_san.env("ASAN_OPTIONS", "detect_leaks=1");
        let out_san = common::output_within(&mut cmd_san, common::scaled(180), "parity san")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out_san.status.code(), Some(0), "{}", text(&out_san.stderr));
        no_findings(&text(&out_san.stderr));
        assert_eq!(
            text(&out_san.stdout),
            interp_out,
            "MIR-O{mir_opt} san differs from interp!\n--- interp\n{interp_out}\n--- C\n{}",
            text(&out_san.stdout)
        );
    }
    // Also verify SIMD @foreign kernels (`cm_mlnn_simd.c`) via `--run-c` (-O2 and ASan+UBSan+LSan) vs pure interp
    let simd_src = dir.join("mlnn_simd_check.cm");
    let simd_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;

pub fn main() with Foreign[MlnnSimd] {
    let cfg = MlnnTrainCfg {
        epochs: 1, warmup_steps: 1, lr: 0.01, weight_decay: 0.01, grad_clip: 1.0,
        dropout_p: 0.1, tau: 0.2, dae_weight: 0.25, margin: 0.5, patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["vector search fast"], positives: ["fast vector index"],
        hard_negs: ["piano jazz chord"], is_cal: [0],
    };
    let enc = match mlnn_train_biencoder_adamw(cfg, pairs, 42) { Ok(m) => m, Err(_) => { return {}; } };
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { return {}; } };
    let q = bytes_from_str("vector search fast");
    var o_pure = bytes_new(64);
    var o_simd = bytes_new(64);
    discard mlnn_char_cnn_pool(q, enc.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc, ws, o_pure);
    discard mlnn_char_cnn_pool_simd(q, enc.cnn, ws);
    discard mlnn_mhsa_1block_encode_simd(enc, ws, o_simd);
    print("simd_pure_eq", bytes_eq(o_pure, 0, o_simd, 0, 64));
    print("b0", widen(bytes_get_i8(o_simd, 0)), widen(bytes_get_i8(o_simd, 63)));
}
"#;
    fs::write(&simd_src, simd_prog).expect("write mlnn_simd_check.cm");
    let simd_interp = run_proto(&[simd_src.to_str().unwrap()], &[], false, 180);
    assert_eq!(simd_interp.status.code(), Some(0), "{}", text(&simd_interp.stderr));
    let simd_out = text(&simd_interp.stdout);
    assert!(simd_out.contains("simd_pure_eq true"), "{simd_out}");

    let simd_c_o2 = run_proto(
        &["--run-c", simd_src.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        240,
    );
    assert_eq!(simd_c_o2.status.code(), Some(0), "{}", text(&simd_c_o2.stderr));
    assert_eq!(text(&simd_c_o2.stdout), simd_out, "SIMD --run-c -O2 != interp");

    let simd_c_san = run_proto(
        &["--run-c", simd_src.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", SAN_CFLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        true,
        240,
    );
    assert_eq!(simd_c_san.status.code(), Some(0), "{}", text(&simd_c_san.stderr));
    no_findings(&text(&simd_c_san.stderr));
    assert_eq!(text(&simd_c_san.stdout), simd_out, "SIMD --run-c san != interp");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zero_post_init_allocations_stats() {
    let dir = scratch("zero_alloc");
    let src = dir.join("mlnn_zero_alloc.cm");
    let program = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.export;

fn parse_n(): Int {
    match parse_int(arg(0)) {
        Ok(v) => v,
        Err(_) => 1,
    }
}

pub fn main() {
    let n = parse_n();
    let cfg = MlnnTrainCfg {
        epochs: 1,
        warmup_steps: 1,
        lr: 0.01,
        weight_decay: 0.01,
        grad_clip: 1.0,
        dropout_p: 0.0,
        tau: 0.2,
        dae_weight: 0.2,
        margin: 0.5,
        patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["alpha beta", "gamma delta"],
        positives: ["alpha beta", "gamma delta"],
        hard_negs: ["omega psi", "theta rho"],
        is_cal: [0, 1],
    };
    let enc = match mlnn_train_biencoder_adamw(cfg, pairs, 7) {
        Ok(m) => m,
        Err(_) => { return {}; },
    };
    let rbatch = MlnnRankBatch {
        feats: [1.0, 0.5, 0.2, 0.1, -0.5, -0.2, 0.0, 0.1],
        labels: [1.0, 0.0],
        qids: [0, 0],
        hard_conflict: [0, 1],
        is_cal: [0, 0],
        d_feat: 4,
    };
    let ranker = match mlnn_train_ranker_adamw(cfg, rbatch, 7) {
        Ok(r) => r,
        Err(_) => { return {}; },
    };
    let blob = match mlnn_export_cmodel(enc, ranker) {
        Ok(b) => b,
        Err(_) => { return {}; },
    };
    let loaded = match mlnn_load_cmodel(blob) {
        Ok(b) => b,
        Err(_) => { return {}; },
    };
    var ws = match mlnn_workspace_new(4) {
        Ok(w) => w,
        Err(_) => { return {}; },
    };
    let tok = bytes_from_str("alpha beta gamma");
    var out_i8 = bytes_new(64);
    let cands: Vec[Float] = [1.0, 0.5, 0.2, 0.1, -0.5, -0.2, 0.0, 0.1];
    var out_probs: Vec[Float] = [];
    // Warmup out_probs capacity
    discard mlnn_wide_deep_res2_score(cands, 2, 4, loaded.ranker, ws, out_probs);

    var sum_b = 0;
    var sum_p = 0.0;
    var i = 0;
    while i < n {
        discard mlnn_char_cnn_pool(tok, loaded.enc.cnn, ws);
        discard mlnn_mhsa_1block_encode(loaded.enc, ws, out_i8);
        discard mlnn_wide_deep_res2_score(cands, 2, 4, loaded.ranker, ws, out_probs);
        sum_b = sum_b + widen(bytes_get_i8(out_i8, 0));
        sum_p = sum_p + out_probs[0];
        i = i + 1;
    }
    print("done", sum_b, sum_p > -1e30);
}
"#;
    fs::write(&src, program).expect("write zero_alloc.cm");
    let c_file = dir.join("mlnn_zero_alloc.c");
    emit_from_mir(&src, &c_file, "1");
    let exe = dir.join("mlnn_zero_alloc");
    compile_c(&c_file, &exe, None, &["-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);

    let run_n = |n: &str| -> (String, BTreeMap<String, u64>) {
        let mut cmd = Command::new(&exe);
        cmd.arg(n).env("CAIMAN_STATS", "1");
        let out = common::output_within(&mut cmd, common::scaled(120), "zero_alloc run")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        (text(&out.stdout), parse_stats(&text(&out.stderr)))
    };

    let (_, st5) = run_n("5");
    let (_, st2000) = run_n("2000");
    println!(
        "mlnn zero_alloc_stats n=5: allocs={} live={} peak_live_bytes={} alloc_grow={} | n=2000: allocs={} live={} peak_live_bytes={} alloc_grow={}",
        st5["allocs"], st5["live"], st5["peak_live_bytes"], st5["alloc_grow"],
        st2000["allocs"], st2000["live"], st2000["peak_live_bytes"], st2000["alloc_grow"]
    );
    assert_eq!(st5["allocs"], st2000["allocs"], "heap allocs grew after init");
    assert_eq!(st5["live"], st2000["live"], "live blocks grew after init");
    assert_eq!(st5["peak_live_bytes"], st2000["peak_live_bytes"], "peak_live_bytes grew after init");
    assert_eq!(st5["alloc_grow"], st2000["alloc_grow"], "alloc_grow grew after init");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn aot_emitted_cm_parity_and_sub_50us_c_o2_latency() {
    let dir = scratch("aot");
    let gen_src = dir.join("gen_aot.cm");
    let gen_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.export;

pub fn main() {
    let cfg = MlnnTrainCfg {
        epochs: 1,
        warmup_steps: 1,
        lr: 0.01,
        weight_decay: 0.01,
        grad_clip: 1.0,
        dropout_p: 0.1,
        tau: 0.2,
        dae_weight: 0.25,
        margin: 0.5,
        patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["alpha beta gamma", "delta epsilon"],
        positives: ["alpha beta", "delta eta"],
        hard_negs: ["omega psi", "theta rho"],
        is_cal: [0, 1],
    };
    let enc = match mlnn_train_biencoder_adamw(cfg, pairs, 99) {
        Ok(m) => m,
        Err(_) => { return {}; },
    };
    let rbatch = MlnnRankBatch {
        feats: [1.5, 0.8, 0.4, 0.2, -0.5, -0.3, 0.1, 0.0],
        labels: [1.0, 0.0],
        qids: [0, 0],
        hard_conflict: [0, 1],
        is_cal: [0, 0],
        d_feat: 4,
    };
    let ranker = match mlnn_train_ranker_adamw(cfg, rbatch, 99) {
        Ok(r) => r,
        Err(_) => { return {}; },
    };
    match mlnn_emit_aot_cm(enc, ranker, "demo_mlnn") {
        Ok(cm_src) => {
            var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { return {}; } };
            var ref_short = bytes_new(64);
            discard mlnn_char_cnn_pool(bytes_from_str("abcdef x"), enc.cnn, ws);
            discard mlnn_mhsa_1block_encode(enc, ws, ref_short);
            var s = "";
            var i = 0;
            while i < 64 {
                if i > 0 { s = s + ","; }
                s = s + int_str(widen(bytes_get_i8(ref_short, i)));
                i = i + 1;
            }
            print("REF_SHORT:" + s);
            print(cm_src);
        },
        Err(_) => print("EMIT_ERR"),
    }
}
"#;
    fs::write(&gen_src, gen_prog).expect("write gen_aot.cm");
    let gen_out = run_proto(&[gen_src.to_str().unwrap()], &[], false, 180);
    assert_eq!(gen_out.status.code(), Some(0), "{}", text(&gen_out.stderr));
    let raw_out = text(&gen_out.stdout);
    let (ref_short_line, aot_cm) = raw_out.split_once('\n').expect("REF_SHORT line");
    let ref_short = ref_short_line.strip_prefix("REF_SHORT:").expect("REF_SHORT prefix");
    assert!(!aot_cm.contains("EMIT_ERR"), "aot emit failed");
    assert!(aot_cm.contains("@export(symbol: \"demo_mlnn_encode_i8x64\")"), "{aot_cm}");
    assert!(aot_cm.contains("@export(symbol: \"demo_mlnn_rank_score\")"), "{aot_cm}");
    assert!(aot_cm.contains("import std.num;"), "{aot_cm}");
    assert!(!aot_cm.contains("@foreign"), "AOT module must have zero @foreign");
    assert!(!aot_cm.contains("Foreign["), "AOT module must have zero Foreign effects");

    // Strip @export(...) lines for standalone pre-M2 execution check + C -O2 latency measurement
    let stripped: String = aot_cm
        .lines()
        .filter(|l| !l.trim_start().starts_with("@export("))
        .collect::<Vec<_>>()
        .join("\n");
    let driver_cm = dir.join("aot_driver.cm");
    let harness = format!(
        "{stripped}\n\npub fn main() with Clock {{\n    let iters = match parse_int(arg(0)) {{ Ok(v) => v, Err(_) => 1 }};\n    let tok = bytes_from_str(\"alpha beta gamma\");\n    var out_i8 = bytes_new(64);\n    var out_short = bytes_new(64);\n    let rc_short = demo_mlnn_encode_i8x64(bytes_from_str(\"abcdef x\"), out_short);\n    var short_csv = \"\";\n    var si = 0;\n    while si < 64 {{ if si > 0 {{ short_csv = short_csv + \",\"; }} short_csv = short_csv + int_str(widen(bytes_get_i8(out_short, si))); si = si + 1; }}\n    var cands_be = bytes_new(2 * 4 * 8);\n    bytes_put_be(cands_be, 0, 8, float_bits(1.5));\n    bytes_put_be(cands_be, 8, 8, float_bits(0.8));\n    bytes_put_be(cands_be, 16, 8, float_bits(0.4));\n    bytes_put_be(cands_be, 24, 8, float_bits(0.2));\n    bytes_put_be(cands_be, 32, 8, float_bits(-0.5));\n    bytes_put_be(cands_be, 40, 8, float_bits(-0.3));\n    bytes_put_be(cands_be, 48, 8, float_bits(0.1));\n    bytes_put_be(cands_be, 56, 8, float_bits(0.0));\n    var probs_be = bytes_new(3 * 8);\n    let t_start = monotonic_ms();\n    var i = 0;\n    var rc1 = 0;\n    var rc2 = 0;\n    while i < iters {{\n        rc1 = demo_mlnn_encode_i8x64(tok, out_i8);\n        i = i + 1;\n    }}\n    let dt_enc = monotonic_ms() - t_start;\n    rc2 = demo_mlnn_rank_score(cands_be, 2, 4, probs_be);\n    print(\"rc\", rc1, rc2, rc_short);\n    print(\"short_csv\", short_csv);\n    print(\"dt_enc_ms\", dt_enc);\n    print(\"i8_0\", widen(bytes_get_i8(out_i8, 0)), widen(bytes_get_i8(out_i8, 63)));\n    print(\"p0\", float_from_bits(bytes_get_be(probs_be, 0, 8)));\n    print(\"pnull\", float_from_bits(bytes_get_be(probs_be, 16, 8)));\n}}\n"
    );
    fs::write(&driver_cm, harness).expect("write aot_driver.cm");

    let interp = run_proto(&[driver_cm.to_str().unwrap(), "1"], &[], false, 180);
    assert_eq!(interp.status.code(), Some(0), "aot interp failed:\n{}", text(&interp.stderr));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("rc 0 0 0"), "{interp_out}");
    assert!(
        interp_out.contains(&format!("short_csv {ref_short}")),
        "AOT short-token output mismatch vs mlnn_mhsa_1block_encode!\nwant: {ref_short}\ngot:\n{interp_out}"
    );

    let c_file = dir.join("aot_driver.c");
    emit_from_mir(&driver_cm, &c_file, "1");
    let exe_o2 = dir.join("aot_driver_o2");
    compile_c(&c_file, &exe_o2, None, &["-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);

    // Bit-exactness check (1 iteration, ignore dt_enc_ms line)
    let mut cmd_1 = Command::new(&exe_o2);
    cmd_1.arg("1");
    let out_1 = common::output_within(&mut cmd_1, common::scaled(60), "aot C -O2 1")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_1.status.code(), Some(0));
    let strip_dt = |s: &str| -> String {
        s.lines().filter(|l| !l.starts_with("dt_enc_ms ")).collect::<Vec<_>>().join("\n")
    };
    assert_eq!(strip_dt(&text(&out_1.stdout)), strip_dt(&interp_out), "AOT C -O2 != interp");

    // Latency check: 5000 Bi-Encoder inferences in C -O2 measured in-process via monotonic_ms() must average < 50 us
    let mut cmd_5000 = Command::new(&exe_o2);
    cmd_5000.arg("5000");
    let out_5000 = common::output_within(&mut cmd_5000, common::scaled(60), "aot C -O2 5000")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_5000.status.code(), Some(0));
    let dt_ms: f64 = text(&out_5000.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("dt_enc_ms "))
        .and_then(|v| v.trim().parse().ok())
        .expect("dt_enc_ms");
    let per_inf_us = (dt_ms * 1000.0) / 5000.0;
    println!("AOT C -O2 encode latency: {per_inf_us:.2} us/iter (5000 iters in {dt_ms} ms)");
    assert!(
        per_inf_us < 50.0,
        "AOT C -O2 inference too slow: {per_inf_us:.2} us/iter (limit < 50 us)"
    );

    // Sanitizer check on AOT C
    let exe_san = dir.join("aot_driver_san");
    compile_c(
        &c_file,
        &exe_san,
        None,
        &[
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
    cmd_san.arg("1").env("ASAN_OPTIONS", "detect_leaks=1");
    let out_san = common::output_within(&mut cmd_san, common::scaled(60), "aot C san")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_san.status.code(), Some(0), "{}", text(&out_san.stderr));
    no_findings(&text(&out_san.stderr));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn aot_rejects_reserved_prefixes_and_nonfinite_weights() {
    let dir = scratch("aot_validation_repro");
    let src = dir.join("aot_validation_repro.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.export;

fn zf(n: Int, v: Float): Vec[Float] {
    var r: Vec[Float] = [];
    var i = 0;
    while i < n { vec_push(r, v); i = i + 1; }
    r
}

fn zi(n: Int, v: Int): Vec[Int] {
    var r: Vec[Int] = [];
    var i = 0;
    while i < n { vec_push(r, v); i = i + 1; }
    r
}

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

pub fn main() {
    let cnn = MlnnCharCnn {
        char_emb: zi(512, 1), conv3_w: zi(528, 1), conv4_w: zi(672, 1),
        conv5_w: zi(840, 1), conv_b: zi(64, 0), use_gelu: false,
    };
    let enc = MlnnBiEncoder {
        cnn: cnn, ln1_g: zf(64, 1.0), ln1_b: zf(64, 0.0),
        wq: zi(4096, 1), wk: zi(4096, 1), wv: zi(4096, 1), wo: zi(4096, 1),
        ln2_g: zf(64, 1.0), ln2_b: zf(64, 0.0),
        ffn_w1: zi(2048, 1), ffn_b1: zi(32, 0), ffn_w2: zi(2048, 1), ffn_b2: zi(64, 0),
        attn_pool_w: zf(64, 0.1),
    };
    var rk = MlnnResRanker {
        d_feat: 4, w1: zf(128, 0.1), b1: zf(32, 0.0), w2: zf(512, 0.05), b2: zf(16, 0.0),
        w3: zf(256, 0.05), b3: zf(16, 0.0), w_deep_out: zf(16, 0.1), b_deep_out: 0.0,
        w_wide: zf(4, 0.2), b_wide: 0.0, null_logit: 0.0, temp: 1.0,
    };
    print("rt_pref", match mlnn_emit_aot_cm(enc, rk, "rt_foo") { Ok(_) => "OK", Err(e) => err_tag(e) });
    print("cmrt_pref", match mlnn_emit_aot_cm(enc, rk, "cm_runtime") { Ok(_) => "OK", Err(e) => err_tag(e) });
    rk.w1[0] = 0.0 / 0.0;
    print("nan_w", match mlnn_emit_aot_cm(enc, rk, "valid_pkg") { Ok(_) => "OK", Err(e) => err_tag(e) });
}
"#;
    fs::write(&src, prog).expect("write aot_validation_repro.cm");
    let out = run_proto(&[src.to_str().unwrap()], &[], false, 120);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let _ = fs::remove_dir_all(&dir);
    assert!(stdout.contains("rt_pref InvalidParam"), "mlnn_emit_aot_cm must reject `rt_` prefix:\n{stdout}");
    assert!(stdout.contains("cmrt_pref InvalidParam"), "mlnn_emit_aot_cm must reject `cm_runtime` prefix:\n{stdout}");
    assert!(stdout.contains("nan_w NonFinite"), "mlnn_emit_aot_cm must reject non-finite weights:\n{stdout}");
}

#[test]
fn training_improves_loss_and_respects_qid_and_cal_split() {
    let dir = scratch("train_empirical");
    let src = dir.join("train_empirical.cm");
    let prog = r#"import std.num;
import std.embed_int8.embed_int8;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;

fn dot_i8(a: borrow Bytes, b: borrow Bytes): Int {
    match embed_dot64_pure(a, b) { Ok(v) => v, Err(_) => -999999 }
}

fn enc_text(enc: borrow MlnnBiEncoder, ws: var MlnnWorkspace, s: Str): Bytes {
    var out = bytes_new(64);
    discard mlnn_char_cnn_pool(bytes_from_str(s), enc.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc, ws, out);
    out
}

pub fn main() {
    var ws = match mlnn_workspace_new(8) { Ok(w) => w, Err(_) => { return {}; } };
    let pairs = MlnnPairBatch {
        anchors: [
            "alpha beta",
            "gamma delta",
            "epsilon zeta",
            "theta iota",
            "kappa lambda"
        ],
        positives: [
            "alpha beta",
            "gamma delta",
            "epsilon zeta",
            "theta iota",
            "kappa lambda"
        ],
        hard_negs: [
            "zzzz xxxx",
            "yyyy wwww",
            "qqqq rrrr",
            "vvvv uuuu",
            "mmmm nnnn"
        ],
        is_cal: [0, 0, 0, 0, 1],
    };
    let cfg1 = MlnnTrainCfg {
        epochs: 1, warmup_steps: 1, lr: 0.04, weight_decay: 0.0, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.2, dae_weight: 0.1, margin: 0.5, patience: 2,
    };
    let cfg8 = MlnnTrainCfg {
        epochs: 8, warmup_steps: 1, lr: 0.04, weight_decay: 0.0, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.2, dae_weight: 0.1, margin: 0.5, patience: 8,
    };
    let e8 = match mlnn_train_biencoder_adamw(cfg8, pairs, 11) { Ok(m) => m, Err(_) => { return {}; } };
    let a0 = enc_text(e8, ws, "alpha beta");
    let p0 = enc_text(e8, ws, "alpha beta");
    let hn0 = enc_text(e8, ws, "zzzz xxxx");
    let ib0 = enc_text(e8, ws, "gamma delta");
    let sp = dot_i8(a0, p0);
    let shn = dot_i8(a0, hn0);
    let sib = dot_i8(a0, ib0);
    print("enc_pos_gt_hn", sp > shn, sp, shn);
    print("enc_pos_gt_inbatch", sp > sib, sp, sib);

    // Ranker: 2 training qids (0, 1) + 1 held-out cal qid (2)
    let rb_a = MlnnRankBatch {
        feats: [
            2.0, 1.5, 1.0, 0.5,   -1.5, -1.0, -0.5, -0.2,
            1.8, 1.2, 0.8, 0.4,   -1.2, -0.8, -0.4, -0.1,
            2.1, 1.4, 0.9, 0.3,   -1.4, -0.9, -0.3, -0.2
        ],
        labels: [1.0, 0.0, 1.0, 0.0, 1.0, 0.0],
        qids: [0, 0, 1, 1, 2, 2],
        hard_conflict: [0, 1, 0, 1, 0, 1],
        is_cal: [0, 0, 0, 0, 1, 1],
        d_feat: 4,
    };
    let rk1 = match mlnn_train_ranker_adamw(cfg1, rb_a, 11) { Ok(r) => r, Err(_) => { return {}; } };
    let rk8 = match mlnn_train_ranker_adamw(cfg8, rb_a, 11) { Ok(r) => r, Err(_) => { return {}; } };
    let test_cands: Vec[Float] = [2.0, 1.5, 1.0, 0.5, -1.5, -1.0, -0.5, -0.2];
    var p1: Vec[Float] = [];
    var p8: Vec[Float] = [];
    discard mlnn_wide_deep_res2_score(test_cands, 2, 4, rk1, ws, p1);
    discard mlnn_wide_deep_res2_score(test_cands, 2, 4, rk8, ws, p8);
    let m1 = p1[0] - p1[1];
    let m8 = p8[0] - p8[1];
    print("rk_pos_gt_conf", p8[0] > p8[1], p8[0], p8[1]);
    print("rk_margin_improved", m8 > m1, m1, m8);

    // Per-qid grouping check: qids=[0,0,1,1] vs qids=[0,0,0,0] on same rows must differ
    let rb_same_q = MlnnRankBatch {
        feats: [
            2.0, 1.5, 1.0, 0.5,   -1.5, -1.0, -0.5, -0.2,
            1.8, 1.2, 0.8, 0.4,   -1.2, -0.8, -0.4, -0.1,
            2.1, 1.4, 0.9, 0.3,   -1.4, -0.9, -0.3, -0.2
        ],
        labels: [1.0, 0.0, 1.0, 0.0, 1.0, 0.0],
        qids: [0, 0, 0, 0, 2, 2],
        hard_conflict: [0, 1, 0, 1, 0, 1],
        is_cal: [0, 0, 0, 0, 1, 1],
        d_feat: 4,
    };
    let rk_sq = match mlnn_train_ranker_adamw(cfg8, rb_same_q, 11) { Ok(r) => r, Err(_) => { return {}; } };
    var psq: Vec[Float] = [];
    discard mlnn_wide_deep_res2_score(test_cands, 2, 4, rk_sq, ws, psq);
    print("rk_qid_differs", float_bits(p8[0]) != float_bits(psq[0]));

    // Calibration early stopping check: flip cal labels to contradict train -> patience=1 stops early so output differs from patience=8
    let rb_bad_cal = MlnnRankBatch {
        feats: [
            2.0, 1.5, 1.0, 0.5,   -1.5, -1.0, -0.5, -0.2,
            1.8, 1.2, 0.8, 0.4,   -1.2, -0.8, -0.4, -0.1,
            2.1, 1.4, 0.9, 0.3,   -1.4, -0.9, -0.3, -0.2
        ],
        labels: [1.0, 0.0, 1.0, 0.0, 0.0, 1.0],
        qids: [0, 0, 1, 1, 2, 2],
        hard_conflict: [0, 1, 0, 1, 1, 0],
        is_cal: [0, 0, 0, 0, 1, 1],
        d_feat: 4,
    };
    let cfg_es = MlnnTrainCfg {
        epochs: 8, warmup_steps: 1, lr: 0.04, weight_decay: 0.0, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.2, dae_weight: 0.1, margin: 0.5, patience: 1,
    };
    let rk_es = match mlnn_train_ranker_adamw(cfg_es, rb_bad_cal, 11) { Ok(r) => r, Err(_) => { return {}; } };
    var pes: Vec[Float] = [];
    discard mlnn_wide_deep_res2_score(test_cands, 2, 4, rk_es, ws, pes);
    print("rk_cal_early_stop", float_bits(p8[0]) != float_bits(pes[0]));
}
"#;
    fs::write(&src, prog).expect("write train_empirical.cm");
    let out = run_proto(&[src.to_str().unwrap()], &[], false, 180);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let _ = fs::remove_dir_all(&dir);
    assert!(stdout.contains("enc_pos_gt_hn true"), "{stdout}");
    assert!(stdout.contains("enc_pos_gt_inbatch true"), "{stdout}");
    assert!(stdout.contains("rk_pos_gt_conf true"), "{stdout}");
    assert!(stdout.contains("rk_margin_improved true"), "{stdout}");
    assert!(stdout.contains("rk_qid_differs true"), "{stdout}");
    assert!(stdout.contains("rk_cal_early_stop true"), "{stdout}");
}

#[test]
fn ascii_case_fold_and_pqrstuvwxy_collision_fix() {
    let dir = scratch("case_fold");
    let gen_src = dir.join("gen_case_fold.cm");
    let gen_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.simd_scratch;
import std.mlnn.train_adamw;
import std.mlnn.export;

fn zf(n: Int, v: Float): Vec[Float] { var r: Vec[Float] = []; var i = 0; while i < n { vec_push(r, v); i = i + 1; } r }
fn zi(n: Int, modv: Int, sc: Int): Vec[Int] { var r: Vec[Int] = []; var i = 0; while i < n { vec_push(r, ((i % modv) - modv / 2) * sc); i = i + 1; } r }

fn enc_pure(enc: borrow MlnnBiEncoder, ws: var MlnnWorkspace, s: Str): Bytes {
    var out = bytes_new(64);
    discard mlnn_char_cnn_pool(bytes_from_str(s), enc.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc, ws, out);
    out
}

fn enc_simd(enc: borrow MlnnBiEncoder, ws: var MlnnWorkspace, s: Str): Bytes with Foreign[MlnnSimd] {
    var out = bytes_new(64);
    discard mlnn_char_cnn_pool_simd(bytes_from_str(s), enc.cnn, ws);
    discard mlnn_mhsa_1block_encode_simd(enc, ws, out);
    out
}

fn enc_scratch(enc: borrow MlnnBiEncoder, ws: var MlnnWorkspace, sc: var Bytes, s: Str): Bytes with Foreign[MlnnSimd] {
    var out = bytes_new(64);
    discard mlnn_char_cnn_pool_simd_scratch(bytes_from_str(s), enc.cnn, ws, sc);
    discard mlnn_mhsa_1block_encode_simd_scratch(enc, ws, sc, out);
    out
}

pub fn main() with Foreign[MlnnSimd] {
    let cnn = MlnnCharCnn {
        char_emb: zi(512, 13, 19), conv3_w: zi(528, 7, 11), conv4_w: zi(672, 9, 9),
        conv5_w: zi(840, 11, 7), conv_b: zi(64, 5, 13), use_gelu: true,
    };
    let enc = MlnnBiEncoder {
        cnn: cnn, ln1_g: zf(64, 1.0), ln1_b: zf(64, 0.0),
        wq: zi(4096, 11, 9), wk: zi(4096, 7, 11), wv: zi(4096, 13, 7), wo: zi(4096, 9, 8),
        ln2_g: zf(64, 1.0), ln2_b: zf(64, 0.0),
        ffn_w1: zi(2048, 7, 9), ffn_b1: zi(32, 3, 11), ffn_w2: zi(2048, 11, 7), ffn_b2: zi(64, 5, 9),
        attn_pool_w: zf(64, 0.125),
    };
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { return {}; } };
    var sc = mlnn_simd_scratch_new();

    let p_low = enc_pure(enc, ws, "pqrstuvwxy");
    let p_dig = enc_pure(enc, ws, "0123456789");
    let p_up = enc_pure(enc, ws, "PQRSTUVWXY");
    print("pqrs_ne_digits_pure", !bytes_eq(p_low, 0, p_dig, 0, 64));
    print("pqrs_eq_upper_pure", bytes_eq(p_low, 0, p_up, 0, 64));

    let a_low_p = enc_pure(enc, ws, "alpha 500mg");
    let a_up_p = enc_pure(enc, ws, "ALPHA 500MG");
    let a_low_s = enc_simd(enc, ws, "alpha 500mg");
    let a_up_s = enc_simd(enc, ws, "ALPHA 500MG");
    let a_low_sc = enc_scratch(enc, ws, sc, "alpha 500mg");
    let a_up_sc = enc_scratch(enc, ws, sc, "ALPHA 500MG");
    print("alpha_pure_eq", bytes_eq(a_low_p, 0, a_up_p, 0, 64));
    print("alpha_simd_eq", bytes_eq(a_low_s, 0, a_up_s, 0, 64) && bytes_eq(a_low_p, 0, a_low_s, 0, 64));
    print("alpha_scratch_eq", bytes_eq(a_low_sc, 0, a_up_sc, 0, 64) && bytes_eq(a_low_p, 0, a_low_sc, 0, 64));

    // Training path (_te_tok_drop) case invariance
    let cfg = MlnnTrainCfg {
        epochs: 2, warmup_steps: 1, lr: 0.02, weight_decay: 0.0, grad_clip: 1.0,
        dropout_p: 0.1, tau: 0.2, dae_weight: 0.2, margin: 0.5, patience: 2,
    };
    let pl = MlnnPairBatch { anchors: ["pqrstuvwxy 500mg"], positives: ["alpha 500mg"], hard_negs: ["0123456789 100g"], is_cal: [0] };
    let pu = MlnnPairBatch { anchors: ["PQRSTUVWXY 500MG"], positives: ["ALPHA 500MG"], hard_negs: ["0123456789 100G"], is_cal: [0] };
    let el = match mlnn_train_biencoder_adamw(cfg, pl, 7) { Ok(m) => m, Err(_) => { return {}; } };
    let eu = match mlnn_train_biencoder_adamw(cfg, pu, 7) { Ok(m) => m, Err(_) => { return {}; } };
    let tl = enc_pure(el, ws, "pqrstuvwxy 500mg");
    let tu = enc_pure(eu, ws, "PQRSTUVWXY 500MG");
    print("train_case_inv_eq", bytes_eq(tl, 0, tu, 0, 64));

    // Emit AOT module to verify _aot_tok too
    let rk = MlnnResRanker {
        d_feat: 4, w1: zf(128, 0.1), b1: zf(32, 0.0), w2: zf(512, 0.05), b2: zf(16, 0.0),
        w3: zf(256, 0.05), b3: zf(16, 0.0), w_deep_out: zf(16, 0.1), b_deep_out: 0.0,
        w_wide: zf(4, 0.2), b_wide: 0.0, null_logit: -0.5, temp: 1.0,
    };
    match mlnn_emit_aot_cm(enc, rk, "cf_aot") {
        Ok(src) => {
            var s = "";
            var i = 0;
            while i < 64 { if i > 0 { s = s + ","; } s = s + int_str(widen(bytes_get_i8(a_low_p, i))); i = i + 1; }
            print("REF_ALPHA:" + s);
            var sd = "";
            i = 0;
            while i < 64 { if i > 0 { sd = sd + ","; } sd = sd + int_str(widen(bytes_get_i8(p_dig, i))); i = i + 1; }
            print("REF_DIG:" + sd);
            print(src);
        },
        Err(_) => print("EMIT_ERR"),
    }
}
"#;
    fs::write(&gen_src, gen_prog).expect("write gen_case_fold.cm");

    let interp = run_proto(&[gen_src.to_str().unwrap()], &[], false, 180);
    assert_eq!(interp.status.code(), Some(0), "{}", text(&interp.stderr));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("pqrs_ne_digits_pure true"), "{interp_out}");
    assert!(interp_out.contains("pqrs_eq_upper_pure true"), "{interp_out}");
    assert!(interp_out.contains("alpha_pure_eq true"), "{interp_out}");
    assert!(interp_out.contains("alpha_simd_eq true"), "{interp_out}");
    assert!(interp_out.contains("alpha_scratch_eq true"), "{interp_out}");
    assert!(interp_out.contains("train_case_inv_eq true"), "{interp_out}");

    // Verify --run-c -O2 matches interpreter identically
    let run_c = run_proto(
        &["--run-c", gen_src.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        240,
    );
    assert_eq!(run_c.status.code(), Some(0), "{}", text(&run_c.stderr));
    assert_eq!(text(&run_c.stdout), interp_out, "case_fold C -O2 != interp");

    // Extract AOT module and verify _aot_tok on interp and C -O2
    let ref_alpha = interp_out
        .lines()
        .find_map(|l| l.strip_prefix("REF_ALPHA:"))
        .expect("REF_ALPHA")
        .to_string();
    let ref_dig = interp_out
        .lines()
        .find_map(|l| l.strip_prefix("REF_DIG:"))
        .expect("REF_DIG")
        .to_string();
    let aot_start = interp_out.find("// @generated by std/mlnn/export.cm").expect("aot start");
    let stripped: String = interp_out[aot_start..]
        .lines()
        .filter(|l| !l.trim_start().starts_with("@export("))
        .collect::<Vec<_>>()
        .join("\n");
    let aot_driver = dir.join("aot_case_fold.cm");
    let aot_prog = format!(
        r#"{stripped}

fn csv64(b: borrow Bytes): Str {{
    var s = ""; var i = 0;
    while i < 64 {{ if i > 0 {{ s = s + ","; }} s = s + int_str(widen(bytes_get_i8(b, i))); i = i + 1; }}
    s
}}

pub fn main() {{
    var o1 = bytes_new(64); var o2 = bytes_new(64); var o3 = bytes_new(64); var o4 = bytes_new(64);
    discard cf_aot_encode_i8x64(bytes_from_str("alpha 500mg"), o1);
    discard cf_aot_encode_i8x64(bytes_from_str("ALPHA 500MG"), o2);
    discard cf_aot_encode_i8x64(bytes_from_str("pqrstuvwxy"), o3);
    discard cf_aot_encode_i8x64(bytes_from_str("0123456789"), o4);
    print("aot_alpha_eq", bytes_eq(o1, 0, o2, 0, 64));
    print("aot_pqrs_ne_dig", !bytes_eq(o3, 0, o4, 0, 64));
    print("aot_alpha_csv", csv64(o1));
    print("aot_dig_csv", csv64(o4));
}}
"#
    );
    fs::write(&aot_driver, aot_prog).expect("write aot_case_fold.cm");
    let aot_interp = run_proto(&[aot_driver.to_str().unwrap()], &[], false, 180);
    assert_eq!(aot_interp.status.code(), Some(0), "{}", text(&aot_interp.stderr));
    let aot_out = text(&aot_interp.stdout);
    assert!(aot_out.contains("aot_alpha_eq true"), "{aot_out}");
    assert!(aot_out.contains("aot_pqrs_ne_dig true"), "{aot_out}");
    assert!(aot_out.contains(&format!("aot_alpha_csv {ref_alpha}")), "{aot_out}");
    assert!(aot_out.contains(&format!("aot_dig_csv {ref_dig}")), "{aot_out}");

    let aot_c = run_proto(
        &["--run-c", aot_driver.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        180,
    );
    assert_eq!(aot_c.status.code(), Some(0), "{}", text(&aot_c.stderr));
    assert_eq!(text(&aot_c.stdout), aot_out, "AOT case_fold C -O2 != interp");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn seeded_per_epoch_shuffle_determinism_and_variation() {
    let dir = scratch("shuffle");
    let src = dir.join("shuffle_test.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;

fn enc_sig(e: borrow MlnnBiEncoder, ws: var MlnnWorkspace, s: Str): Bytes {
    var out = bytes_new(64);
    discard mlnn_char_cnn_pool(bytes_from_str(s), e.cnn, ws);
    discard mlnn_mhsa_1block_encode(e, ws, out);
    out
}

pub fn main() {
    let cfg = MlnnTrainCfg {
        epochs: 3, warmup_steps: 1, lr: 0.02, weight_decay: 0.01, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.2, dae_weight: 0.1, margin: 0.5, patience: 3,
    };
    let pairs = MlnnPairBatch {
        anchors: [
            "alpha 500mg", "beta 250ml", "gamma 100g", "delta 50mg", "epsilon 20ml",
            "zeta 10mg", "eta 300ml", "theta 400g", "iota 15mg", "kappa 60ml"
        ],
        positives: [
            "alpha 500mg tab", "beta 250ml sol", "gamma 100g pwd", "delta 50mg cap", "epsilon 20ml amp",
            "zeta 10mg tab", "eta 300ml syr", "theta 400g pwd", "iota 15mg cap", "kappa 60ml sol"
        ],
        hard_negs: [
            "alpha 100mg", "beta 500ml", "gamma 200g", "delta 10mg", "epsilon 100ml",
            "zeta 50mg", "eta 100ml", "theta 100g", "iota 75mg", "kappa 120ml"
        ],
        is_cal: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    };
    let e42a = match mlnn_train_biencoder_adamw(cfg, pairs, 42) { Ok(m) => m, Err(_) => { return {}; } };
    let e42b = match mlnn_train_biencoder_adamw(cfg, pairs, 42) { Ok(m) => m, Err(_) => { return {}; } };
    let e99 = match mlnn_train_biencoder_adamw(cfg, pairs, 99) { Ok(m) => m, Err(_) => { return {}; } };
    var ws = match mlnn_workspace_new(8) { Ok(w) => w, Err(_) => { return {}; } };
    let b42a = enc_sig(e42a, ws, "alpha 500mg");
    let b42b = enc_sig(e42b, ws, "alpha 500mg");
    let b99 = enc_sig(e99, ws, "alpha 500mg");
    print("enc_seed_eq", bytes_eq(b42a, 0, b42b, 0, 64));
    print("enc_seed_diff", !bytes_eq(b42a, 0, b99, 0, 64));

    let rb = MlnnRankBatch {
        feats: [
            2.0, 1.0, 0.5, 0.2,  -1.0, -0.5, -0.2, 0.0,
            1.8, 0.9, 0.4, 0.1,  -0.9, -0.4, -0.1, 0.0,
            1.5, 0.7, 0.3, 0.1,  -0.7, -0.3, -0.1, 0.0,
            1.2, 0.6, 0.2, 0.0,  -0.6, -0.2, 0.0, -0.1
        ],
        labels: [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0],
        qids: [0, 0, 1, 1, 2, 2, 3, 3],
        hard_conflict: [0, 1, 0, 1, 0, 1, 0, 1],
        is_cal: [0, 0, 0, 0, 0, 0, 0, 0],
        d_feat: 4,
    };
    let r42a = match mlnn_train_ranker_adamw(cfg, rb, 42) { Ok(r) => r, Err(_) => { return {}; } };
    let r42b = match mlnn_train_ranker_adamw(cfg, rb, 42) { Ok(r) => r, Err(_) => { return {}; } };
    let r99 = match mlnn_train_ranker_adamw(cfg, rb, 99) { Ok(r) => r, Err(_) => { return {}; } };
    let tc: Vec[Float] = [2.0, 1.0, 0.5, 0.2, -1.0, -0.5, -0.2, 0.0];
    var p42a: Vec[Float] = []; var p42b: Vec[Float] = []; var p99: Vec[Float] = [];
    discard mlnn_wide_deep_res2_score(tc, 2, 4, r42a, ws, p42a);
    discard mlnn_wide_deep_res2_score(tc, 2, 4, r42b, ws, p42b);
    discard mlnn_wide_deep_res2_score(tc, 2, 4, r99, ws, p99);
    print("rk_seed_eq", float_bits(p42a[0]) == float_bits(p42b[0]) && float_bits(p42a[1]) == float_bits(p42b[1]));
    print("rk_seed_diff", float_bits(p42a[0]) != float_bits(p99[0]));
}
"#;
    fs::write(&src, prog).expect("write shuffle_test.cm");
    let interp = run_proto(&[src.to_str().unwrap()], &[], false, 180);
    assert_eq!(interp.status.code(), Some(0), "{}", text(&interp.stderr));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("enc_seed_eq true"), "{interp_out}");
    assert!(interp_out.contains("enc_seed_diff true"), "{interp_out}");
    assert!(interp_out.contains("rk_seed_eq true"), "{interp_out}");
    assert!(interp_out.contains("rk_seed_diff true"), "{interp_out}");

    let run_c = run_proto(
        &["--run-c", src.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        180,
    );
    assert_eq!(run_c.status.code(), Some(0), "{}", text(&run_c.stderr));
    assert_eq!(text(&run_c.stdout), interp_out, "shuffle C -O2 != interp");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn finite_difference_gradcheck_all_components() {
    let dir = scratch("gradcheck");
    let src = dir.join("gradcheck.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;

fn zf(n: Int): Vec[Float] { var v: Vec[Float] = []; var i = 0; while i < n { vec_push(v, 0.0); i = i + 1; } v }
fn absf(x: Float): Float { if x < 0.0 { 0.0 - x } else { x } }

fn check_enc_range(th: var Vec[Float], pairs: borrow MlnnPairBatch, grad: borrow Vec[Float], lo: Int, hi: Int, max_active: Int): Float {
    let eps = 1e-5;
    var dummy = zf(27608);
    var worst = 0.0;
    var checked = 0;
    var i = lo;
    while i < hi && checked < max_active {
        if absf(grad[i]) > 1e-6 {
            let orig = th[i];
            th[i] = orig + eps;
            let lp = mlnn_test_enc_nce_loss_grad(th, pairs, 0.25, dummy);
            th[i] = orig - eps;
            let lm = mlnn_test_enc_nce_loss_grad(th, pairs, 0.25, dummy);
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

fn check_dae_range(th: var Vec[Float], anchor: borrow Str, tgt: borrow Vec[Float], grad: borrow Vec[Float], lo: Int, hi: Int, max_active: Int): Float {
    let eps = 1e-5;
    var dummy = zf(27608);
    var worst = 0.0;
    var checked = 0;
    var i = lo;
    while i < hi && checked < max_active {
        if absf(grad[i]) > 1e-6 {
            let orig = th[i];
            th[i] = orig + eps;
            let lp = mlnn_test_enc_dae_loss_grad(th, anchor, tgt, 0.5, dummy);
            th[i] = orig - eps;
            let lm = mlnn_test_enc_dae_loss_grad(th, anchor, tgt, 0.5, dummy);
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

pub fn main() {
    let full = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 0 };
    let enc_n = if full != 0 { 6 } else { 1 };
    let dae_n = if full != 0 { 8 } else { 1 };
    let rk_step = if full != 0 { 1 } else { 197 };

    // 1. Encoder (Char-CNN + Pre-LN + 1-Block MHSA + FFN + AttentionPool + L2-norm + InfoNCE)
    var th = mlnn_test_enc_init(42);
    let pairs = MlnnPairBatch {
        anchors: ["ALPHA 500MG"],
        positives: ["ALPHA 500MG TAB"],
        hard_negs: ["OMEGA 100MG"],
        is_cal: [0],
    };
    var grad = zf(27608);
    discard mlnn_test_enc_nce_loss_grad(th, pairs, 0.25, grad);

    let e_cemb = check_enc_range(th, pairs, grad, 0, 512, enc_n);
    let e_wq = check_enc_range(th, pairs, grad, 2744, 6840, enc_n);
    let e_ap = check_enc_range(th, pairs, grad, 23448, 23512, enc_n);
    print("err_char_emb_lt", e_cemb < 1e-5, e_cemb);
    print("err_wq_lt", e_wq < 1e-5, e_wq);
    print("err_ap_lt", e_ap < 1e-5, e_ap);
    if full != 0 {
        let e_c3 = check_enc_range(th, pairs, grad, 512, 1040, enc_n);
        let e_c4 = check_enc_range(th, pairs, grad, 1040, 1712, enc_n);
        let e_c5 = check_enc_range(th, pairs, grad, 1712, 2552, enc_n);
        let e_cb = check_enc_range(th, pairs, grad, 2552, 2616, enc_n);
        let e_ln1 = check_enc_range(th, pairs, grad, 2616, 2744, enc_n);
        let e_wk = check_enc_range(th, pairs, grad, 6840, 10936, enc_n);
        let e_wv = check_enc_range(th, pairs, grad, 10936, 15032, enc_n);
        let e_wo = check_enc_range(th, pairs, grad, 15032, 19128, enc_n);
        let e_ln2 = check_enc_range(th, pairs, grad, 19128, 19256, enc_n);
        let e_fw1 = check_enc_range(th, pairs, grad, 19256, 21304, enc_n);
        let e_fb1 = check_enc_range(th, pairs, grad, 21304, 21336, enc_n);
        let e_fw2 = check_enc_range(th, pairs, grad, 21336, 23384, enc_n);
        let e_fb2 = check_enc_range(th, pairs, grad, 23384, 23448, enc_n);
        print("err_conv345b_lt", e_c3 < 1e-5 && e_c4 < 1e-5 && e_c5 < 1e-5 && e_cb < 1e-5, e_c3, e_c4, e_c5, e_cb);
        print("err_ln12_lt", e_ln1 < 1e-5 && e_ln2 < 1e-5, e_ln1, e_ln2);
        print("err_mhsa_rest_lt", e_wk < 1e-5 && e_wv < 1e-5 && e_wo < 1e-5, e_wk, e_wv, e_wo);
        print("err_ffn_lt", e_fw1 < 1e-5 && e_fb1 < 1e-5 && e_fw2 < 1e-5 && e_fb2 < 1e-5, e_fw1, e_fb1, e_fw2, e_fb2);
    }

    // 2. DAE (TA_OFF_DAE + upstream encoder backprop with fixed target_emb)
    var tgt_emb = zf(64);
    var ti = 0;
    while ti < 64 { tgt_emb[ti] = (float((ti % 7) - 3)) * 0.05; ti = ti + 1; }
    var dgrad = zf(27608);
    discard mlnn_test_enc_dae_loss_grad(th, "ALPHA 500MG", tgt_emb, 0.5, dgrad);
    let e_dae_w = check_dae_range(th, "ALPHA 500MG", tgt_emb, dgrad, 23512, 27608, dae_n);
    let e_dae_up = check_dae_range(th, "ALPHA 500MG", tgt_emb, dgrad, 0, 23512, dae_n);
    print("err_dae_lt", e_dae_w < 1e-5 && e_dae_up < 1e-5, e_dae_w, e_dae_up);

    // 3. 2-Block Wide&Deep Residual (ALL 983 parameters for d_feat=4 in C -O2, strided + scalars in interp)
    let n_p = 983;
    var rth = zf(n_p);
    var rrng = 1337;
    var ri = 0;
    while ri < n_p {
        rrng = (rrng * 1103515245 + 12345) & 2147483647;
        rth[ri] = (float(rrng % 1000) / 1000.0 - 0.5) * 0.1;
        ri = ri + 1;
    }
    rth[n_p - 1] = -0.5;
    let rcfg = MlnnTrainCfg {
        epochs: 1, warmup_steps: 1, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.5, dae_weight: 0.0, margin: 2.0, patience: 1,
    };
    let rbatch = MlnnRankBatch {
        feats: [1.2, 0.7, -0.4, 0.3, -0.5, 0.8, 0.2, -0.6],
        labels: [1.0, 0.0],
        qids: [0, 0],
        hard_conflict: [0, 1],
        is_cal: [0, 0],
        d_feat: 4,
    };
    var rgrad = zf(n_p);
    discard mlnn_test_rk_loss_grad(rth, rbatch, rcfg, 0, rgrad);
    var rk_worst = 0.0;
    var rk_dummy = zf(n_p);
    let eps = 1e-5;
    ri = 0;
    while ri < n_p {
        if ri % rk_step == 0 || ri >= 975 {
            let orig = rth[ri];
            rth[ri] = orig + eps;
            let lp = mlnn_test_rk_loss_grad(rth, rbatch, rcfg, 0, rk_dummy);
            rth[ri] = orig - eps;
            let lm = mlnn_test_rk_loss_grad(rth, rbatch, rcfg, 0, rk_dummy);
            rth[ri] = orig;
            let num = (lp - lm) / (2.0 * eps);
            let err = absf(rgrad[ri] - num);
            if err > rk_worst { rk_worst = err; }
        }
        ri = ri + 1;
    }
    print("err_rk_lt", rk_worst < 1e-5, rk_worst);
}
"#;
    fs::write(&src, prog).expect("write gradcheck.cm");

    let interp = run_proto(&[src.to_str().unwrap(), "0"], &[], false, 240);
    assert_eq!(interp.status.code(), Some(0), "interp failed:\n{}", text(&interp.stderr));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("err_char_emb_lt true"), "{interp_out}");
    assert!(interp_out.contains("err_wq_lt true"), "{interp_out}");
    assert!(interp_out.contains("err_ap_lt true"), "{interp_out}");
    assert!(interp_out.contains("err_dae_lt true"), "{interp_out}");
    assert!(interp_out.contains("err_rk_lt true"), "{interp_out}");

    let c_file = dir.join("gradcheck.c");
    emit_from_mir(&src, &c_file, "1");
    let exe_o2 = dir.join("gradcheck_o2");
    compile_c(&c_file, &exe_o2, None, &["-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);

    // Quick mode: interp == C -O2 bit-exact parity
    let mut cmd_q = Command::new(&exe_o2);
    cmd_q.arg("0");
    let out_q = common::output_within(&mut cmd_q, common::scaled(180), "gradcheck -O2 quick")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_q.status.code(), Some(0), "{}", text(&out_q.stderr));
    assert_eq!(
        text(&out_q.stdout),
        interp_out,
        "gradcheck C -O2 != interp!\n--- interp\n{interp_out}\n--- C\n{}",
        text(&out_q.stdout)
    );

    // Full mode: ALL 983 ranker params + deep sweep across all encoder & DAE blocks
    let mut cmd_f = Command::new(&exe_o2);
    cmd_f.arg("1");
    let out_f = common::output_within(&mut cmd_f, common::scaled(180), "gradcheck -O2 full")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_f.status.code(), Some(0), "{}", text(&out_f.stderr));
    let full_out = text(&out_f.stdout);
    println!("mlnn finite-diff gradcheck (C -O2 full):\n{full_out}");
    assert!(full_out.contains("err_char_emb_lt true"), "{full_out}");
    assert!(full_out.contains("err_conv345b_lt true"), "{full_out}");
    assert!(full_out.contains("err_ln12_lt true"), "{full_out}");
    assert!(full_out.contains("err_wq_lt true"), "{full_out}");
    assert!(full_out.contains("err_mhsa_rest_lt true"), "{full_out}");
    assert!(full_out.contains("err_ffn_lt true"), "{full_out}");
    assert!(full_out.contains("err_ap_lt true"), "{full_out}");
    assert!(full_out.contains("err_dae_lt true"), "{full_out}");
    assert!(full_out.contains("err_rk_lt true"), "{full_out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zero_post_init_simd_allocations_stats() {
    let dir = scratch("zero_alloc_simd");
    let src = dir.join("mlnn_zero_alloc_simd.cm");
    let program = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.simd_scratch;
import std.mlnn.train_adamw;

fn parse_n(): Int { match parse_int(arg(0)) { Ok(v) => v, Err(_) => 1 } }
fn parse_mode(): Int { match parse_int(arg(1)) { Ok(v) => v, Err(_) => 0 } }

pub fn main() with Foreign[MlnnSimd] {
    let n = parse_n();
    let mode = parse_mode();
    let cfg = MlnnTrainCfg {
        epochs: 1, warmup_steps: 1, lr: 0.01, weight_decay: 0.01, grad_clip: 1.0,
        dropout_p: 0.0, tau: 0.2, dae_weight: 0.2, margin: 0.5, patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["alpha beta", "gamma delta"],
        positives: ["alpha beta", "gamma delta"],
        hard_negs: ["omega psi", "theta rho"],
        is_cal: [0, 1],
    };
    let enc = match mlnn_train_biencoder_adamw(cfg, pairs, 7) { Ok(m) => m, Err(_) => { return {}; } };
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { return {}; } };
    var sc = mlnn_simd_scratch_new();
    let tok = bytes_from_str("alpha 500mg");
    var out_i8 = bytes_new(64);
    var sum_b = 0;
    var i = 0;
    while i < n {
        if mode == 0 {
            discard mlnn_char_cnn_pool_simd_scratch(tok, enc.cnn, ws, sc);
            discard mlnn_mhsa_1block_encode_simd_scratch(enc, ws, sc, out_i8);
        } else {
            discard mlnn_char_cnn_pool_simd(tok, enc.cnn, ws);
            discard mlnn_mhsa_1block_encode_simd(enc, ws, out_i8);
        }
        sum_b = sum_b + widen(bytes_get_i8(out_i8, 0));
        i = i + 1;
    }
    print("done", sum_b);
}
"#;
    fs::write(&src, program).expect("write mlnn_zero_alloc_simd.cm");
    let c_file = dir.join("mlnn_zero_alloc_simd.c");
    let emit_out = run_proto(
        &["--emit-c", src.to_str().unwrap(), "-o", c_file.to_str().unwrap()],
        &[],
        false,
        180,
    );
    assert!(
        emit_out.status.success(),
        "--emit-c failed:\nstdout:\n{}\nstderr:\n{}",
        text(&emit_out.stdout),
        text(&emit_out.stderr)
    );
    let exe = dir.join("mlnn_zero_alloc_simd");
    let simd_c = repo().join("std/mlnn/cm_mlnn_simd.c");
    compile_c(&c_file, &exe, Some(&simd_c), &["-O2", "-ffp-contract=off", "-Wall", "-Werror"], false);

    let run_nm = |n: &str, mode: &str| -> BTreeMap<String, u64> {
        let mut cmd = Command::new(&exe);
        cmd.args([n, mode]).env("CAIMAN_STATS", "1");
        let out = common::output_within(&mut cmd, common::scaled(120), "zero_alloc_simd run")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        parse_stats(&text(&out.stderr))
    };

    // Scratch SIMD path: zero allocations in steady state (allocs, live, peak_live_bytes, alloc_grow all constant)
    let st5 = run_nm("5", "0");
    let st2000 = run_nm("2000", "0");
    println!(
        "mlnn simd_scratch stats n=5: allocs={} live={} peak_live_bytes={} alloc_grow={} | n=2000: allocs={} live={} peak_live_bytes={} alloc_grow={}",
        st5["allocs"], st5["live"], st5["peak_live_bytes"], st5["alloc_grow"],
        st2000["allocs"], st2000["live"], st2000["peak_live_bytes"], st2000["alloc_grow"]
    );
    assert_eq!(st5["allocs"], st2000["allocs"], "simd_scratch heap allocs grew after init");
    assert_eq!(st5["live"], st2000["live"], "simd_scratch live blocks grew after init");
    assert_eq!(st5["peak_live_bytes"], st2000["peak_live_bytes"], "simd_scratch peak_live_bytes grew after init");
    assert_eq!(st5["alloc_grow"], st2000["alloc_grow"], "simd_scratch alloc_grow grew after init");
    assert_eq!(st2000["alloc_grow"], 0, "simd_scratch alloc_grow must be 0");

    // Legacy SIMD signatures (arena-wrapped): live, peak_live_bytes, alloc_grow constant
    let la5 = run_nm("5", "1");
    let la2000 = run_nm("2000", "1");
    assert_eq!(la5["live"], la2000["live"], "arena simd live blocks grew after init");
    assert_eq!(la5["peak_live_bytes"], la2000["peak_live_bytes"], "arena simd peak_live_bytes grew after init");
    assert_eq!(la5["alloc_grow"], la2000["alloc_grow"], "arena simd alloc_grow grew after init");
    assert_eq!(la2000["alloc_grow"], 0, "arena simd alloc_grow must be 0");

    let _ = fs::remove_dir_all(&dir);
}
