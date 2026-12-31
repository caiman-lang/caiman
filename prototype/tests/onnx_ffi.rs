//! B-2381 (DECISIONS 119.2; docs/spec/STD_ONNX.md): `std/onnx/` integration tests over POSIX `dlopen`.
//!
//! Compiles a self-contained C11 `mock_ort` shared library into `scratch/onnx_ffi/` and passes it via
//! `CAIMAN_ORT_LIB`, verifying:
//! - Stage-F2 `OrtSession` handle lifecycle (`close()`, `with` block, cancelled riverflow unwind,
//!   close-then-cancel once, `E0107` compile-fail when unclosed).
//! - Error mapping (`LibraryNotFound`, `ModelLoad`, `ShapeMismatch`, `RunFailed`, `AuditRefused`, `InvalidInput`).
//! - `onnx_run_f32`, `onnx_run_f32_into`, two-model cascade arbiter (`onnx_run_cascade`, `onnx_ocr_run_cascade_u8`).
//! - `Classified[Str]` PII boundary (`E0406` on `print`/`log`, `E1002` on `disk_write`) and `opaque` `RedactedOcrText` (`E0706`).
//! - Audited `onnx_redact_pii` (`Block` vs full `Fail` channel) with 0 ASan/UBSan/LSan findings.
//! - `--foreign-audit` visibility, zero C emission delta for non-importers, and optional host `libonnxruntime` probe.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the repository root")
        .to_path_buf()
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

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("onnx_ffi").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "the sanitized run reports `{marker}`\n{}",
            report(out)
        );
    }
}

fn no_fail_lines(out: &Output) {
    let so = text(&out.stdout);
    let bad: Vec<&str> = so
        .lines()
        .filter(|l| l.starts_with("FAIL") || l.contains(" FAIL "))
        .collect();
    assert!(bad.is_empty(), "lines reporting FAIL: {bad:?}\n{}", report(out));
}

fn has_line(out: &Output, want: &str) {
    let so = text(&out.stdout);
    assert!(
        so.lines().any(|l| l == want),
        "missing line `{want}`\n{}",
        report(out)
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Build {
    Plain,
    Sanitized,
}

impl Build {
    fn name(self) -> &'static str {
        if self == Build::Plain { "plain" } else { "sanitized" }
    }
}

fn shared_ext() -> &'static str {
    if cfg!(target_os = "macos") { "dylib" } else { "so" }
}

fn build_mock_ort(dir: &Path) -> PathBuf {
    let src = repo().join("prototype/tests/onnx_ffi/mock_ort.c");
    let lib = dir.join(format!("libmock_ort.{}", shared_ext()));
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc mock_ort").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "failed to compile mock_ort:\n{}", report(&out));
    lib
}

fn build_not_ort(dir: &Path) -> PathBuf {
    let src = dir.join("not_ort.c");
    std::fs::write(&src, "int not_ort_marker(void) { return 42; }\n").expect("write not_ort.c");
    let lib = dir.join(format!("libnot_ort.{}", shared_ext()));
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc not_ort").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "failed to compile not_ort:\n{}", report(&out));
    lib
}

fn prepare_app(label: &str, entry_name: &str, src: &str) -> (PathBuf, PathBuf) {
    let dir = fresh_dir(label);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"onnx_app\"\nlayer = 3\ndepends = [\"std\", \"onnx\"]\nshared = [\"std\", \"onnx\"]\n",
    )
    .expect("write caiman.toml");
    let entry = dir.join(entry_name);
    std::fs::write(&entry, src).expect("write entry");
    (dir, entry)
}

fn fixture(name: &str) -> String {
    let path = repo().join("prototype/tests/onnx_ffi").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn run_c_app_raw(
    dir: &Path,
    entry_name: &str,
    build: Build,
    ort_lib: Option<&str>,
) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", entry_name]).current_dir(dir);
    if build == Build::Sanitized {
        cmd.env("PATH", path_with_macos_llvm())
            .env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    }
    if let Some(p) = ort_lib {
        cmd.env("CAIMAN_ORT_LIB", p);
    } else {
        cmd.env_remove("CAIMAN_ORT_LIB");
    }
    let out = output_within(
        &mut cmd,
        scaled(300),
        &format!("caiman-proto --run-c {entry_name} ({})", build.name()),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    if build == Build::Sanitized {
        no_findings(&out);
    }
    out
}

fn run_c_app(dir: &Path, entry_name: &str, build: Build, ort_lib: Option<&Path>) -> Output {
    run_c_app_raw(
        dir,
        entry_name,
        build,
        ort_lib.map(|p| p.to_str().expect("UTF-8 path")),
    )
}

fn run_check(dir: &Path, entry_name: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg(entry_name).current_dir(dir);
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {entry_name}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

// ---- C1: Lifecycle, cancel unwind, close-once, error mapping ----

fn check_lifecycle(build: Build) {
    let label = format!("lifecycle_{}", build.name());
    let (dir, _) = prepare_app(&label, "onnx_lifecycle.cm", &fixture("lifecycle.cm"));
    let lib = build_mock_ort(&dir);
    let out = run_c_app(&dir, "onnx_lifecycle.cm", build, Some(&lib));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    has_line(&out, "cycles 200 bad 0 live 0 closed 200");
    has_line(&out, "ok with block closed cleanly");
    has_line(&out, "cancel unwind closed 1 live 0");
    has_line(&out, "close then cancel closed 1 live 0");
    has_line(&out, "ok bad_model.onnx is ModelLoad");
    has_line(&out, "ok empty_io_model.onnx is ModelLoad");
    has_line(&out, "ok empty path is InvalidInput");
    has_line(&out, "ok wrong input bytes len is ShapeMismatch");
    has_line(&out, "ok small out buf is ShapeMismatch");
    has_line(&out, "ok run failure is RunFailed");
    has_line(&out, "ok last error populated");
    has_line(&out, "ok u8 output for f32 run is ShapeMismatch");
    has_line(&out, "live end 0");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c1_lifecycle_plain() {
    check_lifecycle(Build::Plain);
}

#[test]
fn c1_lifecycle_sanitized() {
    check_lifecycle(Build::Sanitized);
}

#[test]
fn c1_library_not_found_when_override_missing() {
    let (dir, _) = prepare_app("lib_missing", "onnx_lib_missing.cm", &fixture("lib_missing.cm"));
    let bogus = dir.join("does_not_exist_libonnxruntime.so");
    let out = run_c_app(&dir, "onnx_lib_missing.cm", Build::Sanitized, Some(&bogus));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    has_line(&out, "ok LibraryNotFound");
    has_line(&out, "live 0");

    // Regression: slashless nonexistent name, empty CAIMAN_ORT_LIB, and valid dylib lacking OrtGetApiBase
    // must all fail cleanly with LibraryNotFound and 0 ASan/LSan findings.
    let out_noslash = run_c_app_raw(
        &dir,
        "onnx_lib_missing.cm",
        Build::Sanitized,
        Some("nonexistent_no_slash.dylib"),
    );
    assert_eq!(out_noslash.status.code(), Some(0), "{}", report(&out_noslash));
    has_line(&out_noslash, "ok LibraryNotFound");

    let out_empty = run_c_app_raw(&dir, "onnx_lib_missing.cm", Build::Sanitized, Some(""));
    assert_eq!(out_empty.status.code(), Some(0), "{}", report(&out_empty));
    has_line(&out_empty, "ok LibraryNotFound");

    let not_ort = build_not_ort(&dir);
    let out_bad_sym = run_c_app(&dir, "onnx_lib_missing.cm", Build::Sanitized, Some(&not_ort));
    assert_eq!(out_bad_sym.status.code(), Some(0), "{}", report(&out_bad_sym));
    has_line(&out_bad_sym, "ok LibraryNotFound");

    // Unset CAIMAN_ORT_LIB when no host libonnxruntime is present must also yield LibraryNotFound with 0 leaks.
    let host_candidates = [
        "/opt/homebrew/lib/libonnxruntime.dylib",
        "/usr/local/lib/libonnxruntime.dylib",
        "/usr/lib/libonnxruntime.so",
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
        "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
    ];
    if !host_candidates.iter().map(Path::new).any(|p| p.exists()) {
        let out_unset = run_c_app_raw(&dir, "onnx_lib_missing.cm", Build::Sanitized, None);
        assert_eq!(out_unset.status.code(), Some(0), "{}", report(&out_unset));
        has_line(&out_unset, "ok LibraryNotFound");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c1_unclosed_ort_session_is_e0107() {
    let src = "\
import std.onnx.onnx;

pub fn main() with Foreign[Onnx] {
    match onnx_session_open(\"f32_primary.onnx\") {
        Ok(s) => {
            print(\"forgot to close\");
        },
        Err(_) => {},
    }
}
";
    let (dir, _) = prepare_app("fail_unclosed", "onnx_fail_unclosed.cm", src);
    let out = run_check(&dir, "onnx_fail_unclosed.cm");
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    assert!(
        text(&out.stderr).contains("error[E0107]"),
        "expected E0107 on unclosed OrtSession:\n{}",
        report(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- C2: Float32, Cascade Arbiter, Classified[Str] OCR, Audited PII Redaction ----

fn check_cascade(build: Build) {
    let label = format!("cascade_{}", build.name());
    let (dir, _) = prepare_app(&label, "onnx_cascade.cm", &fixture("cascade.cm"));
    let lib = build_mock_ort(&dir);
    let out = run_c_app(&dir, "onnx_cascade.cm", build, Some(&lib));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    has_line(&out, "ok cascade f32 primary accepted");
    has_line(&out, "ok cascade f32 fallback invoked");
    has_line(&out, "ok run_f32_into wrote 16 bytes");
    has_line(&out, "ok both abstain f32 cascade is RunFailed");
    has_line(&out, "ok both abstain sets last_error");
    has_line(&out, "ok ocr_run_f32 decoded OK");
    has_line(&out, "ok full Fail audit channel refuses");
    has_line(
        &out,
        "ocr primary redacted 3 OK:[EMAIL] SSN [REDACTED] [TOKEN]",
    );
    has_line(
        &out,
        "ocr fallback redacted 3 OK:[EMAIL] tel [REDACTED] [TOKEN]",
    );
    has_line(&out, "ok both abstain ocr cascade is RunFailed");
    has_line(&out, "ok run_u8_into wrote bytes");
    has_line(&out, "ok audit entries recorded");
    has_line(&out, "ok bad utf8 OCR output is RunFailed");
    has_line(&out, "live end 0");

    let so = text(&out.stdout);
    let alice_email = format!("alice{}example.com", "@");
    let bob_email = format!("bob{}example.org", "@");
    for pii in [
        alice_email.as_str(),
        "123-45-6789",
        "tok_live_9876543210",
        bob_email.as_str(),
        "234-5678",
        "sk_test_abc12345",
    ] {
        assert!(!so.contains(pii), "unredacted PII `{pii}` leaked to stdout:\n{so}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c2_cascade_and_pii_redaction_plain() {
    check_cascade(Build::Plain);
}

#[test]
fn c2_cascade_and_pii_redaction_sanitized() {
    check_cascade(Build::Sanitized);
}

// ---- C3: Compile-fail gates (E0406 Classified sink, E1002 disk_write, E0706 opaque RedactedOcrText) ----

#[test]
fn c3_classified_ocr_raw_output_refuses_print_log_disk_write() {
    let cases = [
        (
            "fail_cls_print",
            "onnx_fail_cls_print.cm",
            "E0406",
            "import std.onnx.onnx;\n\
             pub fn main() with Foreign[Onnx] {\n\
                 match onnx_session_open(\"u8_ocr_primary.onnx\") {\n\
                     Ok(s) => {\n\
                         let inp = bytes_new(8);\n\
                         match onnx_ocr_run_u8(s, inp, 1, 8) {\n\
                             Ok(raw) => print(raw),\n\
                             Err(_) => {},\n\
                         }\n\
                         discard s.close();\n\
                     },\n\
                     Err(_) => {},\n\
                 }\n\
             }\n",
        ),
        (
            "fail_cls_log",
            "onnx_fail_cls_log.cm",
            "E0406",
            "import std.onnx.onnx;\n\
             pub fn main() with Foreign[Onnx] {\n\
                 match onnx_session_open(\"u8_ocr_primary.onnx\") {\n\
                     Ok(s) => {\n\
                         let inp = bytes_new(8);\n\
                         match onnx_ocr_run_u8(s, inp, 1, 8) {\n\
                             Ok(raw) => log(raw),\n\
                             Err(_) => {},\n\
                         }\n\
                         discard s.close();\n\
                     },\n\
                     Err(_) => {},\n\
                 }\n\
             }\n",
        ),
        (
            "fail_cls_disk",
            "onnx_fail_cls_disk.cm",
            "E1002",
            "import std.onnx.onnx;\n\
             pub fn main() with Foreign[Onnx], Disk {\n\
                 match onnx_session_open(\"u8_ocr_primary.onnx\") {\n\
                     Ok(s) => {\n\
                         let inp = bytes_new(8);\n\
                         match onnx_ocr_run_u8(s, inp, 1, 8) {\n\
                             Ok(raw) => { discard disk_write(raw); },\n\
                             Err(_) => {},\n\
                         }\n\
                         discard s.close();\n\
                     },\n\
                     Err(_) => {},\n\
                 }\n\
             }\n",
        ),
    ];

    for (label, fname, code, src) in cases {
        let (dir, _) = prepare_app(label, fname, src);
        let out = run_check(&dir, fname);
        assert_ne!(out.status.code(), Some(0), "{label}:\n{}", report(&out));
        assert!(
            text(&out.stderr).contains(&format!("error[{code}]")),
            "{label}: expected error[{code}]:\n{}",
            report(&out)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn c3_opaque_redacted_ocr_text_refuses_forge_and_field_read_e0706() {
    let forge = "\
import std.onnx.onnx;

pub fn main() {
    let forged = RedactedOcrText { text: \"forged\", redactions: 0 };
    print(onnx_redacted_text(forged));
}
";
    let (dir_f, _) = prepare_app("fail_opaque_forge", "onnx_fail_opaque_forge.cm", forge);
    let out_f = run_check(&dir_f, "onnx_fail_opaque_forge.cm");
    assert_ne!(out_f.status.code(), Some(0), "{}", report(&out_f));
    assert!(
        text(&out_f.stderr).contains("error[E0706]"),
        "expected E0706 forging RedactedOcrText:\n{}",
        report(&out_f)
    );
    let _ = std::fs::remove_dir_all(&dir_f);

    let field_read = "\
import std.onnx.onnx;

fn peek(r: RedactedOcrText): Str {
    r.text
}

pub fn main() {}
";
    let (dir_r, _) = prepare_app("fail_opaque_field", "onnx_fail_opaque_field.cm", field_read);
    let out_r = run_check(&dir_r, "onnx_fail_opaque_field.cm");
    assert_ne!(out_r.status.code(), Some(0), "{}", report(&out_r));
    assert!(
        text(&out_r.stderr).contains("error[E0706]"),
        "expected E0706 reading field of opaque RedactedOcrText:\n{}",
        report(&out_r)
    );
    let _ = std::fs::remove_dir_all(&dir_r);
}

// ---- C4: --foreign-audit & non-importer emit-C identity ----

#[test]
fn c4_foreign_audit_lists_all_onnx_declarations() {
    let (dir, _) = prepare_app("audit", "onnx_audit_app.cm", &fixture("app.cm"));
    let mut cmd = Command::new(BIN);
    cmd.args(["--foreign-audit", "onnx_audit_app.cm"]).current_dir(&dir);
    let out = output_within(&mut cmd, scaled(120), "--foreign-audit")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    let decls: Vec<&str> = so.lines().filter(|l| l.contains(" lib=Onnx ")).collect();
    let onnx_src = std::fs::read_to_string(repo().join("std/onnx/onnx.cm"))
        .expect("read std/onnx/onnx.cm");
    let attrs = onnx_src
        .lines()
        .filter(|l| l.starts_with("@foreign("))
        .count();
    assert_eq!(decls.len(), attrs, "{}", report(&out));
    assert_eq!(decls.len(), 15, "expected 15 @foreign declarations (1 handle + 14 fns)");
    for l in &decls {
        let reason = l
            .split("reason=\"")
            .nth(1)
            .and_then(|r| r.strip_suffix('"'))
            .unwrap_or("");
        assert!(reason.len() > 10, "empty or short reason: {l}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap_or_else(|e| panic!("{}: {e}", to.display()));
    for entry in std::fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())) {
        let entry = entry.expect("directory entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target)
                .unwrap_or_else(|e| panic!("{}: {e}", target.display()));
        }
    }
}

#[test]
fn c4_program_without_import_has_identical_emitted_c() {
    let tree = fresh_dir("emitted_c");
    copy_tree(&repo().join("std"), &tree.join("std"));
    for prog in ["examples/line_count.cm", "examples/csv_etl.cm"] {
        let file = Path::new(prog).file_name().expect("file name");
        std::fs::copy(repo().join(prog), tree.join(file))
            .unwrap_or_else(|e| panic!("{prog}: {e}"));
    }
    let emit = |name: &str| -> Vec<u8> {
        let mut cmd = Command::new(BIN);
        cmd.args(["--emit-c", name])
            .current_dir(&tree)
            .env("CAIMAN_STD_ROOT", tree.join("std"));
        let out = output_within(&mut cmd, scaled(120), &format!("--emit-c {name}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        out.stdout
    };
    assert!(tree.join("std/onnx/cm_onnx.c").exists());
    let before: Vec<(String, Vec<u8>)> = ["line_count.cm", "csv_etl.cm"]
        .iter()
        .map(|n| (n.to_string(), emit(n)))
        .collect();
    std::fs::remove_dir_all(tree.join("std/onnx")).expect("remove std/onnx from copy");
    for (name, b) in before {
        let a = emit(&name);
        assert_eq!(b, a, "emitted C of {name} changed when std/onnx was present");
        let c = text(&b).to_lowercase();
        assert!(
            !c.contains("cm_onnx") && !c.contains("ortgetapibase"),
            "emitted C of {name} mentions onnx shim"
        );
    }
    let _ = std::fs::remove_dir_all(&tree);
}

// ---- C5: Optional real libonnxruntime probe ----

#[test]
fn c5_real_libonnxruntime_probe_if_installed() {
    let candidates = [
        "/opt/homebrew/lib/libonnxruntime.dylib",
        "/usr/local/lib/libonnxruntime.dylib",
        "/usr/lib/libonnxruntime.so",
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
        "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
    ];
    let found = candidates.iter().map(Path::new).find(|p| p.exists());
    let Some(real_lib) = found else {
        eprintln!("SKIP: real libonnxruntime not installed on host");
        return;
    };
    // Probe with a nonexistent .onnx path against real libonnxruntime: dlopen succeeds and CreateSession returns ModelLoad.
    let src = "\
import std.onnx.onnx;

pub fn main() with Foreign[Onnx] {
    match onnx_session_open(\"nonexistent_real_probe.onnx\") {
        Ok(s) => { discard s.close(); print(\"FAIL unexpected open\"); },
        Err(e) => match e {
            OnnxError::ModelLoad => print(\"ok real lib ModelLoad\"),
            _ => print(\"FAIL wrong error\"),
        },
    }
    print(\"live\", onnx_live());
}
";
    let (dir, _) = prepare_app("real_probe", "onnx_real_probe.cm", src);
    let out = run_c_app(&dir, "onnx_real_probe.cm", Build::Sanitized, Some(real_lib));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    has_line(&out, "ok real lib ModelLoad");
    has_line(&out, "live 0");
    let _ = std::fs::remove_dir_all(&dir);
}
