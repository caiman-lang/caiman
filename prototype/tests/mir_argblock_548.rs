//! Lane 548 (the MIR C emitter and a block argument that a `borrow`-returning callee's result points into).
//!
//! `keepR({ let r = R { .. }; r })` with `fn keepR(r: borrow R): borrow[r] R { r }` hands the callee a value that a block made. The AST
//! emitter keeps that value (lane 510, cgen.rs `call`), because the result points into it. The MIR emitter freed the temp right after
//! the call (`free_moved` in cgen_mir.rs) and the caller then read the result: a heap-use-after-free in `rt_bytes_get`.
//!
//! `argblock_` tests: each program prints the interpreter's bytes under `--run-mir` (both MIR levels), under the AST C, and under
//! `--emit-c --from-mir` at CAIMAN_MIR_OPT 0 and 1 compiled at gcc -O0 and -O2 with AddressSanitizer and UBSan (no report, exit 0);
//! `--mir-stats` says `verify_errors=0`. The loop programs (`l0*.cm`) also keep their live blocks (gcc -O2, CAIMAN_TRACE=on,
//! CAIMAN_STATS=1, the method of leak_486.rs) at or below the AST C's at n=200 and n=400 (the AST C leaks one block per call, lane 510
//! FINDING 3). `pin_` tests: a value the result does NOT point into is still freed after the call (live blocks equal to a control, equal at
//! n=200 and n=400); they pass on the base and on the head.
//!
//! Generated files go to `scratch/mir_argblock_548/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = prototype().join("../scratch/mir_argblock_548");
    fs::create_dir_all(&dir).expect("create scratch/mir_argblock_548");
    dir
}

/// A program of this lane (`tests/mir_argblock_548/NAME.cm`).
fn prog(name: &str) -> PathBuf {
    prototype().join("tests/mir_argblock_548").join(format!("{name}.cm"))
}

/// A program of the corpus (`tests/programs/NAME.cm`).
fn corpus(name: &str) -> PathBuf {
    prototype().join("tests/programs").join(format!("{name}.cm"))
}

fn caiman() -> Command {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env("CAIMAN_STD_ROOT", prototype().join("../std"));
    c
}

fn text(o: &[u8]) -> String {
    String::from_utf8_lossy(o).to_string()
}

fn interp(src: &Path) -> String {
    let r = caiman().arg(src).output().expect("run the interpreter");
    assert!(r.status.success(), "{}: the interpreter failed: {}", src.display(), text(&r.stderr));
    text(&r.stdout)
}

/// Emits the C of `src`: the AST emitter's (`level` None) or the MIR emitter's at CAIMAN_MIR_OPT `level`.
fn emit(src: &Path, tag: &str, level: Option<u8>, trace: bool) -> PathBuf {
    let stem = src.file_stem().unwrap().to_string_lossy().to_string();
    let c = scratch().join(format!("{tag}__{stem}_{}.c", level.map_or("ast".to_string(), |l| format!("mir{l}"))));
    let mut cmd = caiman();
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    cmd.arg("--emit-c");
    if let Some(l) = level {
        cmd.arg("--from-mir").env("CAIMAN_MIR_OPT", l.to_string());
    }
    let r = cmd.arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(r.status.success(), "{} --emit-c (level {:?}) failed: {}", src.display(), level, text(&r.stderr));
    c
}

fn gcc(c: &Path, args: &[&str]) -> PathBuf {
    let bin = c.with_extension("");
    let bin = PathBuf::from(format!("{}_{}", bin.display(), args.iter().filter(|a| a.starts_with("-O") || a.starts_with("-fsan")).map(|a| a.trim_start_matches('-').replace(['=', ','], "")).collect::<Vec<_>>().join("_")));
    let cc = Command::new("gcc").args(args).arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed on {}: {}", c.display(), text(&cc.stderr));
    bin
}

fn sanitized_build(c: &Path, opt: &str) -> PathBuf {
    gcc(c, &[opt, "-g", "-DRT_FRAME_POISON", "-Wall", "-Werror", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"])
}

fn run_san(bin: &Path) -> Output {
    Command::new(bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program")
}

/// The program's C stdout under the sanitizers: no report, exit 0, stdout equal to `expected`.
fn check_san(what: &str, o: &Output, expected: &str) {
    let stderr = text(&o.stderr);
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{what}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(text(&o.stdout), expected, "{what}: C stdout differs from the interpreter's (exit {:?}): {}", o.status.code(), &stderr[..stderr.len().min(500)]);
    assert!(o.status.success(), "{what}: exit {:?}: {}", o.status.code(), &stderr[..stderr.len().min(500)]);
}

/// The whole table of C1 for one program: interpreter == `expected`; `--run-mir` at both levels equal; `--mir-stats` verify_errors=0 at both
/// levels; the AST C (gcc -O0, sanitizers) equal; the MIR C at CAIMAN_MIR_OPT 0 and 1, gcc -O0 and -O2, sanitizers, equal.
fn argblock_at(tag: &str, src: &Path, expected: &str) {
    assert_eq!(interp(src), expected, "{tag}: the interpreter prints other bytes than the test expects");
    for level in ["0", "1"] {
        let r = caiman().env("CAIMAN_MIR_OPT", level).arg("--run-mir").arg(src).output().expect("run --run-mir");
        assert!(r.status.success(), "{tag}: --run-mir (level {level}) failed: {}", text(&r.stderr));
        assert_eq!(text(&r.stdout), expected, "{tag}: --run-mir (level {level})");
        let st = caiman().env("CAIMAN_MIR_OPT", level).arg("--mir-stats").arg(src).output().expect("run --mir-stats");
        let line = text(&st.stdout);
        assert!(line.contains("verify_errors=0"), "{tag}: --mir-stats (level {level}): {line}");
    }
    let ast = emit(src, tag, None, false);
    check_san(&format!("{tag} [AST C -O0]"), &run_san(&sanitized_build(&ast, "-O0")), expected);
    for level in [0u8, 1] {
        let c = emit(src, tag, Some(level), false);
        for opt in ["-O0", "-O2"] {
            check_san(&format!("{tag} [MIR C, CAIMAN_MIR_OPT={level}, {opt}]"), &run_san(&sanitized_build(&c, opt)), expected);
        }
    }
}

fn argblock(name: &str, expected: &str) {
    argblock_at(&format!("argblock_{name}"), &prog(name), expected);
}

// ---- argblock_: a value a block, `if` or `match` made, kept while the result points into it ----

#[test]
fn argblock_c510_16_block_record() {
    argblock_at("argblock_c510_16", &corpus("c510_16_argblock_borrow_return_record"), "3\n3\n");
}

#[test]
fn argblock_c510_17_if_and_match() {
    argblock_at("argblock_c510_17", &corpus("c510_17_argblock_borrow_return_if_match"), "3\n3\n3\n");
}

#[test]
fn argblock_a01_field_of_the_kept_record() {
    argblock("a01_field", "6\n");
}

#[test]
fn argblock_a02_nested_block() {
    argblock("a02_nested", "5\n12\n");
}

#[test]
fn argblock_a03_record_with_a_result_field() {
    argblock("a03_result", "1\n3\n");
}

#[test]
fn argblock_a04_record_with_an_option_field() {
    argblock("a04_option", "2\n4\n");
}

#[test]
fn argblock_a05_nested_record() {
    argblock("a05_nested_record", "3\n3\n");
}

#[test]
fn argblock_a06_two_block_arguments_the_block_of_b_is_kept() {
    argblock("a06_pick", "5\n3\n");
}

#[test]
fn argblock_a07_if_and_match_with_an_option_record() {
    argblock("a07_if_match_option", "5\n5\n4\n");
}

#[test]
fn argblock_a08_if_and_match_with_a_result_record() {
    argblock("a08_if_match_result", "4\n4\n3\n");
}

// ---- live blocks (gcc -O2, CAIMAN_TRACE=on, CAIMAN_STATS=1) ----

/// Runs the loop program `name` with its count set to `n`, as the C of the AST emitter (`level` None) or of the MIR emitter at `level`;
/// returns the stdout and the live blocks at exit.
fn live(tag: &str, name: &str, n: u32, level: Option<u8>) -> (String, u64) {
    let text0 = fs::read_to_string(prog(name)).expect("read the program");
    assert!(text0.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line");
    let dir = scratch();
    let src = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&src, text0.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = emit(&src, tag, level, true);
    let bin = dir.join(format!("{tag}__{name}_{n}_{}", level.map_or("ast".to_string(), |l| format!("mir{l}"))));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} (level {level:?}) failed: {}", text(&out.stderr));
    let stderr = text(&out.stderr);
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let n_live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let want = interp(&src);
    // CAIMAN_TRACE=on turns stdout into the step trace; the printed value is on its `prints:` line.
    let shown = text(&out.stdout);
    assert!(shown.contains(&format!("prints: {}", want.trim())), "{name} at n={n} (level {level:?}): the C run does not print the interpreter's {want:?}: {shown}");
    (text(&out.stdout), n_live.parse().expect("live is a number"))
}

/// A kept shape in a loop: the MIR C's stdout is the interpreter's (checked in `live`), its live blocks at n=200 and n=400 are at most the
/// AST C's at the same n, at both MIR levels; the sanitized runs at n=200 are clean.
fn kept_loop(tag: &str, name: &str) {
    for n in [200u32, 400] {
        let (_, ast) = live(tag, name, n, None);
        for level in [0u8, 1] {
            let (_, mir) = live(tag, name, n, Some(level));
            eprintln!("{name}: n={n} AST live={ast}; MIR level {level} live={mir}");
            assert!(mir <= ast, "{name} n={n} level {level}: MIR C live blocks {mir} exceed the AST C's {ast}");
        }
    }
    let src = prog(name);
    let want = interp(&src);
    for level in [0u8, 1] {
        let c = emit(&src, tag, Some(level), false);
        for opt in ["-O0", "-O2"] {
            check_san(&format!("{tag} [MIR C, level {level}, {opt}]"), &run_san(&sanitized_build(&c, opt)), &want);
        }
    }
}

#[test]
fn argblock_loop_l01_block_record() {
    kept_loop("argblock_loop_l01", "l01_record_loop");
}

#[test]
fn argblock_loop_l02_if() {
    kept_loop("argblock_loop_l02", "l02_if_loop");
}

#[test]
fn argblock_loop_l03_match() {
    kept_loop("argblock_loop_l03", "l03_match_loop");
}

#[test]
fn argblock_loop_l04_pick_the_block_of_b() {
    kept_loop("argblock_loop_l04", "l04_pick_b_loop");
}

/// A pin: the MIR C's live blocks of `name` equal each other at n=200 and n=400, at both levels, and equal the control's.
fn pin_equal_to_control(tag: &str, name: &str, control: &str) {
    for level in [0u8, 1] {
        let (_, small) = live(tag, name, 200, Some(level));
        let (_, large) = live(tag, name, 400, Some(level));
        let (_, ctl_small) = live(tag, control, 200, Some(level));
        let (_, ctl_large) = live(tag, control, 400, Some(level));
        eprintln!("{name} level {level}: n=200 live={small}; n=400 live={large}; control {control}: {ctl_small}, {ctl_large}");
        assert_eq!(small, large, "{name} level {level}: live blocks grew with the count ({small} at 200, {large} at 400)");
        assert_eq!((small, large), (ctl_small, ctl_large), "{name} level {level}: live blocks differ from the control {control}");
    }
}

#[test]
fn pin_a_block_for_the_parameter_the_result_does_not_borrow_is_freed() {
    pin_equal_to_control("pin_pick_a", "p01_pick_a_block_loop", "p01c_pick_control");
}

#[test]
fn pin_a_block_argument_to_a_callee_returning_an_int_is_freed() {
    pin_equal_to_control("pin_owned_callee", "p02_owned_callee_loop", "p02c_owned_callee_control");
}

#[test]
fn pin_a_named_local_passed_to_a_borrow_returning_callee_is_freed_at_its_scope_end() {
    pin_equal_to_control("pin_named_local", "p03_named_local_loop", "p03c_named_local_control");
}

#[test]
fn pin_the_ast_c_keeps_one_block_per_call_of_the_kept_shapes() {
    for name in ["l01_record_loop", "l02_if_loop", "l04_pick_b_loop"] {
        let (_, small) = live("pin_ast", name, 200, None);
        let (_, large) = live("pin_ast", name, 400, None);
        eprintln!("{name}: AST C live n=200 {small}, n=400 {large}");
        assert_eq!((small, large), (6, 6), "{name}: B-1886 fixed AST C borrow-returning callee temporaries to flat 6/6 (got {small} at 200, {large} at 400)");
    }
}
