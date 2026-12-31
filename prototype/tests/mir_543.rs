//! Lane 543: a `match` or `is` on a `borrow` value binds its whole binder as a retained copy in the MIR, and the checker no longer refuses
//! (Shape R of lane 507's fix round 507b) a read binder that leaves its arm.
//!
//! `verify_` (c543_01 to c543_09, the shapes the MIR verifier refused once the checker let them through): `--mir-stats` reports
//! `verify_errors=0` and `--run-mir` at CAIMAN_MIR_OPT 0 and 1 prints the interpreter's stdout. `lift_` (c543_12 to c543_24, the shapes
//! lane 507 refuses with E0115 although every engine runs them): accepted, verified, and the same equality. `pin_` (c543_10, c543_11 and
//! the loop control) pass on the base and on the head. `live_` (c543_06 and leak543_01 against leak543_00): the AST C live blocks at exit
//! are equal for n=200 and n=400 and equal to the control's. `san_`: every c543 and leak543 program built from `--emit-c` with
//! `-fsanitize=address,undefined` at -O0 and -O2 with leak detection, run, and compared with the interpreter's stdout.
//!
//! Generated files go to `scratch/mir_543/` (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/mir_543");
    fs::create_dir_all(&dir).expect("create scratch/mir_543");
    dir
}

/// The one program whose file name starts with `prefix` (`c543_07` finds `c543_07_join_as_read_argument.cm`).
fn program(prefix: &str) -> PathBuf {
    let dir = proto().join("tests/programs");
    let mut hits: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("programs directory")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "cm") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&format!("{prefix}_"))))
        .collect();
    hits.sort();
    assert_eq!(hits.len(), 1, "exactly one program starts with {prefix}_: {hits:?}");
    hits.remove(0)
}

fn all_programs() -> Vec<PathBuf> {
    let dir = proto().join("tests/programs");
    let mut v: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("programs directory")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "cm") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("c543_") || n.to_string_lossy().starts_with("leak543_")))
        .collect();
    v.sort();
    v
}

fn run(args: &[&str], file: &PathBuf, opt: Option<&str>) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT");
    if let Some(o) = opt {
        c.env("CAIMAN_MIR_OPT", o);
    }
    c.args(args).arg(file).output().expect("run caiman-proto")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn err(o: &Output) -> String {
    let s = String::from_utf8_lossy(&o.stderr).to_string();
    s.chars().take(600).collect()
}

/// The interpreter prints `expect` (the checker accepts the program), `--mir-stats` reports no verifier error and `--run-mir` at OPT 0 and
/// 1 prints the same.
fn engines(prefix: &str, expect: &str) {
    let f = program(prefix);
    let name = f.file_name().expect("name").to_string_lossy().to_string();
    let i = run(&[], &f, None);
    assert!(i.status.success(), "{name} [interpreter]: status {:?}: {}", i.status.code(), err(&i));
    assert_eq!(out(&i).trim(), expect, "{name} [interpreter]");
    let s = run(&["--mir-stats"], &f, None);
    let text = format!("{}{}", out(&s), String::from_utf8_lossy(&s.stderr));
    assert!(s.status.success() && text.contains("verify_errors=0"), "{name} [--mir-stats]: status {:?}: {}", s.status.code(), text.chars().take(600).collect::<String>());
    for opt in ["0", "1"] {
        let m = run(&["--run-mir"], &f, Some(opt));
        assert!(m.status.success(), "{name} [--run-mir OPT {opt}]: status {:?}: {}", m.status.code(), err(&m));
        assert_eq!(out(&m), out(&i), "{name} [--run-mir OPT {opt}] differs from the interpreter's");
    }
}

/// `--emit-c` accepts the program (the checker's verdict) and the engines agree.
fn lifted(prefix: &str, expect: &str) {
    let f = program(prefix);
    let name = f.file_name().expect("name").to_string_lossy().to_string();
    let c = scratch().join(format!("lift_{name}.c"));
    let e = Command::new(BIN).arg("--emit-c").arg(&f).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(e.status.success(), "{name} [--emit-c]: status {:?}: {}", e.status.code(), err(&e));
    let _ = fs::remove_file(&c);
    engines(prefix, expect);
}

// ---- verify_ (C1): the shapes the MIR verifier refuses once the checker lets them through ----
#[test]
fn verify_01_join_of_a_payload_and_the_whole_binder() {
    engines("c543_01", "4 5 7");
}
#[test]
fn verify_02_read_self_returns_a_payload_or_itself() {
    engines("c543_02", "4 5 7");
}
#[test]
fn verify_03_nested_match_on_the_whole_binder() {
    engines("c543_03", "3 5 7");
}
#[test]
fn verify_04_is_binder_and_else_matching_the_whole_value() {
    engines("c543_04", "3 5 7");
}
#[test]
fn verify_05_str_payload_enum_wrapped_and_joined() {
    engines("c543_05", "5five 3 5five");
}
#[test]
fn verify_06_loop_with_the_join() {
    engines("c543_06", "20900");
}
#[test]
fn verify_07_join_as_a_read_argument() {
    engines("c543_07", "3 5 7");
}
#[test]
fn verify_08_a_child_returned_twice() {
    engines("c543_08", "4 10 7");
}
#[test]
fn verify_09_a_let_that_copies_the_join() {
    engines("c543_09", "6 10 7");
}

// ---- lift_ (C2): the shapes lane 507 refuses with E0115 and every engine runs ----
#[test]
fn lift_12_own_of_both_binders() {
    lifted("c543_12", "4 5 7");
}
#[test]
fn lift_13_a_payload_to_a_by_value_function() {
    lifted("c543_13", "3 0 7");
}
#[test]
fn lift_14_a_payload_in_a_struct_literal() {
    lifted("c543_14", "3 0 7");
}
#[test]
fn lift_15_the_whole_binder_to_a_by_value_function() {
    lifted("c543_15", "7 5 7");
}
#[test]
fn lift_16_a_payload_assigned_to_a_var() {
    lifted("c543_16", "3 0 7");
}
#[test]
fn lift_17_the_payload_as_the_only_arm_value() {
    lifted("c543_17", "3 5 7");
}
#[test]
fn lift_18_the_whole_binder_as_the_only_arm_value() {
    lifted("c543_18", "7 5 7");
}
#[test]
fn lift_19_a_payload_in_a_variant_field() {
    lifted("c543_19", "13 0 7");
}
#[test]
fn lift_20_is_not_and_a_return() {
    lifted("c543_20", "3 0 7");
}
#[test]
fn lift_21_the_whole_binder_kept_by_a_let_and_returned() {
    lifted("c543_21", "7 5 7");
}
#[test]
fn lift_22_an_if_of_two_binders_under_a_loop() {
    lifted("c543_22", "18 25 7");
}
#[test]
fn lift_23_own_in_a_let() {
    lifted("c543_23", "3 5 7");
}
#[test]
fn lift_24_a_type_arm_binder_of_a_read_dyn_returned() {
    lifted("c543_24", "2 0 2");
}

// ---- pin_ (C2): pass on the base and on the head ----
#[test]
fn pin_10_the_whole_binder_matched_and_read_again() {
    engines("c543_10", "10 10 7");
}
#[test]
fn pin_11_a_payload_matched_and_read_again() {
    engines("c543_11", "4 5 7");
}

/// Runs the program at `src` with its loop count set to `n` through AST C (`gcc -O2 -Wall -Werror`, CAIMAN_TRACE=on, CAIMAN_STATS=1);
/// returns stdout and the live blocks at exit.
fn live_run(tag: &str, src: &PathBuf, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line", src.display(), COUNT_LINE);
    let name = src.file_stem().expect("stem").to_string_lossy().to_string();
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "{name}: --emit-c failed: {}", err(&emit));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "{name}: gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let o = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(o.status.success(), "{name} at n={n} failed: {}", err(&o));
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = (fs::remove_file(&prog), fs::remove_file(&c), fs::remove_file(&bin));
    // CAIMAN_TRACE=on wraps every printed line as `step N: riverflow 0 prints: <line>`; keep the printed lines.
    let printed: String = String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|l| format!("{l}\n")).collect();
    (printed, live.parse().expect("live is a number"))
}

/// The interpreter's stdout with the loop count set to `n`.
fn interp_at(tag: &str, src: &PathBuf, n: u32) -> String {
    let text = fs::read_to_string(src).expect("read the program");
    let name = src.file_stem().expect("stem").to_string_lossy().to_string();
    let prog = scratch().join(format!("{tag}__{name}_{n}_interp.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let o = run(&[], &prog, None);
    let _ = fs::remove_file(&prog);
    assert!(o.status.success(), "{name} at n={n} [interpreter]: {}", err(&o));
    out(&o)
}

/// `name` prints the interpreter's line and leaves the control's live blocks at n=200 and n=400.
fn live_against_control(tag: &str, name: &str, control: &str) {
    let (src, ctl) = (program(name), program(control));
    let (s200, l200) = live_run(tag, &src, 200);
    let (s400, l400) = live_run(tag, &src, 400);
    let (_, c200) = live_run(tag, &ctl, 200);
    let (_, c400) = live_run(tag, &ctl, 400);
    eprintln!("{name}: n=200 live={l200}; n=400 live={l400}; control {control}: n=200 live={c200}; n=400 live={c400}");
    assert_eq!(s200, interp_at(tag, &src, 200), "{name} n=200: C stdout differs from the interpreter's");
    assert_eq!(s400, interp_at(tag, &src, 400), "{name} n=400: C stdout differs from the interpreter's");
    assert_ne!(s200, s400, "the two runs must differ in their count");
    assert_eq!(l200, l400, "{name}: live blocks grew with the iteration count (n=200: {l200}, n=400: {l400})");
    assert_eq!((l200, l400), (c200, c400), "{name}: live blocks differ from the control {control}");
}

#[test]
fn pin_control_loop_leaves_six_live_blocks_at_both_sizes() {
    let ctl = program("leak543_00");
    let (s200, l200) = live_run("pin_control", &ctl, 200);
    let (s400, l400) = live_run("pin_control", &ctl, 400);
    assert_eq!((s200.trim(), s400.trim()), ("20500", "81000"));
    assert_eq!((l200, l400), (6, 6), "the control's live blocks (provenance: gcc -O2, CAIMAN_TRACE=on, CAIMAN_STATS=1)");
}

// ---- live_ (C3) ----
#[test]
fn live_c543_06_loop_matches_the_control() {
    live_against_control("live_c543_06", "c543_06", "leak543_00");
}
#[test]
fn live_leak543_01_held_and_viakeep_match_the_control() {
    live_against_control("live_leak543_01", "leak543_01", "leak543_00");
}

// ---- san_ (C3) ----
fn sanitized(prefix: &str, opt: &str) {
    let src = program(prefix);
    let name = src.file_stem().expect("stem").to_string_lossy().to_string();
    let dir = scratch();
    let interp = run(&[], &src, None);
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", err(&interp));
    let tag = format!("san_{}{}", prefix, opt.trim_start_matches('-'));
    let c = dir.join(format!("{tag}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "{name}: --emit-c failed: {}", err(&emit));
    let bin = dir.join(&tag);
    let cc = Command::new("gcc").args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "{name}: gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let o = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    let _ = (fs::remove_file(&c), fs::remove_file(&bin));
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(out(&o), out(&interp), "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}", o.status.code(), &stderr[..stderr.len().min(500)]);
    assert!(o.status.success(), "{name} {opt}: exit {:?}", o.status.code());
}

macro_rules! san {
    ($($f:ident $p:literal;)*) => { $(
        #[test]
        fn $f() {
            sanitized($p, "-O0");
            sanitized($p, "-O2");
        }
    )* };
}

san! {
    san_c543_01 "c543_01"; san_c543_02 "c543_02"; san_c543_03 "c543_03"; san_c543_04 "c543_04"; san_c543_05 "c543_05"; san_c543_06 "c543_06";
    san_c543_07 "c543_07"; san_c543_08 "c543_08"; san_c543_09 "c543_09"; san_c543_10 "c543_10"; san_c543_11 "c543_11"; san_c543_12 "c543_12";
    san_c543_13 "c543_13"; san_c543_14 "c543_14"; san_c543_15 "c543_15"; san_c543_16 "c543_16"; san_c543_17 "c543_17"; san_c543_18 "c543_18";
    san_c543_19 "c543_19"; san_c543_20 "c543_20"; san_c543_21 "c543_21"; san_c543_22 "c543_22"; san_c543_23 "c543_23"; san_c543_24 "c543_24";
    san_leak543_00 "leak543_00"; san_leak543_01 "leak543_01";
}

#[test]
fn san_covers_every_program_of_the_lane() {
    // 24 c543 programs and 2 leak543 programs; a program added without a `san_` function fails here.
    assert_eq!(all_programs().len(), 26, "{:?}", all_programs());
}
