//! Integration tests for `B-2509` (`ERR-04`: `std/err` fail-closed PII firewall):
//! - Unopted `AppError` -> unconditional `500` `ProblemKind::Internal`, gRPC `13`, `"INTERNAL_ERROR"`,
//!   generic detail + `trace_id` only, `0` `root_code`/`domain_tag`/`CauseFrame` leakage
//! - `personal == true` -> strips custom dynamic `.public(...)` detail on wire and scrubs tainted
//!   `CauseFrame` attributes to `"[REDACTED]"` in `err_scrub_obs_frames` / `err_format_obs_line`
//!   (seeded canary scan confirming `0` `"CANARY_*"` leaks across `interp`, `--run-c`, `--from-mir`, ASan+LSan)
//! - `compile_fail` pins for `E0406` (`print`/`log` `Classified`), `E0706` (forge `Problem`),
//!   `E1002` (`disk_write` `Classified`), `E1401` (`Classified` to `FieldViolation`/`err_public`/`obs_f_str`)
//! - `err_reveal_diagnostic` releasing plaintext only when `Channel[RevealEntry]` accepts `RevealEntry`,
//!   and returning `Err(AuditFail::Refused)` on full `Fail`, `DropNewest`, and `DropOldest` channels

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::io::Write;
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
fn err_firewall_unopted_500_and_personal_seeded_canary_scrub() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_firewall"), "canary");
    let src_path = dir.join("firewall_canary.cm");
    let src = r#"import std.err.err;
import std.err.grpc_status;
import std.err.problem;
import std.err.firewall;

enum SecretDbErr { Deadlock }
impl Error for SecretDbErr { code: "E_CANARY_DB_ROOT", retryable: true }

enum SubjectPiiErr { Locked(Classified[Str]) }
impl Error for SubjectPiiErr { code: "E_SUBJ_PII", personal: true }

fn kind_at(i: Int): ProblemKind {
    match i % 10 {
        0 => ProblemKind::Validation, 1 => ProblemKind::Unauthenticated,
        2 => ProblemKind::Forbidden, 3 => ProblemKind::NotFound,
        4 => ProblemKind::Conflict, 5 => ProblemKind::RateLimited,
        6 => ProblemKind::PreconditionFailed, 7 => ProblemKind::Timeout,
        8 => ProblemKind::Unavailable, _ => ProblemKind::Internal,
    }
}

pub fn main() {
    var buf = cause_buf_new();
    var jb = bytes_with_cap(4096);
    var trl = bytes_with_cap(1024);
    var sse = bytes_with_cap(4096);
    var obs = bytes_with_cap(4096);

    // 1. Unopted AppError: even with retryable=true and rich CauseFrames, MUST fail closed to 500 Internal!
    var u = err_lift[SecretDbErr]("E_CANARY_SQLSTATE_40001", 40001);
    u = err_context(buf, u, "CANARY_OP_PG_EXEC", 99);
    u = err_with_kv_code(buf, u, "sql", "CANARY_CODE_40001");
    u = err_with_kv_int(buf, u, "secret_row", 777123);
    u = err_retry_after_ms(u, 5000);
    let p500 = err_to_problem_firewall(buf, u, "00112233445566778899aabbccddeeff", "/v1/checkout");
    print(
        "UNOPTED",
        problem_status(p500),
        problem_grpc_status_code(p500),
        problem_code(p500),
        problem_detail(p500),
        problem_is_retryable(p500),
        problem_retry_after_sec(p500),
        problem_field_count(p500)
    );
    discard problem_encode_json(jb, p500);
    let gs500 = problem_encode_grpc(trl, p500);
    discard problem_encode_sse_terminal(sse, p500);
    print("UNOPTED_G", gs500.code, gs500.name, gs500.retryable, gs500.message);
    match str_from_bytes(jb) { Ok(s) => print("WIRE_JSON:" + s), Err(_) => print("ERR") }
    match str_from_bytes(trl) { Ok(s) => print("WIRE_GRPC:" + s), Err(_) => print("ERR") }
    match str_from_bytes(sse) { Ok(s) => print("WIRE_SSE:" + s), Err(_) => print("ERR") }

    // 2. 50 seeded personal == true cases across all 10 ProblemKinds (both ErrorMeta personal:true and err_taint_personal).
    var seed = 1;
    while seed <= 50 {
        cause_buf_reset(buf);
        bytes_clear(jb);
        bytes_clear(trl);
        bytes_clear(sse);
        bytes_clear(obs);
        var pe = if seed % 2 == 0 {
            err_lift[SubjectPiiErr]("E_SUBJ_CHECK", seed)
        } else {
            err_taint_personal(err_lift[SecretDbErr]("E_USER_CHECK", seed))
        };
        pe = err_context(buf, pe, "auth.verify", seed);
        pe = err_with_kv_code(buf, pe, "token_ref", "CANARY_CODE_TOK");
        pe = err_with_kv_masked(buf, pe, "card_tail", "****4111");
        pe = err_with_kv_int(buf, pe, "ssn4", 987654);
        pe = err_with_kv_bool(buf, pe, "has_pii", true);
        let k = kind_at(seed);
        if seed % 5 == 0 {
            var vb = violations_new();
            violations_push(vb, FieldViolation { field: "payment.card_pan", code: "LUHN_INVALID", message: "checksum failed" });
            pe = err_taint_personal(err_from_violations(buf, vb));
            pe = err_with_kv_code(buf, pe, "pan_err", "CANARY_VIOL_TOK");
            pe = err_public(buf, pe, k, "CARD_INVALID", "CANARY_DYNAMIC_DETAIL_SECRET");
        } else {
            pe = err_public(buf, pe, k, "PUBLIC_SAFE", "CANARY_DYNAMIC_DETAIL_SECRET");
        }
        let pp = err_to_problem_firewall(buf, pe, "trace-pers", "/v1/account");
        discard problem_encode_json(jb, pp);
        discard problem_encode_grpc(trl, pp);
        discard problem_encode_sse_terminal(sse, pp);
        discard err_format_obs_line(obs, buf, pe, pp, 1700000000000 + seed);
        match str_from_bytes(jb) { Ok(s) => print("WIRE_JSON:" + s), Err(_) => print("ERR") }
        match str_from_bytes(trl) { Ok(s) => print("WIRE_GRPC:" + s), Err(_) => print("ERR") }
        match str_from_bytes(sse) { Ok(s) => print("WIRE_SSE:" + s), Err(_) => print("ERR") }
        match str_from_bytes(obs) { Ok(s) => print("OBS_JSON:" + s), Err(_) => print("ERR") }
        seed = seed + 1;
    }

    // 3. Non-personal error keeps structured telemetry attributes unredacted.
    cause_buf_reset(buf);
    bytes_clear(obs);
    var np = err_lift[SecretDbErr]("E_NON_PERS", 12);
    np = err_with_kv_code(buf, np, "pg_state", "40001");
    np = err_with_kv_int(buf, np, "attempt", 4);
    np = err_public(buf, np, ProblemKind::Unavailable, "TRY_AGAIN", "upstream overloaded");
    let pnp = err_to_problem_firewall(buf, np, "trace-np", "/v1/health");
    discard err_format_obs_line(obs, buf, np, pnp, 1700000001000);
    match str_from_bytes(obs) { Ok(s) => print("NP_OBS:" + s), Err(_) => print("ERR") }
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let out = text(&interp.stdout);

    assert!(
        out.contains("UNOPTED 500 13 INTERNAL_ERROR An internal error occurred. false 0 0\n"),
        "unopted fail-closed mismatch:\n{out}"
    );
    assert!(
        out.contains("UNOPTED_G 13 INTERNAL false An internal error occurred.\n"),
        "unopted gRPC mismatch:\n{out}"
    );

    // Zero canary leakage across EVERY wire and personal observability output!
    for line in out.lines() {
        if line.starts_with("WIRE_JSON:") || line.starts_with("WIRE_GRPC:") || line.starts_with("WIRE_SSE:") {
            assert!(!line.contains("CANARY_"), "CANARY leaked on wire:\n{line}");
            assert!(!line.contains("777123"), "unopted int leaked on wire:\n{line}");
            assert!(!line.contains("987654"), "personal int leaked on wire:\n{line}");
            assert!(!line.contains("****4111"), "masked frame leaked on wire:\n{line}");
        } else if line.starts_with("OBS_JSON:") {
            assert!(!line.contains("CANARY_"), "CANARY leaked in personal obs line:\n{line}");
            assert!(!line.contains("987654"), "personal int leaked in obs line:\n{line}");
            assert!(!line.contains("****4111"), "personal masked tail leaked in obs line:\n{line}");
            assert!(line.contains("[REDACTED]"), "personal obs line missing [REDACTED]:\n{line}");
        }
    }

    // Parse EVERY WIRE_JSON, OBS_JSON, and NP_OBS line with Python json.loads!
    let py_check = r#"
import json, sys
wire_cnt = 0
obs_cnt = 0
np_cnt = 0
for line in sys.stdin.read().splitlines():
    if line.startswith("WIRE_JSON:"):
        obj = json.loads(line[len("WIRE_JSON:"):])
        assert "CANARY_" not in line
        wire_cnt += 1
    elif line.startswith("OBS_JSON:"):
        obj = json.loads(line[len("OBS_JSON:"):])
        assert obj["personal"] is True
        assert len(obj["frames"]) >= 1
        for fr in obj["frames"]:
            assert fr["val"] == "[REDACTED]", fr
        obs_cnt += 1
    elif line.startswith("NP_OBS:"):
        obj = json.loads(line[len("NP_OBS:"):])
        assert obj["personal"] is False
        assert obj["frames"][0]["val"] == "40001"
        assert obj["frames"][1]["val"] == 4
        np_cnt += 1
assert wire_cnt == 51, wire_cnt
assert obs_cnt == 50, obs_cnt
assert np_cnt == 1, np_cnt
print("FIREWALL_ORACLE_OK")
"#;
    let mut py = Command::new("python3")
        .args(["-I", "-c", py_check])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    py.stdin.as_mut().unwrap().write_all(out.as_bytes()).unwrap();
    let py_out = py.wait_with_output().unwrap();
    assert!(py_out.status.success(), "Python firewall oracle failed:\n{}", report(&py_out));
    assert_eq!(text(&py_out.stdout).trim(), "FIREWALL_ORACLE_OK");

    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), out);

    let run_mir = run_proto(&["--run-c", "--from-mir", src_str], &root, 120);
    assert_eq!(run_mir.status.code(), Some(0), "--run-c --from-mir:\n{}", report(&run_mir));
    assert_eq!(text(&run_mir.stdout), out);

    let ast_san = compile_and_run_c(&src_path, &dir, false, "fw_ast_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&ast_san.stdout), out);
    let mir_san = compile_and_run_c(&src_path, &dir, true, "fw_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), out);
    let mir_o2 = compile_and_run_c(&src_path, &dir, true, "fw_mir_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    assert_eq!(text(&mir_o2.stdout), out);
}

#[test]
fn err_firewall_compile_fail_e0406_e0706_e1002_e1401() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_firewall"), "compile_fail");

    let cases: [(&str, &str, &str); 9] = [
        (
            "e0406_print_classified.cm",
            "pub fn main() {\n    let s: Classified[Str] = classify(\"CANARY_PII\");\n    print(s);\n}\n",
            "E0406",
        ),
        (
            "e0406_log_classified.cm",
            "pub fn main() {\n    let s: Classified[Str] = classify(\"CANARY_PII\");\n    log(s);\n}\n",
            "E0406",
        ),
        (
            "e0706_forge_problem.cm",
            "import std.err.err;\nimport std.err.problem;\n\
             pub fn main() {\n\
                 let p = Problem {\n\
                     kind: ProblemKind::Internal, syntax_err: false, http_status: 500, grpc_code: 13,\n\
                     retryable: false, retry_after_sec: 0, field_count: 0, truncated_fields: 0,\n\
                     detail: \"\", instance: \"\", public_code: \"\", trace_id_hex: \"\",\n\
                     wire_blob: bytes_new(0), json_len: 0, grpc_len: 0, detail_dirty: false,\n\
                     v_fields: vec_new(), v_codes: vec_new(), v_msgs: vec_new()\n\
                 };\n\
                 print(problem_status(p));\n\
             }\n",
            "E0706",
        ),
        (
            "e0706_read_problem_field.cm",
            "import std.err.err;\nimport std.err.problem;\nimport std.err.firewall;\n\
             pub fn main() {\n\
                 var buf = cause_buf_new();\n\
                 let e = err_lift[IoError](\"E_X\", 1);\n\
                 let p = err_to_problem_firewall(buf, e, \"t\", \"/p\");\n\
                 print(bytes_len(p.wire_blob));\n\
             }\n",
            "E0706",
        ),
        (
            "e1002_disk_write_classified.cm",
            "pub fn main() with Disk {\n    let s: Classified[Str] = classify(\"CANARY_DISK\");\n    disk_write(s);\n}\n",
            "E1002",
        ),
        (
            "e1401_field_violation_classified.cm",
            "import std.err.problem;\n\
             pub fn main() {\n\
                 let s: Classified[Str] = classify(\"4111-1111\");\n\
                 let fv = FieldViolation { field: \"pan\", code: \"BAD\", message: s };\n\
                 print(fv.field);\n\
             }\n",
            "E1401",
        ),
        (
            "e1401_err_public_classified.cm",
            "import std.err.err;\n\
             pub fn main() {\n\
                 var buf = cause_buf_new();\n\
                 let e = err_lift[IoError](\"E_X\", 1);\n\
                 let s: Classified[Str] = classify(\"secret\");\n\
                 discard err_public(buf, e, ProblemKind::Forbidden, \"DENY\", s);\n\
             }\n",
            "E1401",
        ),
        (
            "e1401_obs_f_str_classified.cm",
            "import std.obs;\n\
             pub fn main() {\n\
                 var w = bytes_with_cap(256);\n\
                 obs_log_begin(w, 40, 1, \"err\");\n\
                 let s: Classified[Str] = classify(\"secret\");\n\
                 discard obs_f_str(w, \"detail\", s);\n\
             }\n",
            "E1401",
        ),
        (
            "e1401_firewall_trace_classified.cm",
            "import std.err.err;\nimport std.err.firewall;\n\
             pub fn main() {\n\
                 var buf = cause_buf_new();\n\
                 let e = err_lift[IoError](\"E_X\", 1);\n\
                 let s: Classified[Str] = classify(\"secret\");\n\
                 discard err_to_problem_firewall(buf, e, s, \"/p\");\n\
             }\n",
            "E1401",
        ),
    ];

    for (name, src, want) in cases {
        let p = dir.join(name);
        fs::write(&p, src).unwrap();
        let out = run_proto(&[p.to_str().unwrap()], &root, 60);
        assert_eq!(out.status.code(), Some(1), "{name} must fail with {want}:\n{}", report(&out));
        let err = text(&out.stderr);
        assert!(err.contains(want), "{name}: expected `{want}` in stderr:\n{err}");
    }
}

#[test]
fn err_reveal_diagnostic_audit_gate_accept_and_refuse() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_firewall"), "reveal");
    let src_path = dir.join("reveal_gate.cm");
    let src = r#"import std.classified;
import std.err.firewall;

pub fn main() with Suspend {
    let diag: Classified[Str] = classify("RAW_PG_DIAG_DETAIL_40001");
    let ctx = RevealContext { principal: 42, kind: 7, object: 9001, reason: 3 };

    // 1. Block channel with room -> releases plaintext and records exact RevealEntry.
    let ch_blk: Channel[RevealEntry] = channel(2, Block);
    match err_reveal_diagnostic(diag, ch_blk, ctx) {
        Ok(plain) => print("BLK_OK", plain),
        Err(_) => print("BLK_ERR"),
    }
    let rec1 = recv(ch_blk);
    print("BLK_REC", rec1.principal, rec1.kind, rec1.object, rec1.reason);

    // 2. Fail channel with room -> accepts; when full -> refuses with Err(AuditFail::Refused).
    let ch_fail: Channel[RevealEntry] = channel(1, Fail);
    match err_reveal_diagnostic(diag, ch_fail, ctx) {
        Ok(plain) => print("FAIL1_OK", plain),
        Err(_) => print("FAIL1_ERR"),
    }
    match err_reveal_diagnostic(diag, ch_fail, ctx) {
        Ok(_) => print("FAIL2_BAD_RELEASE"),
        Err(AuditFail::Refused) => print("FAIL2_REFUSED"),
    }
    let rec2 = recv(ch_fail);
    print("FAIL_REC", rec2.principal, rec2.object);

    // 3. Full DropNewest channel -> MUST refuse (never drop audit entry, never release plaintext).
    let ch_dn: Channel[RevealEntry] = channel(1, DropNewest);
    discard send(ch_dn, RevealEntry { principal: 1, kind: 1, object: 111, reason: 1 });
    match err_reveal_diagnostic(diag, ch_dn, ctx) {
        Ok(_) => print("DN_BAD_RELEASE"),
        Err(AuditFail::Refused) => print("DN_REFUSED"),
    }
    let keep_dn = recv(ch_dn);
    print("DN_KEPT", keep_dn.object);

    // 4. Full DropOldest channel -> MUST refuse (never evict prior audit entry, never release plaintext).
    let ch_do: Channel[RevealEntry] = channel(1, DropOldest);
    discard send(ch_do, RevealEntry { principal: 2, kind: 2, object: 222, reason: 2 });
    match err_reveal_diagnostic(diag, ch_do, ctx) {
        Ok(_) => print("DO_BAD_RELEASE"),
        Err(AuditFail::Refused) => print("DO_REFUSED"),
    }
    let keep_do = recv(ch_do);
    print("DO_KEPT", keep_do.object);
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();
    let expected = "\
BLK_OK RAW_PG_DIAG_DETAIL_40001
BLK_REC 42 7 9001 3
FAIL1_OK RAW_PG_DIAG_DETAIL_40001
FAIL2_REFUSED
FAIL_REC 42 9001
DN_REFUSED
DN_KEPT 111
DO_REFUSED
DO_KEPT 222
";

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected);

    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), expected);

    let run_mir = run_proto(&["--run-c", "--from-mir", src_str], &root, 120);
    assert_eq!(run_mir.status.code(), Some(0), "--run-c --from-mir:\n{}", report(&run_mir));
    assert_eq!(text(&run_mir.stdout), expected);

    let ast_san = compile_and_run_c(&src_path, &dir, false, "rev_ast_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&ast_san.stdout), expected);
    let mir_san = compile_and_run_c(&src_path, &dir, true, "rev_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), expected);
    let mir_o2 = compile_and_run_c(&src_path, &dir, true, "rev_mir_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    assert_eq!(text(&mir_o2.stdout), expected);
}
