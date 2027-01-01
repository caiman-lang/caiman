//! Integration tests for `B-2507` (`ERR-02`: `std/err` core):
//! - C11 `_Static_assert(sizeof(...) == 48)` & `_Alignof(...) == 8` on emitted `AppError` (AST C & MIR C)
//! - Preserving `(code, retryable, personal)` across `?` (`impl Convert[DomainErr, AppError]`) and sticky `personal`
//! - `P-ERR-1`: `0 B` (`runtime_stat(0)` delta == 0) on `Ok` paths; `1` `512 B` allocation on `1..16` frames;
//!   `0` extra allocations on `17..90` frames with saturating `frame_dropped`; `0` allocs post-`cause_buf_reset`
//!   and `live_delta == 0` under ASan+UBSan+LSan (`detect_leaks=1`) and release `-O2`
//! - `err_is_code`, `err_chain_has_code`, `err_kind`, `err_is_retryable`, `err_is_personal`, `err_domain_tag`,
//!   `err_frame_at` parity across `interp`, `--run-c`, and `--run-c --from-mir`
//! - `compile_fail` pins for `E1401` (`Classified` into `err_with_kv_*`/`err_public`) and `E0706` (`opaque` forgery)

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn compile_and_run_c(
    src: &Path,
    dir: &Path,
    from_mir: bool,
    tag: &str,
    cc_flags: &[&str],
) -> (Output, PathBuf) {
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
    (run_out, c_path)
}

fn find_app_error_c_type(c_src: &str) -> String {
    for line in c_src.lines() {
        let t = line.trim();
        if t.starts_with("typedef struct")
            && t.contains("f_root_code")
            && t.contains("f_packed_meta")
            && t.contains("f_domain_tag")
            && t.contains("f_public_slot")
        {
            if let Some(after_brace) = t.rsplit('}').next() {
                let name = after_brace.trim().trim_end_matches(';').trim();
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    let lines: Vec<&str> = c_src.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if line.contains("f_packed_meta") {
            for candidate in &lines[i..(i + 8).min(lines.len())] {
                let ct = candidate.trim();
                if ct.starts_with('}') && ct.ends_with(';') {
                    let name = ct.trim_start_matches('}').trim_end_matches(';').trim();
                    if !name.is_empty() {
                        return name.to_string();
                    }
                }
            }
        }
    }
    panic!("could not locate emitted C typedef for AppError");
}

#[test]
fn err_app_error_static_assert_48_bytes_ast_and_mir() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_pkg"), "abi48");
    let src_path = dir.join("abi48.cm");
    fs::write(
        &src_path,
        r#"import std.err.err;

enum TinyErr { Boom }
impl Error for TinyErr { code: "E_TINY" }

pub fn main() {
    let e = err_lift[TinyErr]("E_TINY_SUB", 77);
    print(err_root_code(e), err_domain_tag(e));
}
"#,
    )
    .unwrap();

    for (from_mir, tag) in [(false, "abi_ast"), (true, "abi_mir")] {
        let c_path = dir.join(format!("{tag}.c"));
        let emit_args: Vec<&str> = if from_mir {
            vec!["--emit-c", "--from-mir", src_path.to_str().unwrap(), "-o", c_path.to_str().unwrap()]
        } else {
            vec!["--emit-c", src_path.to_str().unwrap(), "-o", c_path.to_str().unwrap()]
        };
        let emit = run_proto(&emit_args, &root, 120);
        assert_eq!(emit.status.code(), Some(0), "emit {tag}:\n{}", report(&emit));
        let mut c_src = fs::read_to_string(&c_path).unwrap();
        let ty_name = find_app_error_c_type(&c_src);
        c_src.push_str(&format!(
            "\n_Static_assert(sizeof({ty_name}) == 48, \"AppError must be exactly 48 bytes\");\n\
             _Static_assert(_Alignof({ty_name}) == 8, \"AppError must be 8-byte aligned\");\n"
        ));
        let checked_c = dir.join(format!("{tag}_checked.c"));
        fs::write(&checked_c, c_src).unwrap();
        let bin = dir.join(format!("{tag}_bin"));
        let mut cc = Command::new("cc");
        cc.args(["-std=c11", "-O2", "-o"])
            .arg(&bin)
            .arg(&checked_c)
            .arg("-lm")
            .env("PATH", path_with_macos_cc());
        let cc_out = output_within(&mut cc, scaled(120), &format!("cc {tag}")).expect("cc");
        assert_eq!(cc_out.status.code(), Some(0), "cc _Static_assert failed for {ty_name}:\n{}", report(&cc_out));
        let run_out = output_within(&mut Command::new(&bin), scaled(30), &format!("run {tag}")).expect("run");
        assert_eq!(run_out.status.code(), Some(0), "run {tag}:\n{}", report(&run_out));
        assert_eq!(text(&run_out.stdout), "E_TINY_SUB 77\n");
    }
}

#[test]
fn err_core_convert_sticky_personal_inspection_and_parity() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_pkg"), "core_parity");
    let src_path = dir.join("err_core_parity.cm");
    let src = r#"import std.err.err;

enum SeatHoldErr { AlreadyHeld, VenueOffline }
impl Error for SeatHoldErr { code: "E_SEAT_HOLD" }

enum PgTransientErr { Serialization }
impl Error for PgTransientErr { code: "E_PG_TRANSIENT", retryable: true }

enum SubjectErr { Locked(Classified[Str]) }
impl Error for SubjectErr { code: "E_SUBJECT", personal: true }

impl Convert[SeatHoldErr, AppError] for SeatHoldErr {
    fn convert(self): AppError {
        match self {
            SeatHoldErr::AlreadyHeld => err_public_static(err_lift[SeatHoldErr]("E_SEAT_TAKEN", 101), ProblemKind::Conflict, 1),
            SeatHoldErr::VenueOffline => err_lift[SeatHoldErr]("", 102),
        }
    }
}

impl Convert[PgTransientErr, AppError] for PgTransientErr {
    fn convert(self): AppError { err_new(self, 40001) }
}

impl Convert[SubjectErr, AppError] for SubjectErr {
    fn convert(self): AppError { err_new(self, 909) }
}

fn step_seat(offline: Bool): Result[SeatHoldErr, Int] {
    if offline { Err(SeatHoldErr::VenueOffline) } else { Err(SeatHoldErr::AlreadyHeld) }
}

fn step_pg(): Result[PgTransientErr, Int] { Err(PgTransientErr::Serialization) }
fn step_subj(): Result[SubjectErr, Int] { Err(SubjectErr::Locked(classify("sub_secret"))) }

fn flow_seat(buf: var CauseBuf, offline: Bool): Result[AppError, Int] {
    let v = step_seat(offline)?;
    Ok(v)
}

fn lift_pg(): Result[AppError, Int] {
    let v = step_pg()?;
    Ok(v)
}

fn lift_subj(): Result[AppError, Int] {
    let v = step_subj()?;
    Ok(v)
}

fn flow_pg(buf: var CauseBuf): Result[AppError, Int] {
    let r = lift_pg();
    res_context(buf, r, "pg.commit", 88)
}

fn flow_subj(buf: var CauseBuf): Result[AppError, Int] {
    let r = lift_subj();
    res_context(buf, r, "auth.lookup", 120)
}

fn kind_id(k: ProblemKind): Int {
    match k {
        ProblemKind::Validation => 0, ProblemKind::Unauthenticated => 1,
        ProblemKind::Forbidden => 2, ProblemKind::NotFound => 3,
        ProblemKind::Conflict => 4, ProblemKind::RateLimited => 5,
        ProblemKind::PreconditionFailed => 6, ProblemKind::Timeout => 7,
        ProblemKind::Unavailable => 8, ProblemKind::Internal => 9,
    }
}

pub fn main() {
    var buf = cause_buf_new();
    match flow_seat(buf, false) {
        Err(e) => {
            print(err_root_code(e), err_is_code(e, "E_SEAT_TAKEN"), err_domain_tag(e), kind_id(err_kind(e)), err_has_public(e), err_is_retryable(e), err_is_personal(e));
        },
        Ok(_) => print("BAD"),
    }
    match flow_seat(buf, true) {
        Err(e) => {
            print(err_root_code(e), err_domain_tag(e), kind_id(err_kind(e)), err_has_public(e));
        },
        Ok(_) => print("BAD"),
    }
    match flow_pg(buf) {
        Err(e0) => {
            var e = err_with_kv_int(buf, e0, "attempt", 3);
            e = err_with_kv_bool(buf, e, "tx_active", true);
            e = err_with_kv_code(buf, e, "sqlstate", "40001");
            e = err_with_kv_code(buf, e, "bad_code", "bad payload!#$");
            e = err_with_kv_code(buf, e, "too_long", "01234567890123456789012345");
            e = err_with_kv_masked(buf, e, "pan_ok", "****4242");
            e = err_with_kv_masked(buf, e, "pan_bad", "41114242");
            e = err_retry_after_ms(e, 2500);
            e = err_public(buf, e, ProblemKind::Unavailable, "DB_BUSY", "try later");
            print(err_root_code(e), err_is_retryable(e), err_retry_after(e), err_is_personal(e), kind_id(err_kind(e)), err_frame_count(e), err_frame_dropped(e));
            print(err_chain_has_code(buf, e, "E_PG_TRANSIENT"), err_chain_has_code(buf, e, "DB_BUSY"), err_chain_has_code(buf, e, "pg.commit"), err_chain_has_code(buf, e, "40001"), err_chain_has_code(buf, e, "MISSING"));
            match err_frame_at(buf, e, 0) { Some(f) => print(f.key_or_op, f.line, f.personal_tainted), None => print("NONE0") }
            match err_frame_at(buf, e, 1) { Some(f) => print(f.key_or_op, f.int_val), None => print("NONE1") }
            match err_frame_at(buf, e, 2) { Some(f) => print(f.key_or_op, f.int_val), None => print("NONE2") }
            match err_frame_at(buf, e, 3) { Some(f) => print(f.key_or_op, f.code_val), None => print("NONE3") }
            match err_frame_at(buf, e, 4) { Some(f) => print(f.key_or_op, f.code_val), None => print("NONE4") }
            match err_frame_at(buf, e, 5) { Some(f) => print(f.key_or_op, f.code_val), None => print("NONE5") }
            match err_frame_at(buf, e, 6) { Some(f) => print(f.key_or_op, f.code_val), None => print("NONE6") }
            match err_frame_at(buf, e, 7) { Some(f) => print(f.key_or_op, f.code_val), None => print("NONE7") }
            match err_frame_at(buf, e, -1) { Some(_) => print("BADM1"), None => print("NONE_M1") }
            match err_frame_at(buf, e, 8) { Some(_) => print("BAD8"), None => print("NONE_8") }
            e = err_non_retryable(e);
            print(err_is_retryable(e), err_retry_after(e));
            e = err_retry_after_ms(e, 99999999);
            print(err_is_retryable(e), err_retry_after(e));
        },
        Ok(_) => print("BAD"),
    }
    cause_buf_reset(buf);
    match flow_subj(buf) {
        Err(e0) => {
            var e = err_public(buf, e0, ProblemKind::Forbidden, "SUBJ_LOCKED", "locked");
            e = err_non_retryable(e);
            e = err_syntax(e);
            print(err_root_code(e), err_is_personal(e), err_is_syntax(e), err_domain_tag(e));
            match err_frame_at(buf, e, 0) { Some(f) => print(f.key_or_op, f.line, f.personal_tainted), None => print("NONE_S") }
        },
        Ok(_) => print("BAD"),
    }
    let e_taint = err_public_static(err_taint_personal(err_lift[SeatHoldErr]("E_TAINT", 5)), ProblemKind::NotFound, 2);
    print(err_is_personal(e_taint), kind_id(err_kind(e_taint)));
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();

    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let expected = "\
E_SEAT_TAKEN true 101 4 true false false
E_SEAT_HOLD 102 9 false
E_PG_TRANSIENT true 2500 false 8 8 0
true true true true false
pg.commit 88 false
attempt 3
tx_active 1
sqlstate 40001
bad_code [INVALID_CODE]
too_long [INVALID_CODE]
pan_ok ****4242
pan_bad ****
NONE_M1
NONE_8
false 0
true 16777215
E_SUBJECT true true 909
auth.lookup 120 true
true 3
";
    assert_eq!(text(&interp.stdout), expected, "interp stdout mismatch");

    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), expected, "--run-c stdout mismatch");

    let run_mir = run_proto(&["--run-c", "--from-mir", src_str], &root, 120);
    assert_eq!(run_mir.status.code(), Some(0), "--run-c --from-mir:\n{}", report(&run_mir));
    assert_eq!(text(&run_mir.stdout), expected, "--run-c --from-mir stdout mismatch");

    let (ast_san, _) = compile_and_run_c(&src_path, &dir, false, "core_ast_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&ast_san.stdout), expected);
    let (mir_san, _) = compile_and_run_c(&src_path, &dir, true, "core_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), expected);
    let (mir_o2, _) = compile_and_run_c(&src_path, &dir, true, "core_mir_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    assert_eq!(text(&mir_o2.stdout), expected);
}

#[test]
fn err_p_err_1_zero_alloc_ok_single_512b_and_saturation() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_pkg"), "perr1");
    let src_path = dir.join("perr1.cm");
    let src = r#"import std.err.err;

enum OpErr { Fail }
impl Error for OpErr { code: "E_OP" }

fn f8(buf: var CauseBuf, x: Int): Result[AppError, Int] { res_context(buf, Ok(x + 1), "f8", 8) }
fn f7(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f8(buf, x); res_context(buf, r, "f7", 7) }
fn f6(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f7(buf, x); res_context(buf, r, "f6", 6) }
fn f5(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f6(buf, x); res_context(buf, r, "f5", 5) }
fn f4(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f5(buf, x); res_context(buf, r, "f4", 4) }
fn f3(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f4(buf, x); res_context(buf, r, "f3", 3) }
fn f2(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f3(buf, x); res_context(buf, r, "f2", 2) }
fn f1(buf: var CauseBuf, x: Int): Result[AppError, Int] { let r = f2(buf, x); res_context(buf, r, "f1", 1) }

fn run_ok_paths(): Int {
    var acc = 0;
    var i = 0;
    while i < 500 {
        var buf = cause_buf_new();
        match f1(buf, i) {
            Ok(v) => {
                if cause_buf_allocated_bytes(buf) == 0 { acc = acc + v; }
            },
            Err(_) => {},
        }
        i = i + 1;
    }
    acc
}

fn run_err_lifecycle(): Int {
    var buf = cause_buf_new();
    let b0 = cause_buf_allocated_bytes(buf);
    let a0 = runtime_stat(0);
    var e = err_lift[OpErr]("E_OP_FAIL", 42);
    e = err_context(buf, e, "layer.0", 10);
    let a1 = runtime_stat(0);
    let b1 = cause_buf_allocated_bytes(buf);
    var i = 1;
    while i < 16 {
        e = err_with_kv_int(buf, e, "k", i);
        i = i + 1;
    }
    let a2 = runtime_stat(0);
    let c16 = err_frame_count(e);
    let d16 = err_frame_dropped(e);
    var j = 16;
    while j < 40 {
        e = err_with_kv_bool(buf, e, "overflow", true);
        j = j + 1;
    }
    let a3 = runtime_stat(0);
    let c40 = err_frame_count(e);
    let d40 = err_frame_dropped(e);
    var k = 40;
    while k < 120 {
        e = err_context(buf, e, "cap", k);
        k = k + 1;
    }
    let a4 = runtime_stat(0);
    let d120 = err_frame_dropped(e);

    // Post-reset reuse loop: 0 allocations across 200 resets and 16-frame pushes!
    var r = 0;
    let ar0 = runtime_stat(0);
    while r < 200 {
        cause_buf_reset(buf);
        var re = err_lift[OpErr]("E_REUSE", r);
        var m = 0;
        while m < 16 {
            re = err_with_kv_int(buf, re, "m", m);
            m = m + 1;
        }
        r = r + 1;
    }
    let ar1 = runtime_stat(0);
    print(b0, b1, a1 - a0, a2 - a1, a3 - a2, a4 - a3, c16, d16, c40, d40, d120, ar1 - ar0);
    0
}

fn run_err_lifecycle_silent(): Int {
    var buf = cause_buf_new();
    var e = err_lift[OpErr]("E_SILENT", 7);
    var i = 0;
    while i < 20 {
        e = err_with_kv_int(buf, e, "k", i);
        i = i + 1;
    }
    err_frame_count(e) + err_frame_dropped(e)
}

pub fn main() with Clock {
    let ok0 = runtime_stat(0);
    let ok_sum = run_ok_paths();
    let ok1 = runtime_stat(0);
    print(ok_sum, ok1 - ok0);
    discard run_err_lifecycle();
    // Measure live_delta across a full 20-frame lifecycle after process print scratch buffer is warm.
    let live0 = runtime_stat(2);
    let tot = run_err_lifecycle_silent();
    let live1 = runtime_stat(2);
    print(tot, live1 - live0);
}
"#;
    fs::write(&src_path, src).unwrap();
    let src_str = src_path.to_str().unwrap();
    let expected = "125250 0\n0 512 1 0 0 0 16 0 16 24 63 0\n20 0\n";

    // On interp, runtime_stat(0..2) returns 0; check logical counts on interp and exact alloc stats on C!
    let interp = run_proto(&[src_str], &root, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.starts_with("125250 0\n0 512 "), "interp unexpected:\n{interp_out}");
    assert!(interp_out.contains(" 16 0 16 24 63 0\n20 0\n"), "interp unexpected:\n{interp_out}");

    let run_c = run_proto(&["--run-c", src_str], &root, 120);
    assert_eq!(run_c.status.code(), Some(0), "--run-c:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), expected, "--run-c P-ERR-1 mismatch");

    let (ast_san, _) = compile_and_run_c(&src_path, &dir, false, "perr1_ast_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&ast_san.stdout), expected);
    let (ast_o2, _) = compile_and_run_c(&src_path, &dir, false, "perr1_ast_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    assert_eq!(text(&ast_o2.stdout), expected);

    // Also run the saturation + reset + 8-frame Ok path on MIR C under ASan+UBSan+LSan and -O2 (without runtime_stat).
    let mir_src = dir.join("perr1_mir.cm");
    fs::write(
        &mir_src,
        r#"import std.err.err;

enum OpErr { Fail }
impl Error for OpErr { code: "E_OP" }

pub fn main() {
    var buf = cause_buf_new();
    let b0 = cause_buf_allocated_bytes(buf);
    var e = err_context(buf, err_lift[OpErr]("E_MIR", 1), "op0", 1);
    let b1 = cause_buf_allocated_bytes(buf);
    var i = 1;
    while i < 90 {
        e = err_with_kv_int(buf, e, "k", i);
        i = i + 1;
    }
    let c = err_frame_count(e);
    let d = err_frame_dropped(e);
    cause_buf_reset(buf);
    let e2 = err_with_kv_int(buf, err_lift[OpErr]("E_MIR2", 2), "k", 99);
    print(b0, b1, c, d, err_frame_count(e2));
}
"#,
    )
    .unwrap();
    let mir_exp = "0 512 16 63 1\n";
    let (mir_san, _) = compile_and_run_c(&mir_src, &dir, true, "perr1_mir_san", &["-std=c11", "-O0", "-g", "-fsanitize=address,undefined"]);
    assert_eq!(text(&mir_san.stdout), mir_exp);
    let (mir_o2, _) = compile_and_run_c(&mir_src, &dir, true, "perr1_mir_o2", &["-std=c11", "-O2", "-ffp-contract=off"]);
    assert_eq!(text(&mir_o2.stdout), mir_exp);
}

#[test]
fn err_pkg_compile_fail_e1401_and_e0706() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/err_pkg"), "fail");

    let cases: [(&str, &str, &str); 6] = [
        (
            "e1401_kv_code_classified.cm",
            "import std.err.err;\npub fn main() {\n    var b = cause_buf_new();\n    let e = err_lift[IoError](\"E_X\", 1);\n    let s: Classified[Str] = classify(\"secret\");\n    discard err_with_kv_code(b, e, \"k\", s);\n}\n",
            "E1401",
        ),
        (
            "e1401_kv_int_classified.cm",
            "import std.err.err;\npub fn main() {\n    var b = cause_buf_new();\n    let e = err_lift[IoError](\"E_X\", 1);\n    let s: Classified[Int] = classify(42);\n    discard err_with_kv_int(b, e, \"k\", s);\n}\n",
            "E1401",
        ),
        (
            "e1401_kv_masked_classified.cm",
            "import std.err.err;\npub fn main() {\n    var b = cause_buf_new();\n    let e = err_lift[IoError](\"E_X\", 1);\n    let s: Classified[Str] = classify(\"****1234\");\n    discard err_with_kv_masked(b, e, \"k\", s);\n}\n",
            "E1401",
        ),
        (
            "e1401_err_public_classified.cm",
            "import std.err.err;\npub fn main() {\n    var b = cause_buf_new();\n    let e = err_lift[IoError](\"E_X\", 1);\n    let s: Classified[Str] = classify(\"secret msg\");\n    discard err_public(b, e, ProblemKind::Forbidden, \"DENY\", s);\n}\n",
            "E1401",
        ),
        (
            "e0706_forge_app_error.cm",
            "import std.err.err;\npub fn main() {\n    let e = AppError { root_code: \"FAKE\", packed_meta: 0, domain_tag: 0, public_slot: 0 };\n    print(err_root_code(e));\n}\n",
            "E0706",
        ),
        (
            "e0706_read_opaque_field.cm",
            "import std.err.err;\npub fn main() {\n    let e = err_lift[IoError](\"E_X\", 1);\n    print(e.packed_meta);\n}\n",
            "E0706",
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
}
