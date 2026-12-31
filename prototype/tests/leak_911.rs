//! Lane 923 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-2277, B-2284, B-1854 escape half, B-2283, B-1973; checks C1 to C3 of the goal).
//!
//! Two causes leave a use after free or a double free on the base: a block-local call-result field owner that the block frees while its
//! value (a `Bytes` or a node field) is still read after the block ends (`{ let b = mkn(i).buf; b } == bytes_new(3)`, c911_27 to c911_30,
//! c911_01 to c911_09, c911_17 to c911_19, c911_23 to c911_24) and a tag test on a node field view that frees the payload twice
//! (`if { let x = mkhn(i); x }.n.r is Ok(_)`, c911_20 to c911_22, c911_25, c911_26). Each program runs its shape in a loop of `n`
//! rounds (`let n = 200;`); the controls c911_c01 to c911_c11 are the bound twins and the clean shapes of the same families:
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report (the heap-use-after-free and double free of the base);
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c911_c01_bound_eq`'s (6 and 6);
//! - `mir_`: `--run-mir` prints the interpreter's lines (the x-series c911_31 to c911_45 have no `mir_` test: their `--run-mir`
//!   fails on the base and on the fix alike, stream A3);
//! - `pin_`: the controls print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, and from the debug-heap build
//!   with no `not live` line.
//! Leak detection is `detect_leaks=1` in every sanitizer build. On this Mac that needs the Homebrew clang shim first on PATH
//! (`PATH=../tools/macos/bin:$PATH cargo test ...`): Apple's AddressSanitizer aborts on `detect_leaks=1`, so an Apple clang abort
//! means a wrong setup, not a result. Generated files go to `scratch/leak_911/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c911_c01_bound_eq";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_911");
    fs::create_dir_all(&dir).expect("create scratch/leak_911");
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

/// The program's stdout from a run with `CAIMAN_TRACE=on`, without the trace: a printed line appears as a `step` line (`step N: ... prints: V`)
/// and is kept as `V`; the other `step` and `trace:` lines are dropped. A `raw_line` writes its line to stdout without a `step` line.
fn printed(trace_out: &str) -> String {
    trace_out
        .lines()
        .filter_map(|l| {
            if let Some((_, v)) = l.split_once(" prints: ") {
                Some(format!("{v}\n"))
            } else if l.starts_with("step ") || l.starts_with("trace:") {
                None
            } else {
                Some(format!("{l}\n"))
            }
        })
        .collect()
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

/// `live_`: equal live blocks at both counts, equal to the control's.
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

/// The same four checks for a program whose `--run-mir` fails on the base and on the fix alike (stream A3): no `mir_` test.
macro_rules! shapes_nomir {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $name:expr;)*) => {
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
        )*
    };
}

// ---- B-2277, B-2284 (the block-local call-result field owner), B-1854 (escape half), B-2283 and B-1973 (node field views): pins ----
shapes! {    out_01_blk_eq, san_01_blk_eq, heap_01_blk_eq, live_01_blk_eq, mir_01_blk_eq, "c911_01_blk_eq";
    out_02_blk_borrow_arg_peek, san_02_blk_borrow_arg_peek, heap_02_blk_borrow_arg_peek, live_02_blk_borrow_arg_peek, mir_02_blk_borrow_arg_peek, "c911_02_blk_borrow_arg_peek";
    out_03_let_blk_peek, san_03_let_blk_peek, heap_03_let_blk_peek, live_03_let_blk_peek, mir_03_let_blk_peek, "c911_03_let_blk_peek";
    out_04_let_blk_copy_peek, san_04_let_blk_copy_peek, heap_04_let_blk_copy_peek, live_04_let_blk_copy_peek, mir_04_let_blk_copy_peek, "c911_04_let_blk_copy_peek";
    out_05_plain_rec_blk_eq, san_05_plain_rec_blk_eq, heap_05_plain_rec_blk_eq, live_05_plain_rec_blk_eq, mir_05_plain_rec_blk_eq, "c911_05_plain_rec_blk_eq";
    out_06_if_blk_peek, san_06_if_blk_peek, heap_06_if_blk_peek, live_06_if_blk_peek, mir_06_if_blk_peek, "c911_06_if_blk_peek";
    out_07_match_arm_peek, san_07_match_arm_peek, heap_07_match_arm_peek, live_07_match_arm_peek, mir_07_match_arm_peek, "c911_07_match_arm_peek";
    out_08_while_cond, san_08_while_cond, heap_08_while_cond, live_08_while_cond, mir_08_while_cond, "c911_08_while_cond";
    out_09_nested_blk, san_09_nested_blk, heap_09_nested_blk, live_09_nested_blk, mir_09_nested_blk, "c911_09_nested_blk";
    out_10_blk_let_holder_nr_is, san_10_blk_let_holder_nr_is, heap_10_blk_let_holder_nr_is, live_10_blk_let_holder_nr_is, mir_10_blk_let_holder_nr_is, "c911_10_blk_let_holder_nr_is";
    out_11_blk_wn_n_r, san_11_blk_wn_n_r, heap_11_blk_wn_n_r, live_11_blk_wn_n_r, mir_11_blk_wn_n_r, "c911_11_blk_wn_n_r";
    out_12_match_arm_node_r, san_12_match_arm_node_r, heap_12_match_arm_node_r, live_12_match_arm_node_r, mir_12_match_arm_node_r, "c911_12_match_arm_node_r";
    out_13_copy_node_r, san_13_copy_node_r, heap_13_copy_node_r, live_13_copy_node_r, mir_13_copy_node_r, "c911_13_copy_node_r";
    out_14_blk_holder_n_r_is, san_14_blk_holder_n_r_is, heap_14_blk_holder_n_r_is, live_14_blk_holder_n_r_is, mir_14_blk_holder_n_r_is, "c911_14_blk_holder_n_r_is";
    out_15_blk_let_node_r_is, san_15_blk_let_node_r_is, heap_15_blk_let_node_r_is, live_15_blk_let_node_r_is, mir_15_blk_let_node_r_is, "c911_15_blk_let_node_r_is";
    out_16_if_blk_let_node_r_is, san_16_if_blk_let_node_r_is, heap_16_if_blk_let_node_r_is, live_16_if_blk_let_node_r_is, mir_16_if_blk_let_node_r_is, "c911_16_if_blk_let_node_r_is";
    out_17_b1854_let_peek, san_17_b1854_let_peek, heap_17_b1854_let_peek, live_17_b1854_let_peek, mir_17_b1854_let_peek, "c911_17_b1854_let_peek";
    out_18_b1854_holder_peek, san_18_b1854_holder_peek, heap_18_b1854_holder_peek, live_18_b1854_holder_peek, mir_18_b1854_holder_peek, "c911_18_b1854_holder_peek";
    out_19_b2193_ne_holder, san_19_b2193_ne_holder, heap_19_b2193_ne_holder, live_19_b2193_ne_holder, mir_19_b2193_ne_holder, "c911_19_b2193_ne_holder";
    out_20_b1973_s02_if_block_n, san_20_b1973_s02_if_block_n, heap_20_b1973_s02_if_block_n, live_20_b1973_s02_if_block_n, mir_20_b1973_s02_if_block_n, "c911_20_b1973_s02_if_block_n";
    out_21_b1973_n18_two_arms, san_21_b1973_n18_two_arms, heap_21_b1973_n18_two_arms, live_21_b1973_n18_two_arms, mir_21_b1973_n18_two_arms, "c911_21_b1973_n18_two_arms";
    out_22_b2192_let_if, san_22_b2192_let_if, heap_22_b2192_let_if, live_22_b2192_let_if, mir_22_b2192_let_if, "c911_22_b2192_let_if";
    out_23_arena_try, san_23_arena_try, heap_23_arena_try, live_23_arena_try, mir_23_arena_try, "c911_23_arena_try";
    out_24_arena_plain, san_24_arena_plain, heap_24_arena_plain, live_24_arena_plain, mir_24_arena_plain, "c911_24_arena_plain";
    out_25_b1973_s04_wn_node, san_25_b1973_s04_wn_node, heap_25_b1973_s04_wn_node, live_25_b1973_s04_wn_node, mir_25_b1973_s04_wn_node, "c911_25_b1973_s04_wn_node";
    out_26_block_node_holder_node_field_result_tag, san_26_block_node_holder_node_field_result_tag, heap_26_block_node_holder_node_field_result_tag, live_26_block_node_holder_node_field_result_tag, mir_26_block_node_holder_node_field_result_tag, "c911_26_block_node_holder_node_field_result_tag";
    out_27_let_node_call_bytes_block_eq, san_27_let_node_call_bytes_block_eq, heap_27_let_node_call_bytes_block_eq, live_27_let_node_call_bytes_block_eq, mir_27_let_node_call_bytes_block_eq, "c911_27_let_node_call_bytes_block_eq";
    out_28_let_node_call_bytes_copy_block_ne, san_28_let_node_call_bytes_copy_block_ne, heap_28_let_node_call_bytes_copy_block_ne, live_28_let_node_call_bytes_copy_block_ne, mir_28_let_node_call_bytes_copy_block_ne, "c911_28_let_node_call_bytes_copy_block_ne";
    out_29_let_holder_call_bytes_block_eq, san_29_let_holder_call_bytes_block_eq, heap_29_let_holder_call_bytes_block_eq, live_29_let_holder_call_bytes_block_eq, mir_29_let_holder_call_bytes_block_eq, "c911_29_let_holder_call_bytes_block_eq";
    out_30_let_holder_call_nested_bytes_copy_block_ne, san_30_let_holder_call_nested_bytes_copy_block_ne, heap_30_let_holder_call_nested_bytes_copy_block_ne, live_30_let_holder_call_nested_bytes_copy_block_ne, mir_30_let_holder_call_nested_bytes_copy_block_ne, "c911_30_let_holder_call_nested_bytes_copy_block_ne";
    out_46_cancel_kept_let, san_46_cancel_kept_let, heap_46_cancel_kept_let, live_46_cancel_kept_let, mir_46_cancel_kept_let, "c911_46_cancel_kept_let";
    out_47_cancel_kept_arg, san_47_cancel_kept_arg, heap_47_cancel_kept_arg, live_47_cancel_kept_arg, mir_47_cancel_kept_arg, "c911_47_cancel_kept_arg";
    out_48_tail_self_call, san_48_tail_self_call, heap_48_tail_self_call, live_48_tail_self_call, mir_48_tail_self_call, "c911_48_tail_self_call";
    out_49_tail_call_borrow_arg, san_49_tail_call_borrow_arg, heap_49_tail_call_borrow_arg, live_49_tail_call_borrow_arg, mir_49_tail_call_borrow_arg, "c911_49_tail_call_borrow_arg";
    out_50_sm_loop_suspend, san_50_sm_loop_suspend, heap_50_sm_loop_suspend, live_50_sm_loop_suspend, mir_50_sm_loop_suspend, "c911_50_sm_loop_suspend";
}

// ---- the x-series pins c911_31 to c911_45 (`--run-mir` fails: stream A3): the C checks only ----
shapes_nomir! {
    out_31_try_after_keep, san_31_try_after_keep, heap_31_try_after_keep, live_31_try_after_keep, "c911_31_try_after_keep";
    out_32_return_after_keep, san_32_return_after_keep, heap_32_return_after_keep, live_32_return_after_keep, "c911_32_return_after_keep";
    out_33_if_branch_loop, san_33_if_branch_loop, heap_33_if_branch_loop, live_33_if_branch_loop, "c911_33_if_branch_loop";
    out_34_continue_break, san_34_continue_break, heap_34_continue_break, live_34_continue_break, "c911_34_continue_break";
    out_35_plain_record_w, san_35_plain_record_w, heap_35_plain_record_w, live_35_plain_record_w, "c911_35_plain_record_w";
    out_36_vec_field, san_36_vec_field, heap_36_vec_field, live_36_vec_field, "c911_36_vec_field";
    out_37_logical_rhs, san_37_logical_rhs, heap_37_logical_rhs, live_37_logical_rhs, "c911_37_logical_rhs";
    out_38_with_close, san_38_with_close, heap_38_with_close, live_38_with_close, "c911_38_with_close";
    out_39_borrow_ret_call, san_39_borrow_ret_call, heap_39_borrow_ret_call, live_39_borrow_ret_call, "c911_39_borrow_ret_call";
    out_40_field_of_lent_rec, san_40_field_of_lent_rec, heap_40_field_of_lent_rec, live_40_field_of_lent_rec, "c911_40_field_of_lent_rec";
    out_41_try_in_block_after_let, san_41_try_in_block_after_let, heap_41_try_in_block_after_let, live_41_try_in_block_after_let, "c911_41_try_in_block_after_let";
    out_42_nested_loops, san_42_nested_loops, heap_42_nested_loops, live_42_nested_loops, "c911_42_nested_loops";
    out_43_match_arm_try, san_43_match_arm_try, heap_43_match_arm_try, live_43_match_arm_try, "c911_43_match_arm_try";
    out_44_two_owners_one_tail, san_44_two_owners_one_tail, heap_44_two_owners_one_tail, live_44_two_owners_one_tail, "c911_44_two_owners_one_tail";
    out_45_while_cond_try, san_45_while_cond_try, heap_45_while_cond_try, live_45_while_cond_try, "c911_45_while_cond_try";
}

// ---- the controls: right from C and from the debug heap; c911_c01_bound_eq is the live reference ----
#[test]
fn pin_01_bound_eq() {
    pinned("c911_c01_bound_eq");
}

#[test]
fn pin_02_bound_peek() {
    pinned("c911_c02_bound_peek");
}

#[test]
fn pin_03_blk_let_node_next_is() {
    pinned("c911_c03_blk_let_node_next_is");
}

#[test]
fn pin_04_bound_holder_nr_is() {
    pinned("c911_c04_bound_holder_nr_is");
}

#[test]
fn pin_05_call_holder_nr_is() {
    pinned("c911_c05_call_holder_nr_is");
}

#[test]
fn pin_06_blk_call_holder_nr_is() {
    pinned("c911_c06_blk_call_holder_nr_is");
}

#[test]
fn pin_07_blk_call_node_r_is() {
    pinned("c911_c07_blk_call_node_r_is");
}

#[test]
fn pin_08_if_holder_nr_is() {
    pinned("c911_c08_if_holder_nr_is");
}

#[test]
fn pin_09_b1854_bound() {
    pinned("c911_c09_b1854_bound");
}

#[test]
fn pin_10_b1973_s04_wn() {
    pinned("c911_c10_b1973_s04_wn");
}

#[test]
fn pin_11_scalar_tail_unchanged() {
    pinned("c911_c11_scalar_tail_unchanged");
}

fn check_inline_b2201(tag: &str, body: &str, check_live: bool) {
    let dir = scratch();
    let src = dir.join(format!("{tag}.cm"));
    fs::write(&src, body).expect("write b2201 program");
    let want = interp(&src);

    let mir = Command::new(BIN).arg("--run-mir").arg(&src).output().expect("run --run-mir");
    assert!(mir.status.success(), "{tag} --run-mir failed: {}", text(&mir.stderr));
    assert_eq!(text(&mir.stdout), want, "{tag} --run-mir differs from interpreter");

    let c = dir.join(format!("{tag}.c"));
    emit(&src, &c, &[], false);
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("{tag}{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run sanitized C");
        let _ = fs::remove_file(&exe);
        let err = text(&out.stderr);
        if let Some(line) = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m))) {
            panic!("{tag} {opt}: sanitizer report: {line}\n{}", head(&err, 1500));
        }
        assert_eq!(out.status.code(), Some(0), "{tag} {opt}: exit {:?}: {}", out.status.code(), head(&err, 800));
        assert_eq!(text(&out.stdout), want, "{tag} {opt}: C differs from interpreter");
    }

    let hc = dir.join(format!("{tag}__heap.c"));
    emit(&src, &hc, &["--debug-heap"], false);
    let hexe = dir.join(format!("{tag}__heap"));
    cc(&hc, &hexe, &["-O0", "-g", "-Wall", "-Werror"]);
    let hout = Command::new(&hexe)
        .current_dir(&dir)
        .env("CAIMAN_HEAP_DUMP", dir.join(format!("{tag}.dump.jsonl")))
        .env("CAIMAN_ALLOC_REPORT", dir.join(format!("{tag}.report.json")))
        .output()
        .expect("run debug-heap");
    let _ = fs::remove_file(&hexe);
    let herr = text(&hout.stderr);
    if let Some(line) = herr.lines().find(|l| l.contains("not live")) {
        panic!("{tag} debug-heap: {line}");
    }
    assert!(hout.status.success(), "{tag} debug-heap exit {:?}", hout.status.code());
    assert_eq!(text(&hout.stdout), want, "{tag} debug-heap differs from interpreter");

    if check_live {
        let mut live_counts = Vec::new();
        for count in [200u32, 400u32] {
            let lsrc = dir.join(format!("{tag}_{count}.cm"));
            fs::write(&lsrc, body.replace(COUNT_LINE, &format!("let n = {count};"))).expect("write counted b2201 program");
            let lc = dir.join(format!("{tag}_{count}.c"));
            emit(&lsrc, &lc, &[], true);
            let lexe = dir.join(format!("{tag}_{count}"));
            cc(&lc, &lexe, &["-O2", "-Wall", "-Werror"]);
            let lout = Command::new(&lexe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run stats");
            let _ = fs::remove_file(&lexe);
            let lerr = text(&lout.stderr);
            assert!(lout.status.success(), "{tag} n={count} exit {:?}: {}", lout.status.code(), head(&lerr, 800));
            assert_eq!(printed(&text(&lout.stdout)), interp(&lsrc), "{tag} n={count}: C differs from interpreter");
            let line = lerr.lines().find(|l| l.starts_with("stats:")).expect("stats line");
            let live: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("live u64");
            live_counts.push(live);
        }
        let (ref_small, ref_large) = lives(tag, CONTROL);
        assert_eq!(live_counts[0], live_counts[1], "{tag}: live blocks grew ({live_counts:?})");
        assert_eq!((live_counts[0], live_counts[1]), (ref_small, ref_large), "{tag}: live differs from control");
    }
}

#[test]
fn b2201_block_outer_node_field_eq_keeps_field_across_interp_mir_and_c() {
    let prog = "\
unique type N { buf: Bytes, o: Option[Bytes], next: Option[N] }
fn mkn(i: Int): N { N { buf: bytes_new(4), o: Some(bytes_new(6)), next: None } }
pub fn main() {
    let y = mkn(9);
    let a = { y.o } == Some(bytes_new(6));
    let b = y.o == Some(bytes_new(6));
    let c = Some(bytes_new(6)) == { y.o };
    let d = { y.buf } == bytes_new(4);
    print(a, b, c, d, bytes_len(y.buf));
}
";
    check_inline_b2201("b2201_exact", prog, false);
}

#[test]
fn b2201_loop_block_if_match_outer_node_field_eq_are_flat() {
    let prog = "\
unique type N { buf: Bytes, o: Option[Bytes], r: Result[ConvertError, Bytes], next: Option[N] }
fn mkn(i: Int): N { N { buf: bytes_new(4), o: Some(bytes_new(6)), r: Ok(bytes_new(5)), next: None } }
pub fn main() {
    let n = 200;
    let y = mkn(9);
    var i = 0;
    var hits = 0;
    while i < n {
        if { y.o } == Some(bytes_new(6)) { hits = hits + 1; }
        if (if i % 2 == 0 { y.o } else { None }) == Some(bytes_new(6)) { hits = hits + 1; }
        if (match i % 3 { 0 => y.o, 1 => y.o, _ => None }) == Some(bytes_new(6)) { hits = hits + 1; }
        if { y.r } != Err(ConvertError::Short) { hits = hits + 1; }
        if (if i % 2 == 0 { y.buf } else { y.buf }) == bytes_new(4) { hits = hits + 1; }
        i = i + 1;
    }
    print(hits, bytes_len(y.buf), y.o == Some(bytes_new(6)));
}
";
    check_inline_b2201("b2201_loops", prog, true);
}
