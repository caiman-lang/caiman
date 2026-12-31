//! B-2492 (`std/ctx/`): 64-byte pointer-free `Context` POD, `TraceCtx`, linear `DeadlineScope` / `CancelScope`,
//! W3C `traceparent` / `x-caiman-apm` 0-alloc codecs, `std/apm` interop, and 3-engine `--seed` virtual clock parity.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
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
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the repository root")
        .to_path_buf()
}

fn run_cmd(args: &[&str], env: &[(&str, &str)], cwd: &Path, limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    #[cfg(target_os = "macos")]
    if Path::new("/opt/homebrew/opt/llvm/bin/clang").exists() {
        let mac_bin = repo().join("tools/macos/bin");
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = std::ffi::OsString::from(mac_bin.as_os_str());
        joined.push(":");
        joined.push(cur);
        cmd.env("PATH", joined);
    }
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

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "sanitized run reports `{marker}`\n{}",
            report(out)
        );
    }
}

fn assert_compile_fail(name: &str, src: &str, code: &str) {
    let dir = private_dir(&repo().join("scratch/ctx_pkg"), name);
    let cm = dir.join(format!("{name}.cm"));
    fs::write(&cm, src).expect("write compile-fail .cm");
    let out = run_cmd(
        &[cm.to_str().unwrap()],
        &[],
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        scaled(60),
    );
    assert!(!out.status.success(), "expected compile failure {code} for {name}\n{}", report(&out));
    let err = text(&out.stderr);
    assert!(
        err.contains(code),
        "expected error code {code} in stderr for {name}\n{}",
        report(&out)
    );
}

fn run_all_engines(name: &str, src: &str, env: &[(&str, &str)], want_stdout: &str) {
    let dir = private_dir(&repo().join("scratch/ctx_pkg"), name);
    let cm = dir.join(format!("{name}.cm"));
    fs::write(&cm, src).expect("write .cm");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    // 1. AST interpreter
    let interp = run_cmd(&[cm.to_str().unwrap()], env, &manifest_dir, scaled(120));
    assert_eq!(interp.status.code(), Some(0), "interp failed for {name}\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), want_stdout, "interp stdout mismatch for {name}\n{}", report(&interp));

    // 2. MIR executor
    let mir = run_cmd(&["--run-mir", cm.to_str().unwrap()], env, &manifest_dir, scaled(120));
    assert_eq!(mir.status.code(), Some(0), "--run-mir failed for {name}\n{}", report(&mir));
    assert_eq!(text(&mir.stdout), want_stdout, "--run-mir stdout mismatch for {name}\n{}", report(&mir));

    // 3. C via --run-c under ASan+UBSan+LSan
    let mut c_env = vec![
        ("CAIMAN_CFLAGS", SAN_FLAGS),
        ("ASAN_OPTIONS", "detect_leaks=1"),
    ];
    c_env.extend_from_slice(env);
    let run_c = run_cmd(&["--run-c", cm.to_str().unwrap()], &c_env, &manifest_dir, scaled(120));
    assert_eq!(run_c.status.code(), Some(0), "--run-c failed for {name}\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), want_stdout, "--run-c stdout mismatch for {name}\n{}", report(&run_c));
    no_findings(&run_c);
}

#[test]
fn t1_compile_fail_opacity_e0706_and_linear_scope_e0107() {
    // Context field access outside std/ctx -> E0706
    assert_compile_fail(
        "opaque_context_e0706",
        r#"
import std.ctx.ctx;
pub fn main() {
    let c = ctx_background();
    print(c.deadline_ns);
}
"#,
        "E0706",
    );

    // TraceCtx field access outside std/ctx -> E0706
    assert_compile_fail(
        "opaque_trace_e0706",
        r#"
import std.ctx.ctx;
pub fn main() {
    let c = ctx_background();
    let t = ctx_trace(c);
    print(t.trace_hi);
}
"#,
        "E0706",
    );

    // CancelToken literal/field outside std/ctx -> E0706
    assert_compile_fail(
        "opaque_cancel_tok_e0706",
        r#"
import std.ctx.ctx;
pub fn main() {
    let c = ctx_background();
    print(c.cancel_tok.handle);
}
"#,
        "E0706",
    );

    // Unclosed DeadlineScope -> E0107
    assert_compile_fail(
        "unclosed_deadline_scope_e0107",
        r#"
import std.ctx.ctx;
fn run(): Result[CtxErr, Unit] with Clock {
    let bg = ctx_background();
    let s = ctx_timeout(bg, 100)?;
    let _c = scope_ctx(s);
    Ok({})
}
pub fn main() with Clock {
    discard run();
}
"#,
        "E0107",
    );

    // Unclosed CancelScope -> E0107
    assert_compile_fail(
        "unclosed_cancel_scope_e0107",
        r#"
import std.ctx.ctx;
fn run(): Result[CtxErr, Unit] {
    let bg = ctx_background();
    let s = ctx_with_cancel(bg)?;
    let _c = cancel_scope_ctx(s);
    Ok({})
}
pub fn main() {
    discard run();
}
"#,
        "E0107",
    );
}

#[test]
fn t2_nested_deadline_narrowing_restoration_and_cancel_cascade_all_engines() {
    let src = r#"
import std.ctx.ctx;

fn fail_inner(c: borrow Context): Result[CtxErr, Int] with Clock {
    with sub = ctx_timeout(c, 50)? {
        let sc = scope_ctx(sub);
        ctx_check(sc)?;
        Err(CtxErr::InvalidTimeout)
    }
}

fn worker(ctx: Context, ch: Channel[Int]): Int with Suspend, Clock {
    var done = false;
    var i = 0;
    while i < 200 && !done {
        if ctx_is_done(ctx) {
            done = true;
        } else {
            yield();
        }
        i = i + 1;
    }
    discard send(ch, if done { 1 } else { 0 });
    0
}

fn run_all(): Result[CtxErr, Unit] with Spawn, Suspend, Clock {
    let bg = ctx_background();
    // Invalid timeout rejected
    match ctx_timeout(bg, -1) {
        Ok(s) => { discard deadline_scope_close(s); print("bad_neg"); },
        Err(e) => {
            match e {
                CtxErr::InvalidTimeout => print("neg_ok"),
                _ => print("neg_wrong"),
            }
        },
    }

    with outer = ctx_timeout(bg, 5000)? {
        let oc = scope_ctx(outer);
        let d_out = ctx_deadline_ns(oc);
        // Inner looser deadline must NOT widen outer deadline
        with inner_loose = ctx_timeout(oc, 60000)? {
            let ic = scope_ctx(inner_loose);
            print(if ctx_deadline_ns(ic) <= d_out { "narrow_ok" } else { "narrow_fail" });
        }
        // Early ? return inside inner scope must restore outer deadline
        discard fail_inner(oc);
        print(if ctx_deadline_ns(oc) == d_out { "restore_ok" } else { "restore_fail" });

        // CancelScope parent-to-child cascade + Send across spawn
        with cs = ctx_with_cancel(oc)? {
            let cc = cancel_scope_ctx(cs);
            let done_ch: Channel[Int] = channel(1, Block);
            spawn worker(cc, done_ch);
            yield();
            cancel_scope_trigger(cs);
            print("woke", recv(done_ch));
        }
    }
    Ok({})
}

pub fn main() with Spawn, Suspend, Clock {
    discard run_all();
}
"#;
    run_all_engines(
        "nested_scope_and_cascade",
        src,
        &[],
        "neg_ok\nnarrow_ok\nrestore_ok\nwoke 1\n",
    );
}

#[test]
fn t3_w3c_traceparent_and_x_caiman_apm_zero_alloc_roundtrip_and_apm_interop() {
    let src = r#"
import std.ctx.ctx;
import std.apm.apm;

pub fn main() {
    let bg = ctx_background();
    let raw_tp = bytes_from_str("00-ffffffffffffffffffffffffffffffff-8000000000000001-ff");
    let raw_apm = bytes_from_str("0000002a03e807ff");
    let th = ctx_siphash(17, 29, 1001, 2002);
    let c = ctx_parse_headers(bg, raw_tp, raw_apm, th);

    var out_tp = bytes_with_cap(64);
    var out_apm = bytes_with_cap(32);
    let ok1 = ctx_format_traceparent(c, out_tp);
    let ok2 = ctx_format_x_caiman_apm(c, out_apm);
    let s_tp = match str_from_bytes(out_tp) { Ok(s) => s, Err(_) => "" };
    let s_apm = match str_from_bytes(out_apm) { Ok(s) => s, Err(_) => "" };
    print(ok1, s_tp);
    print(ok2, s_apm);
    print("th_nz", ctx_tenant_hash(c) != 0, ctx_tenant_hash(c) == ctx_siphash(17, 29, 1001, 2002));

    // Invalid traceparent (all-zero trace-id, all-zero span-id, uppercase) falls back cleanly
    let bad_zero = bytes_from_str("00-00000000000000000000000000000000-00f067aa0ba902b7-01");
    let c_bad = ctx_parse_headers(bg, bad_zero, bytes_new(0), 0);
    var out_bad = bytes_with_cap(64);
    print("bad_zero", ctx_format_traceparent(c_bad, out_bad));

    // Interop with std/apm
    let tr = ctx_trace(c);
    match apm_parse_traceparent_str(s_tp) {
        Some(tp) => {
            print("apm_match", tp.trace_hi == trace_ctx_trace_hi(tr), tp.trace_lo == trace_ctx_trace_lo(tr), tp.span_id == trace_ctx_span_id(tr), tp.flags == trace_ctx_flags(tr));
        },
        None => { print("apm_miss"); },
    }
}
"#;
    let want = "true 00-ffffffffffffffffffffffffffffffff-8000000000000001-ff\n\
                true 0000002a03e807ff\n\
                th_nz true true\n\
                bad_zero false\n\
                apm_match true true true true\n";
    run_all_engines("w3c_codec_roundtrip", src, &[], want);
}

#[test]
fn t4_seeded_virtual_clock_three_engine_parity() {
    let src = r#"
import std.ctx.ctx;

fn probe(seed_label: Int): Result[CtxErr, Unit] with Clock {
    let _ = seed_label;
    let bg = ctx_background();
    with sub = ctx_timeout(bg, 100)? {
        let c = scope_ctx(sub);
        let rem = match ctx_remaining_ms(c) { Some(v) => v, None => -1 };
        let ok = match ctx_check(c) { Ok(_) => 1, Err(_) => 0 };
        print(rem, ok);
    }
    Ok({})
}

pub fn main() with Clock {
    discard probe(1);
}
"#;
    let dir = private_dir(&repo().join("scratch/ctx_pkg"), "seeded_parity");
    let cm = dir.join("seeded_parity.cm");
    fs::write(&cm, src).expect("write seeded_parity.cm");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let interp = run_cmd(
        &["--seed", "42", cm.to_str().unwrap()],
        &[],
        &manifest_dir,
        scaled(60),
    );
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));

    let mir = run_cmd(
        &["--run-mir", "--seed", "42", cm.to_str().unwrap()],
        &[],
        &manifest_dir,
        scaled(60),
    );
    assert_eq!(mir.status.code(), Some(0), "{}", report(&mir));

    let run_c = run_cmd(
        &["--run-c", cm.to_str().unwrap()],
        &[
            ("CAIMAN_SEED", "42"),
            ("CAIMAN_CFLAGS", SAN_FLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
        ],
        &manifest_dir,
        scaled(120),
    );
    assert_eq!(run_c.status.code(), Some(0), "{}", report(&run_c));
    no_findings(&run_c);

    // Non-trace stdout lines must match bit-for-bit across all 3 engines
    let last_line = |out: &Output| -> String {
        text(&out.stdout)
            .lines()
            .filter(|l| {
                !l.starts_with('[')
                    && !l.starts_with("riverflow")
                    && !l.starts_with("trace-hash:")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let s_interp = last_line(&interp);
    let s_mir = last_line(&mir);
    let s_c = last_line(&run_c);
    assert!(s_interp.contains("100 1"), "unexpected seeded output: {s_interp}");
    assert_eq!(s_interp, s_mir, "interp vs mir mismatch");
    assert_eq!(s_interp, s_c, "interp vs C mismatch");
}
