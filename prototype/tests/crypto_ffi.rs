//! Lane 317 (DECISIONS 117.317, B-982; checks C1 to C4): the package `std/crypto/` (SHA-256, HMAC-SHA-256, a CSPRNG, a
//! constant-time compare and a wipe from the system libcrypto behind the shim `cm_crypto.c`), run through the binary.
//! C1: the published vectors pass on the C engine (the functions have no stand-in, so the interpreter cannot run them) and a
//! changed vector fails. C2 is in the `test` blocks of `std/crypto/crypto.cm`. C3: the same tests and the application package
//! are clean under ASan and UBSan with leak detection, a C driver pins the status codes and the untouched output of the shim,
//! two misuses of a raw declaration are refused, and the audit lists five declarations. C4: an application package imports
//! `std.crypto.crypto`, and `std/caiman.toml` still has no foreign section. Generated files go to `scratch/crypto_ffi/`
//! (git-ignored). The two `--run-c` runs of the application share the stem `main`, so they happen in one test.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn run(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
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

/// `scratch/crypto_ffi/<name>`, emptied first.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("crypto_ffi").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(out));
    }
}

/// The number before ` passed;` in a `caiman test` summary line.
fn passed(summary: &str) -> usize {
    let head = summary.split(" passed;").next().expect("a summary line");
    head.rsplit(' ').next().and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("no pass count in: {summary}"))
}

/// C1: the package's tests (the four SHA-256 and four HMAC-SHA-256 vectors, the empty-key MAC, random, compare and wipe) pass
/// on the C engine, with at least 9 tests and no engine diff.
#[test]
fn c1_known_answers_pass_on_the_c_engine() {
    let out = run(&["test", "--engine", "c", "../std/crypto/crypto.cm"], &[], scaled(300));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let summary = so.lines().find(|l| l.starts_with("test result:")).unwrap_or_else(|| panic!("no summary\n{}", report(&out)));
    assert!(summary.starts_with("test result: ok."), "{}", report(&out));
    assert!(passed(summary) >= 9, "{}", report(&out));
    assert!(summary.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));
    assert!(summary.contains("engines c"), "{}", report(&out));
}

/// C1: a one-bit change to an expected SHA-256 value (and, separately, an HMAC value) makes the test fail. The copy of the
/// package lives in `scratch/`, so the real file is untouched.
#[test]
fn c1_a_changed_vector_fails_its_test() {
    for (good, bad) in [
        ("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ac"),
        ("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843", "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3842"),
    ] {
        let dir = fresh_dir("mutant");
        let pkg = dir.join("crypto");
        std::fs::create_dir_all(&pkg).expect("package directory");
        for f in ["caiman.toml", "cm_crypto.c"] {
            std::fs::copy(repo().join("std/crypto").join(f), pkg.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
        let src = read("std/crypto/crypto.cm");
        assert!(src.contains(good), "the expected value {good} is not in crypto.cm");
        std::fs::write(pkg.join("crypto.cm"), src.replace(good, bad)).expect("mutated crypto.cm");
        let out = run(&["test", "--engine", "c", pkg.join("crypto.cm").to_str().expect("UTF-8 path")], &[], scaled(300));
        let so = text(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{}", report(&out));
        assert!(so.contains("1 failed"), "{}", report(&out));
        assert!(so.contains(bad), "the failure must show the changed value\n{}", report(&out));
    }
}

/// C3: the package's tests are clean under ASan and UBSan with leak detection.
#[test]
fn c3_package_tests_are_clean_under_asan_and_ubsan() {
    let out = run(&["test", "--engine", "c", "--sanitize", "../std/crypto/crypto.cm"], &[("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("ASan+UBSan"), "{}", report(&out));
    assert!(so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));
    no_findings(&out);
}

/// C4 and C3: an application package imports `std.crypto.crypto` and prints `main.expected` under `--run-c`, plain and under
/// ASan and UBSan (with leak detection); STD_CRYPTO.md quotes the application verbatim.
#[test]
fn c4_application_imports_std_crypto_and_prints_the_vectors() {
    let expected = read("prototype/tests/crypto_ffi/app/main.expected");
    let plain = run(&["--run-c", "tests/crypto_ffi/app/main.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), expected, "{}", report(&plain));
    let san = run(&["--run-c", "tests/crypto_ffi/app/main.cm"], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), expected, "{}", report(&san));
    no_findings(&san);

    let spec = read("docs/spec/STD_CRYPTO.md");
    let body = read("prototype/tests/crypto_ffi/app/main.cm");
    let quote = format!("`prototype/tests/crypto_ffi/app/main.cm`\n\n```\n{body}```");
    assert!(spec.contains(&quote), "STD_CRYPTO.md does not quote the application verbatim");
}

/// C4: a program that imports only `std` does not link libcrypto and behaves as at the base: `std/caiman.toml` has no foreign
/// section and `examples/line_count.cm` prints its recorded output.
#[test]
fn c4_std_alone_is_unchanged() {
    assert!(!read("std/caiman.toml").contains("foreign"), "std/caiman.toml must stay free of foreign sections");
    let out = run(&["../examples/line_count.cm"], &[], scaled(120));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), read("examples/line_count.expected"), "{}", report(&out));
    assert!(!text(&out.stderr).contains("crypto"), "{}", report(&out));
}

/// C3: the audit lists exactly five declarations, none with a stand-in, each with a non-empty reason.
#[test]
fn c3_foreign_audit_lists_five_declarations_without_stand_in() {
    let out = run(&["--foreign-audit", "../std/crypto/crypto.cm"], &[], scaled(60));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let decls: Vec<&str> = so.lines().filter(|l| l.contains(" lib=Crypto ")).collect();
    assert_eq!(decls.len(), 5, "{}", report(&out));
    for l in &decls {
        assert!(l.contains("stand-in=no"), "{l}");
        let reason = l.split("reason=\"").nth(1).and_then(|r| r.strip_suffix('"')).unwrap_or("");
        assert!(!reason.is_empty(), "empty reason: {l}");
    }
    assert!(so.ends_with("foreign: 5 declarations, 5 without stand-in\n"), "{}", report(&out));
}

/// C3: two misuses of a raw declaration are refused by the checker (fixtures in `tests/crypto_ffi/fail/`).
#[test]
fn c3_checker_refuses_an_aliased_buffer_and_a_var_str() {
    let alias = run(&["--run-c", "tests/crypto_ffi/fail/alias.cm"], &[], scaled(60));
    assert!(!alias.status.success(), "{}", report(&alias));
    assert!(text(&alias.stderr).contains("E0118"), "{}", report(&alias));
    let var_str = run(&["--run-c", "tests/crypto_ffi/fail/var_str.cm"], &[], scaled(60));
    assert!(!var_str.status.success(), "{}", report(&var_str));
    assert!(text(&var_str.stderr).contains("E1505"), "{}", report(&var_str));
}

/// C3: the shim calls only the five library functions (plus `EVP_sha256`, which names the digest) and holds no table.
#[test]
fn c3_shim_calls_only_the_listed_library_functions() {
    let src = read("std/crypto/cm_crypto.c");
    let mut called: Vec<String> = Vec::new();
    let bytes = src.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' {
            let mut j = i;
            while j > 0 && (bytes[j - 1].is_ascii_alphanumeric() || bytes[j - 1] == b'_') {
                j -= 1;
            }
            let name = &src[j..i];
            if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                called.push(name.to_string());
            }
        }
    }
    called.sort();
    called.dedup();
    let allowed = ["CRYPTO_memcmp", "EVP_Digest", "EVP_sha256", "HMAC", "OPENSSL_cleanse", "RAND_bytes"];
    assert_eq!(called, allowed, "symbols called by cm_crypto.c");
    assert!(!src.contains("= {") && !src.contains("[] ="), "the shim must hold no table of constants");
    assert!(!src.contains("malloc") && !src.contains("static "), "the shim allocates nothing and keeps no state");
}

/// C3: a C driver built with the sanitizers against `cm_crypto.c` and `-lcrypto` pins the status codes: a too-small output
/// buffer, a key or count above `int`, empty buffers and null pointers; a refused call leaves its output bytes untouched.
#[test]
fn c3_shim_driver_pins_status_codes_under_asan_and_ubsan() {
    let dir = fresh_dir("driver");
    let driver = dir.join("driver.c");
    std::fs::write(&driver, DRIVER).expect("driver.c");
    let exe = dir.join("driver");
    let shim = repo().join("std/crypto/cm_crypto.c");
    let cc = Command::new("cc")
        .args(["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-fno-omit-frame-pointer", "-o"])
        .arg(&exe)
        .arg(&driver)
        .arg(&shim)
        .arg("-lcrypto")
        .output()
        .expect("cc starts");
    assert!(cc.status.success(), "cc failed:\n{}", report(&cc));
    let mut cmd = Command::new(&exe);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(60), "the C driver").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "driver ok\n", "{}", report(&out));
    no_findings(&out);
}

const DRIVER: &str = r#"#include <stdint.h>
#include <stdio.h>
#include <string.h>
int64_t cm_sha256(const uint8_t *data, size_t n, uint8_t *out, size_t outn);
int64_t cm_hmac_sha256(const uint8_t *key, size_t kn, const uint8_t *data, size_t n, uint8_t *out, size_t outn);
int64_t cm_random_fill(uint8_t *out, size_t n);
int32_t cm_ct_equal(const uint8_t *a, size_t an, const uint8_t *b, size_t bn);
int64_t cm_wipe(uint8_t *p, size_t n);

static int fails = 0;
#define EXPECT(cond) do { if (!(cond)) { printf("FAILED line %d: %s\n", __LINE__, #cond); fails++; } } while (0)

static int untouched(const uint8_t *p, size_t n, uint8_t v) {
    for (size_t i = 0; i < n; i++) if (p[i] != v) return 0;
    return 1;
}

int main(void) {
    uint8_t out[32];
    const uint8_t abc[3] = {'a', 'b', 'c'};
    /* a 31 byte output is a bad size: status -1, output untouched */
    memset(out, 0xEE, sizeof out);
    EXPECT(cm_sha256(abc, 3, out, 31) == -1);
    EXPECT(untouched(out, 32, 0xEE));
    memset(out, 0xEE, sizeof out);
    EXPECT(cm_hmac_sha256(abc, 3, abc, 3, out, 31) == -1);
    EXPECT(untouched(out, 32, 0xEE));
    /* the largest key and count the library's int cannot take: -1, no read, no write */
    memset(out, 0xEE, sizeof out);
    EXPECT(cm_hmac_sha256(abc, (size_t)0x80000000u, abc, 3, out, 32) == -1);
    EXPECT(untouched(out, 32, 0xEE));
    EXPECT(cm_random_fill(out, (size_t)0x80000000u) == -1);
    EXPECT(cm_random_fill(out, (size_t)-1) == -1);
    EXPECT(untouched(out, 32, 0xEE));
    /* a good call: 32 bytes, the digest of abc ends in 0xad and starts with 0xba */
    memset(out, 0, sizeof out);
    EXPECT(cm_sha256(abc, 3, out, 32) == 32);
    EXPECT(out[0] == 0xba && out[31] == 0xad);
    /* an output buffer larger than 32 is allowed and only the first 32 bytes are written */
    uint8_t big[40];
    memset(big, 0xEE, sizeof big);
    EXPECT(cm_sha256(abc, 3, big, 40) == 32);
    EXPECT(untouched(big + 32, 8, 0xEE));
    /* empty input and null pointers with a zero length */
    memset(out, 0, sizeof out);
    EXPECT(cm_sha256(NULL, 0, out, 32) == 32);
    EXPECT(out[0] == 0xe3 && out[31] == 0x55);
    memset(out, 0, sizeof out);
    EXPECT(cm_hmac_sha256(NULL, 0, NULL, 0, out, 32) == 32);
    EXPECT(out[0] == 0xb6 && out[31] == 0xad);
    EXPECT(cm_random_fill(NULL, 0) == 0);
    EXPECT(cm_ct_equal(NULL, 0, NULL, 0) == 1);
    EXPECT(cm_wipe(NULL, 0) == 0);
    /* random fill of a small buffer writes exactly n bytes */
    uint8_t r[17];
    memset(r, 0, sizeof r);
    EXPECT(cm_random_fill(r, 16) == 16);
    EXPECT(r[16] == 0);
    /* compare: equal, one byte different, different length (the shorter length is not read past) */
    uint8_t a[8] = {1, 2, 3, 4, 5, 6, 7, 8}, b[8] = {1, 2, 3, 4, 5, 6, 7, 8};
    EXPECT(cm_ct_equal(a, 8, b, 8) == 1);
    b[7] = 9;
    EXPECT(cm_ct_equal(a, 8, b, 8) == 0);
    EXPECT(cm_ct_equal(a, 8, b, 7) == 0);
    /* wipe zeroes exactly n bytes */
    uint8_t w[9];
    memset(w, 0xAA, sizeof w);
    EXPECT(cm_wipe(w, 8) == 0);
    EXPECT(untouched(w, 8, 0) && w[8] == 0xAA);
    if (fails == 0) printf("driver ok\n");
    return fails == 0 ? 0 : 1;
}
"#;

/// RT3-15 (B-2325): `@foreign` normalizes empty `Bytes` and `Str` FFI slice pointers to a non-NULL static sentinel
/// (`rt3_15_pkg/main.cm` and a `nonnull`-annotated C callee pass under ASan + UBSan).
#[test]
fn rt3_15_foreign_empty_slice_pointers_are_non_null_under_asan_and_ubsan() {
    // 1. Reproducer package `rt3_15_pkg/main.cm` runs cleanly under ASan + UBSan and emits non-NULL guards.
    let emit = run(&["--emit-c", "tests/testing/redteam_tw9/rt3_15_pkg/main.cm"], &[], scaled(120));
    assert_eq!(emit.status.code(), Some(0), "{}", report(&emit));
    let emitted_c = text(&emit.stdout);
    assert!(emitted_c.contains("rt_foreign_empty_byte"), "expected static empty sentinel in emitted C");
    assert!(!emitted_c.contains("cm_sha256((const uint8_t*)v1.p,"), "cr_sha256_raw must not pass raw v1.p without NULL guard");

    let repro = run(
        &["--run-c", "tests/testing/redteam_tw9/rt3_15_pkg/main.cm"],
        &[("CAIMAN_CFLAGS", "-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(repro.status.code(), Some(0), "{}", report(&repro));
    let out_s = text(&repro.stdout);
    assert!(out_s.contains("sha256_empty_null_ptr_call_ran true") && out_s.contains("hmac_empty_ok true"), "{}", report(&repro));
    no_findings(&repro);

    // 2. A `@foreign` callee with `__attribute__((nonnull(1, 3, 5)))` receiving empty BorrowBytes, VarBytes, and BorrowStr.
    let dir = fresh_dir("rt3_15_nonnull");
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"rt3_15_nonnull\"\nlayer = 3\n[foreign.Probe]\nheader = \"stddef.h\"\nc_sources = [\"probe.c\"]\n",
    )
    .expect("caiman.toml");
    std::fs::write(
        dir.join("probe.c"),
        "#include <stddef.h>\n#include <stdint.h>\n\
         __attribute__((nonnull(1, 3, 5))) int64_t rt3_15_check(const uint8_t *a, size_t an, uint8_t *b, size_t bn, const char *s, size_t sn) {\n\
             return (a != NULL && an == 0 && b != NULL && bn == 0 && s != NULL && sn == 0) ? 1 : 0;\n\
         }\n",
    )
    .expect("probe.c");
    std::fs::write(
        dir.join("main.cm"),
        "@foreign(lib: Probe, reason: \"test non-NULL empty slice pointers\", symbol: \"rt3_15_check\")\n\
         fn check_empty(a: borrow Bytes, b: var Bytes, s: borrow Str): Int with Foreign[Probe];\n\
         pub fn main() with Foreign[Probe] {\n\
             let a = bytes_new(0);\n\
             var b = bytes_new(0);\n\
             let s = \"\";\n\
             print(check_empty(a, b, s));\n\
         }\n",
    )
    .expect("main.cm");
    let nonnull = run(
        &["--run-c", dir.join("main.cm").to_str().expect("UTF-8 path")],
        &[("CAIMAN_CFLAGS", "-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(nonnull.status.code(), Some(0), "{}", report(&nonnull));
    assert_eq!(text(&nonnull.stdout), "1\n", "{}", report(&nonnull));
    no_findings(&nonnull);
}

/// RT3-15 (B-2325): `cm_sha256` guards `NULL` input with `n == 0`, and `cm_sha256`, `cm_hmac_sha256`, and `cm_random_fill`
/// call `OPENSSL_cleanse` on output buffers before returning `-2` error codes.
#[test]
fn rt3_15_cm_crypto_error_paths_cleanse_output_under_asan_and_ubsan() {
    let dir = fresh_dir("rt3_15_cleanse");
    let driver = dir.join("cleanse_driver.c");
    std::fs::write(
        &driver,
        r#"#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <openssl/evp.h>

static int evp_saw_nonnull = 0;
static int fail_mode = 1; /* 1 = library error (0/NULL), 2 = bad digest len */

int stub_evp_digest(const void *data, size_t count, unsigned char *md, unsigned int *size, const EVP_MD *type, ENGINE *impl) {
    (void)type; (void)impl;
    if (count == 0 && data != NULL) evp_saw_nonnull = 1;
    if (md != NULL) memset(md, 0xA5, 32);
    if (fail_mode == 2) {
        if (size) *size = 16;
        return 1;
    }
    return 0;
}

unsigned char *stub_hmac(const EVP_MD *evp_md, const void *key, int key_len, const unsigned char *d, size_t n, unsigned char *md, unsigned int *md_len) {
    (void)evp_md; (void)key; (void)key_len; (void)d; (void)n;
    if (md != NULL) memset(md, 0xA5, 32);
    if (fail_mode == 2) {
        if (md_len) *md_len = 16;
        return md;
    }
    return NULL;
}

int stub_rand_bytes(unsigned char *buf, int num) {
    if (buf != NULL && num > 0) memset(buf, 0xA5, (size_t)num);
    return 0;
}

int64_t cm_sha256(const uint8_t *data, size_t n, uint8_t *out, size_t outn);
int64_t cm_hmac_sha256(const uint8_t *key, size_t kn, const uint8_t *data, size_t n, uint8_t *out, size_t outn);
int64_t cm_random_fill(uint8_t *out, size_t n);

static int all_zero(const uint8_t *p, size_t n) {
    for (size_t i = 0; i < n; i++) if (p[i] != 0) return 0;
    return 1;
}

int main(void) {
    uint8_t out[40];
    const uint8_t abc[3] = {'a', 'b', 'c'};

    fail_mode = 1;
    memset(out, 0x11, sizeof out);
    if (cm_sha256(NULL, 0, out, sizeof out) != -2 || !evp_saw_nonnull || !all_zero(out, sizeof out)) return 2;

    memset(out, 0x11, sizeof out);
    if (cm_hmac_sha256(abc, 3, abc, 3, out, sizeof out) != -2 || !all_zero(out, sizeof out)) return 3;

    memset(out, 0x11, sizeof out);
    if (cm_random_fill(out, 24) != -2 || !all_zero(out, 24)) return 4;

    fail_mode = 2;
    memset(out, 0x11, sizeof out);
    if (cm_sha256(abc, 3, out, sizeof out) != -2 || !all_zero(out, sizeof out)) return 5;

    memset(out, 0x11, sizeof out);
    if (cm_hmac_sha256(abc, 3, abc, 3, out, sizeof out) != -2 || !all_zero(out, sizeof out)) return 6;

    printf("cleanse ok\n");
    return 0;
}
"#,
    )
    .expect("cleanse_driver.c");
    let exe = dir.join("cleanse_driver");
    let shim = repo().join("std/crypto/cm_crypto.c");
    let cc = Command::new("cc")
        .args([
            "-O1",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
            "-DEVP_Digest=stub_evp_digest",
            "-DHMAC=stub_hmac",
            "-DRAND_bytes=stub_rand_bytes",
            "-o",
        ])
        .arg(&exe)
        .arg(&driver)
        .arg(&shim)
        .arg("-lcrypto")
        .output()
        .expect("cc starts");
    assert!(cc.status.success(), "cc failed:\n{}", report(&cc));
    let mut cmd = Command::new(&exe);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(60), "the cleanse driver").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "cleanse ok\n", "{}", report(&out));
    no_findings(&out);
}

