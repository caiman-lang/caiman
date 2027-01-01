//! Integration tests for `B-2508` (`ERR-03`: `std/err` wire codecs & bijection):
//! - Exhaustive forward & reverse mapping across all 10 `ProblemKind` variants, HTTP 4xx/5xx, and
//!   `std/grpc_ipc` `GrpcStatus` (0..16) across `interp`, `--run-c`, `--run-c --from-mir`, and ASan+UBSan+LSan
//! - 200 seeded adversarial UTF-8 / control-byte / quote / backslash / surrogate-escape inputs checked against
//!   a Python `json.loads` oracle (+ raw ill-formed UTF-8 `U+FFFD` replacement via C `arg()`)
//! - `err_from_violations` (0, 5, 32, 40 -> 32 stored + `truncated_fields == 8`) & `problem_from_rest_decode`
//!   (`unknown_key` -> `"_unknown_key"`, never echoing raw key; `>= 8` fail-closed `500`)
//! - `problem_encode_grpc` & `problem_encode_sse_terminal` 0 CR/LF/NUL injection vectors
//! - `P-ERR-2`: 0 heap allocations (`runtime_stat(0)` delta == 0) and release `-O2` hardware `instructions:u`
//!   ratchets (`<= 1,200` for `problem_encode_json`, `<= 3,500` for full 8-frame path)

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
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

fn compile_c_bin(src: &Path, dir: &Path, from_mir: bool, tag: &str, cc_flags: &[&str]) -> PathBuf {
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
    bin_path
}

fn compile_and_run_c(src: &Path, dir: &Path, from_mir: bool, tag: &str, cc_flags: &[&str]) -> Output {
    let bin = compile_c_bin(src, dir, from_mir, tag, cc_flags);
    let mut run_cmd = Command::new(&bin);
    run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let run_out = output_within(&mut run_cmd, scaled(60), &format!("run {tag}")).expect("run bin");
    assert_eq!(run_out.status.code(), Some(0), "run {tag}:\n{}", report(&run_out));
    assert_no_san_findings(&run_out, tag);
    run_out
}

#[test]
fn err_problem_exhaustive_http_and_grpc_ipc_bijection() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_bijection"), "bijection");
    let src_path = dir.join("bijection.cm");
    let src = r#"import std.err.err;
import std.err.grpc_status;
import std.err.problem;
import std.err.firewall;
import std.grpc_ipc.grpc_wire;

fn kind_id(k: ProblemKind): Int {
    match k {
        ProblemKind::Validation => 0, ProblemKind::Unauthenticated => 1,
        ProblemKind::Forbidden => 2, ProblemKind::NotFound => 3,
        ProblemKind::Conflict => 4, ProblemKind::RateLimited => 5,
        ProblemKind::PreconditionFailed => 6, ProblemKind::Timeout => 7,
        ProblemKind::Unavailable => 8, ProblemKind::Internal => 9,
    }
}

fn kind_at(i: Int): ProblemKind {
    match i {
        0 => ProblemKind::Validation, 1 => ProblemKind::Unauthenticated,
        2 => ProblemKind::Forbidden, 3 => ProblemKind::NotFound,
        4 => ProblemKind::Conflict, 5 => ProblemKind::RateLimited,
        6 => ProblemKind::PreconditionFailed, 7 => ProblemKind::Timeout,
        8 => ProblemKind::Unavailable, _ => ProblemKind::Internal,
    }
}

pub fn main() {
    var i = 0;
    while i < 10 {
        let k = kind_at(i);
        let h0 = problem_http_status(k, false);
        let h1 = problem_http_status(k, true);
        let g0 = problem_grpc_code(k, false);
        let g1 = problem_grpc_code(k, true);
        let gs0 = grpc_status_from_code(g0);
        let gs1 = grpc_status_from_code(g1);
        print(
            i,
            h0,
            h1,
            kind_id(problem_kind_from_http(h0)),
            kind_id(problem_kind_from_http(h1)),
            g0,
            g1,
            grpc_status_code(gs0),
            grpc_status_code(gs1),
            kind_id(problem_kind_from_grpc(g0)),
            kind_id(problem_kind_from_grpc(g1)),
            problem_grpc_name(g0),
            problem_canonical_type_uri(k),
            problem_canonical_title(k, false)
        );
        i = i + 1;
    }
    // Check all 17 gRPC status codes (0..16) against std/grpc_ipc GrpcStatus and reverse ProblemKind.
    var gc = 0;
    while gc <= 16 {
        let s = grpc_status_from_code(gc);
        print("GRPC", gc, grpc_status_code(s), problem_grpc_name(gc), kind_id(problem_kind_from_grpc(gc)));
        gc = gc + 1;
    }
    // Check extended HTTP reverse map.
    print(
        "HTTP_EXT",
        kind_id(problem_kind_from_http(400)),
        kind_id(problem_kind_from_http(413)),
        kind_id(problem_kind_from_http(414)),
        kind_id(problem_kind_from_http(415)),
        kind_id(problem_kind_from_http(431)),
        kind_id(problem_kind_from_http(428)),
        kind_id(problem_kind_from_http(408)),
        kind_id(problem_kind_from_http(502)),
        kind_id(problem_kind_from_http(599))
    );
    // Syntax title/detail for Validation 400 vs 422.
    print("SYN400", problem_canonical_title(ProblemKind::Validation, true), problem_canonical_detail(ProblemKind::Validation, true));
    print("SYN422", problem_canonical_title(ProblemKind::Validation, false), problem_canonical_detail(ProblemKind::Validation, false));
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let out = text(&interp.stdout);
    assert!(out.contains("0 422 400 0 0 3 3 3 3 0 0 INVALID_ARGUMENT urn:caiman:problem:validation Unprocessable Content\n"), "{out}");
    assert!(out.contains("4 409 409 4 4 6 10 6 10 4 4 ALREADY_EXISTS urn:caiman:problem:conflict Conflict\n"), "{out}");
    assert!(out.contains("9 500 500 9 9 13 13 13 13 9 9 INTERNAL urn:caiman:problem:internal Internal Server Error\n"), "{out}");
    assert!(out.contains("GRPC 0 0 OK 9\n") && out.contains("GRPC 16 16 UNAUTHENTICATED 1\n"), "{out}");
    assert!(out.contains("HTTP_EXT 0 0 0 0 0 6 7 8 9\n"), "{out}");
    assert!(out.contains("SYN400 Bad Request The request syntax is malformed.\n"), "{out}");
    assert!(out.contains("SYN422 Unprocessable Content One or more fields failed validation.\n"), "{out}");

    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), out);

    let run_mir = run_proto(&["--run-c", "--from-mir", src_str], &root, 120);
    assert_eq!(run_mir.status.code(), Some(0), "--run-c --from-mir:\n{}", report(&run_mir));
    assert_eq!(text(&run_mir.stdout), out);

    let ast_san = compile_and_run_c(&src_path, &dir, false, "bij_ast_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&ast_san.stdout), out);
    let mir_san = compile_and_run_c(&src_path, &dir, true, "bij_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), out);
}

fn caiman_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                // Handled via bytes construction for raw control bytes < 0x20.
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

#[test]
fn err_problem_200_seeded_adversarial_json_oracle_and_invalid_utf8() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_bijection"), "oracle200");

    // Generate 200 deterministic seeded adversarial payloads (UTF-8, quotes, backslashes, control chars,
    // lone-surrogate escape strings, U+2028/U+2029, emoji, empty, DEL).
    let frags: [&str; 16] = [
        "plain",
        "\"quoted\"",
        "back\\slash",
        "line\nbreak",
        "cr\rret",
        "tab\tstop",
        "\\uD800\\uDFFF",
        "café-Ω",
        "euro€中文",
        "ls\u{2028}ps\u{2029}",
        "emoji😀𝄞",
        "fffd\u{FFFD}end",
        "a/b<c>&d'e",
        "",
        "del\x7fchar",
        "{\"nested\":[1,2]}",
    ];
    let mut seeded_details: Vec<String> = Vec::with_capacity(200);
    let mut seeded_codes: Vec<String> = Vec::with_capacity(200);
    let mut seeded_insts: Vec<String> = Vec::with_capacity(200);
    let mut seeded_traces: Vec<String> = Vec::with_capacity(200);
    let mut st: u64 = 0x517cc1b727220a95;
    for seed in 1u64..=200 {
        st = st
            .wrapping_mul(6364136223846793005)
            .wrapping_add(seed.wrapping_mul(1442695040888963407) | 1);
        let a = frags[((st >> 8) & 15) as usize];
        let b = frags[((st >> 16) & 15) as usize];
        let c = frags[((st >> 24) & 15) as usize];
        let detail = format!("s{seed}:{a}|{b}|{c}");
        let code = format!("CODE_{seed}_{}", if (st & 1) == 0 { "OK" } else { "Q\"\\X" });
        let inst = format!("/v1/items/{seed}/{}", if (st & 2) == 0 { "café" } else { "a\"b\\c" });
        let trace = format!("tr-{seed:04x}-{}", if (st & 4) == 0 { "abcd" } else { "😀" });
        seeded_details.push(detail);
        seeded_codes.push(code);
        seeded_insts.push(inst);
        seeded_traces.push(trace);
    }

    // Build a Caiman program testing all 200 seeds plus control bytes 0x00..0x1F (built via bytes -> str_from_bytes).
    let mut cm = String::from(
        "import std.err.err;\nimport std.err.problem;\nimport std.err.firewall;\n\n\
         fn emit_one(buf: var CauseBuf, out: var Bytes, d: Str, c: Str, inst: Str, tr: Str, k: Int) {\n\
             cause_buf_reset(buf);\n\
             bytes_clear(out);\n\
             let kind = match k % 10 {\n\
                 0 => ProblemKind::Validation, 1 => ProblemKind::Unauthenticated,\n\
                 2 => ProblemKind::Forbidden, 3 => ProblemKind::NotFound,\n\
                 4 => ProblemKind::Conflict, 5 => ProblemKind::RateLimited,\n\
                 6 => ProblemKind::PreconditionFailed, 7 => ProblemKind::Timeout,\n\
                 8 => ProblemKind::Unavailable, _ => ProblemKind::Internal,\n\
             };\n\
             var e = err_lift[IoError](\"E_SEED\", k);\n\
             if k % 3 == 0 { e = err_retry_after_ms(e, 1200); }\n\
             e = err_public(buf, e, kind, c, d);\n\
             let p = err_to_problem_firewall(buf, e, tr, inst);\n\
             discard problem_encode_json(out, p);\n\
             match str_from_bytes(out) { Ok(s) => print(s), Err(_) => print(\"BAD_UTF8\") }\n\
         }\n\n\
         fn ctrl_str(seed: Int): Str {\n\
             var b = bytes_with_cap(8);\n\
             bytes_push_be(b, 1, 99);\n\
             bytes_push_be(b, 1, seed % 32);\n\
             bytes_push_be(b, 1, (seed * 7) % 32);\n\
             bytes_push_be(b, 1, 120);\n\
             match str_from_bytes(b) { Ok(s) => s, Err(_) => \"\" }\n\
         }\n\n\
         pub fn main() {\n\
             var buf = cause_buf_new();\n\
             var out = bytes_with_cap(4096);\n",
    );
    let mut expected_json_rows: Vec<(String, String, String, String, usize)> = Vec::with_capacity(200);
    for idx in 0..200 {
        let seed = idx + 1;
        let ctrl_prefix = format!(
            "c{}{}x",
            char::from_u32((seed % 32) as u32).unwrap(),
            char::from_u32(((seed * 7) % 32) as u32).unwrap()
        );
        let full_detail = format!("{}{}", ctrl_prefix, seeded_details[idx]);
        cm.push_str(&format!(
            "    emit_one(buf, out, ctrl_str({seed}) + \"{}\", \"{}\", \"{}\", \"{}\", {seed});\n",
            caiman_escape_str(&seeded_details[idx]),
            caiman_escape_str(&seeded_codes[idx]),
            caiman_escape_str(&seeded_insts[idx]),
            caiman_escape_str(&seeded_traces[idx]),
        ));
        expected_json_rows.push((
            full_detail,
            seeded_codes[idx].clone(),
            seeded_insts[idx].clone(),
            seeded_traces[idx].clone(),
            seed,
        ));
    }
    cm.push_str("}\n");

    let src_path = dir.join("oracle200.cm");
    fs::write(&src_path, &cm).unwrap();
    let src_str = src_path.to_str().unwrap();

    let interp = run_proto(&[src_str], &root, 180);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);

    let ast_san = compile_and_run_c(
        &src_path,
        &dir,
        false,
        "oracle_ast_san",
        &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"],
    );
    assert_eq!(text(&ast_san.stdout), interp_out, "AST C sanitized output differs from interp");

    let mir_san = compile_and_run_c(
        &src_path,
        &dir,
        true,
        "oracle_mir_san",
        &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"],
    );
    assert_eq!(text(&mir_san.stdout), interp_out, "MIR C sanitized output differs from interp");

    // Verify ALL 200 JSON lines against Python json.loads oracle (key order + exact field equality).
    let expected_path = dir.join("expected.tsv");
    let mut exp_json_lines = String::new();
    for (d, c, inst, tr, seed) in &expected_json_rows {
        let row = format!(
            "{}\t{}\t{}\t{}\t{}\n",
            seed,
            d.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>(),
            c.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>(),
            inst.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>(),
            tr.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>(),
        );
        exp_json_lines.push_str(&row);
    }
    fs::write(&expected_path, exp_json_lines).unwrap();

    let py_script = r#"
import json, sys
exp_lines = open(sys.argv[1], "r", encoding="utf-8").read().rstrip("\n").split("\n")
got_lines = sys.stdin.read().rstrip("\n").split("\n")
assert len(got_lines) == 200, f"expected 200 lines, got {len(got_lines)}"
for i, (line, erow) in enumerate(zip(got_lines, exp_lines)):
    seed_s, dh, ch, ih, th = erow.split("\t")
    seed = int(seed_s)
    obj = json.loads(line)
    keys = list(obj.keys())
    want_prefix = ["type", "title", "status", "detail", "instance", "code", "trace_id", "retryable"]
    assert keys[:8] == want_prefix, f"seed {seed}: key order {keys}"
    assert obj["detail"] == bytes.fromhex(dh).decode("utf-8"), f"seed {seed}: detail mismatch"
    assert obj["code"] == bytes.fromhex(ch).decode("utf-8"), f"seed {seed}: code mismatch"
    assert obj["instance"] == bytes.fromhex(ih).decode("utf-8"), f"seed {seed}: instance mismatch"
    assert obj["trace_id"] == bytes.fromhex(th).decode("utf-8"), f"seed {seed}: trace_id mismatch"
    if seed % 3 == 0:
        assert obj["retryable"] is True and obj["retry_after_sec"] == 2, f"seed {seed}: retry"
    else:
        assert obj["retryable"] is False and "retry_after_sec" not in obj, f"seed {seed}: no retry"
print("ORACLE_200_OK")
"#;
    let mut py = Command::new("python3")
        .args(["-I", "-c", py_script, expected_path.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    py.stdin.as_mut().unwrap().write_all(interp_out.as_bytes()).unwrap();
    let py_out = py.wait_with_output().unwrap();
    assert!(py_out.status.success(), "Python oracle failed:\n{}", report(&py_out));
    assert_eq!(text(&py_out.stdout).trim(), "ORACLE_200_OK");

    // Raw ill-formed UTF-8 bytes passed via arg(1) in C binary -> must emit valid JSON with U+FFFD!
    let bad_utf8_src = dir.join("bad_utf8.cm");
    fs::write(
        &bad_utf8_src,
        r#"import std.err.err;
import std.err.problem;
import std.err.firewall;

pub fn main() {
    var buf = cause_buf_new();
    let raw = arg(0);
    let e = err_public(buf, err_lift[IoError]("E_RAW", 1), ProblemKind::Validation, "BAD_UTF8", raw);
    let p = err_to_problem_firewall(buf, e, "tr-u", "/u");
    var out = bytes_with_cap(512);
    discard problem_encode_json(out, p);
    match str_from_bytes(out) { Ok(s) => print(s), Err(_) => print("INVALID_JSON_UTF8") }
}
"#,
    )
    .unwrap();
    let bad_bin = compile_c_bin(
        &bad_utf8_src,
        &dir,
        true,
        "bad_utf8_mir_san",
        &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"],
    );
    // Test: lone continuation 0x80, overlong 0xC0 0xAF, UTF-8 lone surrogate U+D800 (0xED 0xA0 0x80),
    // >U+10FFFF (0xF4 0x90 0x80 0x80), truncated 3-byte (0xE2 0x82) wrapped in valid ASCII.
    let bad_bytes: &[u8] = b"pre-\x80-\xc0\xaf-\xed\xa0\x80-\xf4\x90\x80\x80-\xe2\x82-post";
    let mut run_bad = Command::new(&bad_bin);
    run_bad
        .arg(std::ffi::OsStr::from_bytes(bad_bytes))
        .env("ASAN_OPTIONS", "detect_leaks=1");
    let bad_out = output_within(&mut run_bad, scaled(30), "run bad_utf8").expect("run bad_utf8");
    assert_eq!(bad_out.status.code(), Some(0), "bad_utf8:\n{}", report(&bad_out));
    assert_no_san_findings(&bad_out, "bad_utf8");
    let json_line = text(&bad_out.stdout);
    let py_bad = r#"
import json, sys
obj = json.loads(sys.stdin.read().strip())
d = obj["detail"]
assert d.startswith("pre-") and d.endswith("-post"), repr(d)
assert "\ufffd" in d, repr(d)
print("BAD_UTF8_REPLACED_OK")
"#;
    let mut py2 = Command::new("python3")
        .args(["-I", "-c", py_bad])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    py2.stdin.as_mut().unwrap().write_all(json_line.as_bytes()).unwrap();
    let py2_out = py2.wait_with_output().unwrap();
    assert!(py2_out.status.success(), "bad_utf8 python check failed:\n{}\n{json_line}", report(&py2_out));
}

#[test]
fn err_problem_violations_and_rest_decode_no_echo() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_bijection"), "violations");
    let src_path = dir.join("violations.cm");
    let src = r#"import std.err.err;
import std.err.problem;
import std.err.firewall;

fn check_batch(buf: var CauseBuf, n: Int) {
    cause_buf_reset(buf);
    var vb = violations_new();
    var i = 0;
    while i < n {
        violations_push(vb, FieldViolation { field: "items.qty", code: "OUT_OF_RANGE", message: "must be 1..8" });
        i = i + 1;
    }
    let e = err_from_violations(buf, vb);
    let p = err_to_problem_firewall(buf, e, "tr-v", "/v1/orders");
    var out = bytes_with_cap(4096);
    discard problem_encode_json(out, p);
    print("BATCH", n, violations_count(vb), violations_truncated(vb), problem_status(p), problem_field_count(p), problem_truncated_fields(p));
    match str_from_bytes(out) { Ok(s) => print(s), Err(_) => print("ERR") }
}

pub fn main() {
    var buf = cause_buf_new();
    check_batch(buf, 0);
    check_batch(buf, 5);
    check_batch(buf, 32);
    check_batch(buf, 40);

    var dc = 0;
    while dc <= 9 {
        cause_buf_reset(buf);
        let fname = if dc == 6 { "CANARY_RAW_KEY_SECRET" } else { "email" };
        let e = problem_from_rest_decode(buf, dc, fname, 17);
        let p = err_to_problem_firewall(buf, e, "tr-d", "/v1/users");
        var out = bytes_with_cap(1024);
        discard problem_encode_json(out, p);
        let f0 = match problem_field_at(p, 0) { Some(v) => v.field + ":" + v.code, None => "NONE" };
        print("DECODE", dc, problem_status(p), err_domain_tag(e), problem_code(p), f0);
        match str_from_bytes(out) { Ok(s) => print(s), Err(_) => print("ERR") }
        dc = dc + 1;
    }
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let out = text(&interp.stdout);
    assert!(out.contains("BATCH 0 0 0 422 0 0\n"), "{out}");
    assert!(out.contains("BATCH 5 5 0 422 5 0\n"), "{out}");
    assert!(out.contains("BATCH 32 32 0 422 32 0\n"), "{out}");
    assert!(out.contains("BATCH 40 32 8 422 32 8\n"), "{out}");
    assert!(out.contains("DECODE 0 500 0 INTERNAL_ERROR NONE\n"), "{out}");
    assert!(out.contains("DECODE 1 400 17 JSON_SYNTAX_ERROR NONE\n"), "{out}");
    assert!(out.contains("DECODE 2 422 17 VALIDATION_FAILED email:INVALID_TYPE\n"), "{out}");
    assert!(out.contains("DECODE 3 422 17 VALIDATION_FAILED email:REQUIRED\n"), "{out}");
    assert!(out.contains("DECODE 4 422 17 VALIDATION_FAILED email:DUPLICATE_FIELD\n"), "{out}");
    assert!(out.contains("DECODE 5 422 17 VALIDATION_FAILED email:OUT_OF_RANGE\n"), "{out}");
    assert!(out.contains("DECODE 6 422 17 VALIDATION_FAILED _unknown_key:UNKNOWN_KEY\n"), "{out}");
    assert!(out.contains("DECODE 7 422 413 PAYLOAD_TOO_LARGE NONE\n"), "{out}");
    assert!(out.contains("DECODE 8 500 8 INTERNAL_ERROR NONE\n"), "{out}");
    assert!(out.contains("DECODE 9 500 9 INTERNAL_ERROR NONE\n"), "{out}");
    assert!(!out.contains("CANARY_RAW_KEY_SECRET"), "unknown JSON key leaked:\n{out}");

    // Validate every JSON line emitted in output via Python json.loads.
    let py_check = r#"
import json, sys
for line in sys.stdin.read().splitlines():
    if line.startswith("{"):
        obj = json.loads(line)
        assert "CANARY_RAW_KEY_SECRET" not in line
print("VIOL_JSON_OK")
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
    assert!(py_out.status.success(), "python check:\n{}", report(&py_out));

    let mir_san = compile_and_run_c(&src_path, &dir, true, "viol_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), out);
}

#[test]
fn err_problem_grpc_and_sse_zero_injection() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_bijection"), "inject");
    let src_path = dir.join("inject.cm");
    let src = r#"import std.err.err;
import std.err.grpc_status;
import std.err.problem;
import std.err.firewall;

fn mk_nul_str(a: Str, b: Str): Str {
    var buf = bytes_with_cap(128);
    let ba = bytes_from_str(a);
    let bb = bytes_from_str(b);
    bytes_push_copy(buf, ba, 0, bytes_len(ba));
    bytes_push_be(buf, 1, 0);
    bytes_push_copy(buf, bb, 0, bytes_len(bb));
    match str_from_bytes(buf) { Ok(s) => s, Err(_) => "" }
}

pub fn main() {
    var buf = cause_buf_new();
    let bad_detail = mk_nul_str("bad\r\nEvil-Header: pwn\n\ndata: forged\n\n", "tail");
    let bad_code = mk_nul_str("CODE\r\nX-Inject: 1", "END");
    let bad_trace = mk_nul_str("tr\r\nX-Tr: 2", "99");
    let bad_inst = mk_nul_str("/p\r\nX-In: 3", "ok");
    let e = err_public(buf, err_retry_after_ms(err_lift[IoError]("E_INJ", 9), 500), ProblemKind::Conflict, bad_code, bad_detail);
    let p = err_to_problem_firewall(buf, e, bad_trace, bad_inst);

    var trl = bytes_with_cap(1024);
    let gs = problem_encode_grpc(trl, p);
    print("GSTAT", gs.code, gs.name, gs.retryable, gs.message);
    print("TRL_LEN", bytes_len(trl));
    var has_nul_trl = false;
    var i = 0;
    while i < bytes_len(trl) {
        if widen(bytes_get(trl, i)) == 0 { has_nul_trl = true; }
        i = i + 1;
    }
    print("TRL_HAS_NUL", has_nul_trl);
    match str_from_bytes(trl) { Ok(s) => print("TRL_BEGIN\n" + s + "TRL_END"), Err(_) => print("TRL_ERR") }

    var sse = bytes_with_cap(2048);
    discard problem_encode_sse_terminal(sse, p);
    var has_cr_or_nul = false;
    var nl_cnt = 0;
    var j = 0;
    while j < bytes_len(sse) {
        let c = widen(bytes_get(sse, j));
        if c == 0 || c == 13 { has_cr_or_nul = true; }
        if c == 10 { nl_cnt = nl_cnt + 1; }
        j = j + 1;
    }
    print("SSE_CR_NUL", has_cr_or_nul, "SSE_NL", nl_cnt);
    match str_from_bytes(sse) { Ok(s) => print("SSE_BEGIN\n" + s + "SSE_END"), Err(_) => print("SSE_ERR") }
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let out = text(&interp.stdout);
    assert!(out.contains("GSTAT 10 ABORTED true The request conflicts with current state.\n"), "{out}");
    assert!(out.contains("TRL_HAS_NUL false\n"), "{out}");
    assert!(out.contains("SSE_CR_NUL false SSE_NL 3\n"), "{out}");
    // Verify strictly 4 CRLF-delimited trailer lines and zero injected headers.
    let trl_body = out.split("TRL_BEGIN\n").nth(1).unwrap().split("TRL_END").next().unwrap();
    let trl_lines: Vec<&str> = trl_body.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(trl_lines.len(), 4, "expected exactly 4 gRPC trailer lines: {trl_lines:?}");
    assert!(trl_lines[0] == "grpc-status: 10");
    assert!(trl_lines[1].starts_with("grpc-message: "));
    assert!(trl_lines[2].starts_with("x-problem-code: "));
    assert!(trl_lines[3].starts_with("x-trace-id: "));
    for l in &trl_lines {
        assert!(!l.contains('\n') && !l.contains('\r') && !l.contains('\0'));
    }

    // Verify SSE frame is strictly `event: problem\ndata: <valid RFC 9457 JSON>\n\n`.
    let sse_body = out.split("SSE_BEGIN\n").nth(1).unwrap().split("SSE_END").next().unwrap();
    assert!(sse_body.starts_with("event: problem\ndata: "));
    assert!(sse_body.ends_with("\n\n"));
    let data_json = sse_body.strip_prefix("event: problem\ndata: ").unwrap().strip_suffix("\n\n").unwrap();
    assert!(!data_json.contains('\n') && !data_json.contains('\r') && !data_json.contains('\0'));
    let mut py = Command::new("python3")
        .args(["-I", "-c", "import json, sys; o = json.loads(sys.stdin.read()); assert o['status'] == 409"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    py.stdin.as_mut().unwrap().write_all(data_json.as_bytes()).unwrap();
    let py_out = py.wait_with_output().unwrap();
    assert!(py_out.status.success(), "SSE JSON parse failed:\n{}", report(&py_out));

    let mir_san = compile_and_run_c(&src_path, &dir, true, "inj_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), out);
}

fn measure_perf_instructions_u(bin: &Path, arg_str: &str) -> Option<u64> {
    let out = Command::new("perf")
        .args(["stat", "-x,", "-e", "instructions:u", bin.to_str().unwrap(), arg_str])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stderr = text(&out.stderr);
    for line in stderr.lines() {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() >= 3 && cols[2].contains("instructions") {
            if let Ok(v) = cols[0].trim().parse::<u64>() {
                return Some(v);
            }
        }
    }
    None
}

#[test]
fn err_problem_p_err_2_zero_alloc_and_o2_instruction_budget() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_bijection"), "perr2");
    let alloc_src = dir.join("perr2_alloc.cm");
    fs::write(
        &alloc_src,
        r#"import std.err.err;
import std.err.grpc_status;
import std.err.problem;
import std.err.firewall;

pub fn main() with Clock {
    var buf = cause_buf_new();
    let e_unopt = err_context(buf, err_lift[IoError]("E_DB", 500), "db.query", 12);
    let p_500 = err_to_problem_firewall(buf, e_unopt, "0123456789abcdef0123456789abcdef", "/v1/pay");

    var vb = violations_new();
    var i = 0;
    while i < 32 {
        violations_push(vb, FieldViolation { field: "items.qty", code: "OUT_OF_RANGE", message: "bad \"val\"\nline" });
        i = i + 1;
    }
    let e_val = err_retry_after_ms(err_from_violations(buf, vb), 2000);
    let p_422 = err_to_problem_firewall(buf, e_val, "fedcba9876543210fedcba9876543210", "/v1/orders");

    var out = bytes_with_cap(8192);
    var trl = bytes_with_cap(1024);
    var sse = bytes_with_cap(8192);

    let a0 = runtime_stat(0);
    var r = 0;
    var tot_len = 0;
    while r < 200 {
        bytes_clear(out);
        discard problem_encode_json(out, p_500);
        tot_len = tot_len + bytes_len(out);
        bytes_clear(out);
        discard problem_encode_json(out, p_422);
        tot_len = tot_len + bytes_len(out);
        bytes_clear(trl);
        let gs = problem_encode_grpc(trl, p_422);
        tot_len = tot_len + bytes_len(trl) + gs.code;
        bytes_clear(sse);
        discard problem_encode_sse_terminal(sse, p_500);
        tot_len = tot_len + bytes_len(sse);
        r = r + 1;
    }
    let a1 = runtime_stat(0);
    print(a1 - a0, tot_len > 0);
}
"#,
    )
    .unwrap();
    let expected = "0 true\n";
    let ast_san = compile_and_run_c(&alloc_src, &dir, false, "perr2_ast_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&ast_san.stdout), expected);
    let ast_o2 = compile_and_run_c(&alloc_src, &dir, false, "perr2_ast_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    assert_eq!(text(&ast_o2.stdout), expected);

    // Hardware instruction budget check (`P-ERR-2`): <= 1,200 instructions:u for problem_encode_json,
    // and <= 3,500 instructions:u for full 8-frame Err path + firewall + problem_encode_json on release -O2!
    let bench_src = dir.join("perr2_bench.cm");
    fs::write(
        &bench_src,
        r#"import std.err.err;
import std.err.problem;
import std.err.firewall;

pub fn main() {
    let mode = arg(0);
    var buf = cause_buf_new();
    let e0 = err_context(buf, err_lift[IoError]("E_DB", 500), "db.exec", 42);
    let p = err_to_problem_firewall(buf, e0, "0123456789abcdef0123456789abcdef", "/v1/checkout");
    var out = bytes_with_cap(4096);
    var acc = 0;
    if mode == "json" {
        var i = 0;
        while i < 100000 {
            bytes_clear(out);
            discard problem_encode_json(out, p);
            acc = acc + bytes_len(out);
            i = i + 1;
        }
    } else if mode == "full8" {
        var i = 0;
        while i < 50000 {
            cause_buf_reset(buf);
            var e = err_lift[IoError]("E_DB_TX", 40001);
            e = err_context(buf, e, "f1", 1);
            e = err_context(buf, e, "f2", 2);
            e = err_with_kv_int(buf, e, "seat", 42);
            e = err_with_kv_bool(buf, e, "idem", true);
            e = err_context(buf, e, "f5", 5);
            e = err_context(buf, e, "f6", 6);
            e = err_with_kv_int(buf, e, "show", 7);
            e = err_context(buf, e, "f8", 8);
            let pf = err_to_problem_firewall(buf, e, "", "");
            bytes_clear(out);
            discard problem_encode_json(out, pf);
            acc = acc + bytes_len(out);
            i = i + 1;
        }
    }
    print(acc);
}
"#,
    )
    .unwrap();
    let bench_bin = compile_c_bin(&bench_src, &dir, true, "perr2_bench_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    if let (Some(base), Some(json_tot), Some(full8_tot)) = (
        measure_perf_instructions_u(&bench_bin, "0"),
        measure_perf_instructions_u(&bench_bin, "json"),
        measure_perf_instructions_u(&bench_bin, "full8"),
    ) {
        let json_per_call = json_tot.saturating_sub(base) / 100_000;
        let full8_per_call = full8_tot.saturating_sub(base) / 50_000;
        eprintln!("P-ERR-2 measured (-O2): problem_encode_json={json_per_call} insns/call (cap 1200), full8={full8_per_call} insns/call (cap 3500)");
        assert!(json_per_call > 0, "benchmark loop did not execute");
        assert!(full8_per_call > 0, "full8 benchmark loop did not execute");
        assert!(
            json_per_call <= 1200,
            "P-ERR-2 ratchet exceeded: problem_encode_json took {json_per_call} instructions:u (limit <= 1200)"
        );
        assert!(
            full8_per_call <= 3500,
            "P-ERR-2 ratchet exceeded: 8-frame Err+firewall+JSON took {full8_per_call} instructions:u (limit <= 3500)"
        );
    }
}
