//! B-2375 (`caiman bind`): TDD integration suite for `caiman-proto bind inspect|generate|test --sanitize`,
//! `_Static_assert` ABI verification, `isolation = "worker"` crash/timeout containment, F2/F3/`Classified[T]`
//! wrappers, and the Apache Arrow C Data Interface reference binding (`examples/ffi_cbind_arrow/`).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("cbind_cli_tests").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
    dir
}

fn run_in(dir: &Path, args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_clean_san(out: &Output) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{setup_err}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "sanitized run reported `{marker}`\n{}",
            report(out)
        );
    }
}

#[test]
fn inspect_parses_c11_header_deterministically_with_pii_hints() {
    let dir = fresh_dir("inspect");
    let header = dir.join("demo_api.h");
    std::fs::write(
        &header,
        r#"
#ifndef DEMO_API_H
#define DEMO_API_H
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

typedef int64_t DemoId;

typedef enum DemoStatus {
    DEMO_OK = 0,
    DEMO_ERR = -1
} DemoStatus;

typedef struct DemoSpan {
    int32_t code;
    int64_t count;
} DemoSpan;

typedef struct DemoCtx DemoCtx;

DemoCtx* demo_open(const char* name);
void demo_close(DemoCtx* ctx);
int32_t demo_hash(const uint8_t* data, size_t data_len, uint8_t* out, size_t out_len);
int32_t demo_verify_user(const char* ssn, size_t ssn_len, const char* secret_token);
double demo_score(DemoId id, bool normalize);

#endif
"#,
    )
    .expect("write demo_api.h");

    let out_toml = dir.join("demo_api.cbind.toml");
    let r1 = run_in(
        &dir,
        &[
            "bind",
            "inspect",
            "demo_api.h",
            "--lib",
            "DemoApi",
            "--link",
            "m",
            "-o",
            out_toml.to_str().unwrap(),
        ],
        &[],
        scaled(30),
    );
    assert_eq!(r1.status.code(), Some(0), "{}", report(&r1));

    let r2 = run_in(
        &dir,
        &[
            "bind",
            "inspect",
            "demo_api.h",
            "--lib",
            "DemoApi",
            "--link",
            "m",
        ],
        &[],
        scaled(30),
    );
    assert_eq!(r2.status.code(), Some(0), "{}", report(&r2));

    let written = std::fs::read_to_string(&out_toml).expect("read generated .cbind.toml");
    assert_eq!(written, text(&r2.stdout), "inspect output must be deterministic");
    assert!(written.contains("lib = \"DemoApi\""), "{written}");
    assert!(written.contains("link = [\"m\"]"), "{written}");
    assert!(written.contains("header = \"demo_api.h\""), "{written}");
    assert!(written.contains("DemoStatus"), "{written}");
    assert!(written.contains("DemoSpan"), "{written}");
    assert!(written.contains("demo_hash"), "{written}");
    assert!(written.contains("demo_score"), "{written}");
    assert!(
        written.contains("classified_sinks") && written.contains("ssn") && written.contains("secret_token"),
        "expected PII candidate classified_sinks hints:\n{written}"
    );
}

#[test]
fn generate_is_byte_identical_and_checks_static_asserts_positive_and_negative() {
    let dir = fresh_dir("static_asserts");
    std::fs::write(
        dir.join("pair.h"),
        r#"
#include <stdint.h>
#include <stddef.h>

typedef struct Pair {
    int32_t a;
    uint64_t b;
} Pair;

static inline int64_t pair_sum(int32_t a, uint64_t b) {
    return (int64_t)a + (int64_t)b;
}
"#,
    )
    .expect("write pair.h");

    let good_toml = r#"
stem = "pair"
lib = "Pair"
link = []
header = "pair.h"
shim_header = "stdint.h"
isolation = "none"
seed_standin = true

[[type]]
name = "Pair"
kind = "repr_c"
ctype = "Pair"
size = 16
align = 8
fields = [
  { name = "a", ctype = "int32_t", cm_type = "Int32", offset = 0, signed = true },
  { name = "b", ctype = "uint64_t", cm_type = "UInt64", offset = 8, signed = false },
]

[[fn]]
name = "pair_sum"
symbol = "pair_sum"
reason = "pure scalar arithmetic"
ret = "Int64"
params = [
  { name = "a", cm_type = "Int32", c_type = "int32_t" },
  { name = "b", cm_type = "UInt64", c_type = "uint64_t" },
]
"#;
    std::fs::write(dir.join("pair.cbind.toml"), good_toml).expect("write pair.cbind.toml");

    let out1 = dir.join("gen1");
    let out2 = dir.join("gen2");
    let g1 = run_in(
        &dir,
        &["bind", "generate", "pair.cbind.toml", "--out-dir", out1.to_str().unwrap()],
        &[],
        scaled(30),
    );
    assert_eq!(g1.status.code(), Some(0), "{}", report(&g1));
    let g2 = run_in(
        &dir,
        &["bind", "generate", "pair.cbind.toml", "--out-dir", out2.to_str().unwrap()],
        &[],
        scaled(30),
    );
    assert_eq!(g2.status.code(), Some(0), "{}", report(&g2));

    for fname in ["pair_shim.h", "pair_shim.c", "pair_worker.c", "pair.cm"] {
        let b1 = std::fs::read(out1.join(fname)).unwrap_or_else(|e| panic!("read gen1/{fname}: {e}"));
        let b2 = std::fs::read(out2.join(fname)).unwrap_or_else(|e| panic!("read gen2/{fname}: {e}"));
        assert_eq!(b1, b2, "generated {fname} is not deterministic");
    }

    let shim_c = std::fs::read_to_string(out1.join("pair_shim.c")).unwrap();
    assert!(shim_c.contains("_Static_assert(sizeof(Pair) == 16"), "{shim_c}");
    assert!(shim_c.contains("_Static_assert(_Alignof(Pair) == 8"), "{shim_c}");
    assert!(shim_c.contains("_Static_assert(offsetof(Pair, a) == 0"), "{shim_c}");
    assert!(shim_c.contains("_Static_assert(offsetof(Pair, b) == 8"), "{shim_c}");
    assert!(shim_c.contains("_Static_assert(((int32_t)-1) < 0"), "{shim_c}");
    assert!(shim_c.contains("_Static_assert(((uint64_t)-1) > 0"), "{shim_c}");

    // Positive compile of pair_shim.c
    let cc_ok = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Wno-unused-parameter", "-Werror", "-I"])
        .arg(&dir)
        .arg("-c")
        .arg(out1.join("pair_shim.c"))
        .arg("-o")
        .arg(out1.join("pair_shim.o"))
        .output()
        .expect("run cc");
    assert!(
        cc_ok.status.success(),
        "good pair_shim.c failed cc:\n{}",
        report(&cc_ok)
    );

    // Negative _Static_assert checks: wrong size, wrong offset, wrong signedness must fail cc compilation.
    let bad_cases = [
        ("bad_size", good_toml.replace("size = 16", "size = 12")),
        ("bad_offset", good_toml.replace("offset = 8", "offset = 4")),
        ("bad_signed", good_toml.replace("signed = false", "signed = true")),
    ];
    for (tag, bad_toml) in bad_cases {
        let bad_cfg = dir.join(format!("{tag}.cbind.toml"));
        let bad_out = dir.join(tag);
        std::fs::write(&bad_cfg, bad_toml).unwrap();
        let gr = run_in(
            &dir,
            &["bind", "generate", bad_cfg.to_str().unwrap(), "--out-dir", bad_out.to_str().unwrap()],
            &[],
            scaled(30),
        );
        assert_eq!(gr.status.code(), Some(0), "generate {tag}:\n{}", report(&gr));
        let cc_bad = Command::new("cc")
            .args(["-std=c11", "-I"])
            .arg(&dir)
            .arg("-c")
            .arg(bad_out.join("pair_shim.c"))
            .arg("-o")
            .arg(bad_out.join("pair_shim.o"))
            .output()
            .expect("run cc");
        assert!(
            !cc_bad.status.success(),
            "{tag}: expected cc to fail on wrong _Static_assert"
        );
        let stderr = text(&cc_bad.stderr);
        assert!(
            stderr.contains("static assertion") || stderr.contains("_Static_assert"),
            "{tag}: expected static assertion error, got:\n{stderr}"
        );
    }
}

#[test]
fn generate_wrappers_handles_f3_standin_and_classified_sinks_end_to_end() {
    let dir = fresh_dir("e2e_wrappers");
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(
        dir.join("vendor/vault.h"),
        r#"
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

typedef struct VaultCtx {
    int32_t tag;
} VaultCtx;

static inline VaultCtx* vault_open(int32_t tag) {
    VaultCtx* v = (VaultCtx*)calloc(1, sizeof(VaultCtx));
    if (v) v->tag = tag;
    return v;
}

static inline void vault_close(void* p) {
    free(p);
}

static inline int32_t vault_tag(VaultCtx* v) {
    return v ? v->tag : -1;
}

static inline int32_t vault_xor_copy(const uint8_t* src, size_t src_len, uint8_t* dst, size_t dst_len, uint8_t key) {
    if (!src || !dst || dst_len < src_len) return -1;
    for (size_t i = 0; i < src_len; i++) {
        dst[i] = (uint8_t)(src[i] ^ key);
    }
    return 0;
}

static inline int32_t vault_check_secret(const char* secret, size_t secret_len) {
    return (secret && secret_len > 0) ? 0 : -1;
}

static inline int32_t vault_blocking_fill(uint8_t* buf, size_t len, int32_t fill_byte) {
    if (!buf) return -1;
    for (size_t i = 0; i < len; i++) {
        buf[i] = (uint8_t)fill_byte;
    }
    return (int32_t)len;
}
"#,
    )
    .expect("write vault.h");

    let contract = r#"
stem = "vault"
lib = "Vault"
link = []
header = "vendor/vault.h"
shim_header = "stdint.h"
isolation = "none"
seed_standin = true
error_type = "VaultError"
max_probe_bytes = 4096

[[type]]
name = "VaultCtx"
kind = "handle"
ctype = "VaultCtx"
closes = "vault_close"
reason = "frees the VaultCtx pointer allocated by vault_open"

[[fn]]
name = "vault_open"
symbol = "vault_open"
reason = "allocates a VaultCtx handle"
ret = "Option[VaultCtx]"
params = [{ name = "tag", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "vault_tag"
symbol = "vault_tag"
reason = "reads tag from handle without retaining it"
ret = "Int32"
params = [{ name = "v", cm_type = "borrow VaultCtx", c_type = "VaultCtx*" }]

[[fn]]
name = "vault_xor_copy"
symbol = "vault_xor_copy"
reason = "copies XORed bytes from src to dst within lengths; keeps no pointers"
ret = "Int32"
status_map = "nonzero_err"
params = [
  { name = "src", cm_type = "borrow Bytes", c_type = "const uint8_t*, size_t" },
  { name = "dst", cm_type = "var Bytes", c_type = "uint8_t*, size_t" },
  { name = "key", cm_type = "UInt8", c_type = "uint8_t" },
]

[[fn]]
name = "vault_check_secret"
symbol = "vault_check_secret"
reason = "validates secret token length only; keeps no pointer"
ret = "Int32"
status_map = "nonzero_err"
classified_sinks = ["secret"]
classified_policy = "audit_reveal"
params = [{ name = "secret", cm_type = "borrow Str", c_type = "const char*, size_t" }]

[[fn]]
name = "vault_redact_ssn"
symbol = "vault_check_secret"
reason = "accepts redacted ssn string length only; keeps no pointer"
ret = "Int32"
status_map = "nonzero_err"
classified_sinks = ["secret"]
classified_policy = "redact"
params = [{ name = "secret", cm_type = "borrow Str", c_type = "const char*, size_t" }]

[[fn]]
name = "vault_blocking_fill"
symbol = "vault_blocking_fill"
reason = "fills unique Bytes buffer on F3 blocking worker thread"
blocking = true
deadline_ms = 1000
result_struct = "VaultFillOut"
status_type = "Int32"
params = [
  { name = "buf", cm_type = "unique Bytes", c_type = "uint8_t*, size_t" },
  { name = "fill_byte", cm_type = "Int32", c_type = "int32_t" },
]
"#;
    std::fs::write(dir.join("vault.cbind.toml"), contract).expect("write vault.cbind.toml");

    let gen = run_in(&dir, &["bind", "generate", "vault.cbind.toml"], &[], scaled(30));
    assert_eq!(gen.status.code(), Some(0), "{}", report(&gen));

    let cm_src = std::fs::read_to_string(dir.join("vault.cm")).unwrap();
    assert!(!cm_src.contains("pub enum "), "must not emit pub enum:\n{cm_src}");
    assert!(!cm_src.contains("pub struct "), "must not emit pub struct:\n{cm_src}");
    assert!(cm_src.contains("unique type VaultFillOut"), "{cm_src}");
    assert!(cm_src.contains("resource type VaultCtx closes VaultError"), "{cm_src}");
    assert!(cm_src.contains("cls_reveal_str"), "{cm_src}");
    assert!(cm_src.contains("cls_mask_full"), "{cm_src}");
    assert!(cm_src.contains("[classified-sink: secret]"), "{cm_src}");

    // Run `caiman-proto bind test --sanitize`
    let bt = run_in(&dir, &["bind", "test", "vault.cbind.toml", "--sanitize"], &[], scaled(120));
    assert_eq!(bt.status.code(), Some(0), "bind test failed:\n{}", report(&bt));
    assert_clean_san(&bt);

    // Wire a package around vault.cm + main.cm and verify --run-c (ASan+UBSan+LSan) + --foreign-audit + --audit!
    std::fs::write(
        dir.join("caiman.toml"),
        r#"package = "vault_demo"
layer = 2
depends = ["std"]
shared = ["std"]
exposes = ["*"]

[foreign.Vault]
header = "stdint.h"
c_sources = ["vault_shim.c"]
"#,
    )
    .unwrap();
    let lw = run_in(&dir, &["--lock-write", "."], &[], scaled(30));
    assert_eq!(lw.status.code(), Some(0), "vault lock-write:\n{}", report(&lw));

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.classified;
import vault;

fn main() with Foreign[Vault], Suspend {
    match vault_open(42) {
        Some(h) => {
            print("tag", vault_tag(h));
            discard h.close();
        },
        None => print("open_failed"),
    }

    let src = bytes_from_str("abc");
    var dst = bytes_new(3);
    match vault_xor_copy(src, dst, 1) {
        Ok(_) => print("xor", widen(bytes_get(dst, 0))),
        Err(_) => print("xor_err"),
    }

    let sec = classify("top-secret-value");
    let audit = channel(4, Block);
    match vault_check_secret_safe(sec, audit.clone(), 1, 2, 3, 4) {
        Ok(_) => print("reveal_ok"),
        Err(_) => print("reveal_err"),
    }
    let entry = recv(audit);
    print("audit_principal", entry.principal);

    match vault_redact_ssn_safe(sec) {
        Ok(_) => print("redact_ok"),
        Err(_) => print("redact_err"),
    }

    let b = bytes_new(8);
    match vault_blocking_fill(b, 77) {
        Ok(res) => {
            let VaultFillOut { status, buf } = res;
            print("fill", widen(status), widen(bytes_get(buf, 0)));
        },
        Err(_) => print("fill_err"),
    }
}
"#,
    )
    .unwrap();

    let run_san = run_in(
        &dir,
        &["--run-c", "main.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(run_san.status.code(), Some(0), "{}", report(&run_san));
    assert_eq!(
        text(&run_san.stdout),
        "tag 42\nxor 96\nreveal_ok\naudit_principal 1\nredact_ok\nfill 8 77\n",
        "{}",
        report(&run_san)
    );
    assert_clean_san(&run_san);

    let faudit = run_in(&dir, &["--foreign-audit", "main.cm"], &[], scaled(60));
    assert_eq!(faudit.status.code(), Some(0), "{}", report(&faudit));
    let fa_out = text(&faudit.stdout);
    assert!(fa_out.contains("[classified-sink: secret]"), "{fa_out}");
    assert!(fa_out.contains("blocking=yes deadline=1000"), "{fa_out}");

    let audit = run_in(&dir, &["--audit", "main.cm"], &[], scaled(60));
    assert_eq!(audit.status.code(), Some(0), "{}", report(&audit));
    let a_out = text(&audit.stdout);
    assert!(a_out.contains("via=cls_reveal_str"), "{a_out}");
    assert!(a_out.contains("[classified-sink: secret]"), "{a_out}");

    // Verify seed_standin = true bodies execute cleanly under interpreter & --seed, and AuditRefused fires on DropNewest
    std::fs::write(
        dir.join("standin_main.cm"),
        r#"import std.classified;
import vault;

fn main() with Foreign[Vault], Suspend {
    let src = bytes_from_str("abc");
    var dst = bytes_new(3);
    match vault_xor_copy(src, dst, 1) {
        Ok(_) => print("standin_xor_ok"),
        Err(_) => print("standin_xor_err"),
    }
    let sec = classify("top-secret");
    let ch_drop: Channel[RevealEntry] = channel(1, DropNewest);
    discard send(ch_drop, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
    match vault_check_secret_safe(sec, ch_drop, 1, 2, 3, 4) {
        Ok(_) => print("unexpected_ok"),
        Err(e) => match e {
            VaultError::AuditRefused => print("audit_refused"),
            _ => print("other_err"),
        },
    }
    let b = bytes_new(8);
    match vault_blocking_fill(b, 77) {
        Ok(res) => {
            let VaultFillOut { status, buf } = res;
            print("standin_fill", widen(status), bytes_len(buf));
        },
        Err(_) => print("standin_fill_err"),
    }
}
"#,
    )
    .unwrap();

    let interp = run_in(&dir, &["standin_main.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(
        text(&interp.stdout),
        "standin_xor_ok\naudit_refused\nstandin_fill 0 8\n",
        "{}",
        report(&interp)
    );

    let seeded = run_in(&dir, &["--seed", "42", "standin_main.cm"], &[], scaled(60));
    assert_eq!(seeded.status.code(), Some(0), "{}", report(&seeded));
    assert!(text(&seeded.stdout).contains("trace-hash:"), "{}", report(&seeded));
}

#[test]
fn worker_isolation_handles_segfault_abort_timeout_and_negative_returns() {
    let dir = fresh_dir("worker_iso");
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(
        dir.join("vendor/hazards.h"),
        r#"
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <signal.h>
#include <time.h>

static inline int64_t haz_echo(int64_t x) {
    return x;
}

static inline int64_t haz_segv(int64_t x) {
    (void)x;
    raise(SIGSEGV);
    return 0;
}

static inline int64_t haz_abort(int64_t x) {
    (void)x;
    abort();
}

static inline int64_t haz_hang(int64_t x) {
    struct timespec ts = { 0, 50000000L };
    while (x >= 0) {
        nanosleep(&ts, NULL);
    }
    return 0;
}

static inline int32_t haz_f3_job(uint8_t* buf, size_t n, int32_t mode) {
    if (mode == 1) abort();
    if (mode == 2) {
        struct timespec ts = { 0, 50000000L };
        for (;;) nanosleep(&ts, NULL);
    }
    if (buf && n > 0) buf[0] = 0x5A;
    return 0;
}
"#,
    )
    .expect("write hazards.h");

    let contract = r#"
stem = "hazards"
lib = "Hazards"
link = []
header = "vendor/hazards.h"
shim_header = "stdint.h"
isolation = "worker"
timeout_ms = 500
error_type = "BindError"

[[fn]]
name = "haz_echo"
symbol = "haz_echo"
reason = "echoes int64 in isolated worker"
ret = "Int64"
params = [{ name = "x", cm_type = "Int64", c_type = "int64_t" }]

[[fn]]
name = "haz_segv"
symbol = "haz_segv"
reason = "triggers SIGSEGV inside worker"
ret = "Int64"
params = [{ name = "x", cm_type = "Int64", c_type = "int64_t" }]

[[fn]]
name = "haz_abort"
symbol = "haz_abort"
reason = "triggers SIGABRT inside worker"
ret = "Int64"
params = [{ name = "x", cm_type = "Int64", c_type = "int64_t" }]

[[fn]]
name = "haz_hang"
symbol = "haz_hang"
reason = "hangs past poll timeout inside worker"
ret = "Int64"
timeout_ms = 120
params = [{ name = "x", cm_type = "Int64", c_type = "int64_t" }]

[[fn]]
name = "haz_f3_job"
symbol = "haz_f3_job"
reason = "blocking F3 job running in isolated worker"
blocking = true
deadline_ms = 2000
timeout_ms = 500
result_struct = "HazF3Out"
status_type = "Int32"
params = [
  { name = "buf", cm_type = "unique Bytes", c_type = "uint8_t*, size_t" },
  { name = "mode", cm_type = "Int32", c_type = "int32_t" },
]
"#;
    std::fs::write(dir.join("hazards.cbind.toml"), contract).unwrap();

    let gen = run_in(&dir, &["bind", "generate", "hazards.cbind.toml"], &[], scaled(30));
    assert_eq!(gen.status.code(), Some(0), "{}", report(&gen));

    // 1. Run `caiman bind test --sanitize` (exercises posix_spawn worker binary + sanitizer probes)
    let bt = run_in(&dir, &["bind", "test", "hazards.cbind.toml", "--sanitize"], &[], scaled(120));
    assert_eq!(bt.status.code(), Some(0), "bind test failed:\n{}", report(&bt));
    assert_clean_san(&bt);

    // 2. Run full Caiman program with both fork() fallback and posix_spawn worker binary under ASan+UBSan+LSan
    std::fs::write(
        dir.join("caiman.toml"),
        r#"package = "haz_pkg"
layer = 2
exposes = ["*"]

[foreign.Hazards]
header = "stdint.h"
c_sources = ["hazards_shim.c"]
"#,
    )
    .unwrap();
    let lw = run_in(&dir, &["--lock-write", "."], &[], scaled(30));
    assert_eq!(lw.status.code(), Some(0), "hazards lock-write:\n{}", report(&lw));

    std::fs::write(
        dir.join("main.cm"),
        r#"import hazards;

fn show_i64(label: Str, r: Result[BindError, Int64]) {
    match r {
        Ok(v) => print(label, "ok", widen(v)),
        Err(e) => match e {
            BindError::ForeignCrashed => print(label, "crashed"),
            BindError::ForeignTimeout => print(label, "timeout"),
            BindError::Invalid => print(label, "invalid"),
            BindError::AuditRefused => print(label, "audit"),
        },
    }
}

fn main() with Foreign[Hazards], Suspend {
    // Collision-free negative return values (-1000, -2, -3)
    show_i64("echo_neg1000", haz_echo(-1000));
    show_i64("echo_neg2", haz_echo(-2));
    show_i64("echo_neg3", haz_echo(-3));
    show_i64("segv", haz_segv(1));
    show_i64("abort", haz_abort(1));
    show_i64("hang", haz_hang(1));

    let b0 = bytes_new(16);
    match haz_f3_job(b0, 0) {
        Ok(out) => {
            let HazF3Out { status, buf } = out;
            print("f3_ok", widen(status), widen(bytes_get(buf, 0)));
        },
        Err(_) => print("f3_ok_err"),
    }

    let b1 = bytes_new(16);
    match haz_f3_job(b1, 1) {
        Ok(_) => print("f3_abort_unexpected_ok"),
        Err(e) => match e {
            BindError::ForeignCrashed => print("f3_abort", "crashed"),
            _ => print("f3_abort", "other"),
        },
    }

    let b2 = bytes_new(16);
    match haz_f3_job(b2, 2) {
        Ok(_) => print("f3_hang_unexpected_ok"),
        Err(e) => match e {
            BindError::ForeignTimeout => print("f3_hang", "timeout"),
            _ => print("f3_hang", "other"),
        },
    }
}
"#,
    )
    .unwrap();

    let want = "\
echo_neg1000 ok -1000
echo_neg2 ok -2
echo_neg3 ok -3
segv crashed
abort crashed
hang timeout
f3_ok 0 90
f3_abort crashed
f3_hang timeout
";

    // Build standalone worker binary so we test posix_spawn path as well as fork() fallback
    let worker_bin = dir.join("hazards_worker");
    let cc_w = Command::new("cc")
        .args(SAN_FLAGS.split_whitespace())
        .args(["-std=c11", "-Wall", "-Wextra", "-Wno-unused-parameter", "-Werror", "-I"])
        .arg(&dir)
        .arg("-o")
        .arg(&worker_bin)
        .arg(dir.join("hazards_worker.c"))
        .output()
        .expect("compile worker");
    assert!(cc_w.status.success(), "worker compile failed:\n{}", report(&cc_w));

    // Path A: posix_spawn external worker
    let run_spawn = run_in(
        &dir,
        &["--run-c", "main.cm"],
        &[
            ("CAIMAN_CFLAGS", SAN_FLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
            ("CM_HAZARDS_WORKER", worker_bin.to_str().unwrap()),
        ],
        scaled(300),
    );
    assert_eq!(run_spawn.status.code(), Some(0), "{}", report(&run_spawn));
    assert_eq!(text(&run_spawn.stdout), want, "{}", report(&run_spawn));
    assert_clean_san(&run_spawn);

    // Path B: fork() fallback (no CM_HAZARDS_WORKER)
    let run_fork = run_in(
        &dir,
        &["--run-c", "main.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(run_fork.status.code(), Some(0), "{}", report(&run_fork));
    assert_eq!(text(&run_fork.stdout), want, "{}", report(&run_fork));
    assert_clean_san(&run_fork);
}

#[test]
fn arrow_reference_binding_passes_c_tests_and_audit_with_zero_leaks() {
    let arrow_dir = repo().join("examples/ffi_cbind_arrow");
    assert!(arrow_dir.join("caiman.toml").is_file(), "missing examples/ffi_cbind_arrow/caiman.toml");
    assert!(arrow_dir.join("arrow_c_abi.h").is_file(), "missing arrow_c_abi.h");
    assert!(arrow_dir.join("arrow_c.cbind.toml").is_file(), "missing arrow_c.cbind.toml");

    // Verify bind test --sanitize passes on arrow_c.cbind.toml
    let bt = run_in(
        &arrow_dir,
        &["bind", "test", "arrow_c.cbind.toml", "--sanitize"],
        &[],
        scaled(120),
    );
    assert_eq!(bt.status.code(), Some(0), "arrow bind test failed:\n{}", report(&bt));
    assert_clean_san(&bt);

    // Verify determinism: bind generate into a scratch dir matches checked-in generated files
    let gen_check = fresh_dir("arrow_gen_check");
    let gen = run_in(
        &arrow_dir,
        &[
            "bind",
            "generate",
            "arrow_c.cbind.toml",
            "--out-dir",
            gen_check.to_str().unwrap(),
        ],
        &[],
        scaled(30),
    );
    assert_eq!(gen.status.code(), Some(0), "{}", report(&gen));
    for fname in ["arrow_c_shim.h", "arrow_c_shim.c", "arrow_c_worker.c", "arrow_c.cm"] {
        let checked_in = std::fs::read(arrow_dir.join(fname))
            .unwrap_or_else(|e| panic!("missing examples/ffi_cbind_arrow/{fname}: {e}"));
        let generated = std::fs::read(gen_check.join(fname)).unwrap();
        assert_eq!(
            checked_in, generated,
            "examples/ffi_cbind_arrow/{fname} drifted from `caiman bind generate`"
        );
    }

    // Run `caiman-proto test --engine c --sanitize` on examples/ffi_cbind_arrow/arrow_c_tests.cm
    let test_out = run_in(
        &arrow_dir,
        &["test", "arrow_c_tests.cm", "--engine", "c", "--sanitize"],
        &[("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(test_out.status.code(), Some(0), "{}", report(&test_out));
    assert!(
        text(&test_out.stdout).contains("0 failed;"),
        "{}",
        report(&test_out)
    );
    assert_clean_san(&test_out);

    // Verify --foreign-audit lists ArrowSchema & ArrowArray handles and functions
    let audit = run_in(
        &arrow_dir,
        &["--foreign-audit", "arrow_c_tests.cm"],
        &[],
        scaled(60),
    );
    assert_eq!(audit.status.code(), Some(0), "{}", report(&audit));
    let a_out = text(&audit.stdout);
    assert!(a_out.contains("ArrowSchema kind=handle"), "{a_out}");
    assert!(a_out.contains("ArrowArray kind=handle"), "{a_out}");
}

#[test]
fn inspect_handles_nested_braces_and_const_handle_params() {
    let dir = fresh_dir("inspect_nested_const");
    let header = dir.join("tricky_api.h");
    std::fs::write(
        &header,
        r#"
#ifndef TRICKY_API_H
#define TRICKY_API_H
#include <stdint.h>

typedef struct TrickyCtx TrickyCtx;

typedef struct {
    int32_t id;
    struct {
        int32_t a;
        int32_t b;
    } inner;
} NestedPair;

int32_t use_const_handle(const TrickyCtx* ctx, const char* ssn_token);
int32_t use_const_struct_handle(const struct TrickyCtx* ctx);

#endif
"#,
    )
    .expect("write tricky_api.h");

    let out_toml = dir.join("tricky_api.cbind.toml");
    let r = run_in(
        &dir,
        &["bind", "inspect", "tricky_api.h", "-o", out_toml.to_str().unwrap()],
        &[],
        scaled(30),
    );
    assert_eq!(r.status.code(), Some(0), "{}", report(&r));
    let toml = std::fs::read_to_string(&out_toml).expect("read tricky_api.cbind.toml");

    // 1. Nested braces inside struct must not emit bogus `ctype = "}"` or `"struct { ..."` fields.
    assert!(
        !toml.contains("ctype = \"}\""),
        "inspect emitted broken nested-brace field:\n{toml}"
    );
    // 2. `const TrickyCtx*` and `const struct TrickyCtx*` must map to `borrow TrickyCtx`.
    assert!(
        toml.contains("cm_type = \"borrow TrickyCtx\""),
        "inspect failed to map const handle pointer to borrow TrickyCtx:\n{toml}"
    );
    assert!(
        !toml.contains("const TrickyCtx*") || !toml.contains("cm_type = \"const TrickyCtx*\""),
        "inspect emitted invalid cm_type for const handle pointer:\n{toml}"
    );

    // 3. Generated contract must pass `bind generate`.
    let gen_dir = dir.join("gen");
    let g = run_in(
        &dir,
        &["bind", "generate", out_toml.to_str().unwrap(), "--out-dir", gen_dir.to_str().unwrap()],
        &[],
        scaled(30),
    );
    assert_eq!(g.status.code(), Some(0), "bind generate failed:\n{}", report(&g));
}

#[test]
fn gate2_worker_str_and_blocking_c_status_and_sigmask() {
    let dir = fresh_dir("gate2_worker_str");
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(
        dir.join("vendor/str_worker.h"),
        r#"
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <signal.h>

static inline const char* sw_get_str(int32_t mode) {
    if (mode == 0) return NULL;
    if (mode == 2) {
        return "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
               "0123456789abcdef0123456789abcdef";
    }
    return "hello-worker-str";
}

static inline int32_t sw_f3_custom(uint8_t* buf, size_t n, int32_t mode) {
    if (mode == 1) abort();
    if (mode == 2) raise(SIGSEGV);
    if (buf && n > 0) buf[0] = 0x33;
    return mode;
}
"#,
    )
    .unwrap();

    let contract = r#"
stem = "strw"
lib = "StrW"
link = []
header = "vendor/str_worker.h"
shim_header = "stdint.h"
isolation = "worker"
timeout_ms = 500
error_type = "BindError"

[[fn]]
name = "sw_get_str_sync"
symbol = "sw_get_str"
reason = "returns string or NULL in non-blocking worker"
ret = "Str"
params = [{ name = "mode", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "sw_get_str_blk"
symbol = "sw_get_str"
reason = "returns long string in F3 blocking worker without unique Bytes"
blocking = true
deadline_ms = 2000
ret = "Str"
params = [{ name = "mode", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "sw_get_opt_str_blk"
symbol = "sw_get_str"
reason = "returns Option[Str] in F3 blocking worker without unique Bytes"
blocking = true
deadline_ms = 2000
ret = "Option[Str]"
params = [{ name = "mode", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "sw_f3_custom"
symbol = "sw_f3_custom"
reason = "returns custom non-zero c_status and exercises sigmask reset on F3 pool thread"
blocking = true
deadline_ms = 2000
result_struct = "SwF3Out"
status_type = "Int32"
params = [
  { name = "buf", cm_type = "unique Bytes", c_type = "uint8_t*, size_t" },
  { name = "mode", cm_type = "Int32", c_type = "int32_t" },
]
"#;
    std::fs::write(dir.join("strw.cbind.toml"), contract).unwrap();

    let gen = run_in(&dir, &["bind", "generate", "strw.cbind.toml"], &[], scaled(30));
    assert_eq!(gen.status.code(), Some(0), "{}", report(&gen));

    // Verify generated strw.cm uses unsigned bytes_get_u32 + 2147483647 mask for Str and allocates >= 4096 for blocking Str
    let cm = std::fs::read_to_string(dir.join("strw.cm")).unwrap();
    assert!(cm.contains("bytes_get_u32"), "missing unsigned tag decode:\n{cm}");
    assert!(cm.contains("2147483647"), "missing length mask:\n{cm}");
    assert!(!cm.contains("bytes_new(16)"), "must not hardcode 16B env for blocking Str:\n{cm}");

    std::fs::write(
        dir.join("caiman.toml"),
        r#"package = "strw_pkg"
layer = 2
exposes = ["*"]

[foreign.StrW]
header = "stdint.h"
c_sources = ["strw_shim.c"]
"#,
    )
    .unwrap();
    let lw = run_in(&dir, &["--lock-write", "."], &[], scaled(30));
    assert_eq!(lw.status.code(), Some(0), "{}", report(&lw));

    std::fs::write(
        dir.join("main.cm"),
        r#"import strw;

fn main() with Foreign[StrW], Suspend {
    match sw_get_str_sync(1) {
        Ok(s) => print("sync_ok", s, len(s)),
        Err(_) => print("sync_err"),
    }
    match sw_get_str_sync(0) {
        Ok(s) => print("sync_null_unexpected", s),
        Err(e) => match e {
            BindError::Invalid => print("sync_null_invalid"),
            _ => print("sync_null_other"),
        },
    }
    match sw_get_str_blk(2) {
        Ok(s) => print("blk_long", len(s)),
        Err(_) => print("blk_long_err"),
    }
    match sw_get_opt_str_blk(0) {
        Ok(opt) => match opt {
            None => print("blk_opt_none"),
            Some(s) => print("blk_opt_some", s),
        },
        Err(_) => print("blk_opt_err"),
    }
    let b0 = bytes_new(8);
    match sw_f3_custom(b0, 0) {
        Ok(out) => {
            let SwF3Out { status, buf } = out;
            print("f3_zero", widen(status), widen(bytes_get(buf, 0)));
        },
        Err(_) => print("f3_zero_err"),
    }
    let b42 = bytes_new(8);
    match sw_f3_custom_raw(b42, 42) {
        Ok(out) => {
            let SwF3Out { status, buf } = out;
            print("f3_raw42", widen(status), widen(bytes_get(buf, 0)));
        },
        Err(_) => print("f3_raw42_err"),
    }
    let b_abt = bytes_new(8);
    match sw_f3_custom(b_abt, 1) {
        Ok(_) => print("f3_abt_unexpected_ok"),
        Err(e) => match e {
            BindError::ForeignCrashed => print("f3_abt_crashed"),
            _ => print("f3_abt_other"),
        },
    }
    let b_segv = bytes_new(8);
    match sw_f3_custom(b_segv, 2) {
        Ok(_) => print("f3_segv_unexpected_ok"),
        Err(e) => match e {
            BindError::ForeignCrashed => print("f3_segv_crashed"),
            _ => print("f3_segv_other"),
        },
    }
}
"#,
    )
    .unwrap();

    let want = "\
sync_ok hello-worker-str 16
sync_null_invalid
blk_long 96
blk_opt_none
f3_zero 0 51
f3_raw42 42 51
f3_abt_crashed
f3_segv_crashed
";

    let worker_bin = dir.join("strw_worker");
    let cc_w = Command::new("cc")
        .args(SAN_FLAGS.split_whitespace())
        .args(["-std=c11", "-Wall", "-Wextra", "-Wno-unused-parameter", "-Werror", "-I"])
        .arg(&dir)
        .arg("-o")
        .arg(&worker_bin)
        .arg(dir.join("strw_worker.c"))
        .output()
        .expect("compile strw_worker");
    assert!(cc_w.status.success(), "worker compile failed:\n{}", report(&cc_w));

    // Test posix_spawn from F3 pool worker thread (verifies POSIX_SPAWN_SETSIGMASK reset)
    let run_spawn = run_in(
        &dir,
        &["--run-c", "main.cm"],
        &[
            ("CAIMAN_CFLAGS", SAN_FLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
            ("CM_STRW_WORKER", worker_bin.to_str().unwrap()),
        ],
        scaled(300),
    );
    assert_eq!(run_spawn.status.code(), Some(0), "{}", report(&run_spawn));
    assert_eq!(text(&run_spawn.stdout), want, "{}", report(&run_spawn));
    assert_clean_san(&run_spawn);

    // Test fork() fallback from F3 pool worker thread (verifies sigprocmask reset)
    let run_fork = run_in(
        &dir,
        &["--run-c", "main.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(run_fork.status.code(), Some(0), "{}", report(&run_fork));
    assert_eq!(text(&run_fork.stdout), want, "{}", report(&run_fork));
    assert_clean_san(&run_fork);
}

#[test]
fn gate2_blocking_non_isolated_status_map_and_classified() {
    let dir = fresh_dir("gate2_blk_combos");
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(
        dir.join("vendor/blk_combo.h"),
        r#"
#include <stdint.h>
#include <stddef.h>

static inline int32_t bc_nonzero(int32_t x) {
    return x == 0 ? 0 : -1;
}

static inline int32_t bc_neg(int32_t x) {
    return x;
}

static inline int32_t bc_redact(int64_t ssn) {
    return ssn == 0 ? 0 : -1;
}

static inline int32_t bc_audit(int64_t secret) {
    return secret == 999 ? 7 : -1;
}
"#,
    )
    .unwrap();

    let contract = r#"
stem = "blkc"
lib = "BlkC"
link = []
header = "vendor/blk_combo.h"
shim_header = "stdint.h"
isolation = "none"
seed_standin = true
error_type = "BlkError"

[[fn]]
name = "bc_nonzero"
symbol = "bc_nonzero"
reason = "blocking nonzero_err check"
blocking = true
deadline_ms = 1000
ret = "Int32"
status_map = "nonzero_err"
params = [{ name = "x", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "bc_neg"
symbol = "bc_neg"
reason = "blocking neg_err check"
blocking = true
deadline_ms = 1000
ret = "Int32"
status_map = "neg_err"
params = [{ name = "x", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "bc_redact"
symbol = "bc_redact"
reason = "blocking classified redact sink"
blocking = true
deadline_ms = 1000
ret = "Int32"
classified_sinks = ["ssn"]
classified_policy = "redact"
params = [{ name = "ssn", cm_type = "Int", c_type = "int64_t" }]

[[fn]]
name = "bc_audit"
symbol = "bc_audit"
reason = "blocking classified audit_reveal sink"
blocking = true
deadline_ms = 1000
ret = "Int32"
classified_sinks = ["secret"]
classified_policy = "audit_reveal"
params = [{ name = "secret", cm_type = "Int", c_type = "int64_t" }]
"#;
    std::fs::write(dir.join("blkc.cbind.toml"), contract).unwrap();

    let gen = run_in(&dir, &["bind", "generate", "blkc.cbind.toml"], &[], scaled(30));
    assert_eq!(gen.status.code(), Some(0), "{}", report(&gen));

    std::fs::write(
        dir.join("caiman.toml"),
        r#"package = "blkc_pkg"
layer = 2
depends = ["std"]
shared = ["std"]
exposes = ["*"]

[foreign.BlkC]
header = "stdint.h"
c_sources = ["blkc_shim.c"]
"#,
    )
    .unwrap();
    let lw = run_in(&dir, &["--lock-write", "."], &[], scaled(30));
    assert_eq!(lw.status.code(), Some(0), "{}", report(&lw));

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.classified;
import blkc;

fn main() with Foreign[BlkC], Suspend {
    match bc_nonzero(0) {
        Ok(_) => print("nz_ok"),
        Err(_) => print("nz_err"),
    }
    match bc_nonzero(5) {
        Ok(_) => print("nz_bad_ok"),
        Err(_) => print("nz_bad_err"),
    }
    match bc_neg(42) {
        Ok(v) => print("neg_ok", v),
        Err(_) => print("neg_err"),
    }
    match bc_neg(-3) {
        Ok(_) => print("neg_bad_ok"),
        Err(_) => print("neg_bad_err"),
    }
    let ssn = classify(123456789);
    match bc_redact_safe(ssn) {
        Ok(rc) => print("redact_ok", widen(rc)),
        Err(_) => print("redact_err"),
    }
    let sec = classify(999);
    let ch = channel(2, Block);
    match bc_audit_safe(sec, ch.clone(), 1, 2, 3, 4) {
        Ok(v) => print("audit_ok", widen(v)),
        Err(_) => print("audit_err"),
    }
    let ev = recv(ch);
    print("audit_ev", ev.principal);
}
"#,
    )
    .unwrap();

    let run_c = run_in(
        &dir,
        &["--run-c", "main.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(run_c.status.code(), Some(0), "{}", report(&run_c));
    assert_eq!(
        text(&run_c.stdout),
        "nz_ok\nnz_bad_err\nneg_ok 42\nneg_bad_err\nredact_ok 0\naudit_ok 7\naudit_ev 1\n",
        "{}",
        report(&run_c)
    );
    assert_clean_san(&run_c);
}
