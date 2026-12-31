//! Lane 579 sanitizer, debug-heap and live-block checks (B-2003, REVIEW2 BK1; checks C1 and C2 of the goal).
//!
//! A statement that drops a record field read through a lane 120 node (`discard mkn(i).w;`, `mkn(i).w;`, `discard mkh(i).n.w;`,
//! `discard { mkn(i) }.w;`, their named twins, a `borrow` or a by-value parameter's `discard n.w;`) frees nothing there: the field is
//! a view of the node's storage, and the node frees it once. Each program `tests/programs/c579_*.cm` runs its shapes in a loop of `n`
//! rounds (`let n = 200;`):
//! - `san_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   with `ASAN_OPTIONS=detect_leaks=1` exits 0, writes no sanitizer report and prints the interpreter's lines;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `gcc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c579_c1_control`'s; the riverflow program
//!   c579_16 is compared with itself only, and the holder form c579_03 may leave the holder's own two buffers a round (`a` and `w.b`,
//!   B-546's class: at most 400 more live blocks at n=400 than at n=200).
//! The pins `c579_p1` and `c579_p2` and the control pass on the base and on the head.
//!
//! Generated files go to `scratch/leak_579/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c579_c1_control";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_579");
    fs::create_dir_all(&dir).expect("create scratch/leak_579");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn head(s: &str, n: usize) -> &str {
    // The core map reads every identifier of a test file as a std name (tools/core_map.py), so this file avoids the names of std functions.
    let mut k = if s.len() < n { s.len() } else { n };
    while !s.is_char_boundary(k) {
        k -= 1;
    }
    &s[..k]
}

/// The interpreter's stdout for `src` (the reference every C run is compared with).
fn interp(src: &Path) -> String {
    let out = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(out.status.success(), "{}: the interpreter failed: {}", src.display(), text(&out.stderr));
    text(&out.stdout)
}

fn emit(src: &Path, c: &Path, flags: &[&str], trace: bool) {
    let mut cmd = Command::new(BIN);
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    let out = cmd.arg("--emit-c").args(flags).arg(src).arg("-o").arg(c).output().expect("run --emit-c");
    assert!(out.status.success(), "--emit-c {flags:?} failed for {}: {}", src.display(), text(&out.stderr));
}

fn gcc(c: &Path, exe: &Path, flags: &[&str]) {
    let out = Command::new("gcc").args(flags).arg("-o").arg(exe).arg(c).arg("-lm").output().expect("run gcc");
    assert!(out.status.success(), "gcc {flags:?} failed for {}: {}", c.display(), text(&out.stderr));
}

/// `san_`: the C of `name` built at -O0 and -O2 with the sanitizers, run with leak detection: exit 0, no report, the interpreter's lines.
fn sanitized(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("san__{name}.c"));
    emit(&src, &c, &[], false);
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("san__{name}{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        gcc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
        let _ = fs::remove_file(&exe);
        let err = text(&out.stderr);
        let first = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m)));
        if let Some(line) = first {
            panic!("{name} {opt}: a sanitizer report: {line}\n{}", head(&err, 1500));
        }
        assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), head(&err, 800));
        assert_eq!(text(&out.stdout), want, "{name} {opt}: C prints other lines than the interpreter");
    }
}

/// `heap_`: the `--debug-heap` build of `name` at -O0 frees no block that is not live, exits 0 and prints the interpreter's lines.
fn debug_heap(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("heap__{name}.c"));
    emit(&src, &c, &["--debug-heap"], false);
    let exe = dir.join(format!("heap__{name}"));
    gcc(&c, &exe, &["-O0", "-g", "-Wall", "-Werror"]);
    // The dump and the report a debug-heap run writes at exit go to the scratch directory, never to the current directory.
    let out = Command::new(&exe)
        .current_dir(&dir)
        .env("CAIMAN_HEAP_DUMP", dir.join(format!("heap__{name}.dump.jsonl")))
        .env("CAIMAN_ALLOC_REPORT", dir.join(format!("heap__{name}.report.json")))
        .output()
        .expect("run the debug-heap build");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    let not_live = err.lines().find(|l| l.contains("not live"));
    if let Some(line) = not_live {
        panic!("{name}: the debug heap: {line}");
    }
    assert!(out.status.success(), "{name}: the debug-heap build exits {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(text(&out.stdout), want, "{name}: the debug-heap build prints other lines than the interpreter");
}

/// The values the program printed, one per line, from a run with `CAIMAN_TRACE=on` (which wraps each printed line in a `step` line).
fn printed(trace_out: &str) -> String {
    trace_out.lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|v| format!("{v}\n")).collect()
}

/// Runs `name` with its loop count set to `n`: the C is built with `gcc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; the printed
/// lines must equal the interpreter's at that count. Returns the live blocks at exit. `tag` (the calling test's name) is in every
/// generated file name, so two tests that run the same program (the control) never write or run the same file in parallel.
fn live_at(tag: &str, name: &str, n: u32) -> u64 {
    let body = fs::read_to_string(program(name)).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line to set the count");
    let dir = scratch();
    let src = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&src, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    emit(&src, &c, &[], true);
    let exe = dir.join(format!("{tag}__{name}_{n}"));
    gcc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
    let out = Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    assert!(out.status.success(), "{name} at n={n}: exit {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(printed(&text(&out.stdout)), interp(&src), "{name} at n={n}: C prints other lines than the interpreter");
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    live.parse().expect("live is a number")
}

/// The live blocks of `name` at n=200 and n=400.
fn lives(tag: &str, name: &str) -> (u64, u64) {
    (live_at(tag, name, 200), live_at(tag, name, 400))
}

/// `live_`: equal live blocks at both counts, equal to the control's.
fn live_like_control(tag: &str, name: &str) {
    let (small, large) = lives(tag, name);
    let (ctl_small, ctl_large) = lives(tag, CONTROL);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; control {CONTROL}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {CONTROL}");
}

// ---- C1: the BK1 shapes of B-2003 (v24, v26, v46, v67, g20) ----
#[test]
fn san_01_discard_node_call_field() {
    sanitized("c579_01_discard_node_call_field");
}

#[test]
fn heap_01_discard_node_call_field() {
    debug_heap("c579_01_discard_node_call_field");
}

#[test]
fn live_01_discard_node_call_field() {
    live_like_control("live_01", "c579_01_discard_node_call_field");
}

#[test]
fn san_02_stmt_node_call_field() {
    sanitized("c579_02_stmt_node_call_field");
}

#[test]
fn heap_02_stmt_node_call_field() {
    debug_heap("c579_02_stmt_node_call_field");
}

#[test]
fn live_02_stmt_node_call_field() {
    live_like_control("live_02", "c579_02_stmt_node_call_field");
}

#[test]
fn san_03_discard_holder_node_field() {
    sanitized("c579_03_discard_holder_node_field");
}

#[test]
fn heap_03_discard_holder_node_field() {
    debug_heap("c579_03_discard_holder_node_field");
}

/// The holder form: memory-safe (the `san_` and `heap_` tests), and its live blocks grow by at most the holder's own two buffers a round
/// (`a` and `w.b`, B-546's class, which this lane does not free).
#[test]
fn live_03_discard_holder_node_field() {
    let name = "c579_03_discard_holder_node_field";
    let (small, large) = lives("live_03", name);
    eprintln!("{name}: n=200 live={small}; n=400 live={large} (at most 400 more at n=400: the holder's own buffers, B-546)");
    assert!(large >= small && large - small <= 400, "{name}: live blocks n=200 {small}, n=400 {large}: more than 2 a round");
}

#[test]
fn san_04_discard_block_node_field() {
    sanitized("c579_04_discard_block_node_field");
}

#[test]
fn heap_04_discard_block_node_field() {
    debug_heap("c579_04_discard_block_node_field");
}

#[test]
fn live_04_discard_block_node_field() {
    live_like_control("live_04", "c579_04_discard_block_node_field");
}

#[test]
fn san_05_discard_node_option_record() {
    sanitized("c579_05_discard_node_option_record");
}

#[test]
fn heap_05_discard_node_option_record() {
    debug_heap("c579_05_discard_node_option_record");
}

#[test]
fn live_05_discard_node_option_record() {
    live_like_control("live_05", "c579_05_discard_node_option_record");
}

// ---- C1: their named twins (the normal form of goal 576 does not fix them) ----
#[test]
fn san_06_named_discard_node_field() {
    sanitized("c579_06_named_discard_node_field");
}

#[test]
fn heap_06_named_discard_node_field() {
    debug_heap("c579_06_named_discard_node_field");
}

#[test]
fn live_06_named_discard_node_field() {
    live_like_control("live_06", "c579_06_named_discard_node_field");
}

#[test]
fn san_07_named_stmt_node_field() {
    sanitized("c579_07_named_stmt_node_field");
}

#[test]
fn heap_07_named_stmt_node_field() {
    debug_heap("c579_07_named_stmt_node_field");
}

#[test]
fn live_07_named_stmt_node_field() {
    live_like_control("live_07", "c579_07_named_stmt_node_field");
}

#[test]
fn san_08_named_holder_node_field() {
    sanitized("c579_08_named_holder_node_field");
}

#[test]
fn heap_08_named_holder_node_field() {
    debug_heap("c579_08_named_holder_node_field");
}

#[test]
fn live_08_named_holder_node_field() {
    live_like_control("live_08", "c579_08_named_holder_node_field");
}

#[test]
fn san_09_named_block_node_field() {
    sanitized("c579_09_named_block_node_field");
}

#[test]
fn heap_09_named_block_node_field() {
    debug_heap("c579_09_named_block_node_field");
}

#[test]
fn live_09_named_block_node_field() {
    live_like_control("live_09", "c579_09_named_block_node_field");
}

#[test]
fn san_10_named_node_option_record() {
    sanitized("c579_10_named_node_option_record");
}

#[test]
fn heap_10_named_node_option_record() {
    debug_heap("c579_10_named_node_option_record");
}

#[test]
fn live_10_named_node_option_record() {
    live_like_control("live_10", "c579_10_named_node_option_record");
}

// ---- C1: the siblings of F4 (parameters, a read after the discard, payload kinds, roots and positions, a riverflow) ----
#[test]
fn san_11_borrow_param_discard() {
    sanitized("c579_11_borrow_param_discard");
}

#[test]
fn heap_11_borrow_param_discard() {
    debug_heap("c579_11_borrow_param_discard");
}

#[test]
fn live_11_borrow_param_discard() {
    live_like_control("live_11", "c579_11_borrow_param_discard");
}

#[test]
fn san_12_byvalue_param_discard() {
    sanitized("c579_12_byvalue_param_discard");
}

#[test]
fn heap_12_byvalue_param_discard() {
    debug_heap("c579_12_byvalue_param_discard");
}

#[test]
fn live_12_byvalue_param_discard() {
    live_like_control("live_12", "c579_12_byvalue_param_discard");
}

#[test]
fn san_13_named_discard_then_read() {
    sanitized("c579_13_named_discard_then_read");
}

#[test]
fn heap_13_named_discard_then_read() {
    debug_heap("c579_13_named_discard_then_read");
}

#[test]
fn live_13_named_discard_then_read() {
    live_like_control("live_13", "c579_13_named_discard_then_read");
}

#[test]
fn san_14_payload_kinds() {
    sanitized("c579_14_payload_kinds");
}

#[test]
fn heap_14_payload_kinds() {
    debug_heap("c579_14_payload_kinds");
}

#[test]
fn live_14_payload_kinds() {
    live_like_control("live_14", "c579_14_payload_kinds");
}

#[test]
fn san_15_roots_and_positions() {
    sanitized("c579_15_roots_and_positions");
}

#[test]
fn heap_15_roots_and_positions() {
    debug_heap("c579_15_roots_and_positions");
}

#[test]
fn live_15_roots_and_positions() {
    live_like_control("live_15", "c579_15_roots_and_positions");
}

#[test]
fn san_16_riverflow_discard() {
    sanitized("c579_16_riverflow_discard");
}

#[test]
fn heap_16_riverflow_discard() {
    debug_heap("c579_16_riverflow_discard");
}

/// The riverflow form: equal live blocks at both counts (check C2 compares it with itself only, not with the control).
#[test]
fn live_16_riverflow_discard() {
    let name = "c579_16_riverflow_discard";
    let (small, large) = lives("live_16", name);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
}

// ---- C2: the pins and the control, right on the base and on the head ----
#[test]
fn san_p1_pin_holder_and_plain() {
    sanitized("c579_p1_pin_holder_and_plain");
}

#[test]
fn heap_p1_pin_holder_and_plain() {
    debug_heap("c579_p1_pin_holder_and_plain");
}

#[test]
fn san_p2_pin_no_free() {
    sanitized("c579_p2_pin_no_free");
}

#[test]
fn heap_p2_pin_no_free() {
    debug_heap("c579_p2_pin_no_free");
}

#[test]
fn san_c1_control() {
    sanitized(CONTROL);
}

#[test]
fn heap_c1_control() {
    debug_heap(CONTROL);
}
