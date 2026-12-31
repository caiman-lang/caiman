//! Lane 442 leak checks (DECISIONS 117.442): B-955 (the cancel unwind of a bound `Result` whose error is a unique record or a
//! `unique enum` with a Bytes field, pinned: lane 320's D2 frees it by tag) and B-1126 (an `on_unwind` function whose only
//! resource is an arena frees it when the deadline abandons the unwind inside the block).
//!
//! Every program is emitted as C and built with `gcc -O2 -Wall -Werror`; its live blocks at exit are compared with a control at
//! two sizes (never an absolute number: channels leave one block each until exit, B-473). A second function per group builds the
//! same programs with `-fsanitize=address,undefined` at -O0 and -O2, runs them with leak detection on, and asserts that no
//! sanitizer report appears and that the output equals the interpreter's.
//!
//! Generated files go to `scratch/leak_442/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn programs() -> PathBuf {
    root().join("tests/programs")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = root().join("../scratch/leak_442").join(tag);
    fs::create_dir_all(&dir).expect("create scratch/leak_442");
    dir
}

/// Writes `file` with its loop count set to `n` under `dir`; returns the path.
fn with_count(file: &str, n: u32, dir: &Path) -> PathBuf {
    let text = fs::read_to_string(programs().join(file)).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{file} has no `{COUNT_LINE}` line to set the count");
    let prog = dir.join(format!("{}_{n}.cm", file.trim_end_matches(".cm")));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    prog
}

fn emit_c(prog: &Path) -> PathBuf {
    let c = prog.with_extension("c");
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    c
}

/// Live blocks at exit of `file` at loop count `n` (gcc -O2, CAIMAN_STATS=1); `tag` keeps parallel tests apart.
fn live_blocks(file: &str, n: u32, tag: &str) -> u64 {
    let dir = scratch(tag);
    let c = emit_c(&with_count(file, n, &dir));
    let bin = c.with_extension("");
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("live is a number")
}

/// The live blocks of `file` equal the control's at each of `sizes`.
fn equals_control(file: &str, control: &str, sizes: [u32; 2], tag: &str) {
    for n in sizes {
        let with = live_blocks(file, n, tag);
        let base = live_blocks(control, n, &format!("{tag}_ctl"));
        eprintln!("{file} n={n}: live={with}, control {control} live={base}");
        assert_eq!(with, base, "{file} at n={n}: live blocks differ from the control {control} by {}", with as i64 - base as i64);
    }
}

fn interp(prog: &Path) -> String {
    let out = Command::new(BIN).arg(prog).output().expect("run the interpreter");
    assert!(out.status.success(), "the interpreter failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The emitted C of `file` (count 20) under ASan and UBSan at -O0 and -O2 with leak detection: no report, and stdout equal to the interpreter's.
fn sanitized(files: &[&str], tag: &str) {
    let dir = scratch(tag);
    for file in files {
        let prog = with_count(file, 20, &dir);
        let want = interp(&prog);
        let c = emit_c(&prog);
        for opt in ["-O0", "-O2"] {
            let bin = dir.join(format!("{}{}", file.trim_end_matches(".cm"), opt));
            let cc = Command::new("gcc")
                .args([opt, "-g", "-Wall", "-Werror", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
                .arg(&bin)
                .arg(&c)
                .arg("-lm")
                .output()
                .expect("run gcc");
            assert!(cc.status.success(), "{file} {opt}: gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
            let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("UBSAN_OPTIONS", "print_stacktrace=1").output().expect("run the program");
            let err = String::from_utf8_lossy(&out.stderr).to_string();
            assert!(out.status.success() && !err.contains("ERROR: ") && !err.contains("runtime error"), "{file} {opt}: sanitizer report or failure:\n{err}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{file} {opt}: C and interpreter stdout differ");
        }
    }
}

// ----- B-955: PIN. Lane 320's D2 frees such a Result by tag; on the base of this lane every shape already equals its control. -----

const B955_CONTROL: &str = "cancel442_b955_control_bytes_ok.cm";
const B955_SHAPES: [&str; 4] = ["cancel442_b955_rec_err.cm", "cancel442_b955_enum_err.cm", "cancel442_b955_error_impl.cm", "cancel442_b955_ok_rec.cm"];

#[test]
fn b955_a_cancelled_bound_result_with_a_unique_record_or_enum_payload_leaves_the_live_blocks_of_the_control() {
    for file in B955_SHAPES {
        equals_control(file, B955_CONTROL, [200, 400], "b955");
    }
}

#[test]
fn b955_the_shapes_run_clean_under_asan_and_ubsan() {
    let mut files = B955_SHAPES.to_vec();
    files.push(B955_CONTROL);
    sanitized(&files, "b955_san");
}

// ----- B-1126: an on_unwind function whose only resource is an arena is a state machine, so the abandon frees the arena. -----

const B1126_CONTROL: &str = "wrap442_arena_control.cm";

#[test]
fn b1126_an_unwind_abandoned_inside_an_arena_block_leaves_the_live_blocks_of_the_control() {
    equals_control("wrap442_arena_abandon.cm", B1126_CONTROL, [20, 40], "b1126");
}

#[test]
fn b1126_a_nested_arena_an_arena_with_a_bytes_owner_and_a_completed_unwind_leave_the_live_blocks_of_the_control() {
    for file in ["wrap442_arena_nested.cm", "wrap442_arena_and_bytes.cm", "wrap442_arena_completes.cm", "wrap442_plain_stays_wrapped.cm"] {
        equals_control(file, B1126_CONTROL, [20, 40], "b1126_more");
    }
}

#[test]
fn b1126_the_unwind_function_is_a_state_machine_only_when_it_has_an_arena_or_a_buffer() {
    let dir = scratch("b1126_shape");
    // (program, functions emitted as a plain body behind a step wrapper). `main` spawns, so it is a state machine in every program; the on_unwind function is the only one that can be wrapped.
    for (file, wrapped) in [
        ("wrap442_arena_abandon.cm", 0),
        ("wrap442_arena_nested.cm", 0),
        ("wrap442_arena_completes.cm", 0),
        ("wrap442_arena_and_bytes.cm", 0),
        ("wrap442_arena_control.cm", 0),
        ("wrap442_plain_stays_wrapped.cm", 1),
    ] {
        let c = emit_c(&with_count(file, 20, &dir));
        let text = fs::read_to_string(c).expect("read the C");
        let defs = text.lines().filter(|l| l.starts_with("static ") && l.contains("__body(")).count();
        assert_eq!(defs, wrapped, "{file}: functions emitted as a plain body");
    }
}

#[test]
fn b1126_the_programs_run_clean_under_asan_and_ubsan() {
    sanitized(
        &[
            "wrap442_arena_abandon.cm",
            "wrap442_arena_nested.cm",
            "wrap442_arena_completes.cm",
            "wrap442_arena_and_bytes.cm",
            "wrap442_arena_control.cm",
            "wrap442_plain_stays_wrapped.cm",
        ],
        "b1126_san",
    );
}
