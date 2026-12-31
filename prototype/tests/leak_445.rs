//! Lane 445 checks (BACKLOG B-831 and B-697, checks C1 to C3): two leak classes of the C backend that show as live blocks
//! growing with the number of rounds, in C only.
//!
//! B-831 (`cell` tests): the `set` method of a `Cell` made a box with `rt_alloc` that nothing freed. Each program
//! `tests/programs/leak445_cell*.cm` sets cells in a loop of `let n = 200;` rounds. The live blocks at exit (CAIMAN_STATS=1,
//! `gcc -O2 -Wall -Werror`) must be equal at n=200 and n=400 and equal to a control (the same program without the lines that end
//! `// set`), and the program must agree with the interpreter under AddressSanitizer and UBSan with leak detection at -O0 and -O2.
//! The budget tests check that the arena charge of a struct with a Cell field is the interpreter's, at the exact byte.
//!
//! B-697 (`holder` tests): a `unique type` that holds a lane 120 node tree (an `Option` recursion) and a Bytes leaked the Bytes
//! at every drop. Each program `tests/programs/leak445_h_*.cm` makes one holder per round and drops, moves, passes, returns or
//! destructures it, leaves it by an early return, sends it over a channel or cancels the riverflow that holds it; the control
//! (`leak445_h_ctl.cm`, `leak445_h_cancel_ctl.cm`, `leak445_h_chan_ctl.cm`) is the same tree in a holder without Bytes.
//!
//! Generated files go to `scratch/leak_445/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const SAN: &str = "-g -fsanitize=address,undefined -fno-sanitize-recover=all";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_445");
    fs::create_dir_all(&dir).expect("create scratch/leak_445");
    dir
}

fn program_text(name: &str) -> String {
    fs::read_to_string(repo_prototype().join("tests/programs").join(format!("{name}.cm"))).expect("read the program")
}

/// The program with the lines that end `// set` removed: the same loop and the same allocations, no `set`.
fn control_of(text: &str) -> String {
    text.lines().filter(|l| !l.trim_end().ends_with("// set")).collect::<Vec<_>>().join("\n") + "\n"
}

fn with_count(text: &str, n: u32) -> String {
    assert!(text.contains(COUNT_LINE), "the program has no `{COUNT_LINE}` line to set the count");
    text.replace(COUNT_LINE, &format!("let n = {n};"))
}

fn write_prog(tag: &str, text: &str) -> PathBuf {
    let p = scratch().join(format!("{tag}.cm"));
    fs::write(&p, text).expect("write the program");
    p
}

/// Emits C for the program, builds it with `gcc -O2 -Wall -Werror`, runs it with CAIMAN_STATS=1; returns stdout and the live blocks at exit.
fn live_blocks(tag: &str, text: &str) -> (String, u64) {
    let prog = write_prog(tag, text);
    let dir = scratch();
    let c = dir.join(format!("{tag}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(tag);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{tag} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = fs::remove_file(&bin);
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// Runs the program in the interpreter: stdout, stderr and the exit status.
fn interp(prog: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(BIN).arg(prog).args(args).output().expect("run the interpreter");
    (String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string(), out.status.code().unwrap_or(-1))
}

/// Runs the program as C (`--run-c`) built with `opt` and the sanitizers, leak detection on.
fn san_c(prog: &Path, opt: &str, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(BIN)
        .arg("--run-c")
        .arg(prog)
        .args(args)
        .env("CAIMAN_CFLAGS", format!("{opt} {SAN}"))
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run --run-c");
    (String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string(), out.status.code().unwrap_or(-1))
}

/// The C build at -O0 and at -O2 under the sanitizers prints what the interpreter prints and reports nothing.
fn agree_under_sanitizers(tag: &str, text: &str) {
    let prog = write_prog(tag, text);
    let (want, _, status) = interp(&prog, &[]);
    assert_eq!(status, 0, "{tag}: the interpreter failed");
    for opt in ["-O0", "-O2"] {
        let (got, err, st) = san_c(&prog, opt, &[]);
        let reported: Vec<&str> = REPORTS.iter().copied().filter(|r| err.contains(r)).collect();
        assert!(reported.is_empty() && st == 0, "{tag} {opt}: status {st}, sanitizer reports {reported:?}\n{err}");
        assert_eq!(got, want, "{tag} {opt}: C output differs from the interpreter's");
    }
}

/// Live blocks at n=200 and n=400 are equal, and equal to the control's at n=200 (and n=400).
fn check_against(program: &str, control: &str) {
    let text = program_text(program);
    let ctl = if control == program { control_of(&text) } else { program_text(control) };
    let (_, c200) = live_blocks(&format!("{program}_ctl_200"), &with_count(&ctl, 200));
    let (_, c400) = live_blocks(&format!("{program}_ctl_400"), &with_count(&ctl, 400));
    let (_, l200) = live_blocks(&format!("{program}_200"), &with_count(&text, 200));
    let (_, l400) = live_blocks(&format!("{program}_400"), &with_count(&text, 400));
    eprintln!("{program}: n=200 live={l200}; n=400 live={l400}; control n=200 live={c200}; n=400 live={c400}");
    assert_eq!(l200, l400, "{program}: live blocks grew with the iteration count (n=200: {l200}, n=400: {l400})");
    assert_eq!(c200, c400, "{control}: the control's live blocks differ between the two counts");
    assert_eq!(l200, c200, "{program}: live blocks differ from the control's (program {l200}, control {c200})");
    agree_under_sanitizers(program, &with_count(&text, 200));
}

fn check_cell(program: &str) {
    check_against(program, program);
}

fn check_holder(program: &str) {
    check_against(program, "leak445_h_ctl");
}

#[test]
fn cell_one_set_per_round_leaves_no_box() {
    check_cell("leak445_cell_loop");
}

#[test]
fn cell_three_cells_of_one_holder() {
    check_cell("leak445_cells_many");
}

#[test]
fn cell_bool_and_float_boxes() {
    check_cell("leak445_cell_bool_float");
}

#[test]
fn cell_set_after_a_copy_of_the_holder_keeps_the_copy_valid() {
    check_cell("leak445_cell_after_copy");
}

#[test]
fn cell_sets_in_an_arena_opened_every_round() {
    check_cell("leak445_cell_nested_arena");
}

#[test]
fn holder_of_a_tree_and_bytes_is_dropped() {
    check_holder("leak445_h_drop");
}

#[test]
fn holder_of_a_tree_and_bytes_is_moved() {
    check_holder("leak445_h_move");
}

#[test]
fn holder_of_a_tree_and_bytes_is_passed_by_value() {
    check_holder("leak445_h_pass");
}

#[test]
fn holder_of_a_tree_and_bytes_is_returned() {
    check_holder("leak445_h_ret");
}

#[test]
fn holder_of_a_tree_and_bytes_is_destructured() {
    check_holder("leak445_h_destructure");
}

#[test]
fn holder_of_a_tree_and_bytes_is_left_by_an_early_return() {
    check_holder("leak445_h_early");
}

#[test]
fn holder_of_nodes_that_own_bytes_and_a_bytes_is_dropped_and_moved() {
    check_against("leak445_h_nodebytes", "leak445_h_nodebytes_ctl");
}

#[test]
fn holder_of_a_tree_and_bytes_is_cancelled_with_its_riverflow() {
    check_against("leak445_h_cancel", "leak445_h_cancel_ctl");
}

#[test]
fn holder_of_a_tree_and_bytes_crosses_a_channel() {
    check_against("leak445_h_chan", "leak445_h_chan_ctl");
}

/// Fix round 445b (445v finding 1): a `Result` of a holder (tree and Bytes) matched with a binder that is only read.
#[test]
fn holder_in_a_result_matched_with_a_read_only_binder() {
    check_against("leak445_h_res_read", "leak445_h_res_read_ctl");
}

/// Fix round 445b: the same `Result`, with the binder read, with the binder moved into a call, and with the Err arm taken: each block is freed once.
#[test]
fn holder_in_a_result_is_read_moved_and_missed_without_a_double_free() {
    check_against("leak445_h_res_arms", "leak445_h_res_arms_ctl");
}

/// The lane 120 form of the quarantined acceptance program prints 3 and frees each block once (ASan, UBSan, leak detection).
#[test]
fn holder_twin_of_the_acceptance_program_prints_3_without_a_double_free() {
    let text = program_text("c445_unique_tree_bytes_move");
    let prog = write_prog("c445_twin", &text);
    let (out, _, status) = interp(&prog, &[]);
    assert_eq!((out.as_str(), status), ("3\n", 0));
    agree_under_sanitizers("c445_twin", &text);
}

/// The size of a struct with a Cell field, for the arena budget: the payload types of the Cell, from one byte to 64.
const PAYLOADS: [(&str, &str); 6] = [
    ("Int", "1"),
    ("Bool", "true"),
    ("Float", "0.5"),
    ("P1", "P1 { a: 1 }"),
    ("P3", "P3 { a: 1, b: 2, c: 3 }"),
    ("P8", "P8 { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8 }"),
];

fn budget_source(payload: &str, init: &str, budget: u64) -> String {
    let text = program_text("c445_budget_probe");
    let decls = "struct P1 { a: Int }\nstruct P3 { a: Int, b: Int, c: Int }\nstruct P8 { a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int }\n";
    let s = text
        .replace("struct K { c: Cell[Int], t: Int }", &format!("{decls}struct K {{ c: Cell[{payload}], t: Int }}"))
        .replace("budget 1000", &format!("budget {budget}"))
        .replace("K.new_in(a, c: 1, t: 2)", &format!("K.new_in(a, c: {init}, t: 2)"))
        .replace("k.c.set(3);", &format!("k.c.set({init});"))
        .replace("j.c.set(5);", &format!("j.c.set({init});"))
        .replace("print(k.c.get() + j.c.get() + k.t + j.t);", "print(k.t + j.t);");
    assert!(s.contains(&format!("Cell[{payload}]")) && s.contains(&format!("budget {budget}")));
    s
}

/// The arena charge of a struct with a Cell field is the interpreter's (R-REG-6): for each payload type the budget at which the
/// interpreter stops building the second struct is also the one at which C stops, with the same error text and exit status,
/// and one allocation unit (8 bytes) below it both engines fail the same way.
#[test]
fn cell_arena_charge_is_the_interpreters_at_the_exact_byte() {
    for (payload, init) in PAYLOADS {
        // The smallest budget (a multiple of 8) at which the interpreter builds both structs.
        let mut edge = None;
        for budget in (8..=400u64).step_by(8) {
            let prog = write_prog(&format!("budget_{payload}"), &budget_source(payload, init, budget));
            if interp(&prog, &[]).2 == 0 {
                edge = Some(budget);
                break;
            }
        }
        let edge = edge.unwrap_or_else(|| panic!("{payload}: no budget up to 400 builds the two structs"));
        for budget in [edge, edge - 8] {
            let prog = write_prog(&format!("budget_{payload}_{budget}"), &budget_source(payload, init, budget));
            let want = interp(&prog, &[]);
            assert_eq!(want.2 == 0, budget == edge, "{payload}: the interpreter's edge is not at {edge}");
            for opt in ["-O0", "-O2"] {
                let got = san_c(&prog, opt, &[]);
                assert_eq!(got, want, "{payload} budget {budget} {opt}: C differs from the interpreter (stdout, stderr, status)");
            }
        }
        eprintln!("{payload}: the interpreter and C build both structs from a budget of {edge} bytes");
    }
}

// Lane 524 (B-1548, mutant (e) of cgen.rs `owned_code_in`, the `Result` arm: the Ok test `tag == 0` becomes `tag != 0`): the two
// 445c probe shapes the 18 tests above let through. `result_by_tag_` programs take the by-tag free of a whole `Result`: q07 takes the
// Err arm with a unique record that owns a Bytes (an invalid free under (e)), q20 drops a `Result` of a holder unmatched (live blocks
// 439 and 872 against 6 under (e), with no sanitizer report, so the live-block comparison is the kill).

/// 445c probe q07: an Err arm taken whose payload is a unique record holding a Bytes, read, consumed, and left to the by-tag free.
#[test]
fn result_by_tag_err_arm_taken_with_a_bytes_payload_is_freed_once() {
    check_against("leak445_h_res_err_bytes", "leak445_h_res_err_bytes_ctl");
}

/// 445c probe q20: a `Result` of a holder dropped unmatched (`discard`, a callee that drops it, an unused call value).
#[test]
fn result_by_tag_holder_dropped_unmatched_leaves_no_block() {
    check_against("leak445_h_res_unmatched", "leak445_h_res_unmatched_ctl");
}

#[test]
fn b1553_queued_channel_drop_and_cancelled_worker_channel_are_flat() {
    let cases: &[(&str, &str)] = &[
        (
            "b1553_queued_bytes",
            "pub fn main() with Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let c = channel(4, Block);\n\
                     discard send(c, bytes_new(64));\n\
                     discard send(c, bytes_new(64));\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i);\n\
             }\n",
        ),
        (
            "b1553_queued_holder",
            "unique type T { v: Int, l: Option[T], r: Option[T] }\n\
             unique type H { t: Option[T], b: Bytes, k: Int }\n\
             fn mk(i: Int): H { H { t: Some(T { v: i, l: None, r: None }), b: bytes_new(32), k: i } }\n\
             pub fn main() with Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let c = channel(4, Block);\n\
                     discard send(c, mk(i));\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i);\n\
             }\n",
        ),
        (
            "b1553_cancelled_worker_local_chan",
            "fn worker() with Suspend {\n\
                 let c = channel(2, Block);\n\
                 discard send(c, bytes_new(64));\n\
                 yield();\n\
                 yield();\n\
                 print(\"unreached\", bytes_len(recv(c)));\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let h = spawn worker();\n\
                     yield();\n\
                     cancel(h);\n\
                     yield();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i);\n\
             }\n",
        ),
        (
            "b1553_cancelled_worker_shared_chan_with_queued_bytes",
            "fn worker(c: Channel[Bytes]) with Suspend {\n\
                 discard recv(c);\n\
                 discard recv(c);\n\
             }\n\
             pub fn main() with Spawn, Suspend {\n\
                 let n = 200;\n\
                 var i = 0;\n\
                 while i < n {\n\
                     let c = channel(2, Block);\n\
                     let h = spawn worker(c);\n\
                     yield();\n\
                     discard send(c, bytes_new(64));\n\
                     yield();\n\
                     cancel(h);\n\
                     discard send(c, bytes_new(64));\n\
                     yield();\n\
                     i = i + 1;\n\
                 }\n\
                 print(\"done\", i);\n\
             }\n",
        ),
    ];
    for &(name, src) in cases {
        let (_, l200) = live_blocks(&format!("{name}_200"), src);
        let (_, l400) = live_blocks(&format!("{name}_400"), &with_count(src, 400));
        assert_eq!(l200, l400, "{name}: live grew ({l200} at n=200 vs {l400} at n=400)");
        assert!(l200 <= 8, "{name}: live {l200} > 8");
        agree_under_sanitizers(name, src);
    }
}
