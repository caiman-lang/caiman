//! Milestone 3 Integrated E2E Test: `std/mlnn` (`B-2435`) + `@export` / `--emit-c-lib` (`B-2389`).
//! Trains a `std/mlnn` Bi-Encoder + ResRanker, emits an AOT pure-Caiman module via
//! `mlnn_emit_aot_cm`, compiles it via `caiman-proto --from-mir --emit-c-lib` to freestanding
//! `<stem>.c` + `<stem>.h`, archives into `lib<stem>.a` (`ar rcs`), links a pure C host driver,
//! verifies symbol visibility, bit-exact `interp == C .a/.h` parity, `< 50 us` C `-O2` inference
//! latency, and 0 ASan/UBSan/LSan findings (`detect_leaks=1`).

mod common;

use common::{output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn fresh_dir(sub: &str) -> PathBuf {
    let d = common::private_dir(&repo_root().join("scratch"), "mlnn_aot_e2e").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("UTF-8 path")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn run_proto(args: &[&str], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo_root()).args(args);
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_cmd(mut cmd: Command, what: &str, limit: Duration) -> Output {
    output_within(&mut cmd, limit, what).unwrap_or_else(|e| panic!("{e}"))
}

fn san_cc() -> PathBuf {
    if cfg!(target_os = "macos") {
        let p = repo_root().join("tools/macos/bin/cc");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cc")
}

fn check_no_sanitizer_findings(stderr: &str) {
    if let Some(err) = common::sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in SAN_MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

#[test]
fn mlnn_aot_emit_c_lib_static_archive_parity_latency_and_sanitizers() {
    let dir = fresh_dir("e2e");

    // 1. Train std/mlnn Bi-Encoder + ResRanker and emit AOT `.cm` module (zero Python, zero ONNX).
    let gen_cm = dir.join("train_and_emit.cm");
    let gen_src = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.export;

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
    let pairs = MlnnPairBatch {
        anchors: [
            "vector search fast",
            "neural network train",
            "conformal risk control",
            "static binary export"
        ],
        positives: [
            "fast vector index",
            "train neural net",
            "risk conformal set",
            "export static lib"
        ],
        hard_negs: [
            "weather forecast rain",
            "cooking pasta dinner",
            "mountain bike trail",
            "piano jazz chord"
        ],
        is_cal: [0, 0, 1, 1],
    };
    let enc = match mlnn_train_biencoder_adamw(cfg, pairs, 42) {
        Ok(m) => m,
        Err(_) => { print("ERR_ENC"); return {}; },
    };
    let rbatch = MlnnRankBatch {
        feats: [
            2.0, 1.5, 0.8, 0.5,
            -0.5, 0.1, -0.2, 0.0,
            -1.5, -1.0, -0.4, -0.3,
            0.1, 0.2, 0.0, -0.1,
            2.2, 1.7, 0.9, 0.6,
            -1.0, -0.8, -0.5, -0.2
        ],
        labels: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        qids: [0, 0, 0, 1, 1, 1],
        hard_conflict: [0, 1, 0, 1, 0, 0],
        is_cal: [0, 0, 0, 1, 1, 1],
        d_feat: 4,
    };
    let ranker = match mlnn_train_ranker_adamw(cfg, rbatch, 42) {
        Ok(r) => r,
        Err(_) => { print("ERR_RANK"); return {}; },
    };
    match mlnn_emit_aot_cm(enc, ranker, "caiman_mlnn") {
        Ok(src) => print(src),
        Err(_) => print("ERR_AOT"),
    }
}
"#;
    fs::write(&gen_cm, gen_src).expect("write train_and_emit.cm");
    let gen_out = run_proto(&[path_str(&gen_cm)], scaled(180));
    assert_eq!(gen_out.status.code(), Some(0), "{}", report(&gen_out));
    let aot_cm_text = text(&gen_out.stdout);
    assert!(!aot_cm_text.contains("ERR_"), "AOT generation failed:\n{aot_cm_text}");
    assert!(aot_cm_text.contains("@export(symbol: \"caiman_mlnn_encode_i8x64\")"));
    assert!(aot_cm_text.contains("@export(symbol: \"caiman_mlnn_rank_score\")"));
    assert!(!aot_cm_text.contains("@foreign"));
    assert!(!aot_cm_text.contains("Foreign["));
    let lower_aot = aot_cm_text.to_ascii_lowercase();
    assert!(!lower_aot.contains("onnx"), "AOT module must not reference ONNX");
    assert!(!lower_aot.contains("python"), "AOT module must not reference Python");

    let aot_cm_path = dir.join("mlnn_aot_model.cm");
    fs::write(&aot_cm_path, &aot_cm_text).expect("write mlnn_aot_model.cm");

    // 2. Run the exact same AOT `.cm` in the Caiman interpreter to obtain bit-exact ground truth.
    let interp_cm_path = dir.join("mlnn_aot_interp.cm");
    let interp_harness = format!(
        r#"{aot_cm_text}

fn dump_i8x64(tag: Str, b: borrow Bytes) {{
    var i = 0;
    while i < 64 {{
        print(tag, i, widen(bytes_get_i8(b, i)));
        i = i + 1;
    }}
}}

pub fn main() {{
    var out0 = bytes_new(64);
    var out1 = bytes_new(64);
    var out2 = bytes_new(64);
    let rc_e0 = caiman_mlnn_encode_i8x64(bytes_from_str("vector search fast"), out0);
    let rc_e1 = caiman_mlnn_encode_i8x64(bytes_from_str("neural network train"), out1);
    let rc_e2 = caiman_mlnn_encode_i8x64(bytes_from_str("mountain bike trail"), out2);
    print("ENC_RC", rc_e0, rc_e1, rc_e2);
    dump_i8x64("E0", out0);
    dump_i8x64("E1", out1);
    dump_i8x64("E2", out2);

    var cands_be = bytes_new(3 * 4 * 8);
    let feats: Vec[Float] = [
        2.5, 2.0, 1.0, 0.7,
        0.1, 0.2, 0.0, -0.1,
        -1.5, -1.0, -0.4, -0.3
    ];
    var i = 0;
    while i < 12 {{
        bytes_put_be(cands_be, i * 8, 8, float_bits(feats[i]));
        i = i + 1;
    }}
    var probs_be = bytes_new(4 * 8);
    let rc_r = caiman_mlnn_rank_score(cands_be, 3, 4, probs_be);
    print("RANK_RC", rc_r);
    i = 0;
    while i < 4 {{
        print("P_BITS", i, bytes_get_be(probs_be, i * 8, 8));
        i = i + 1;
    }}
}}
"#
    );
    fs::write(&interp_cm_path, interp_harness).expect("write mlnn_aot_interp.cm");
    let interp_out = run_proto(&[path_str(&interp_cm_path)], scaled(180));
    assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
    let interp_stdout = text(&interp_out.stdout);
    assert!(interp_stdout.contains("ENC_RC 0 0 0"), "{interp_stdout}");
    assert!(interp_stdout.contains("RANK_RC 0"), "{interp_stdout}");

    // 3. Emit freestanding C11 `.c` + `.h` via `caiman-proto --from-mir --emit-c-lib`.
    let clib_dir = dir.join("clib");
    let emit_out = run_proto(
        &["--from-mir", "--emit-c-lib", path_str(&clib_dir), path_str(&aot_cm_path)],
        scaled(180),
    );
    assert_eq!(emit_out.status.code(), Some(0), "{}", report(&emit_out));

    let c_path = clib_dir.join("mlnn_aot_model.c");
    let h_path = clib_dir.join("mlnn_aot_model.h");
    assert!(c_path.exists(), "missing mlnn_aot_model.c");
    assert!(h_path.exists(), "missing mlnn_aot_model.h");

    let h_text = fs::read_to_string(&h_path).expect("read mlnn_aot_model.h");
    assert!(h_text.contains("void cm_runtime_init(void);"), "{h_text}");
    assert!(h_text.contains("void cm_runtime_shutdown(void);"), "{h_text}");
    assert!(h_text.contains("caiman_mlnn_encode_i8x64("), "{h_text}");
    assert!(h_text.contains("caiman_mlnn_rank_score("), "{h_text}");

    let c_text = fs::read_to_string(&c_path).expect("read mlnn_aot_model.c");
    assert!(!c_text.contains("\nint main("), "emitted library C must not define main()");
    assert!(c_text.contains("CM_EXPORT_VIS"), "missing CM_EXPORT_VIS");

    // 4. Compile `<stem>.c` with `-O2 -ffp-contract=off -fvisibility=hidden` into `.o`, archive with `ar rcs`.
    let obj_path = clib_dir.join("mlnn_aot_model.o");
    let archive_path = clib_dir.join("libmlnn_aot_model.a");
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
    let cc_obj_out = run_cmd(cc_obj, "cc -c -O2 -fvisibility=hidden", scaled(180));
    assert!(cc_obj_out.status.success(), "{}", report(&cc_obj_out));

    let mut ar_cmd = Command::new("ar");
    ar_cmd.args(["rcs", path_str(&archive_path), path_str(&obj_path)]);
    let ar_out = run_cmd(ar_cmd, "ar rcs", scaled(60));
    assert!(ar_out.status.success(), "{}", report(&ar_out));
    assert!(archive_path.exists(), "missing libmlnn_aot_model.a");

    // 5. Verify symbol visibility from the static archive (link `.a` into a `.so` with whole-archive
    //    so hidden internal symbols stay hidden and only CM_EXPORT_VIS symbols are exported).
    let vis_so = clib_dir.join("libmlnn_aot_model_vis.so");
    let mut vis_cmd = Command::new("cc");
    if cfg!(target_os = "macos") {
        vis_cmd.args([
            "-shared",
            "-Wl,-all_load",
            path_str(&archive_path),
            "-lm",
            "-o",
            path_str(&vis_so),
        ]);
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
    let vis_out = run_cmd(vis_cmd, "link .a -> .so for visibility check", scaled(120));
    assert!(vis_out.status.success(), "{}", report(&vis_out));

    let mut nm_cmd = Command::new("nm");
    if cfg!(target_os = "macos") {
        nm_cmd.args(["-gU", path_str(&vis_so)]);
    } else {
        nm_cmd.args(["-D", "--defined-only", path_str(&vis_so)]);
    }
    let nm_out = run_cmd(nm_cmd, "nm visibility check", scaled(30));
    assert!(nm_out.status.success(), "{}", report(&nm_out));
    let syms = text(&nm_out.stdout);
    for expected in [
        "cm_runtime_init",
        "cm_runtime_shutdown",
        "caiman_mlnn_encode_i8x64",
        "caiman_mlnn_rank_score",
    ] {
        assert!(syms.contains(expected), "missing exported symbol `{expected}` in:\n{syms}");
    }
    assert!(
        !syms.contains("__cm_impl_"),
        "internal `__cm_impl_*` symbol leaked in exported symbols:\n{syms}"
    );
    assert!(
        !syms.lines().any(|l| l.ends_with(" main") || l.ends_with(" _main")),
        "`main` leaked in exported symbols:\n{syms}"
    );

    // 6. Pure C host driver linked against `libmlnn_aot_model.a` (`-lm`).
    let host_c_path = dir.join("host_driver.c");
    let host_c = r#"#define _POSIX_C_SOURCE 200809L
#include "mlnn_aot_model.h"
#include <assert.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

static uint64_t fbits(double x) {
    uint64_t u;
    memcpy(&u, &x, sizeof u);
    return u;
}

static void put_be64(uint8_t* p, uint64_t u) {
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)(u >> (8 * (7 - i)));
}

static uint64_t get_be64(const uint8_t* p) {
    uint64_t u = 0;
    for (int i = 0; i < 8; i++) u = (u << 8) | (uint64_t)p[i];
    return u;
}

static double bits_to_double(uint64_t u) {
    double x;
    memcpy(&x, &u, sizeof x);
    return x;
}

static void print_i8x64(const char* tag, const uint8_t* buf) {
    for (int i = 0; i < 64; i++) {
        int8_t s;
        memcpy(&s, &buf[i], 1);
        printf("%s %d %d\n", tag, i, (int)s);
    }
}

int main(int argc, char** argv) {
    int run_bench = (argc > 1 && strcmp(argv[1], "--bench") == 0);

    cm_runtime_init();

    const char* s0 = "vector search fast";
    const char* s1 = "neural network train";
    const char* s2 = "mountain bike trail";
    uint8_t out0[64], out1[64], out2[64];
    int64_t rc_e0 = caiman_mlnn_encode_i8x64((const uint8_t*)s0, strlen(s0), out0, sizeof out0);
    int64_t rc_e1 = caiman_mlnn_encode_i8x64((const uint8_t*)s1, strlen(s1), out1, sizeof out1);
    int64_t rc_e2 = caiman_mlnn_encode_i8x64((const uint8_t*)s2, strlen(s2), out2, sizeof out2);
    printf("ENC_RC %" PRId64 " %" PRId64 " %" PRId64 "\n", rc_e0, rc_e1, rc_e2);
    print_i8x64("E0", out0);
    print_i8x64("E1", out1);
    print_i8x64("E2", out2);

    const double feats[12] = {
        2.5, 2.0, 1.0, 0.7,
        0.1, 0.2, 0.0, -0.1,
        -1.5, -1.0, -0.4, -0.3
    };
    uint8_t cands_be[12 * 8];
    for (int i = 0; i < 12; i++) {
        put_be64(cands_be + i * 8, fbits(feats[i]));
    }
    uint8_t probs_be[4 * 8];
    int64_t rc_r = caiman_mlnn_rank_score(cands_be, sizeof cands_be, 3, 4, probs_be, sizeof probs_be);
    printf("RANK_RC %" PRId64 "\n", rc_r);
    double p_sum = 0.0;
    for (int i = 0; i < 4; i++) {
        uint64_t bits = get_be64(probs_be + i * 8);
        double p = bits_to_double(bits);
        assert(p >= 0.0 && p <= 1.0);
        p_sum += p;
        printf("P_BITS %d %" PRId64 "\n", i, (int64_t)bits);
    }
    assert(p_sum > 0.999999 && p_sum < 1.000001);
    // p_null is index 3
    assert(bits_to_double(get_be64(probs_be + 3 * 8)) > 0.0);

    // Negative / boundary error checks
    assert(caiman_mlnn_encode_i8x64((const uint8_t*)"   ", 3, out0, sizeof out0) == -1);
    assert(caiman_mlnn_encode_i8x64((const uint8_t*)s0, strlen(s0), out0, 16) == -2);
    assert(caiman_mlnn_rank_score(cands_be, sizeof cands_be, 3, 99, probs_be, sizeof probs_be) == -1);

    if (run_bench) {
        for (int w = 0; w < 100; w++) {
            assert(caiman_mlnn_encode_i8x64((const uint8_t*)s0, strlen(s0), out0, sizeof out0) == 0);
            assert(caiman_mlnn_rank_score(cands_be, sizeof cands_be, 3, 4, probs_be, sizeof probs_be) == 0);
        }
        struct timespec t0, t1;
        const int iters = 5000;
        double enc_us = 1e18;
        double rank_us = 1e18;
        for (int r = 0; r < 3; r++) {
            clock_gettime(CLOCK_MONOTONIC, &t0);
            for (int i = 0; i < iters; i++) {
                assert(caiman_mlnn_encode_i8x64((const uint8_t*)s0, strlen(s0), out0, sizeof out0) == 0);
            }
            clock_gettime(CLOCK_MONOTONIC, &t1);
            double enc_ns = (double)(t1.tv_sec - t0.tv_sec) * 1e9 + (double)(t1.tv_nsec - t0.tv_nsec);
            double cur_enc = (enc_ns / 1000.0) / (double)iters;
            if (cur_enc < enc_us) enc_us = cur_enc;

            clock_gettime(CLOCK_MONOTONIC, &t0);
            for (int i = 0; i < iters; i++) {
                assert(caiman_mlnn_rank_score(cands_be, sizeof cands_be, 3, 4, probs_be, sizeof probs_be) == 0);
            }
            clock_gettime(CLOCK_MONOTONIC, &t1);
            double rank_ns = (double)(t1.tv_sec - t0.tv_sec) * 1e9 + (double)(t1.tv_nsec - t0.tv_nsec);
            double cur_rank = (rank_ns / 1000.0) / (double)iters;
            if (cur_rank < rank_us) rank_us = cur_rank;
        }

        fprintf(stderr, "BENCH_ENC_US=%.3f\nBENCH_RANK_US=%.3f\n", enc_us, rank_us);
    }

    cm_runtime_shutdown();
    return 0;
}
"#;
    fs::write(&host_c_path, host_c).expect("write host_driver.c");

    // Link pure C `-O2` host binary against `libmlnn_aot_model.a` (`-lm`).
    let host_o2 = dir.join("host_o2");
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
    let link_o2_out = run_cmd(link_o2, "link host_o2 against libmlnn_aot_model.a", scaled(120));
    assert!(link_o2_out.status.success(), "{}", report(&link_o2_out));

    let mut run_o2 = Command::new(&host_o2);
    run_o2.arg("--bench");
    let o2_out = run_cmd(run_o2, "run host_o2 --bench", scaled(120));
    assert_eq!(o2_out.status.code(), Some(0), "{}", report(&o2_out));
    assert_eq!(
        text(&o2_out.stdout),
        interp_stdout,
        "C -O2 (.a/.h) differs from interpreter!\n--- interp\n{interp_stdout}\n--- C\n{}",
        text(&o2_out.stdout)
    );

    let o2_err = text(&o2_out.stderr);
    let enc_us: f64 = o2_err
        .lines()
        .find_map(|l| l.strip_prefix("BENCH_ENC_US="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("missing BENCH_ENC_US in stderr:\n{o2_err}"));
    let rank_us: f64 = o2_err
        .lines()
        .find_map(|l| l.strip_prefix("BENCH_RANK_US="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("missing BENCH_RANK_US in stderr:\n{o2_err}"));
    println!("mlnn AOT C -O2 (.a/.h): encode_i8x64={enc_us:.2} us/iter, rank_score={rank_us:.2} us/iter");
    assert!(
        enc_us < 50.0,
        "AOT C -O2 encode_i8x64 latency {enc_us:.2} us >= 50.0 us"
    );
    assert!(
        rank_us < 50.0,
        "AOT C -O2 rank_score latency {rank_us:.2} us >= 50.0 us"
    );

    // 7. Compile & run exact same `.c` + `.h` + C host driver under ASan+UBSan+LSan (`tools/macos/bin/cc` on macOS).
    let host_san = dir.join("host_san");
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
    let link_san_out = run_cmd(link_san, "compile host_san", scaled(120));
    assert!(link_san_out.status.success(), "{}", report(&link_san_out));

    let mut run_san = Command::new(&host_san);
    run_san.env("ASAN_OPTIONS", "detect_leaks=1");
    let san_out = run_cmd(run_san, "run host_san", scaled(120));
    assert_eq!(san_out.status.code(), Some(0), "{}", report(&san_out));
    check_no_sanitizer_findings(&text(&san_out.stderr));
    assert_eq!(
        text(&san_out.stdout),
        interp_stdout,
        "C sanitized differs from interpreter!\n--- interp\n{interp_stdout}\n--- C san\n{}",
        text(&san_out.stdout)
    );

    let _ = fs::remove_dir_all(&dir);
}
