//! Lane 903 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-2082, B-2077, B-2078, B-2092, B-2062; checks C1 to C3 of the goal),
//! and lane 925 (B-2265): the `out_`, `san_` and `live_` pins of the counted-record block temporaries (`h01` to `h07`, control `c903_hc1_ctl`).
//!
//! An owned `Option` or `Result` payload (or Bytes) that a field read or a block made and that only a tag test or a comparison reads
//! (`tests/programs/c903_*.cm`). Each program runs its shape in a loop of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c903_c1_bound_twin_option_to_borrow`'s;
//! - `mir_`: `--run-mir` prints the interpreter's lines.
//! - `pin_`: the controls `c903_c1` to `c903_c6` and `c903_14` print the interpreter's lines from C at -O0 and -O2 with no sanitizer
//!   report, and from the debug-heap build with no `not live` line.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_903/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c903_c1_bound_twin_option_to_borrow";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_903");
    fs::create_dir_all(&dir).expect("create scratch/leak_903");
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

fn cc(c: &Path, exe: &Path, flags: &[&str]) {
    let out = Command::new("cc").args(flags).arg("-o").arg(exe).arg(c).arg("-lm").output().expect("run cc");
    assert!(out.status.success(), "cc {flags:?} failed for {}: {}", c.display(), text(&out.stderr));
}

/// One sanitized run of `name` at -O0 and at -O2: (opt, exit status, stdout, stderr) each. `tag` keeps the files of two tests apart.
fn sanitized_runs(tag: &str, name: &str) -> Vec<(&'static str, Option<i32>, String, String)> {
    let src = program(name);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}.c"));
    emit(&src, &c, &[], false);
    let mut runs = Vec::new();
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("{tag}__{name}{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run the program");
        if let Some(msg) = common::sanitizer_setup_error(&text(&out.stderr)) {
            panic!("{name} {opt}: {msg}");
        }
        let _ = fs::remove_file(&exe);
        runs.push((opt, out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    runs
}

/// `out_`: the C of `name` built at -O0 and -O2 with the sanitizers prints the interpreter's lines.
fn same_output(name: &str) {
    let want = interp(&program(name));
    for (opt, _, stdout, _) in sanitized_runs("out", name) {
        let first = stdout.lines().zip(want.lines()).find(|(a, b)| a != b);
        assert_eq!(stdout, want, "{name} {opt}: C prints other lines than the interpreter (first differing line, C then interpreter: {first:?})");
    }
}

/// `san_`: the C of `name` built at -O0 and -O2 with the sanitizers exits 0 and writes no report.
fn no_report(name: &str) {
    for (opt, code, _, err) in sanitized_runs("san", name) {
        let first = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m)));
        if let Some(line) = first {
            panic!("{name} {opt}: a sanitizer report: {line}\n{}", head(&err, 1500));
        }
        assert_eq!(code, Some(0), "{name} {opt}: exit {code:?}: {}", head(&err, 800));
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
    cc(&c, &exe, &["-O0", "-g", "-Wall", "-Werror"]);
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

/// Runs `name` with its loop count set to `n`: the C is built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; the printed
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
    cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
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

/// `live_`: equal live blocks at both counts, equal to the reference's.
fn live_like(tag: &str, name: &str, reference: &str) {
    let (small, large) = lives(tag, name);
    let (ref_small, ref_large) = lives(tag, reference);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; reference {reference}: n=200 live={ref_small}; n=400 live={ref_large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ref_small, ref_large), "{name}: live blocks differ from the reference {reference}");
}

/// `pin_`: a control is right from C (the interpreter's lines, no sanitizer report) and from the debug-heap build.
fn pinned(name: &str) {
    same_output(name);
    no_report(name);
    debug_heap(name);
}

/// The `--run-mir` stdout for `src`, compared with the interpreter's.
fn mir_lines(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let out = Command::new(BIN).arg("--run-mir").arg(&src).output().expect("run --run-mir");
    assert!(out.status.success(), "{name}: --run-mir failed: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), want, "{name}: --run-mir prints other lines than the interpreter");
}

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $mir:ident, $name:expr;)*) => {
        $(
            #[test]
            fn $out() {
                same_output($name);
            }

            #[test]
            fn $san() {
                no_report($name);
            }

            #[test]
            fn $heap() {
                debug_heap($name);
            }

            #[test]
            fn $live() {
                live_like(stringify!($live), $name, CONTROL);
            }

            #[test]
            fn $mir() {
                mir_lines($name);
            }
        )*
    };
}

// ---- B-2082, B-2077, B-2078, B-2092: an owned Option or Result (or Bytes) payload that only a tag test or a comparison reads ----
shapes! {
    out_01_named_node_option_match_borrows_payload, san_01_named_node_option_match_borrows_payload, heap_01_named_node_option_match_borrows_payload, live_01_named_node_option_match_borrows_payload, mir_01_named_node_option_match_borrows_payload, "c903_01_named_node_option_match_borrows_payload";
    out_02_named_node_option_match_scalar, san_02_named_node_option_match_scalar, heap_02_named_node_option_match_scalar, live_02_named_node_option_match_scalar, mir_02_named_node_option_match_scalar, "c903_02_named_node_option_match_scalar";
    out_03_block_holder_option_to_borrow, san_03_block_holder_option_to_borrow, heap_03_block_holder_option_to_borrow, live_03_block_holder_option_to_borrow, mir_03_block_holder_option_to_borrow, "c903_03_block_holder_option_to_borrow";
    out_04_block_holder_option_eq_none, san_04_block_holder_option_eq_none, heap_04_block_holder_option_eq_none, live_04_block_holder_option_eq_none, mir_04_block_holder_option_eq_none, "c903_04_block_holder_option_eq_none";
    out_05_match_holder_option_to_borrow, san_05_match_holder_option_to_borrow, heap_05_match_holder_option_to_borrow, live_05_match_holder_option_to_borrow, mir_05_match_holder_option_to_borrow, "c903_05_match_holder_option_to_borrow";
    out_06_if_holder_option_two_arms, san_06_if_holder_option_two_arms, heap_06_if_holder_option_two_arms, live_06_if_holder_option_two_arms, mir_06_if_holder_option_two_arms, "c903_06_if_holder_option_two_arms";
    out_07_block_holder_binding_field_is_some, san_07_block_holder_binding_field_is_some, heap_07_block_holder_binding_field_is_some, live_07_block_holder_binding_field_is_some, mir_07_block_holder_binding_field_is_some, "c903_07_block_holder_binding_field_is_some";
    out_08_bytes_block_eq_fresh_bytes, san_08_bytes_block_eq_fresh_bytes, heap_08_bytes_block_eq_fresh_bytes, live_08_bytes_block_eq_fresh_bytes, mir_08_bytes_block_eq_fresh_bytes, "c903_08_bytes_block_eq_fresh_bytes";
    out_09_let_field_chain_eq_none, san_09_let_field_chain_eq_none, heap_09_let_field_chain_eq_none, live_09_let_field_chain_eq_none, mir_09_let_field_chain_eq_none, "c903_09_let_field_chain_eq_none";
    out_10_let_copy_chain_ne_none, san_10_let_copy_chain_ne_none, heap_10_let_copy_chain_ne_none, live_10_let_copy_chain_ne_none, mir_10_let_copy_chain_ne_none, "c903_10_let_copy_chain_ne_none";
    out_11_with_value_option_eq_none, san_11_with_value_option_eq_none, heap_11_with_value_option_eq_none, live_11_with_value_option_eq_none, mir_11_with_value_option_eq_none, "c903_11_with_value_option_eq_none";
    out_12_with_value_option_borrow_arg, san_12_with_value_option_borrow_arg, heap_12_with_value_option_borrow_arg, live_12_with_value_option_borrow_arg, mir_12_with_value_option_borrow_arg, "c903_12_with_value_option_borrow_arg";
    out_13_with_value_option_ne_none, san_13_with_value_option_ne_none, heap_13_with_value_option_ne_none, live_13_with_value_option_ne_none, mir_13_with_value_option_ne_none, "c903_13_with_value_option_ne_none";
}

// ---- lane 924 (B-2247, B-2282, B-2266): the lane 903 probes v01 to v08 (sound on head, 6/6 live at both counts, equal to the control); v00 is pinned below ----
shapes! {
    out_v01_var_moved_in_block_reassigned, san_v01_var_moved_in_block_reassigned, heap_v01_var_moved_in_block_reassigned, live_v01_var_moved_in_block_reassigned, mir_v01_var_moved_in_block_reassigned, "c903_v01_var_moved_in_block_reassigned";
    out_v02_cond_move_if_arm, san_v02_cond_move_if_arm, heap_v02_cond_move_if_arm, live_v02_cond_move_if_arm, mir_v02_cond_move_if_arm, "c903_v02_cond_move_if_arm";
    out_v03_cond_move_match_arm, san_v03_cond_move_match_arm, heap_v03_cond_move_match_arm, live_v03_cond_move_match_arm, mir_v03_cond_move_match_arm, "c903_v03_cond_move_match_arm";
    out_v04_chain_eq, san_v04_chain_eq, heap_v04_chain_eq, live_v04_chain_eq, mir_v04_chain_eq, "c903_v04_chain_eq";
    out_v05_field_let_chain_eq, san_v05_field_let_chain_eq, heap_v05_field_let_chain_eq, live_v05_field_let_chain_eq, mir_v05_field_let_chain_eq, "c903_v05_field_let_chain_eq";
    out_v06_outer_let_of_field_then_block, san_v06_outer_let_of_field_then_block, heap_v06_outer_let_of_field_then_block, live_v06_outer_let_of_field_then_block, mir_v06_outer_let_of_field_then_block, "c903_v06_outer_let_of_field_then_block";
    out_v07_early_continue, san_v07_early_continue, heap_v07_early_continue, live_v07_early_continue, mir_v07_early_continue, "c903_v07_early_continue";
    out_v08_rec_field_of_block_chain, san_v08_rec_field_of_block_chain, heap_v08_rec_field_of_block_chain, live_v08_rec_field_of_block_chain, mir_v08_rec_field_of_block_chain, "c903_v08_rec_field_of_block_chain";
}

// ---- the controls: the bound twin (CONTROL, live_ above) and the other bound twins; B-2062 (c903_14) is pinned: 6/6 on the base ----
#[test]
fn pin_c1() {
    pinned("c903_c1_bound_twin_option_to_borrow");
}

#[test]
fn pin_c2() {
    pinned("c903_c2_bound_twin_holder_is_some");
}

#[test]
fn pin_c3() {
    pinned("c903_c3_bound_twin_bytes_eq");
}

#[test]
fn pin_c4() {
    pinned("c903_c4_bound_twin_option_ne_none");
}

#[test]
fn pin_c5() {
    pinned("c903_c5_plain_record_field_borrow");
}

#[test]
fn pin_c6() {
    pinned("c903_c6_bound_twin_holder_result_eq_ok");
}

#[test]
fn pin_14() {
    pinned("c903_14_pin_holder_result_eq_ok");
}

#[test]
fn pin_v00_ctl() {
    pinned("c903_v00_ctl");
}

// ---- lane 925 (B-2265): the counted-record block temporaries the statement already releases (field read, third alternative, through a block, an if, a match and a nested block); guards the lane 925 change (D) of `field`. Each reads 6/6 on the base and the fixed compiler, equal to the control c903_hc1_ctl's ----
macro_rules! shapes_h {
    ($($out:ident, $san:ident, $live:ident, $name:expr;)*) => {
        $(
            #[test]
            fn $out() {
                same_output($name);
            }

            #[test]
            fn $san() {
                no_report($name);
            }

            #[test]
            fn $live() {
                live_like(stringify!($live), $name, "c903_hc1_ctl");
            }
        )*
    };
}

shapes_h! {
    out_h01_str_rec_block_let, san_h01_str_rec_block_let, live_h01_str_rec_block_let, "c903_h01_str_rec_block_let";
    out_h02_str_rec_if, san_h02_str_rec_if, live_h02_str_rec_if, "c903_h02_str_rec_if";
    out_h03_str_rec_match, san_h03_str_rec_match, live_h03_str_rec_match, "c903_h03_str_rec_match";
    out_h07_nested_str_block, san_h07_nested_str_block, live_h07_nested_str_block, "c903_h07_nested_str_block";
}
