//! End-to-end tests for `B-2506` (`ERR-01`):
//! - `impl Error` field defaults (`retryable = false`, `personal = false`) and `code` validation (`E0501`)
//! - Fail-closed `Classified` taint enforcement (direct, transitive, and cross-package `opaque` types -> `E0501`)
//! - Zero-cost compile-time `error_code[E]()`, `error_retryable[E]()`, `error_personal[E]()` intrinsics
//!   across `interp`, `--run-c`, `--run-c --from-mir`, ASan+UBSan+LSan, and `-O2`
//! - `runtime_stat(0)` allocation delta == 0 over 10,000 loop iterations
//! - `caiman-proto --audit`, `--audit --json`, and `--audit --diff` round-trip transparency

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn path_with_macos_cc() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    let mac_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && mac_bin.join("cc").exists() {
        format!("{}:{}", mac_bin.display(), base)
    } else {
        base
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "status {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_no_san_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`:\n{}", report(out));
    }
    assert!(
        !err.contains("detect_leaks is not supported"),
        "{label}: LeakSanitizer not active:\n{}",
        report(out)
    );
}

fn run_proto(args: &[&str], cwd: &Path, secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", path_with_macos_cc())
        .env("ASAN_OPTIONS", "detect_leaks=1");
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_and_run_c(src: &Path, dir: &Path, from_mir: bool, tag: &str, cc_flags: &[&str]) -> Output {
    let root = repo();
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit_args: Vec<&str> = if from_mir {
        vec!["--emit-c", "--from-mir", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()]
    } else {
        vec!["--emit-c", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()]
    };
    let emit = run_proto(&emit_args, &root, 120);
    assert_eq!(emit.status.code(), Some(0), "emit-c {tag}:\n{}", report(&emit));
    let mut cc = Command::new("cc");
    cc.args(cc_flags)
        .arg("-o")
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm")
        .env("PATH", path_with_macos_cc());
    let cc_out = output_within(&mut cc, scaled(120), &format!("cc {tag}")).expect("run cc");
    assert_eq!(cc_out.status.code(), Some(0), "cc {tag}:\n{}", report(&cc_out));

    let mut run_cmd = Command::new(&bin_path);
    run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let run_out = output_within(&mut run_cmd, scaled(60), &format!("run {tag}")).expect("run bin");
    assert_eq!(run_out.status.code(), Some(0), "run {tag}:\n{}", report(&run_out));
    assert_no_san_findings(&run_out, tag);
    run_out
}

#[test]
fn err_meta_parity_across_interp_c_mir_san_and_o2() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_meta_01"), "parity");
    let src_path = dir.join("err_meta_parity.cm");
    let src = r#"
enum SeatHoldErr { AlreadyHeld, LimitPerOrder, VenueOffline }
impl Error for SeatHoldErr { code: "E_SEAT_HOLD" }

enum UpstreamTimeout { ReadTimedOut }
impl Error for UpstreamTimeout { code: "E_UPSTREAM_TIMEOUT", retryable: true }

enum SubjectLookupErr { Locked(Classified[Str]), Missing }
impl Error for SubjectLookupErr { code: "E_SUBJECT_LOOKUP", personal: true }

unique enum UniqueBufErr { WithBuf(Bytes), Empty }
impl Error for UniqueBufErr { code: "E_UNIQUE_BUF", retryable: true, personal: true }

idempotent fn lift_code[E: Error](): Str { error_code[E]() }
idempotent fn lift_retry[E: Error](): Bool { error_retryable[E]() }
idempotent fn lift_pers[E: Error](): Bool { error_personal[E]() }
fn chain_code[E: Error](): Str { lift_code[E]() }

pub fn main() {
    print(error_code[SeatHoldErr]());
    print(error_retryable[SeatHoldErr]());
    print(error_personal[SeatHoldErr]());
    print(lift_code[UpstreamTimeout]());
    print(lift_retry[UpstreamTimeout]());
    print(lift_pers[UpstreamTimeout]());
    print(lift_code[SubjectLookupErr]());
    print(lift_retry[SubjectLookupErr]());
    print(lift_pers[SubjectLookupErr]());
    print(chain_code[UniqueBufErr]());
    print(lift_retry[UniqueBufErr]());
    print(lift_pers[UniqueBufErr]());
    print(error_code[Full]());
    print(error_code[DecodeError]());
    print(error_code[IoError]());
    print(error_code[ConvertError]());
    print(error_retryable[IoError]());
    print(error_personal[IoError]());

    var acc = 0;
    var i = 0;
    while i < 10000 {
        let c1 = error_code[SeatHoldErr]();
        let c2 = lift_code[UpstreamTimeout]();
        let c3 = error_code[IoError]();
        if len(c1) == 11 && len(c2) == 18 && len(c3) == 4 {
            acc = acc + 1;
        }
        if error_retryable[UpstreamTimeout]() && !error_retryable[SeatHoldErr]() {
            acc = acc + 1;
        }
        if error_personal[SubjectLookupErr]() && !error_personal[SeatHoldErr]() {
            acc = acc + 1;
        }
        if lift_retry[UniqueBufErr]() && lift_pers[UniqueBufErr]() {
            acc = acc + 1;
        }
        i = i + 1;
    }
    print(acc);
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    // 1. Interpreter
    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);
    let expected = "\
E_SEAT_HOLD
false
false
E_UPSTREAM_TIMEOUT
true
false
E_SUBJECT_LOOKUP
false
true
E_UNIQUE_BUF
true
true
E_FULL
E_DECODE
E_IO
E_CONVERT
false
false
40000
";
    assert_eq!(interp_out, expected, "interp stdout mismatch");

    // 2. --run-c (AST C emitter)
    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), expected, "--run-c stdout differs from interp");

    // 3. --run-c --from-mir (MIR C emitter)
    let run_mir = run_proto(&["--run-c", "--from-mir", src_str], &root, 120);
    assert_eq!(run_mir.status.code(), Some(0), "--run-c --from-mir:\n{}", report(&run_mir));
    assert_eq!(text(&run_mir.stdout), expected, "--run-c --from-mir stdout differs from interp");

    // 4. AST C under ASan + UBSan + LSan
    let ast_san = compile_and_run_c(
        &src_path,
        &dir,
        false,
        "ast_san",
        &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"],
    );
    assert_eq!(text(&ast_san.stdout), expected, "ast_san stdout differs");

    // 5. MIR C under ASan + UBSan + LSan
    let mir_san = compile_and_run_c(
        &src_path,
        &dir,
        true,
        "mir_san",
        &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"],
    );
    assert_eq!(text(&mir_san.stdout), expected, "mir_san stdout differs");

    // 6. MIR C under -O2
    let mir_o2 = compile_and_run_c(
        &src_path,
        &dir,
        true,
        "mir_o2",
        &["-std=c11", "-O2", "-ffp-contract=off"],
    );
    assert_eq!(text(&mir_o2.stdout), expected, "mir_o2 stdout differs");

    // Verify MIR-emitted C folded intrinsics to static literals (no runtime helper calls).
    let mir_c_src = fs::read_to_string(dir.join("mir_o2.c")).unwrap();
    assert!(mir_c_src.contains("\"E_SEAT_HOLD\"") && mir_c_src.contains("\"E_UPSTREAM_TIMEOUT\""));
    assert!(!mir_c_src.contains("error_code(") && !mir_c_src.contains("error_retryable(") && !mir_c_src.contains("error_personal("));
}

#[test]
fn err_meta_zero_alloc_10k_loop_runtime_stat() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_meta_01"), "alloc");
    let src_path = dir.join("err_meta_alloc.cm");
    let src = r#"
enum SeatHoldErr { AlreadyHeld }
impl Error for SeatHoldErr { code: "E_SEAT_HOLD" }

enum UpstreamTimeout { ReadTimedOut }
impl Error for UpstreamTimeout { code: "E_UPSTREAM_TIMEOUT", retryable: true }

enum SubjectLookupErr { Locked(Classified[Str]) }
impl Error for SubjectLookupErr { code: "E_SUBJECT_LOOKUP", personal: true }

idempotent fn lift_code[E: Error](): Str { error_code[E]() }
idempotent fn lift_retry[E: Error](): Bool { error_retryable[E]() }
idempotent fn lift_pers[E: Error](): Bool { error_personal[E]() }

pub fn main() with Clock {
    let a0 = runtime_stat(0);
    var acc = 0;
    var i = 0;
    while i < 10000 {
        let c1 = error_code[SeatHoldErr]();
        let c2 = lift_code[UpstreamTimeout]();
        let c3 = error_code[IoError]();
        if len(c1) == 11 && len(c2) == 18 && len(c3) == 4 {
            acc = acc + 1;
        }
        if lift_retry[UpstreamTimeout]() && !lift_retry[SeatHoldErr]() {
            acc = acc + 1;
        }
        if lift_pers[SubjectLookupErr]() && !lift_pers[SeatHoldErr]() {
            acc = acc + 1;
        }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    print(acc);
    print(a1 - a0);
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();
    let expected = "30000\n0\n";

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected, "interp runtime_stat delta != 0");

    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), expected, "--run-c runtime_stat delta != 0");

    let ast_san = compile_and_run_c(
        &src_path,
        &dir,
        false,
        "alloc_san",
        &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"],
    );
    assert_eq!(text(&ast_san.stdout), expected, "alloc_san runtime_stat delta != 0");

    let ast_o2 = compile_and_run_c(
        &src_path,
        &dir,
        false,
        "alloc_o2",
        &["-std=c11", "-O2", "-ffp-contract=off"],
    );
    assert_eq!(text(&ast_o2.stdout), expected, "alloc_o2 runtime_stat delta != 0");
}

#[test]
fn err_meta_audit_lists_resolved_fields_and_roundtrips_diff() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_meta_01"), "audit");
    let src_path = dir.join("audit_err.cm");
    let src = r#"
enum SeatHoldErr { AlreadyHeld }
impl Error for SeatHoldErr { code: "E_SEAT_HOLD" }

enum UpstreamTimeout { TimedOut }
impl Error for UpstreamTimeout { code: "E_UPSTREAM_TIMEOUT", retryable: true }

enum SubjectLookupErr { Locked(Classified[Str]) }
impl Error for SubjectLookupErr { code: "E_SUBJECT_LOOKUP", personal: true }

enum ExplicitErr { Boom }
impl Error for ExplicitErr { code: "E_EXPLICIT", retryable: true, personal: true }

pub fn main() {
    print(error_code[SeatHoldErr]());
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    // Text mode
    let txt = run_proto(&["--audit", src_str], &root, 120);
    assert_eq!(txt.status.code(), Some(0), "--audit:\n{}", report(&txt));
    let out = text(&txt.stdout);
    assert!(
        out.contains("audit: error-meta main type=SeatHoldErr code=E_SEAT_HOLD retryable=false personal=false defaulted=retryable,personal\n"),
        "missing defaulted SeatHoldErr row:\n{out}"
    );
    assert!(
        out.contains("audit: error-meta main type=UpstreamTimeout code=E_UPSTREAM_TIMEOUT retryable=true personal=false defaulted=personal\n"),
        "missing UpstreamTimeout row:\n{out}"
    );
    assert!(
        out.contains("audit: error-meta main type=SubjectLookupErr code=E_SUBJECT_LOOKUP retryable=false personal=true defaulted=retryable\n"),
        "missing SubjectLookupErr row:\n{out}"
    );
    assert!(
        out.contains("audit: error-meta main type=ExplicitErr code=E_EXPLICIT retryable=true personal=true defaulted=none\n"),
        "missing ExplicitErr row:\n{out}"
    );

    // JSON mode + Python schema verification
    let js = run_proto(&["--audit", "--json", src_str], &root, 120);
    assert_eq!(js.status.code(), Some(0), "--audit --json:\n{}", report(&js));
    let json_text = text(&js.stdout);
    let script = r#"
import json, sys
d = json.load(sys.stdin)
assert d["schema"] == "caiman-audit/1", d["schema"]
rows = {r["type"]: r for r in d["rows"] if r["kind"] == "error-meta"}
assert rows["SeatHoldErr"]["code"] == "E_SEAT_HOLD"
assert rows["SeatHoldErr"]["retryable"] == "false"
assert rows["SeatHoldErr"]["personal"] == "false"
assert rows["SeatHoldErr"]["defaulted"] == "retryable,personal"
assert rows["UpstreamTimeout"]["defaulted"] == "personal"
assert rows["SubjectLookupErr"]["defaulted"] == "retryable"
assert rows["ExplicitErr"]["defaulted"] == "none"
print("OK")
"#;
    let mut py = Command::new("python3")
        .args(["-I", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    std::io::Write::write_all(py.stdin.as_mut().unwrap(), json_text.as_bytes()).unwrap();
    let py_out = py.wait_with_output().unwrap();
    assert!(py_out.status.success(), "python3 check failed:\n{}\n{json_text}", text(&py_out.stderr));

    // --audit --diff round-trip with baseline JSON containing `error-meta` rows
    let base_path = dir.join("base.json");
    fs::write(&base_path, &json_text).unwrap();
    let diff = run_proto(
        &["--audit", "--diff", base_path.to_str().unwrap(), src_str],
        &root,
        120,
    );
    assert_eq!(diff.status.code(), Some(0), "--audit --diff:\n{}", report(&diff));
}

#[test]
fn err_meta_compile_fail_diagnostics_and_cross_pkg_opaque_taint() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_meta_01"), "fail");

    let cases: [(&str, &str, &str); 12] = [
        (
            "missing_code.cm",
            "enum E { A }\nimpl Error for E { retryable: false }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "empty_code.cm",
            "enum E { A }\nimpl Error for E { code: \"\" }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "bad_code_punct.cm",
            "enum E { A }\nimpl Error for E { code: \"E-BAD\" }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "direct_classified.cm",
            "enum E { Secret(Classified[Int]) }\nimpl Error for E { code: \"E_SEC\" }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "transitive_classified.cm",
            "struct Leaf { s: Classified[Str] }\nstruct Boxed { opt: Option[Leaf] }\nenum Outer { Wrap(Boxed) }\nimpl Error for Outer { code: \"E_OUTER\", personal: false }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "channel_classified.cm",
            "struct ChanErr { ch: Channel[Classified[Str]] }\nimpl Error for ChanErr { code: \"E_CHAN\", personal: false }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "sender_classified.cm",
            "struct SndErr { tx: Sender[Classified[Str]] }\nimpl Error for SndErr { code: \"E_SND\", personal: false }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "receiver_classified.cm",
            "unique type RecvErr { rx: unique Receiver[Classified[Str]] }\nimpl Error for RecvErr { code: \"E_RECV\", personal: false }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "dup_impl_true_then_false.cm",
            "struct DupErr { s: Classified[Str] }\nimpl Error for DupErr { code: \"E_DUP1\", personal: true }\nimpl Error for DupErr { code: \"E_DUP2\", personal: false }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "dup_impl_false_then_true.cm",
            "struct DupErr2 { s: Classified[Str] }\nimpl Error for DupErr2 { code: \"E_DUP1\", personal: false }\nimpl Error for DupErr2 { code: \"E_DUP2\", personal: true }\npub fn main() {}\n",
            "error[E0501]:",
        ),
        (
            "non_error_arg.cm",
            "struct Plain { n: Int }\npub fn main() { print(error_code[Plain]()); }\n",
            "error[E0601]:",
        ),
        (
            "unbounded_param.cm",
            "enum E { A }\nimpl Error for E { code: \"E_A\" }\nfn f[T](): Str { error_code[T]() }\npub fn main() { print(f[E]()); }\n",
            "error[E0605]:",
        ),
    ];

    for (name, src, want) in cases {
        let p = dir.join(name);
        fs::write(&p, src).unwrap();
        let out = run_proto(&[p.to_str().unwrap()], &root, 60);
        assert_eq!(out.status.code(), Some(1), "{name} must fail:\n{}", report(&out));
        let err = text(&out.stderr);
        assert!(err.contains(want), "{name}: expected `{want}` in stderr:\n{err}");
    }

    // Cross-package opaque type (`AuthPrincipal`) transitively holding `Classified[Str]`:
    // fails closed with E0501 if `personal: true` is omitted, and compiles when `personal: true` is set.
    let auth_dir = dir.join("auth_pkg");
    let app_dir = dir.join("app_pkg");
    fs::create_dir_all(&auth_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        auth_dir.join("caiman.toml"),
        "package = \"auth_pkg\"\nlayer = 1\nexposes = [\"AuthPrincipal\", \"mk_principal\"]\nopaque = [\"AuthPrincipal\"]\n",
    )
    .unwrap();
    fs::write(
        auth_dir.join("auth.cm"),
        "struct AuthPrincipal { sub: Classified[Str] }\npub fn mk_principal(): AuthPrincipal { AuthPrincipal { sub: classify(\"user42\") } }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("caiman.toml"),
        "package = \"app_pkg\"\nlayer = 2\ndepends = [\"auth_pkg\"]\nexposes = [\"main\"]\n",
    )
    .unwrap();
    let app_bad = app_dir.join("bad.cm");
    fs::write(
        &app_bad,
        "import auth_pkg.auth;\nenum AuthWrapErr { Denied(AuthPrincipal), Empty }\nimpl Error for AuthWrapErr { code: \"E_AUTH_WRAP\" }\npub fn main() { print(error_code[AuthWrapErr]()); }\n",
    )
    .unwrap();
    let bad_out = run_proto(&["app_pkg/bad.cm"], &dir, 60);
    assert_eq!(bad_out.status.code(), Some(1), "opaque Classified without personal: true must fail:\n{}", report(&bad_out));
    let bad_err = text(&bad_out.stderr);
    assert!(
        bad_err.contains("error[E0501]:") && bad_err.contains("Classified") && bad_err.contains("personal: true"),
        "expected E0501 Classified taint on opaque AuthPrincipal:\n{bad_err}"
    );

    let app_ok = app_dir.join("ok.cm");
    fs::write(
        &app_ok,
        "import auth_pkg.auth;\nenum AuthWrapErr { Denied(AuthPrincipal), Empty }\nimpl Error for AuthWrapErr { code: \"E_AUTH_WRAP\", personal: true }\npub fn main() { print(error_code[AuthWrapErr]()); print(error_personal[AuthWrapErr]()); }\n",
    )
    .unwrap();
    let ok_out = run_proto(&["app_pkg/ok.cm"], &dir, 60);
    assert_eq!(ok_out.status.code(), Some(0), "opaque Classified with personal: true must pass:\n{}", report(&ok_out));
    assert_eq!(text(&ok_out.stdout), "E_AUTH_WRAP\ntrue\n");
}
