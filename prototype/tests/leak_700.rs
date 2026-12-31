//! Lane 320 leak checks (DECISIONS 117.320 D3, B-700): a `Str` made by `int_str` or `+` and held by nobody else is freed in C.
//! Each program `tests/programs/leak700_*.cm` runs one shape in a loop; it is emitted as C, built with `gcc -O2 -Wall -Werror`,
//! run with `CAIMAN_STATS=1`, and must exit 0 with equal live blocks at exit for n=200 and n=400. The escape twins (a Str that
//! is passed, returned, stored or sent) are also run under ASan and UBSan, and the interpreter and C print the same lines.
//!
//! Generated files go to `scratch/leak_700/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/leak_700");
    fs::create_dir_all(&dir).expect("create scratch/leak_700");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Emits the program with its count set to `n`; returns the .cm and .c paths.
fn emit(program: &str, n: u32) -> (PathBuf, PathBuf) {
    emit_path(&src(program), program, n)
}

fn emit_path(from: &Path, program: &str, n: u32) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(from).expect("read the program");
    let dir = scratch();
    let prog = dir.join(format!("{program}_{n}.cm"));
    let text = if text.contains(COUNT_LINE) { text.replace(COUNT_LINE, &format!("let n = {};", n)) } else { text };
    fs::write(&prog, text).expect("write the program");
    let c = dir.join(format!("{program}_{n}.c"));
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn build(c: &Path, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension("");
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Live blocks at exit (gcc -O2) and stdout.
fn live(program: &str, n: u32) -> (String, u64) {
    live_path(&src(program), program, n)
}

fn live_path(from: &Path, program: &str, n: u32) -> (String, u64) {
    let (_, c) = emit_path(from, program, n);
    let bin = build(&c, &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), v.parse().expect("number"))
}

fn flat(program: &str) {
    let (_, small) = live(program, 200);
    let (_, large) = live(program, 400);
    eprintln!("{program}: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "{program}: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
}

/// The program's live blocks at n=200 and n=400 equal those of a control program at the same n: a loop of cancelled workers keeps
/// one runtime-owned block per round with or without a `Str`.
fn equals_control(program: &str, control: &str) {
    let ctl = proto().join("tests/programs").join(control);
    for n in [200, 400] {
        let (_, with) = live(program, n);
        let (_, base) = live_path(&ctl, &format!("ctl_{}", control.trim_end_matches(".cm")), n);
        assert_eq!(with, base, "{program} at n={n}: live blocks differ from the control {control}");
    }
}

/// The program runs under ASan and UBSan with leak detection on at the given optimization level: no report, same stdout as the interpreter.
fn clean_under_asan_opt(program: &str, opt: &str) {
    let (prog, c) = emit(program, 200);
    let bin = build(&c, &[opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{program} ({opt}): sanitizer report: {err}");
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} ({opt}): interpreter and C differ");
}

fn clean_under_asan(program: &str) {
    clean_under_asan_opt(program, "-O1");
}

#[test]
fn a_str_made_in_a_loop_by_int_str_is_freed() {
    flat("leak700_str_loop");
}

#[test]
fn let_bound_reassigned_and_concatenated_strs_are_freed() {
    flat("leak700_str_forms");
}

#[test]
fn print_of_a_concatenation_does_not_leak() {
    flat("leak700_print_concat");
}

#[test]
fn a_literal_reassigned_over_a_heap_value_and_the_reverse_are_clean() {
    flat("leak700_literal_over_heap");
    clean_under_asan("leak700_literal_over_heap");
}

#[test]
fn a_str_compared_after_a_reassignment_is_clean() {
    flat("leak700_eq_after_reassign");
    clean_under_asan("leak700_eq_after_reassign");
}

#[test]
fn a_private_str_held_across_a_cancelled_suspension_is_freed() {
    equals_control("leak700_cancel_heap", "cancel_bytes_0_ok_baseline_no_bytes.cm");
    equals_control("leak700_cancel_literal", "cancel_bytes_0_ok_baseline_no_bytes.cm");
    clean_under_asan("leak700_cancel_heap");
    clean_under_asan("leak700_cancel_literal");
}

#[test]
fn escaping_strs_are_never_freed_and_keep_working() {
    for opt in ["-O0", "-O2"] {
        clean_under_asan_opt("leak700_str_escapes", opt);
        clean_under_asan_opt("leak700_str_escapes_bound", opt);
        clean_under_asan_opt("leak700_sent_and_captured", opt);
    }
    let interp = Command::new(BIN).arg(src("leak700_str_escapes")).output().expect("interpreter");
    assert_eq!(
        String::from_utf8_lossy(&interp.stdout),
        "123!\n123\ng456 true g456-ok\n789t true 789t!\n12 true\n"
    );

    // B-1289: confirm a mutant that frees an escaping Str binding triggers heap-use-after-free under ASan when Str content is read.
    let (_, c) = emit("leak700_str_escapes_bound", 200);
    let c_text = fs::read_to_string(&c).expect("read emitted C");
    let fn_at = c_text.find("__give(int64_t v1) {").expect("give fn body in emitted C");
    let ret_at = fn_at + c_text[fn_at..].find("rt_str_retain(").expect("retain in give()");
    let ret_end = ret_at + c_text[ret_at..].find(';').expect("end of retain") + 1;
    let mut_c = scratch().join("leak700_str_escapes_bound_uaf_mutant.c");
    fs::write(&mut_c, format!("{}/* mutant: free escaping Str */{}", &c_text[..ret_at], &c_text[ret_end..])).expect("write mutant C");
    let mut_bin = build(&mut_c, &["-O0", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    let mut_out = Command::new(&mut_bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run mutant");
    let mut_err = String::from_utf8_lossy(&mut_out.stderr);
    assert!(
        !mut_out.status.success() && mut_err.contains("heap-use-after-free"),
        "wrong-free mutant must trigger ASan heap-use-after-free, status={:?}\nstderr:\n{mut_err}",
        mut_out.status.code()
    );
}

#[test]
fn b700_print_1000_parse_int_bytes_from_str_discard_and_file_unlink_are_flat() {
    let src = r#"
struct D { slot0: Str }
pub fn main() with Disk {
    let n = 200;
    let d = D { slot0: "/nonexistent_b700_probe_" };
    var i = 0;
    var acc = 0;
    while i < n {
        print("a=" + int_str(i));
        acc = acc + match parse_int(int_str(i)) { Ok(v) => v, Err(_) => 0 };
        let bs = bytes_from_str("s=" + int_str(i));
        acc = acc + bytes_len(bs);
        discard int_str(i);
        discard file_unlink(d.slot0 + int_str(i) + ".tmp");
        i = i + 1;
    }
    print(acc);
}
"#;
    let dir = scratch();
    let measure = |n: u32| -> (PathBuf, PathBuf, String, u64) {
        let prog = dir.join(format!("b700_probe_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("b700_probe_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success(), "b700 n={n}: {}", String::from_utf8_lossy(&out.stderr));
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
        (prog, c, String::from_utf8_lossy(&out.stdout).to_string(), lv)
    };
    let (prog200, _, _, live200) = measure(200);
    let (_, _, _, live1000) = measure(1000);
    eprintln!("b700_probe: n=200 live={live200}; n=1000 live={live1000}");
    assert_eq!((live200, live1000), (6, 6), "b700_probe: expected flat 6/6 live at n=200 and n=1000, got ({live200}, {live1000})");

    let c_san = dir.join("b700_probe_san.c");
    let e = Command::new(BIN).arg("--emit-c").arg(&prog200).arg("-o").arg(&c_san).output().expect("emit san");
    assert!(e.status.success(), "--emit-c san failed: {}", String::from_utf8_lossy(&e.stderr));
    let bin = build(&c_san, &["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run san");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "b700_probe san: {err}");
    let interp = Command::new(BIN).arg(&prog200).output().expect("interpreter");
    assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout));
}
