//! Lane 589 checks (DECISIONS 117.589, B-2080, 564x-2): a late-typed `var` (`var o = None;`, `var r = Err(..)`) read BEFORE the statement
//! that fixes its type, by a statement whose later `var` argument's callee overwrites the slot. The read is retained through a marker that
//! `resolve_late` fills with the final kind, and released with that kind on every exit and in a cancelled frame's drop.
//! Five families. `san_`: each c589 program is emitted as C and built under ASan and UBSan at -O0 and -O2 with leak detection on; its stdout
//! equals the interpreter's and the run has no sanitizer report (c589_01 to c589_08 fail on the base). `heap_`: the `--debug-heap` build at
//! -O0 prints the interpreter's lines and reports no free of an address that is not live. `live_` and `flow_` (the riverflow c589_08): the
//! live blocks at exit at n=200 and n=400 (gcc -O2, `CAIMAN_TRACE=on`, `CAIMAN_STATS=1`) are at most the typed twin's plus one block per late
//! slot per call of the function that declares it (B-1530: a late slot's last value is not released at its scope end), and grow by at most
//! that many from n=200 to n=400. `pin_`: the counted-value operations and the line count of the program part of the C of the pins and the
//! control are the base's.
//!
//! Base numbers: compiler commit cd6b86e9a, release binary sha256 prefix 67512a589742, gcc 16.2.1 (laptop), measured by scratch/w589/probe.sh.
//! The typed twins (every late slot typed at its declaration, built in scratch/w589/twins/, not tracked) leave 6 live blocks at n=200 and 400.
//! Generated files go to `scratch/leak_589/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    // One directory per kind of test (the test threads are named after the tests): the kinds of one program run in parallel and must not
    // write the same file. The name stays short: the emitter derives function names from the path.
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("main").split('_').next().unwrap_or("main").replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    let dir = proto().join("../scratch/leak_589").join(name);
    fs::create_dir_all(&dir).expect("create scratch/leak_589/<test>");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Writes the program with its count set to `n` and emits it (`extra` flags before the file); returns the .cm and .c paths.
fn emit_with(program: &str, n: u32, extra: &[&str], tag: &str) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(src(program)).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{program} has no `{COUNT_LINE}` line");
    let dir = scratch();
    let prog = dir.join(format!("{program}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{program}_{n}{tag}.c"));
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").args(extra).arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn emit(program: &str, n: u32) -> (PathBuf, PathBuf) {
    emit_with(program, n, &[], "")
}

fn build(c: &Path, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension("");
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn interp(prog: &Path) -> String {
    let out = Command::new(BIN).arg(prog).output().expect("interpreter");
    assert!(out.status.success(), "the interpreter failed on {}: {}", prog.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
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

/// C1: the program runs under ASan and UBSan with leak detection on, at -O0 and -O2: no report, the interpreter's stdout.
fn clean_under_asan(program: &str) {
    let (prog, c) = emit(program, 200);
    let want = interp(&prog);
    for opt in ["-O0", "-O2"] {
        let bin = build(&c, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(want, String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
}

/// C1: the `--debug-heap` build at -O0 prints the interpreter's lines, exits 0 and frees no address that is not live.
fn clean_under_debug_heap(program: &str) {
    let (prog, c) = emit_with(program, 200, &["--debug-heap"], "_dh");
    let want = interp(&prog);
    let bin = build(&c, &["-O0"]);
    // The debug heap writes its dump files to the working directory: the test's scratch directory, not the crate.
    let out = Command::new(&bin).current_dir(scratch()).output().expect("run");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !err.contains("not live"), "{program}: debug heap report: {err}");
    assert_eq!(want, String::from_utf8_lossy(&out.stdout), "{program}: interpreter and the debug-heap C differ");
}

/// C2: at n=200 and n=400 the output equals the interpreter's; the live blocks at n=200 are at most `cap200` (the typed twin's plus one
/// block per late slot per call of the function that declares it) and grow by at most `growth` from n=200 to n=400.
fn live_within(program: &str, cap200: u64, growth: u64) {
    let (s, so) = live(program, 200);
    let (l, lo) = live(program, 400);
    eprintln!("{program}: n=200 live={s} (cap {cap200}); n=400 live={l}; growth {} (cap {growth})", l as i64 - s as i64);
    for (n, out) in [(200, &so), (400, &lo)] {
        assert_eq!(interp(&scratch().join(format!("{program}_{n}.cm"))), *out, "{program} n={n}: interpreter and C differ");
    }
    assert!(s <= cap200, "{program}: {s} live blocks at n=200, above {cap200}");
    assert!(l as i64 - s as i64 <= growth as i64, "{program}: live blocks grow by {} from n=200 to n=400, above {growth}", l as i64 - s as i64);
}

// san_: c589_01 to c589_08 fail on the base (heap-use-after-free; c589_04 a double free).

#[test]
fn san_c589_01_option_loop() {
    clean_under_asan("c589_01_option_loop");
}

#[test]
fn san_c589_02_print_form() {
    clean_under_asan("c589_02_print_form");
}

#[test]
fn san_c589_03_result_err() {
    clean_under_asan("c589_03_result_err");
}

#[test]
fn san_c589_04_option_option() {
    clean_under_asan("c589_04_option_option");
}

#[test]
fn san_c589_05_option_record() {
    clean_under_asan("c589_05_option_record");
}

#[test]
fn san_c589_06_exits() {
    clean_under_asan("c589_06_exits");
}

#[test]
fn san_c589_07_two_slots() {
    clean_under_asan("c589_07_two_slots");
}

#[test]
fn san_c589_08_riverflow_cancel() {
    clean_under_asan("c589_08_riverflow_cancel");
}

// heap_: the debug-heap build of each program.

#[test]
fn heap_c589_01_option_loop() {
    clean_under_debug_heap("c589_01_option_loop");
}

#[test]
fn heap_c589_02_print_form() {
    clean_under_debug_heap("c589_02_print_form");
}

#[test]
fn heap_c589_03_result_err() {
    clean_under_debug_heap("c589_03_result_err");
}

#[test]
fn heap_c589_04_option_option() {
    clean_under_debug_heap("c589_04_option_option");
}

#[test]
fn heap_c589_05_option_record() {
    clean_under_debug_heap("c589_05_option_record");
}

#[test]
fn heap_c589_06_exits() {
    clean_under_debug_heap("c589_06_exits");
}

#[test]
fn heap_c589_07_two_slots() {
    clean_under_debug_heap("c589_07_two_slots");
}

#[test]
fn heap_c589_08_riverflow_cancel() {
    clean_under_debug_heap("c589_08_riverflow_cancel");
}

// live_: the typed twins leave 6 at n=200 and 400. A late slot of `main` adds at most 1 and no growth; a late slot of a function that each
// round calls once adds at most 200 at n=200 and 200 of growth (B-1530). Base (cd6b86e9a): 7/7, 7/7, 7/7, a double free (c589_04), 7/7,
// 236/466 and 8/8 at n=200/400.

#[test]
fn live_c589_01_option_loop() {
    live_within("c589_01_option_loop", 6 + 1, 0);
}

#[test]
fn live_c589_02_print_form() {
    live_within("c589_02_print_form", 6 + 1, 0);
}

#[test]
fn live_c589_03_result_err() {
    live_within("c589_03_result_err", 6 + 1, 0);
}

#[test]
fn live_c589_04_option_option() {
    live_within("c589_04_option_option", 6 + 1, 0);
}

#[test]
fn live_c589_05_option_record() {
    live_within("c589_05_option_record", 6 + 1, 0);
}

#[test]
fn live_c589_06_exits() {
    // Two late slots, one in each of two functions that each round calls once.
    live_within("c589_06_exits", 6 + 2 * 200, 2 * 200);
}

#[test]
fn live_c589_07_two_slots() {
    // Two late slots of `main`.
    live_within("c589_07_two_slots", 6 + 2, 0);
}

// flow_: the riverflow. One late slot in `worker`, which each round calls twice (one joined, one cancelled at its suspension inside the
// reading statement). Base (cd6b86e9a): 406/806, with a heap-use-after-free. A drop that misses the read's release adds one block a round.

#[test]
fn flow_c589_08_riverflow_cancel_live() {
    live_within("c589_08_riverflow_cancel", 6 + 2 * 200, 2 * 200);
}

/// The lines of the emitted C that belong to the program (not to the runtime text the emitter pastes before it): the first `#line`
/// directive that names the program's .cm file starts the program's own functions.
fn program_part(c_text: &str, stem: &str) -> String {
    let start = c_text.lines().position(|l| l.starts_with("#line ") && l.contains(stem)).expect("a #line directive that names the program");
    c_text.lines().skip(start).collect::<Vec<_>>().join("\n")
}

/// The lines of `text` that carry a counted-value operation (retain, release, pin or a record's `csg_` glue).
fn counted_ops(text: &str) -> Vec<String> {
    text.lines().filter(|l| l.contains("retain") || l.contains("release") || l.contains("rt_str_pin") || l.contains("csg_")).map(|l| l.to_string()).collect()
}

/// C2: the program part of the C keeps the base's counted-value operations and line count (`#line` lines included: a marker that resolves to
/// nothing leaves no line).
fn pin_as_base(program: &str, base_lines: usize, base_ops: &[&str]) {
    let (_, c) = emit(program, 200);
    let text = fs::read_to_string(&c).expect("read the emitted C");
    let mine = program_part(&text, program);
    assert!(!mine.contains("/*CS"), "{program}: a marker is left in the C");
    let ops = counted_ops(&mine);
    assert_eq!(ops, base_ops, "{program}: the counted-value operations differ from the base's");
    assert_eq!(mine.lines().count(), base_lines, "{program}: the program part's line count differs from the base's");
}

#[test]
fn pin_c589_p1_typed_twin() {
    pin_as_base("c589_p1_typed_twin", P1_LINES, P1_OPS);
}

#[test]
fn pin_c589_p2_read_after_typing() {
    pin_as_base("c589_p2_read_after_typing", P2_LINES, P2_OPS);
}

#[test]
fn pin_c589_p3_option_int() {
    pin_as_base("c589_p3_option_int", P3_LINES, P3_OPS);
}

#[test]
fn pin_c589_p4_pure_reads() {
    pin_as_base("c589_p4_pure_reads", P4_LINES, P4_OPS);
    // B-1530: c589_p4_pure_reads now releases its late slots on reassignment and scope exit (flat at 6 live blocks, matching its typed twin).
    live_within("c589_p4_pure_reads", 6, 0);
}

#[test]
fn pin_c589_c1_no_late_slot() {
    pin_as_base("c589_c1_no_late_slot", C1_LINES, C1_OPS);
}

// The base's numbers (commit cd6b86e9a, binary 67512a589742), for the C that this file's `emit` writes under scratch/leak_589/pin/.
// B-1530 updated P2 and P4 to include the late-slot `SetVar` and scope-end releases (pure reads in P4 still emit zero retains).
const P1_LINES: usize = 312;
const P1_OPS: &[&str] = &[
    "if ((*v1).tag == 1) { rt_str_release_slot(&(*v1).some); }",
    "rt_str_release_slot(&t4);",
    "rt_str_release_slot(&t10);",
    "if (t14.tag == 1) { rt_str_retain(t14.some); }",
    "if (t14.tag == 1) { rt_str_release_slot(&t14.some); }",
    "if (v8.tag == 1) { rt_str_release_slot(&v8.some); }",
];
const P2_LINES: usize = 330;
const P2_OPS: &[&str] = &[
    "if ((*v1).tag == 1) { rt_str_release_slot(&(*v1).some); }",
    "rt_str_release_slot(&t4);",
    "rt_str_release_slot(&t10);",
    "if (v8.tag == 1) { rt_str_release_slot(&v8.some); }",
    "if (t17.tag == 1) { rt_str_retain(t17.some); }",
    "if (t17.tag == 1) { rt_str_release_slot(&t17.some); }",
    "if (v8.tag == 1) { rt_str_release_slot(&v8.some); }",
];
const P3_LINES: usize = 280;
const P3_OPS: &[&str] = &[];
const P4_LINES: usize = 434;
const P4_OPS: &[&str] = &[
    "rt_str_release_slot(&t10);",
    "rt_str_release_slot(&t10);",
    "if (v8.tag == 1) { rt_str_release_slot(&v8.some); }",
    "rt_str_release_slot(&t26);",
    "if (v11.tag == 0) { rt_str_release_slot(&v11.u.ok); }",
    "rt_str_release_slot(&t32);",
    "if (v11.tag == 0) { rt_str_release_slot(&v11.u.ok); }",
    "if (v8.tag == 1) { rt_str_release_slot(&v8.some); }",
];
const C1_LINES: usize = 318;
const C1_OPS: &[&str] = &[
    "if ((*v1).tag == 1) { rt_str_release_slot(&(*v1).some); }",
    "rt_str_release_slot(&t4);",
    "rt_str_release_slot(&t10);",
    "if (t15.tag == 1) { rt_str_retain(t15.some); }",
    "if (t15.tag == 1) { rt_str_release_slot(&t15.some); }",
    "if (v9.tag == 1) { rt_str_release_slot(&v9.some); }",
];

fn flat_inline_589(tag: &str, source: &str) {
    let dir = scratch();
    let run_at = |n: u32| -> (u64, String, PathBuf, PathBuf) {
        let prog = dir.join(format!("{tag}_{n}.cm"));
        fs::write(&prog, source.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write inline");
        let c = dir.join(format!("{tag}_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let plain = Command::new(&bin).output().expect("run");
        assert!(plain.status.success(), "{tag} at n={n} failed: {}", String::from_utf8_lossy(&plain.stderr));
        let traced = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run traced");
        assert!(traced.status.success());
        let err = String::from_utf8_lossy(&traced.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number");
        (lv, String::from_utf8_lossy(&plain.stdout).to_string(), prog, c)
    };
    let (s, so, prog200, c200) = run_at(200);
    let (l, lo, prog400, _) = run_at(400);
    eprintln!("{tag}: n=200 live={s}; n=400 live={l}");
    assert_eq!(interp(&prog200), so, "{tag} n=200: interpreter and C differ");
    assert_eq!(interp(&prog400), lo, "{tag} n=400: interpreter and C differ");
    assert_eq!(s, l, "{tag}: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    assert_eq!(s, 6, "{tag}: expected flat 6 live blocks, got {s}");
    let want = interp(&prog200);
    for opt in ["-O0", "-O2"] {
        let bin = build(&c200, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run san");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{tag} {opt}: sanitizer report: {err}");
        assert_eq!(want, String::from_utf8_lossy(&out.stdout), "{tag} {opt}: interpreter and C differ");
    }
}

#[test]
fn b1530_late_var_option_str_loop_is_flat() {
    let src = r#"
fn sets(o: var Option[Str], i: Int): Int { o = Some(int_str(i) + "zz"); i }
fn so(a: Option[Str], k: Int): Int { match a { Some(s) => len(s + "!") + k, None => k } }
fn per_round(i: Int): Int {
    var y = None;
    let a = y;
    let t = so(a, sets(y, i));
    var r = Err(IoError::NotFound);
    r = Ok(int_str(i) + "ok");
    let u = match r { Ok(s) => len(s), Err(_) => 0 };
    y = Some(int_str(i) + "last");
    t + u + match y { Some(s) => len(s), None => 0 }
}
pub fn main() {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        tot = tot + per_round(i);
        i = i + 1;
    }
    print(tot)
}
"#;
    flat_inline_589("b1530_opt_str", src);
}

#[test]
fn b1530_late_var_own_and_try_are_flat() {
    let src = r#"
fn sets(o: var Option[Str], i: Int): Int { o = Some(int_str(i) + "zz"); i }
fn so(a: Option[Str], k: Int): Int { match a { Some(s) => len(s + "!") + k, None => k } }
fn fallible(i: Int): Result[IoError, Int] {
    if i % 3 == 0 { Err(IoError::NotFound) } else { Ok(i) }
}
fn step_try(i: Int): Result[IoError, Int] {
    var o = None;
    o = Some(int_str(i) + "tr");
    let k = so(own(o), sets(o, i)) + fallible(i)?;
    Ok(k)
}
pub fn main() {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        match step_try(i) { Ok(v) => { tot = tot + v; }, Err(_) => { tot = tot + 1; } }
        i = i + 1;
    }
    print(tot)
}
"#;
    flat_inline_589("b1530_own_try", src);
}
