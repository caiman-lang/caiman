//! Lane 564 checks (DECISIONS 117.564, B-1944): a late-typed `var o = None;` that holds an `Option[Str]` (or any counted kind) is read
//! by a statement that also passes it to a `var` parameter whose callee overwrites it; the caller must not read the freed old value.
//! Three families. `san_`: each c564 program is emitted as C and built under ASan and UBSan at -O0 and -O2 with leak detection on; its
//! stdout equals the interpreter's and the run has no sanitizer report (c564_01 to c564_03 fail on the base, the four pins are clean on it).
//! `live_`: the loop programs' live blocks at exit at n=200 and n=400 (gcc -O2, `CAIMAN_TRACE=on`, `CAIMAN_STATS=1`) are not above the
//! numbers the base measured, and do not grow faster (B-1530, the leak of the last value of a late var, is neither fixed nor made worse).
//! `pin_`: the emitted C of the `Option[Int]` program has no counted-value operation added.
//!
//! Base numbers: compiler commit 9afe58348, release binary sha256 prefix 0ba25e273f67, gcc 16.2.1 (laptop), measured by
//! scratch/b1944/probe.sh. Generated files go to `scratch/leak_564/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    // One directory per kind of test (the test threads are named after the tests: `san_`, `live_`, `pin_`): the three kinds of one
    // program run in parallel and must not write the same file. The name stays short: the emitter derives function names from the path.
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("main").split('_').next().unwrap_or("main").replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    let dir = proto().join("../scratch/leak_564").join(name);
    fs::create_dir_all(&dir).expect("create scratch/leak_564/<test>");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Emits the program with its count set to `n`; returns the .cm and .c paths.
fn emit(program: &str, n: u32) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(src(program)).expect("read the program");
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

/// Live blocks at exit (gcc -O2) and the program's stdout. The binary runs twice: with `CAIMAN_TRACE=on` at run time stdout also carries
/// the trace lines, so the plain run gives the stdout and the traced run gives the stats line.
fn live(program: &str, n: u32) -> (u64, String) {
    let (_, c) = emit(program, n);
    let bin = build(&c, &["-O2"]);
    let plain = Command::new(&bin).output().expect("run");
    assert!(plain.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&plain.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} (traced) failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (v.parse().expect("number"), String::from_utf8_lossy(&plain.stdout).to_string())
}

/// The program runs under ASan and UBSan with leak detection on, at -O0 and -O2: no report, the interpreter's stdout.
fn clean_under_asan(program: &str) {
    let (prog, c) = emit(program, 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
}

/// C2: at n=200 and n=400 the output equals the interpreter's, the live blocks are not above the base's at either size, and the growth
/// between the sizes is not above the base's growth.
fn live_no_worse_than_base(program: &str, base200: u64, base400: u64) {
    let (s, so) = live(program, 200);
    let (l, lo) = live(program, 400);
    eprintln!("{program}: n=200 live={s} (base {base200}); n=400 live={l} (base {base400}); growth {} (base {})", l as i64 - s as i64, base400 as i64 - base200 as i64);
    for (n, out) in [(200, &so), (400, &lo)] {
        let interp = Command::new(BIN).arg(scratch().join(format!("{program}_{n}.cm"))).output().expect("interpreter");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), *out, "{program} n={n}: interpreter and C differ");
    }
    assert!(s <= base200 && l <= base400, "{program}: more live blocks than the base (n=200: {s} against {base200}, n=400: {l} against {base400})");
    assert!(l as i64 - s as i64 <= base400 as i64 - base200 as i64, "{program}: live blocks grow faster than the base's (n=200: {s}, n=400: {l})");
}

// san_: one test per program. c564_01 to c564_03 fail on the base (heap-use-after-free); the four pins are clean on it.

#[test]
fn san_c564_01_print_form() {
    clean_under_asan("c564_01_print_form");
}

#[test]
fn san_c564_02_match_form() {
    clean_under_asan("c564_02_match_form");
}

#[test]
fn san_c564_03_loop_form() {
    clean_under_asan("c564_03_loop_form");
}

#[test]
fn san_c564_p1_typed() {
    clean_under_asan("c564_p1_typed");
}

#[test]
fn san_c564_p2_result() {
    clean_under_asan("c564_p2_result");
}

#[test]
fn san_c564_p3_option_int() {
    clean_under_asan("c564_p3_option_int");
}

#[test]
fn san_c564_p4_option_tag() {
    clean_under_asan("c564_p4_option_tag");
}

// live_: the base's numbers (commit 9afe58348, binary 0ba25e273f67) at n=200 and n=400.

#[test]
fn live_c564_03_loop_form() {
    live_no_worse_than_base("c564_03_loop_form", 206, 406);
}

#[test]
fn live_c564_p1_typed() {
    live_no_worse_than_base("c564_p1_typed", 6, 6);
}

#[test]
fn live_c564_p2_result() {
    live_no_worse_than_base("c564_p2_result", 6, 6);
}

#[test]
fn live_c564_p3_option_int() {
    live_no_worse_than_base("c564_p3_option_int", 6, 6);
}

#[test]
fn live_c564_p4_option_tag() {
    live_no_worse_than_base("c564_p4_option_tag", 207, 407);
}

/// The lines of the emitted C that belong to the program (not to the runtime text the emitter pastes before it): the first `#line`
/// directive that names the program's .cm file starts the program's own functions (everything before it is runtime, type declarations,
/// prototypes and formatters), and the text from there to the end is the program's functions, its frame glue and `main`.
fn program_part(c_text: &str, stem: &str) -> String {
    let start = c_text.lines().position(|l| l.starts_with("#line ") && l.contains(stem)).expect("a #line directive that names the program");
    c_text.lines().skip(start).collect::<Vec<_>>().join("\n")
}

/// The lines of `text` that carry a counted-value operation (retain, release, pin or a record's `csg_` glue).
fn counted_ops(text: &str) -> String {
    text.lines().filter(|l| l.contains("retain") || l.contains("release") || l.contains("rt_str_pin") || l.contains("csg_")).collect::<Vec<_>>().join("\n")
}

#[test]
fn pin_an_option_int_late_var_gets_no_counted_operation() {
    // Base (commit 9afe58348, binary 0ba25e273f67): the program part of c564_p3_option_int's C has no such line (0 of 363 lines).
    const BASE_COUNTED_OPS: &str = "";
    let (_, c) = emit("c564_p3_option_int", 200);
    let text = fs::read_to_string(&c).expect("read the emitted C");
    let mine = program_part(&text, "c564_p3_option_int");
    assert!(mine.lines().count() >= 100, "the program part is too small to be the program's functions ({} lines)", mine.lines().count());
    assert!(mine.contains("__seti(") && mine.contains("__si(") && mine.contains("__main__body"), "the program part misses the program's functions");
    assert_eq!(counted_ops(&mine), BASE_COUNTED_OPS, "the C of an Option[Int] late var gained a counted-value operation");
}
