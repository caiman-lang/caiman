//! B-2384 (`std/embed_int8/`): differential verification across interpreter, C11 scalar, and C11 SIMD
//! (ARM64 NEON / x86_64 AVX2 / portable scalar fallback), ASan+UBSan+LSan cleanliness, and `-O2` bench throughput.

mod common;

use common::{output_within, private_dir, sanitizer_setup_error, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O0 -g -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer";
const OPT_CFLAGS: &str = "-O2";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repository root").to_path_buf()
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

fn cc_cmd(sanitized: bool) -> Command {
    let mut cmd = Command::new("cc");
    if sanitized {
        cmd.env("PATH", path_with_macos_llvm());
    }
    cmd
}

fn run(args: &[&str], env: &[(&str, &str)], use_macos_llvm: bool, limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    if use_macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    if let Some(setup_err) = sanitizer_setup_error(&err) {
        panic!("{setup_err}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn passed(summary: &str) -> usize {
    let head = summary.split(" passed;").next().expect("summary line");
    head.rsplit(' ').next().and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("no pass count in: {summary}"))
}

#[test]
fn package_tests_pass_both_engines_with_zero_diffs() {
    let out = run(
        &["test", "../std/embed_int8/embed_int8.cm"],
        &[("CAIMAN_LINT", "deny")],
        false,
        scaled(300),
    );
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let summary = so.lines().find(|l| l.starts_with("test result:")).unwrap_or_else(|| panic!("no summary\n{}", report(&out)));
    assert!(summary.starts_with("test result: ok."), "{}", report(&out));
    assert!(passed(summary) >= 4, "{}", report(&out));
    assert!(summary.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));
    assert!(summary.contains("engines interp+c"), "{}", report(&out));
}

#[test]
fn package_tests_clean_under_asan_ubsan_lsan() {
    let out = run(
        &["test", "--sanitize", "../std/embed_int8/embed_int8.cm"],
        &[("CAIMAN_CFLAGS", SAN_CFLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        true,
        scaled(300),
    );
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("ASan+UBSan"), "{}", report(&out));
    assert!(so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));
    no_findings(&out);
}

#[test]
fn foreign_audit_lists_three_declarations_with_standin() {
    let out = run(&["--foreign-audit", "../std/embed_int8/embed_int8.cm"], &[], false, scaled(60));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let decls: Vec<&str> = so.lines().filter(|l| l.contains(" lib=EmbedSimd ")).collect();
    assert_eq!(decls.len(), 3, "{}", report(&out));
    for l in &decls {
        assert!(l.contains("header=stdint.h"), "{l}");
        assert!(l.contains("stand-in=yes"), "{l}");
        let reason = l.split("reason=\"").nth(1).and_then(|r| r.strip_suffix('"')).unwrap_or("");
        assert!(!reason.is_empty(), "empty reason: {l}");
    }
    assert!(so.ends_with("foreign: 3 declarations, 0 without stand-in\n"), "{}", report(&out));
}

#[test]
fn differential_interp_vs_c_o2_vs_c_sanitized_app() {
    let expected = read("prototype/tests/embed_int8_ffi/app/main.expected");

    let interp = run(&["tests/embed_int8_ffi/app/main.cm"], &[], false, scaled(180));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected, "interpreter mismatch\n{}", report(&interp));

    let c_o2 = run(
        &["--run-c", "tests/embed_int8_ffi/app/main.cm"],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        scaled(300),
    );
    assert_eq!(c_o2.status.code(), Some(0), "{}", report(&c_o2));
    assert_eq!(text(&c_o2.stdout), expected, "C -O2 mismatch\n{}", report(&c_o2));

    let c_san = run(
        &["--run-c", "tests/embed_int8_ffi/app/main.cm"],
        &[("CAIMAN_CFLAGS", SAN_CFLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        true,
        scaled(300),
    );
    assert_eq!(c_san.status.code(), Some(0), "{}", report(&c_san));
    assert_eq!(text(&c_san.stdout), expected, "C sanitized mismatch\n{}", report(&c_san));
    no_findings(&c_san);
}

#[test]
fn c_driver_simd_vs_scalar_differential_and_edge_cases_sanitized_and_o2() {
    let dir = private_dir(&repo().join("scratch/embed_int8_ffi"), "driver");
    let driver = dir.join("driver.c");
    std::fs::write(&driver, C_DRIVER).expect("write driver.c");
    let shim = repo().join("std/embed_int8/cm_embed_simd.c");

    // 1. -O0 -g -fsanitize=address,undefined + detect_leaks=1
    let exe_san = dir.join("driver_san");
    let cc_san = cc_cmd(true)
        .args(["-std=c11", "-O0", "-g", "-Wall", "-Wextra", "-Werror", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer", "-o"])
        .arg(&exe_san)
        .arg(&driver)
        .arg(&shim)
        .output()
        .expect("cc san starts");
    assert!(cc_san.status.success(), "cc san failed:\n{}", report(&cc_san));
    let mut cmd_san = Command::new(&exe_san);
    cmd_san.env("ASAN_OPTIONS", "detect_leaks=1");
    let out_san = output_within(&mut cmd_san, scaled(120), "sanitized C driver").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_san.status.code(), Some(0), "{}", report(&out_san));
    assert!(text(&out_san.stdout).contains("driver_ok max_diff=0"), "{}", report(&out_san));
    no_findings(&out_san);

    // 2. -O2 -Wall -Wextra -Werror (plus single vs batch throughput measurement)
    let exe_o2 = dir.join("driver_o2");
    let cc_o2 = cc_cmd(false)
        .args(["-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-o"])
        .arg(&exe_o2)
        .arg(&driver)
        .arg(&shim)
        .output()
        .expect("cc o2 starts");
    assert!(cc_o2.status.success(), "cc o2 failed:\n{}", report(&cc_o2));
    let mut cmd_o2 = Command::new(&exe_o2);
    let out_o2 = output_within(&mut cmd_o2, scaled(120), "O2 C driver").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_o2.status.code(), Some(0), "{}", report(&out_o2));
    assert!(text(&out_o2.stdout).contains("driver_ok max_diff=0"), "{}", report(&out_o2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bench_o2_runs_single_and_batch_rows() {
    let out = run(
        &["bench", "../std/embed_int8/embed_int8.cm"],
        &[("CAIMAN_CFLAGS", OPT_CFLAGS)],
        false,
        scaled(300),
    );
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("_em_bench_single"), "{}", report(&out));
    assert!(so.contains("_em_bench_batch"), "{}", report(&out));
    assert!(so.contains("2 bench row(s)"), "{}", report(&out));
}

#[test]
fn manifest_omits_link_and_std_remains_clean() {
    let toml = read("std/embed_int8/caiman.toml");
    assert!(!toml.contains("link"), "std/embed_int8/caiman.toml must omit `link`");
    assert!(toml.contains("layer = 2"), "{toml}");
    assert!(toml.contains("header = \"stdint.h\""), "{toml}");
    assert!(toml.contains("cm_embed_simd.c"), "{toml}");
    assert!(!toml.contains("em_dot64_raw") && !toml.contains("em_topk_raw") && !toml.contains("em_batch_scores_raw"), "private shims must stay unexposed");

    let src = read("std/embed_int8/embed_int8.cm");
    assert!(!src.contains("// core:"), "std/embed_int8/embed_int8.cm must omit // core: comments");

    let std_toml = read("std/caiman.toml");
    assert!(!std_toml.contains("foreign"), "std/caiman.toml must stay free of foreign sections");
}

const C_DRIVER: &str = r#"#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int64_t cm_embed_dot64_scalar(const uint8_t *a, size_t an, const uint8_t *b, size_t bn);
int64_t cm_embed_dot64_simd(const uint8_t *a, size_t an, const uint8_t *b, size_t bn);
int64_t cm_embed_topk_scalar(
    const uint8_t *q, size_t qn, const uint8_t *c, size_t cn,
    int64_t n_docs, int64_t k,
    uint8_t *out_idx, size_t out_idx_n, uint8_t *out_scores, size_t out_scores_n);
int64_t cm_embed_topk_simd(
    const uint8_t *q, size_t qn, const uint8_t *c, size_t cn,
    int64_t n_docs, int64_t k,
    uint8_t *out_idx, size_t out_idx_n, uint8_t *out_scores, size_t out_scores_n);
int64_t cm_embed_batch_scores_simd(
    const uint8_t *q, size_t qn, const uint8_t *c, size_t cn,
    int64_t n_docs, uint8_t *out_scores, size_t out_scores_n);

static int fails = 0;
#define EXPECT(cond) do { if (!(cond)) { fprintf(stderr, "FAILED line %d: %s\n", __LINE__, #cond); fails++; } } while (0)

static uint32_t xorshift32(uint32_t *s) {
    uint32_t x = *s;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *s = x;
    return x;
}

static int32_t read_be32(const uint8_t *p) {
    uint32_t u = ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
                 ((uint32_t)p[2] << 8) | (uint32_t)p[3];
    return (int32_t)u;
}

static int64_t read_be64(const uint8_t *p) {
    uint64_t u = ((uint64_t)p[0] << 56) | ((uint64_t)p[1] << 48) |
                 ((uint64_t)p[2] << 40) | ((uint64_t)p[3] << 32) |
                 ((uint64_t)p[4] << 24) | ((uint64_t)p[5] << 16) |
                 ((uint64_t)p[6] << 8) | (uint64_t)p[7];
    return (int64_t)u;
}

int main(void) {
    int64_t max_diff = 0;
    uint8_t a[64], b[64];

    /* Extremes: (-128)*(-128)*64, (-128)*(127)*64, (127)*(127)*64, and -1 dot */
    memset(a, (uint8_t)(int8_t)-128, 64);
    memset(b, (uint8_t)(int8_t)-128, 64);
    EXPECT(cm_embed_dot64_simd(a, 64, b, 64) == 1048576LL);
    EXPECT(cm_embed_dot64_scalar(a, 64, b, 64) == 1048576LL);

    memset(b, 127, 64);
    EXPECT(cm_embed_dot64_simd(a, 64, b, 64) == -1040384LL);
    EXPECT(cm_embed_dot64_scalar(a, 64, b, 64) == -1040384LL);

    memset(a, 0, 64);
    memset(b, 0, 64);
    a[0] = 1;
    b[0] = (uint8_t)(int8_t)-1;
    EXPECT(cm_embed_dot64_simd(a, 64, b, 64) == -1LL);
    EXPECT(cm_embed_dot64_scalar(a, 64, b, 64) == -1LL);

    /* 1000 randomized dot64 vectors: SIMD == scalar (max_diff == 0) */
    uint32_t rng = 0x12345678u;
    for (int t = 0; t < 1000; t++) {
        for (int i = 0; i < 64; i++) {
            a[i] = (uint8_t)(int8_t)((int32_t)(xorshift32(&rng) % 256u) - 128);
            b[i] = (uint8_t)(int8_t)((int32_t)(xorshift32(&rng) % 256u) - 128);
        }
        int64_t ds = cm_embed_dot64_scalar(a, 64, b, 64);
        int64_t dv = cm_embed_dot64_simd(a, 64, b, 64);
        int64_t diff = ds >= dv ? ds - dv : dv - ds;
        if (diff > max_diff) max_diff = diff;
        EXPECT(ds == dv);
    }

    /* Invalid dimensions and NULL safety */
    EXPECT(cm_embed_dot64_simd(NULL, 64, b, 64) == -2147483648LL);
    EXPECT(cm_embed_dot64_simd(a, 63, b, 64) == -2147483648LL);
    EXPECT(cm_embed_dot64_simd(a, 64, b, 65) == -2147483648LL);

    /* Batch Top-K differential: batch=1, batch=1024 with k=1,8,64,1024,2000 */
    enum { N = 1024 };
    uint8_t *corpus = (uint8_t *)malloc((size_t)N * 64u);
    uint8_t *idx_simd = (uint8_t *)malloc((size_t)N * 8u);
    uint8_t *idx_scal = (uint8_t *)malloc((size_t)N * 8u);
    uint8_t *sc_simd = (uint8_t *)malloc((size_t)N * 4u);
    uint8_t *sc_scal = (uint8_t *)malloc((size_t)N * 4u);
    EXPECT(corpus && idx_simd && idx_scal && sc_simd && sc_scal);

    for (size_t i = 0; i < (size_t)N * 64u; i++) {
        corpus[i] = (uint8_t)(int8_t)((int32_t)(xorshift32(&rng) % 256u) - 128);
    }
    for (int i = 0; i < 64; i++) {
        a[i] = (uint8_t)(int8_t)((int32_t)(xorshift32(&rng) % 256u) - 128);
    }

    const int64_t ks[5] = { 1, 8, 64, 1024, 2000 };
    for (int ki = 0; ki < 5; ki++) {
        int64_t k = ks[ki];
        int64_t n_docs = (k == 1 && ki == 0) ? 1 : N;
        int64_t r1 = cm_embed_topk_simd(a, 64, corpus, (size_t)n_docs * 64u, n_docs, k, idx_simd, (size_t)N * 8u, sc_simd, (size_t)N * 4u);
        int64_t r2 = cm_embed_topk_scalar(a, 64, corpus, (size_t)n_docs * 64u, n_docs, k, idx_scal, (size_t)N * 8u, sc_scal, (size_t)N * 4u);
        int64_t want = k < n_docs ? k : n_docs;
        EXPECT(r1 == want && r2 == want);
        for (int64_t j = 0; j < want; j++) {
            int64_t i1 = read_be64(idx_simd + j * 8);
            int64_t i2 = read_be64(idx_scal + j * 8);
            int32_t s1 = read_be32(sc_simd + j * 4);
            int32_t s2 = read_be32(sc_scal + j * 4);
            if (i1 != i2 || s1 != s2) max_diff++;
            EXPECT(i1 == i2 && s1 == s2);
            if (j > 0) {
                int64_t ip = read_be64(idx_simd + (j - 1) * 8);
                int32_t sp = read_be32(sc_simd + (j - 1) * 4);
                EXPECT(sp > s1 || (sp == s1 && ip < i1));
            }
        }
    }

    /* Batch scores check */
    EXPECT(cm_embed_batch_scores_simd(a, 64, corpus, (size_t)N * 64u, N, sc_simd, (size_t)N * 4u) == N);
    for (int64_t j = 0; j < N; j++) {
        int32_t got = read_be32(sc_simd + j * 4);
        int64_t ref = cm_embed_dot64_scalar(a, 64, corpus + (size_t)j * 64u, 64);
        if (got != ref) max_diff++;
        EXPECT(got == ref);
    }

    /* Error codes on invalid inputs */
    EXPECT(cm_embed_topk_simd(NULL, 0, corpus, (size_t)N * 64u, N, 4, idx_simd, 32, sc_simd, 16) == -1);
    EXPECT(cm_embed_topk_simd(a, 64, corpus, 100, 1, 1, idx_simd, 8, sc_simd, 4) == -1);
    EXPECT(cm_embed_topk_simd(a, 64, corpus, 64, 2, 1, idx_simd, 8, sc_simd, 4) == -2);
    EXPECT(cm_embed_topk_simd(a, 64, corpus, 64, 1, -1, idx_simd, 8, sc_simd, 4) == -3);
    EXPECT(cm_embed_topk_simd(a, 64, corpus, 64, 1, 1, idx_simd, 4, sc_simd, 4) == -4);
    EXPECT(cm_embed_topk_simd(a, 64, corpus, 64, 1, 1, idx_simd, 8, sc_simd, 2) == -4);
    EXPECT(cm_embed_topk_simd(a, 64, NULL, 0, 0, 5, NULL, 0, NULL, 0) == 0);
    EXPECT(cm_embed_topk_simd(a, 64, corpus, 64, 1, 0, NULL, 0, NULL, 0) == 0);

    free(corpus);
    free(idx_simd);
    free(idx_scal);
    free(sc_simd);
    free(sc_scal);

    printf("driver_ok max_diff=%lld fails=%d\n", (long long)max_diff, fails);
    return (fails == 0 && max_diff == 0) ? 0 : 1;
}
"#;
