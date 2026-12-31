//! Lane 485 leak and sanitizer checks (BACKLOG B-1601, lane 465a FINDING 2 and lane 465 FINDING 7): the leak_465.rs method at n=200
//! and n=400, with a control.
//!
//! A copy of a node `let` of a borrow (`let v = nd.view(); let x = v;`, `let w = x; let y = w;` for `x: borrow N`, a `match` that
//! yields `v`) is a read: the checker refuses every consuming use of a lent node, so C must leave the source readable (`copy_*`). A
//! copy of an owned counted node still moves it (`owned_*`, D2: no double free, live blocks equal the control's, and the
//! node dies with its new owner: peak live bytes equal the control's). Each loop program `tests/programs/leak485_*.cm` is emitted as C, built
//! with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and equal to
//! its control's (`live_*`). The sanitizer tests build the C of a `c485_*` or `leak485_*` program with `-fsanitize=address,undefined`
//! at `-O0` and `-O2`, run it with leak detection, and compare stdout with the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_485/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_485");
    fs::create_dir_all(&dir).expect("create scratch/leak_485");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (a shared control)
/// never write or run the same file in parallel (443a B1 and B4: one gcc read a half-written C file, one run hit "Text file busy").
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    run_mode(src, tag, name, n, false)
}

fn run_mode(src: &Path, tag: &str, name: &str, n: u32, from_mir: bool) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let mode = if from_mir { "mir" } else { "ast" };
    let prog = dir.join(format!("{tag}__{name}_{mode}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{mode}_{n}.c"));
    let mut emit_cmd = Command::new(BIN);
    emit_cmd.env("CAIMAN_TRACE", "on").arg("--emit-c");
    if from_mir {
        emit_cmd.arg("--from-mir");
    }
    let emit = emit_cmd.arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c ({mode}) failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{mode}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc ({mode}) failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} ({mode}) at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// Lane 485 (D2): the peak live bytes of `name` (run once, as written), read from the same stats line as the live blocks.
fn peak(tag: &str, name: &str) -> u64 {
    let src = program(name);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}_peak.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_peak"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" peak_live_bytes=").nth(1).and_then(|r| r.split(' ').next()).expect("a peak_live_bytes count");
    v.parse().expect("peak_live_bytes is a number")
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
    sanitized_at_mode(tag, name, src, opt, false);
}

fn sanitized_at_mode(tag: &str, name: &str, src: &Path, opt: &str, from_mir: bool) {
    let dir = scratch();
    let mode = if from_mir { "mir" } else { "ast" };
    let interp = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_{mode}_san.c"));
    let mut emit_cmd = Command::new(BIN);
    emit_cmd.arg("--emit-c");
    if from_mir {
        emit_cmd.arg("--from-mir");
    }
    let emit = emit_cmd.arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c ({mode}) failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{mode}_san{}", opt.trim_start_matches('-')));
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

// Copies of a lent node: each fails on the base with a UBSan `member access within null pointer` (the copy emptied the source).

#[test]
fn copy_of_a_view_leaves_the_view_readable() {
    sanitized_both("copy_of_a_view_leaves_the_view_readable", &["c485_01_copy_of_a_view", "leak485_01_copy_of_a_view"]);
}

#[test]
fn copy_of_a_param_copy_leaves_the_first_copy_readable() {
    sanitized_both("copy_of_a_param_copy_leaves_the_first_copy_readable", &["c485_02_param_copy_chain", "leak485_03_param_copy_chain"]);
}

#[test]
fn copy_yielded_by_a_match_leaves_the_name_readable() {
    sanitized_both("copy_yielded_by_a_match_leaves_the_name_readable", &["c485_03_match_yields_a_copy", "leak485_05_match_yields_a_copy"]);
}

#[test]
fn copy_chain_of_three_leaves_every_link_readable() {
    sanitized_both("copy_chain_of_three_leaves_every_link_readable", &["c485_04_chain_of_three", "leak485_06_chain_of_three"]);
}

#[test]
fn copy_inside_a_let_block_leaves_the_name_readable() {
    sanitized_both("copy_inside_a_let_block_leaves_the_name_readable", &["c485_05_copy_in_a_block", "leak485_07_copy_in_a_block"]);
}

#[test]
fn copy_twice_leaves_both_copies_and_the_source_readable() {
    sanitized_both("copy_twice_leaves_both_copies_and_the_source_readable", &["c485_06_double_copy", "leak485_08_double_copy"]);
}

#[test]
fn copy_variants_agree_with_the_interpreter() {
    sanitized_both("copy_variants_agree_with_the_interpreter", &["c485_07_copy_variants", "leak485_09_break_continue"]);
}

/// Validator 485 (Sonnet) FINDING 1: a record that holds a node is lent without being borrowed too (`let v = w.wview();`, a node field
/// `let` through a `borrow` record parameter).
#[test]
fn copy_of_a_lent_record_holding_a_node_leaves_it_readable() {
    sanitized_both("copy_of_a_lent_record_holding_a_node_leaves_it_readable", &["c485_13_record_holding_a_node", "leak485_14_record_field_copy_chain"]);
}

/// Pin (passes on the base): one copy of a `borrow` parameter is not an emptying read (the parameter is in `fx.borrowed`).
#[test]
fn pin_one_param_copy_agrees_with_the_interpreter() {
    sanitized_both("pin_one_param_copy_agrees_with_the_interpreter", &["c485_08_param_copy_pin"]);
}

// Live blocks: every loop of a copy against a control that never copies the name (base: the copies segfault, the controls give 6 and 6).

#[test]
fn live_blocks_of_a_copied_view_equal_the_control() {
    check("live_blocks_of_a_copied_view_equal_the_control", "leak485_01_copy_of_a_view", "leak485_02_control");
}

#[test]
fn live_blocks_of_a_param_copy_chain_equal_the_control() {
    check("live_blocks_of_a_param_copy_chain_equal_the_control", "leak485_03_param_copy_chain", "leak485_04_param_control");
}

#[test]
fn live_blocks_of_a_match_yielding_a_view_equal_the_control() {
    check("live_blocks_of_a_match_yielding_a_view_equal_the_control", "leak485_05_match_yields_a_copy", "leak485_02_control");
}

#[test]
fn live_blocks_of_a_chain_of_three_equal_the_control() {
    check("live_blocks_of_a_chain_of_three_equal_the_control", "leak485_06_chain_of_three", "leak485_04_param_control");
}

#[test]
fn live_blocks_of_a_copy_in_a_let_block_equal_the_control() {
    check("live_blocks_of_a_copy_in_a_let_block_equal_the_control", "leak485_07_copy_in_a_block", "leak485_02_control");
}

#[test]
fn live_blocks_of_two_copies_equal_the_control() {
    check("live_blocks_of_two_copies_equal_the_control", "leak485_08_double_copy", "leak485_02_control");
}

#[test]
fn live_blocks_of_a_copy_with_break_and_continue_equal_the_control() {
    check("live_blocks_of_a_copy_with_break_and_continue_equal_the_control", "leak485_09_break_continue", "leak485_02_control");
}

#[test]
fn live_blocks_of_a_record_field_copy_chain_equal_the_control() {
    check("live_blocks_of_a_record_field_copy_chain_equal_the_control", "leak485_14_record_field_copy_chain", "leak485_15_record_control");
}

// Owned pins (D2, pass on the base): a copy of an owned counted node still moves it; no double free, live blocks equal the control.

#[test]
fn owned_node_let_moved_by_a_let_is_freed_once() {
    let tag = "owned_node_let_moved_by_a_let_is_freed_once";
    sanitized_both(tag, &["c485_09_owned_moves", "leak485_10_owned_copy"]);
    check(tag, "leak485_10_owned_copy", "leak485_11_owned_control");
}

#[test]
fn owned_node_let_moved_into_a_function_is_freed_once() {
    let tag = "owned_node_let_moved_into_a_function_is_freed_once";
    sanitized_both(tag, &["leak485_12_owned_into_a_function"]);
    check(tag, "leak485_12_owned_into_a_function", "leak485_13_owned_function_control");
}

/// D2: an owned node moved (into a function, or by a `let` in an inner block) dies with its new owner, not at the end of `main`:
/// the peak live bytes equal the control's, where the node is made and consumed in one expression (equal on the base and the head; a
/// retain in place of the move, mutant (b) of step 4, keeps both 100000-byte buffers live: 200524 against 100480 in the step 4 probe).
#[test]
fn owned_node_moved_dies_with_its_new_owner() {
    let tag = "owned_node_moved_dies_with_its_new_owner";
    let names = ["c485_10_owned_peak_move_into_a_function", "c485_11_owned_peak_move_by_a_let", "c485_12_owned_peak_control"];
    sanitized_both(tag, &names);
    let ctl = peak(tag, names[2]);
    for n in &names[..2] {
        let p = peak(tag, n);
        eprintln!("{n}: peak_live_bytes={p}; control {}: {ctl}", names[2]);
        assert_eq!(p, ctl, "{n}: peak live bytes differ from the control's (the owned move became a retain)");
    }
}

#[test]
fn b1784_cancelled_in_recv_joined_and_channel_in_struct_or_return_are_flat() {
    let cases: &[(&str, &str)] = &[
        (
            "cancel_recv_plain",
            "fn worker(c: Channel[Int]) with Suspend {\n\
                 let q = recv(c);\n\
                 print(\"unreachable\", q);\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let c = channel(1, Block);\n\
                     let h = spawn worker(c);\n\
                     yield();\n\
                     cancel(h);\n\
                     yield();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i)\n\
             }\n",
        ),
        (
            "cancel_recv_with_node",
            "struct Node { val: Int, next: Option[Node] }\n\
             fn mk(): Node { Node { val: 7, next: Some(Node { val: 9, next: None }) } }\n\
             fn keep(n: borrow Node): Int { n.val }\n\
             fn worker(c: Channel[Int]) with Suspend {\n\
                 let root = mk();\n\
                 let q = recv(c);\n\
                 print(\"unreachable\", q + keep(root));\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let c = channel(1, Block);\n\
                     let h = spawn worker(c);\n\
                     yield();\n\
                     cancel(h);\n\
                     yield();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i)\n\
             }\n",
        ),
        (
            "cancel_recv_with_node_view_copy",
            "struct Node { val: Int, next: Option[Node] }\n\
             fn mk(): Node { Node { val: 7, next: Some(Node { val: 9, next: None }) } }\n\
             fn keep(n: borrow Node): Int { n.val }\n\
             fn worker(c: Channel[Int]) with Suspend {\n\
                 let root = mk();\n\
                 let v = match root.next { Some(k) => k, None => Node { val: 0, next: None } };\n\
                 let cpy = v;\n\
                 let q = recv(c);\n\
                 print(\"unreachable\", q + keep(cpy));\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let c = channel(1, Block);\n\
                     let h = spawn worker(c);\n\
                     yield();\n\
                     cancel(h);\n\
                     yield();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i)\n\
             }\n",
        ),
        (
            "joined_plain",
            "fn worker(c: Channel[Int]): Int with Suspend { recv(c) }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 var s = 0;\n\
                 while i < n {\n\
                     let c = channel(1, Block);\n\
                     let h = spawn worker(c);\n\
                     discard send(c, i);\n\
                     s = s + h.join();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"s\", s)\n\
             }\n",
        ),
        (
            "joined_with_node",
            "struct Node { val: Int, next: Option[Node] }\n\
             fn mk(x: Int): Node { Node { val: x, next: Some(Node { val: x + 1, next: None }) } }\n\
             fn keep(n: borrow Node): Int { n.val }\n\
             fn worker(c: Channel[Int]): Int with Suspend {\n\
                 let root = mk(recv(c));\n\
                 keep(root)\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 var s = 0;\n\
                 while i < n {\n\
                     let c = channel(1, Block);\n\
                     let h = spawn worker(c);\n\
                     discard send(c, i);\n\
                     s = s + h.join();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"s\", s)\n\
             }\n",
        ),
        (
            "joined_with_node_view_copy",
            "struct Node { val: Int, next: Option[Node] }\n\
             fn mk(x: Int): Node { Node { val: x, next: Some(Node { val: x + 1, next: None }) } }\n\
             fn keep(n: borrow Node): Int { n.val }\n\
             fn worker(c: Channel[Int]): Int with Suspend {\n\
                 let root = mk(recv(c));\n\
                 let v = match root.next { Some(k) => k, None => Node { val: 0, next: None } };\n\
                 let cpy = v;\n\
                 keep(cpy)\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 var s = 0;\n\
                 while i < n {\n\
                     let c = channel(1, Block);\n\
                     let h = spawn worker(c);\n\
                     discard send(c, i);\n\
                     s = s + h.join();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"s\", s)\n\
             }\n",
        ),
        (
            "struct_and_returned_chan",
            "unique type Box { c: Channel[Int] }\n\
             fn mkchan(): Channel[Int] { channel(1, Block) }\n\
             fn worker(b: Box): Int with Suspend { recv(b.c) }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 var s = 0;\n\
                 while i < n {\n\
                     let c = mkchan();\n\
                     let h = spawn worker(Box { c: c.clone() });\n\
                     discard send(c, i);\n\
                     s = s + h.join();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"s\", s)\n\
             }\n",
        ),
    ];
    let dir = scratch();
    for &(name, src) in cases {
        let p200 = dir.join(format!("b1784_{name}_200.cm"));
        fs::write(&p200, src).unwrap();
        let mir = Command::new(BIN).arg("--run-mir").arg(&p200).output().expect("run --run-mir");
        assert!(mir.status.success(), "{name}: --run-mir failed: {}", String::from_utf8_lossy(&mir.stderr));
        for from_mir in [false, true] {
            let mode = if from_mir { "MIR-C" } else { "AST-C" };
            let (out200, live200) = run_mode(&p200, "b1784", name, 200, from_mir);
            let (out400, live400) = run_mode(&p200, "b1784", name, 400, from_mir);
            assert_ne!(out200, out400);
            assert_eq!(live200, live400, "{name} ({mode}): n=200 live {live200} != n=400 live {live400}");
            assert!(live200 <= 8, "{name} ({mode}): live {live200} > 8");
            sanitized_at_mode("b1784", name, &p200, "-O0", from_mir);
            sanitized_at_mode("b1784", name, &p200, "-O2", from_mir);
        }
    }
}
