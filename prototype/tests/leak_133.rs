//! Lane 133 leak checks (BACKLOG B-030, B-031, B-374, B-375; DECISIONS 133.1): the leak_f25.rs pattern at n=200 and n=400.
//!
//! K2 (B-030, field assignment) and K3 (B-031, cancel unwind) were fixed by lane 010 and keep their tests in leak_f25.rs
//! (`bytes_field_assignment_frees_the_old_buffer`, `cancellation_unwind_frees_owned_bytes`); they are re-run here at
//! n=200 and n=400. K4 (B-374: channel message, struct field, Result payload) and K5 (B-375: a name moved on some paths)
//! have the programs `tests/programs/leak133_*.cm`. Each is emitted as C, built with `gcc -O2 -Wall -Werror`, run with
//! `CAIMAN_STATS=1`, and the live blocks at exit must be equal for the two counts.
//!
//! Generated files go to `scratch/leak_133/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_133");
    fs::create_dir_all(&dir).expect("create scratch/leak_133");
    dir
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
fn run(src: &Path, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

fn check(program: &str, small: u32, large: u32) {
    let src = repo_prototype().join("tests/programs").join(format!("{program}.cm"));
    let (out_small, live_small) = run(&src, program, small);
    let (out_large, live_large) = run(&src, program, large);
    eprintln!("{program}: n={small} live={live_small}; n={large} live={live_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(
        live_small, live_large,
        "{program}: live blocks grew with the iteration count (n={small}: {live_small}, n={large}: {live_large})"
    );
}

#[test]
fn k2_field_assignment_frees_the_old_buffer() {
    check("field_bytes_1_ok_assign_frees_old", 200, 400);
}

#[test]
fn k3_cancel_unwind_frees_owned_bytes() {
    let dir = repo_prototype().join("tests/programs");
    for n in [200, 400] {
        let (_, with_bytes) = run(&dir.join("cancel_bytes_1_ok_unwind_frees_owned.cm"), "cancel_bytes_1_ok_unwind_frees_owned", n);
        let (_, baseline) = run(&dir.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), "cancel_bytes_0_ok_baseline_no_bytes", n);
        assert_eq!(with_bytes, baseline, "n={n}: cancelled riverflows leaked Bytes buffers");
    }
}

#[test]
fn k4_channel_message_dropped_is_freed() {
    check("leak133_k4_1_channel_message_dropped", 200, 400);
}

#[test]
fn k4_struct_field_bytes_is_freed() {
    check("leak133_k4_2_struct_field", 200, 400);
}

#[test]
fn k4_result_payload_is_freed() {
    check("leak133_k4_3_result_payload", 200, 400);
}

#[test]
fn k5_moved_by_send_on_one_path_is_freed_on_the_other() {
    check("leak133_k5_1_moved_by_send_on_one_path", 200, 400);
}

#[test]
fn k5_moved_into_struct_or_call_on_some_paths_is_freed_on_the_others() {
    check("leak133_k5_2_moved_into_struct_on_one_path", 200, 400);
}

/// B-683: a block yields an owned Bytes temporary into a `borrow` parameter (`h({ var b = bytes_new(4096); b })`); the
/// temporary is freed after the call, so the live blocks do not grow with n and stay at most 10 at exit.
#[test]
fn block_yield_borrow_argument_frees_the_temporary() {
    let src = repo_prototype().join("tests/programs/b683_0_block_yield_loop.cm");
    let (_, small) = run(&src, "b683_0_block_yield_loop", 1000);
    let (_, large) = run(&src, "b683_0_block_yield_loop", 20000);
    eprintln!("b683_0_block_yield_loop: n=1000 live={small}; n=20000 live={large}");
    assert_eq!(small, large, "live blocks grew with n (n=1000: {small}, n=20000: {large})");
    assert!(large <= 10, "a block-yielded borrow argument leaked: {large} live blocks at exit");
}

/// B-683: the `if` and `match` forms of a yielded owned buffer (the same site as the block form) are freed too.
#[test]
fn block_yield_if_and_match_arms_free_the_temporary() {
    check("b683_4_if_match_yield_loop", 200, 400);
}
