//! Lane 510 leak and sanitizer checks (B-1346, B-1347, B-1350; lane 318 FINDINGS 1, 2 and 5; lane 318v FINDINGS 1 and 2): the leak_486.rs
//! method at n=200 and n=400, with a control.
//!
//! A tag test of a block, `if` or `match` that binds a `borrow` alias of a node and yields a field of it must not free the owner's field
//! (`alias_`). A block, `if` or `match` that yields a value it made (a local `Result` or record, a field of a node bound inside) into a
//! `borrow` argument frees that value once after the call (`argblock_`). The `pin_` tests pass on the base and on the head.
//! Each loop program `tests/programs/leak510_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its
//! live blocks at exit must be equal for the two counts and equal to its control's. The sanitizer functions build the C of the `c510_*`
//! and `leak510_*` programs with `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare stdout with the
//! interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_510/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_510");
    fs::create_dir_all(&dir).expect("create scratch/leak_510");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Emits `prog` as C, builds it with `gcc -O2 -Wall -Werror`, runs it with `CAIMAN_STATS=1`; returns stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (a shared control)
/// never write or run the same file in parallel (443a B1 and B4).
fn build_run(prog: &Path, tag: &str, stem: &str) -> (String, u64) {
    let dir = scratch();
    let c = dir.join(format!("{tag}__{stem}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{stem}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{stem} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = fs::remove_file(&bin);
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The values the program printed, one per line, from a run with `CAIMAN_TRACE=on` (which wraps each printed line in a `step` line).
fn printed(trace_out: &str) -> String {
    trace_out.lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|v| format!("{v}\n")).collect()
}

/// Runs the loop program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let prog = scratch().join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    build_run(&prog, tag, &format!("{name}_{n}"))
}

/// The interpreter's stdout for `src` (the reference every C run is compared with).
fn interp(src: &Path) -> String {
    let out = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(out.status.success(), "{}: the interpreter failed: {}", src.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the control's; the outputs equal the interpreter's.
fn check(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(printed(&out_small), interp(&program(name)), "{name}: C output at n=200 differs from the interpreter's");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// A pin: the loop program has `want` live blocks at both counts and the interpreter's output.
fn pin_live(tag: &str, name: &str, want: u64) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (_, live_large) = run(&program(name), tag, name, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}");
    assert_eq!(printed(&out_small), interp(&program(name)), "{name}: C output differs from the interpreter's");
    assert_eq!((live_small, live_large), (want, want), "{name}: live blocks at n=200 and n=400");
}

/// A single run (no loop): the program's output equals the interpreter's and its live blocks at exit are `want`.
fn single_live(tag: &str, name: &str, want: u64) {
    let src = program(name);
    let (out, live) = build_run(&src, tag, name);
    eprintln!("{name}: live={live}");
    assert_eq!(printed(&out), interp(&src), "{name}: C output differs from the interpreter's");
    assert_eq!(live, want, "{name}: live blocks at exit");
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let _ = fs::remove_file(&bin);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}", out.status.code(), &stderr[..stderr.len().min(500)]);
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), &stderr[..stderr.len().min(500)]);
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

// ---- D2 (B-1346, 318 FINDING 5, 318v FINDING 1): a tag test of a block that binds a `borrow` alias of a node and yields a field ----
#[test]
fn alias_tag_test_of_a_result_field_keeps_the_owner_field() {
    sanitized_both("alias_tag_test_of_a_result_field_keeps_the_owner_field", &["c510_01_alias_tag_test"]);
}

#[test]
fn alias_tag_test_through_a_match_arm_keeps_the_owner_field() {
    sanitized_both("alias_tag_test_through_a_match_arm_keeps_the_owner_field", &["c510_02_alias_tag_match_arm"]);
}

#[test]
fn alias_tag_test_of_an_option_field_keeps_the_owner_field() {
    sanitized_both("alias_tag_test_of_an_option_field_keeps_the_owner_field", &["c510_03_alias_tag_option"]);
}

#[test]
fn alias_tag_test_through_if_branches_keeps_the_owner_fields() {
    sanitized_both("alias_tag_test_through_if_branches_keeps_the_owner_fields", &["c510_04_alias_tag_if_arms"]);
}

#[test]
fn alias_tag_test_through_a_copy_of_an_outer_alias_keeps_the_owner_field() {
    sanitized_both("alias_tag_test_through_a_copy_of_an_outer_alias_keeps_the_owner_field", &["c510_15_alias_copy_of_outer_alias"]);
}

#[test]
fn alias_tag_test_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "alias_tag_test_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_01_alias_tag_loop", "leak510_20_control_named_tag");
    sanitized_both(tag, &["leak510_01_alias_tag_loop"]);
}

#[test]
fn alias_option_tag_test_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "alias_option_tag_test_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_02_alias_tag_option_loop", "leak510_21_control_option_named_tag");
    sanitized_both(tag, &["leak510_02_alias_tag_option_loop"]);
}

// ---- D1 (B-1350, B-1347, 318 FINDING 1, 318v FINDING 2): a value the block made, into a `borrow` argument ----
#[test]
fn argblock_result_block_if_and_match_are_freed_once() {
    sanitized_both("argblock_result_block_if_and_match_are_freed_once", &["c510_06_argblock_result"]);
}

#[test]
fn argblock_record_is_freed_once() {
    sanitized_both("argblock_record_is_freed_once", &["c510_07_argblock_record"]);
}

#[test]
fn argblock_node_field_of_a_node_bound_inside_is_freed_once() {
    sanitized_both("argblock_node_field_of_a_node_bound_inside_is_freed_once", &["c510_08_argblock_node_field"]);
}

#[test]
fn argblock_p04_single_run_leaves_six_live_blocks() {
    let tag = "argblock_p04_single_run_leaves_six_live_blocks";
    single_live(tag, "c510_13_argblock_p04_single", 6);
    sanitized_both(tag, &["c510_13_argblock_p04_single"]);
}

#[test]
fn argblock_result_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "argblock_result_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_03_argblock_result_loop", "leak510_22_control_call_result");
    check(tag, "leak510_03_argblock_result_loop", "leak510_23_control_let_result");
    sanitized_both(tag, &["leak510_03_argblock_result_loop"]);
}

#[test]
fn argblock_if_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "argblock_if_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_04_argblock_if_loop", "leak510_22_control_call_result");
    sanitized_both(tag, &["leak510_04_argblock_if_loop"]);
}

#[test]
fn argblock_match_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "argblock_match_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_05_argblock_match_loop", "leak510_22_control_call_result");
    sanitized_both(tag, &["leak510_05_argblock_match_loop"]);
}

#[test]
fn argblock_record_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "argblock_record_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_06_argblock_record_loop", "leak510_24_control_call_record");
    sanitized_both(tag, &["leak510_06_argblock_record_loop"]);
}

#[test]
fn argblock_node_field_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "argblock_node_field_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak510_07_argblock_node_field_loop", "leak510_25_control_node_let");
    sanitized_both(tag, &["leak510_07_argblock_node_field_loop"]);
}

// ---- D3: the pins, right on the base and on the head ----
#[test]
fn pin_named_tag_test_of_a_node_field() {
    let tag = "pin_named_tag_test_of_a_node_field";
    sanitized_both(tag, &["c510_05_pin_named_tag_test"]);
    single_live(tag, "c510_05_pin_named_tag_test", 6);
    pin_live(tag, "leak510_20_control_named_tag", 6);
}

#[test]
fn pin_alias_block_in_a_borrow_argument_p18_and_p21() {
    let tag = "pin_alias_block_in_a_borrow_argument_p18_and_p21";
    sanitized_both(tag, &["c510_10_pin_alias_borrow_arg", "c510_11_pin_alias_match_arm"]);
    single_live(tag, "c510_10_pin_alias_borrow_arg", 6);
    single_live(tag, "c510_11_pin_alias_match_arm", 6);
}

#[test]
fn pin_bytes_block_into_a_borrow_argument() {
    let tag = "pin_bytes_block_into_a_borrow_argument";
    sanitized_both(tag, &["c510_12_pin_bytes_block_alias", "leak510_26_pin_bytes_block_loop"]);
    single_live(tag, "c510_12_pin_bytes_block_alias", 6);
    pin_live(tag, "leak510_26_pin_bytes_block_loop", 6);
}

/// A callee that returns `borrow[r]` of the block-made value: the value must not be freed after the call (the result points into it). The
/// base keeps it (a leak the checker's rules allow); the head must not free it (the Opus validator's heap-use-after-free).
#[test]
fn pin_borrow_returning_callee_keeps_the_block_made_argument() {
    let tag = "pin_borrow_returning_callee_keeps_the_block_made_argument";
    sanitized_both(tag, &["c510_16_argblock_borrow_return_record", "c510_17_argblock_borrow_return_if_match"]);
}

#[test]
fn pin_call_result_argument() {
    let tag = "pin_call_result_argument";
    sanitized_both(tag, &["c510_14_pin_call_result_arg", "leak510_22_control_call_result"]);
    pin_live(tag, "leak510_22_control_call_result", 6);
    pin_live(tag, "leak510_23_control_let_result", 6);
    pin_live(tag, "leak510_24_control_call_record", 6);
}

#[test]
fn b1886_borrow_returning_callee_in_reader_and_let_copy_are_flat() {
    let tag = "b1886_borrow_returning_callee_in_reader_and_let_copy_are_flat";
    let dir = scratch();
    let body = "\
unique type R { buf: Bytes, k: Int }
unique type Chunk { buf: Bytes, more: Result[ConvertError, Bytes], next: Option[Chunk] }
fn mkrec(k: Int): R { R { buf: bytes_new(k), k: k } }
fn mkc(): Chunk { Chunk { buf: bytes_new(5), more: Ok(bytes_new(3)), next: None } }
fn rlen(r: borrow R): Int { bytes_len(r.buf) + r.k }
fn plen(r: borrow Result[ConvertError, Bytes]): Int { 7 }
fn gid[T](x: borrow T): borrow[x] T { x }
fn tail_gid_k(k: Int): Int { gid({ let q = mkrec(k); q }).k }
fn ret_gid_k(k: Int): Int { return gid({ let q = mkrec(k); q }).k; }
fn run(n: Int): Int {
    var i = 0;
    var s = 0;
    while i < n && gid({ let q = mkrec(5); q }).k > 0 {
        let q2 = mkrec(5);
        s = s + rlen({ let z = q2; z });
        s = s + plen({ let d = mkc(); let m = d.more; m });
        s = s + rlen(gid({ let q = mkrec(5); q }));
        s = s + rlen(gid(gid({ let q = mkrec(5); q })));
        s = s + rlen({ let k = 1; gid({ let q = mkrec(k + 4); q }) });
        s = s + rlen(gid(if i % 2 == 0 { let q = mkrec(5); q } else { mkrec(6) }));
        let bk = gid({ let q = mkrec(5); q }).k;
        var vk = gid({ let q = mkrec(5); q }).k;
        vk = vk + gid({ let q = mkrec(5); q }).k;
        s = s + bk + vk + tail_gid_k(5) + ret_gid_k(5);
        if gid({ let q = mkrec(5); q }).k > 0 {
            s = s + 1;
        }
        i = i + 1;
    }
    s
}
pub fn main() {
    let n = 200;
    print(run(n));
}
";
    let p200 = dir.join(format!("{tag}_200.cm"));
    let p400 = dir.join(format!("{tag}_400.cm"));
    fs::write(&p200, body).expect("write b1886 200");
    fs::write(&p400, body.replace(COUNT_LINE, "let n = 400;")).expect("write b1886 400");

    let want = interp(&p200);
    for opt in ["-O0", "-O2"] {
        let c = dir.join(format!("{tag}_san.c"));
        let emit = Command::new(BIN).arg("--emit-c").arg(&p200).arg("-o").arg(&c).output().expect("emit-c");
        assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
        let bin = dir.join(format!("{tag}_san{}", opt.trim_start_matches('-')));
        let cc = Command::new("gcc")
            .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
            .arg(&bin)
            .arg(&c)
            .arg("-lm")
            .output()
            .expect("gcc");
        assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
        assert!(report.is_empty(), "{tag} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
        assert_eq!(String::from_utf8_lossy(&out.stdout), want);
        assert!(out.status.success());
    }

    let (out200, live200) = build_run(&p200, tag, "200");
    let (out400, live400) = build_run(&p400, tag, "400");
    assert_ne!(out200, out400);
    assert_eq!(printed(&out200), want);
    assert_eq!((live200, live400), (6, 6), "b1886 live blocks must be flat 6/6");
}
