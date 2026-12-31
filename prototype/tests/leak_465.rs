//! Lane 465 leak and sanitizer checks (BACKLOG B-1601, second half): the leak_464.rs method at n=200 and n=400, with a control.
//!
//! The borrow that does not come from a field read of a plain record: a `let` bound to a call of a function that returns `borrow[..]`
//! (`borrow_call_tail`), a `let` bound to a field of a `borrow self` method result and a `borrow` parameter (`method_and_param`), each
//! yielded through a block, `if` or `match`; and a field of a node read as such a tail, whose root is a borrow (a `borrow` parameter, a
//! name bound to a borrow) or outlives the `let` (`node_field_tail`): C must not take that field out of the node. Each loop program
//! `tests/programs/leak465_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at
//! exit must be equal for the two counts and equal to its control's (`live_blocks`). The sanitizer tests build the C of every `c465_*`
//! and `leak465_*` program with `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare stdout with
//! the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_465/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_465");
    fs::create_dir_all(&dir).expect("create scratch/leak_465");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (a shared control)
/// never write or run the same file in parallel (443a B1 and B4: one gcc read a half-written C file, one run hit "Text file busy").
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the control's.
fn check(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    sanitized_at(tag, name, &program(name), opt);
}

/// `sanitized` for the program at `src` (a generated one, for the table of arm kinds).
fn sanitized_at(tag: &str, name: &str, src: &Path, opt: &str) {
    let dir = scratch();
    let interp = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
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
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}",
        out.status.code(),
        &stderr[..stderr.len().min(500)]
    );
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), &stderr[..stderr.len().min(500)]);
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

const BORROW_CALL_PROGRAMS: [&str; 6] = ["c465_01_borrow_call_tails", "c465_02_borrow_calls_in_functions", "c465_09_consuming_twins", "leak465_01_borrow_call_match", "leak465_03_borrow_call_if", "leak465_04_two_borrow_calls"];
const METHOD_PARAM_PROGRAMS: [&str; 10] = ["c465_03_method_result_tails", "c465_04_method_result_field_tails", "c465_05_borrow_param_field_tails", "c465_07_node_vec_field_tails", "c465_08_borrow_param_tails", "leak465_05_method_result_field", "leak465_06_borrow_call_in_a_function", "leak465_07_borrow_param_match", "leak465_09_param_field_tail", "leak465_11_method_name_field_match"];
const NODE_FIELD_PROGRAMS: [&str; 4] = ["c465_06_let_node_field_tails", "leak465_10_node_field_if", "leak465_12_fresh_node_field_match", "leak465_13_fresh_node_control"];

#[test]
fn borrow_call_tail_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("borrow_call_tail_programs_agree_with_the_interpreter_under_sanitizers", &BORROW_CALL_PROGRAMS);
}

/// One program per kind of tail over a name bound to a borrow call (`let u = head(t);` or `let u = hv(t);`): each is a block
/// `{ <source>; <tail> }`, run in C under the sanitizers at -O0 and -O2 and compared with the interpreter.
const ARM_HEAD: &str = "fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }
fn vs(x: borrow Vec[Int]): Int { vec_len(x) + x[0] }
fn fresh(): Bytes { bytes_new(5) }
fn head(b: borrow Bytes): borrow[b] Bytes { b }
fn hv(x: borrow Vec[Int]): borrow[x] Vec[Int] { x }
unique type N { buf: Bytes, next: Option[N] }
unique type R { buf: Bytes }
unique type RV { v: Vec[Int] }
enum Color { Red, Blue }
sealed trait Vw { fn view(borrow self): borrow[self] N; }
impl Vw for N { fn view(borrow self): borrow[self] N { self } }
pub fn main() {
    let k = 1;
    let o = Some(3);
    let c = Color::Blue;
    let nd = N { buf: bytes_new(4), next: None };
";
const ARM_NODE: &str = "    let a = { let t = nd.buf; let u = head(t); BODY };
    print(peek(a));
    print(peek(nd.buf));
}
";
const ARM_DIRECT: &str = "    let a = { let u = head(nd.buf); BODY };
    print(peek(a));
    print(peek(nd.buf));
}
";
const ARM_RECORD: &str = "    let r = R { buf: bytes_new(4) };
    let a = { let t = r.buf; let u = head(t); BODY };
    print(peek(a));
    print(peek(r.buf));
}
";
const ARM_METHOD: &str = "    let a = { let u = nd.view().buf; BODY };
    print(peek(a));
    print(peek(nd.buf));
}
";
const ARM_VEC: &str = "    let r = RV { v: [4, 5, 6] };
    let a = { let t = r.v; let u = hv(t); BODY };
    print(vs(a));
    print(vs(r.v));
}
";
const ARM_SHADOW: &str = "    let ob = Some(bytes_new(6));
    let a = { let t = nd.buf; let u = head(t); BODY };
    print(peek(a));
    print(peek(nd.buf));
}
";

#[test]
fn borrow_call_tail_every_kind_of_arm_agrees_with_the_interpreter_under_sanitizers() {
    let tag = "borrow_call_tail_every_kind_of_arm_agrees_with_the_interpreter_under_sanitizers";
    let rows: [(&str, &str, &str); 18] = [
        ("wild", ARM_NODE, "match k { _ => u }"),
        ("lit", ARM_NODE, "match k { 0 => u, 1 => u, _ => u }"),
        ("bind", ARM_NODE, "match k { m => u }"),
        ("variant_bind", ARM_NODE, "match o { Some(x) => u, None => u }"),
        ("variant_nobind", ARM_NODE, "match o { Some(_) => u, None => u }"),
        ("unit_enum", ARM_NODE, "match c { Color::Red => u, Color::Blue => u }"),
        ("if", ARM_NODE, "if k > 0 { u } else { u }"),
        ("nested_block", ARM_NODE, "{ { u } }"),
        ("variant_block_body", ARM_NODE, "match o { Some(_) => { if k > 0 { u } else { u } }, None => u }"),
        ("match_in_match", ARM_NODE, "match k { _ => match o { Some(_) => u, None => u } }"),
        ("copy_then_match", ARM_NODE, "let w = u; match o { Some(_) => w, None => w }"),
        ("direct_variant", ARM_DIRECT, "match o { Some(_) => u, None => u }"),
        ("record_variant", ARM_RECORD, "match o { Some(_) => u, None => u }"),
        ("record_if", ARM_RECORD, "if k > 0 { u } else { u }"),
        ("method_variant", ARM_METHOD, "match o { Some(_) => u, None => u }"),
        ("vec_variant", ARM_VEC, "match o { Some(_) => u, None => u }"),
        ("vec_unit_enum", ARM_VEC, "match c { Color::Red => u, Color::Blue => u }"),
        ("binder_shadows_the_name", ARM_SHADOW, "match ob { Some(u) => u, None => fresh() }"),
    ];
    let dir = scratch();
    for (label, tail, body) in rows {
        let text = format!("{ARM_HEAD}{}", tail.replace("BODY", body));
        let src = dir.join(format!("{tag}__arm_{label}.cm"));
        fs::write(&src, text).expect("write the arm program");
        for opt in ["-O0", "-O2"] {
            sanitized_at(tag, &format!("arm_{label}"), &src, opt);
        }
    }
}

#[test]
fn method_and_param_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("method_and_param_programs_agree_with_the_interpreter_under_sanitizers", &METHOD_PARAM_PROGRAMS);
}

#[test]
fn node_field_tail_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("node_field_tail_programs_agree_with_the_interpreter_under_sanitizers", &NODE_FIELD_PROGRAMS);
}

#[test]
fn live_blocks_borrow_call_variant_match_loop_equal_its_control() {
    check("live_blocks_borrow_call_variant_match_loop_equal_its_control", "leak465_01_borrow_call_match", "leak465_02_control");
}

#[test]
fn live_blocks_borrow_call_if_loop_equal_its_control() {
    check("live_blocks_borrow_call_if_loop_equal_its_control", "leak465_03_borrow_call_if", "leak465_02_control");
}

#[test]
fn live_blocks_two_borrow_calls_merged_by_a_match_equal_its_control() {
    check("live_blocks_two_borrow_calls_merged_by_a_match_equal_its_control", "leak465_04_two_borrow_calls", "leak465_02_control");
}

#[test]
fn live_blocks_method_result_field_loop_equal_its_control() {
    check("live_blocks_method_result_field_loop_equal_its_control", "leak465_05_method_result_field", "leak465_02_control");
}

#[test]
fn live_blocks_borrow_call_in_a_function_loop_equal_its_control() {
    check("live_blocks_borrow_call_in_a_function_loop_equal_its_control", "leak465_06_borrow_call_in_a_function", "leak465_02_control");
}

#[test]
fn live_blocks_borrow_param_match_loop_equal_its_control() {
    check("live_blocks_borrow_param_match_loop_equal_its_control", "leak465_07_borrow_param_match", "leak465_08_param_control");
}

#[test]
fn live_blocks_borrow_param_field_tail_loop_equal_its_control() {
    check("live_blocks_borrow_param_field_tail_loop_equal_its_control", "leak465_09_param_field_tail", "leak465_08_param_control");
}

#[test]
fn live_blocks_node_field_if_loop_equal_its_control() {
    check("live_blocks_node_field_if_loop_equal_its_control", "leak465_10_node_field_if", "leak465_02_control");
}

#[test]
fn live_blocks_method_name_field_match_loop_equal_its_control() {
    check("live_blocks_method_name_field_match_loop_equal_its_control", "leak465_11_method_name_field_match", "leak465_02_control");
}

#[test]
fn live_blocks_fresh_node_field_match_loop_equal_its_control() {
    check("live_blocks_fresh_node_field_match_loop_equal_its_control", "leak465_12_fresh_node_field_match", "leak465_13_fresh_node_control");
}
