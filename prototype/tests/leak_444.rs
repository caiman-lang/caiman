//! Lane 444 leak and soundness checks (BACKLOG B-834, B-924): a binder of a destructuring `let` or of a match arm whose type is
//! a unique record, a user `unique enum`, an `Option` or a `Result` that owns a buffer is owned by its arm (by its scope for a
//! destructuring binder): the scrutinee's copy is cleared when the binder takes the payload, and the arm frees the binder by
//! tag at its end unless it was moved on.
//!
//! Leak method (leak_290.rs, leak_299.rs): each program `tests/programs/leak444_*.cm` is a loop with the literal `let n = 200;`.
//! It is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit are compared
//! at n=200 and n=400 with a control that has the same shape and frees nothing (the same channel for the `try_recv` shapes,
//! the same cancelled riverflow for the cancel shapes; the runtime's own blocks, and one block per channel, are in both).
//!
//! Soundness method: every `leak444_*` and `c444_*` program is built with `-fsanitize=address,undefined` at -O0 and -O2, run with
//! leak detection on, and must print what the interpreter prints with no sanitizer report (a double free shows as one).
//!
//! Generated files go to `scratch/leak_444/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_444");
    fs::create_dir_all(&dir).expect("create scratch/leak_444");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit. `name` makes the
/// scratch file names unique to the test that calls (tests run in parallel, and a control is run by several of them).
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
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n=200 and n=400 must equal those of `control` (difference 0 at both sizes).
fn check(name: &str, control: &str) {
    let mut seen = Vec::new();
    for n in [200, 400] {
        let (out, live) = run(&program(name), name, n);
        let (_, live_ctl) = run(&program(control), &format!("{name}__ctl_{control}"), n);
        eprintln!("{name}: n={n} live={live}; control {control}: live={live_ctl}");
        seen.push((n, out, live, live_ctl));
    }
    assert_ne!(seen[0].1, seen[1].1, "the two runs must differ in their count (the program ran with the new count)");
    for (n, _, live, live_ctl) in &seen {
        assert_eq!(live, live_ctl, "{name}: live blocks differ from the control {control} at n={n} ({live} against {live_ctl})");
    }
}

const SAN_O0: &str = "-O0 -g -fsanitize=address,undefined -fno-sanitize-recover=all";
const SAN_O2: &str = "-O2 -g -fsanitize=address,undefined -fno-sanitize-recover=all";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

/// The program built with the sanitizers prints what the interpreter prints and writes no report.
fn sanitized(name: &str, flags: &str) {
    let src = program(name);
    let interp = Command::new(BIN).arg(&src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = Command::new(BIN)
        .arg("--run-c")
        .arg(&src)
        .env("CAIMAN_CFLAGS", flags)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run --run-c");
    let err = String::from_utf8_lossy(&c.stderr).to_string();
    for r in REPORTS {
        assert!(!err.contains(r), "{name} ({flags}): sanitizer report `{r}`:\n{err}");
    }
    assert!(c.status.success(), "{name} ({flags}): C exited with {:?}:\n{err}", c.status.code());
    assert_eq!(
        String::from_utf8_lossy(&c.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} ({flags}): C stdout differs from the interpreter's"
    );
}

fn names(prefix: &str) -> Vec<String> {
    let dir = repo_prototype().join("tests/programs");
    let mut v: Vec<String> = fs::read_dir(dir)
        .expect("read tests/programs")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .filter(|s| s.starts_with(prefix) && s.ends_with(".cm"))
        .map(|s| s.trim_end_matches(".cm").to_string())
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no program starts with {prefix}");
    v
}

// ---- C1 (B-834): a destructuring let, and a match on a Result record -----------------------------------------------------

#[test]
fn destructure_record_field() {
    check("leak444_01_destructure_record", "leak444_00_control_dropped");
}

#[test]
fn destructure_holder_unused() {
    check("leak444_02_destructure_holder_unused", "leak444_00_control_dropped");
}

#[test]
fn destructure_node_owner() {
    check("leak444_15_destructure_node_owner", "leak444_00_control_dropped");
}

/// Pin: lane 320 already frees the record payload of a `Result` that a match binds (M6).
#[test]
fn record_arm_result_pin() {
    check("leak444_03_record_arm_result_pin", "leak444_00_control_dropped");
}

/// Pin: `Ok(rec)` of a named `Result` (f01).
#[test]
fn record_arm_ok_rec_named_pin() {
    check("leak444_08_ok_rec_named_pin", "leak444_00_control_dropped");
}

// ---- C2 (B-924): Option and unique enum binders --------------------------------------------------------------------------

#[test]
fn option_enum_some_record() {
    check("leak444_04_option_some_record", "leak444_00_control_dropped");
}

#[test]
fn option_enum_enum_payload_record() {
    check("leak444_05_enum_payload_record", "leak444_00_control_dropped");
}

#[test]
fn option_enum_destructured_option_field() {
    check("leak444_06_destructured_option_field", "leak444_00_control_dropped");
}

#[test]
fn option_enum_destructured_option_field_matched() {
    check("leak444_07_destructured_option_field_matched", "leak444_00_control_dropped");
}

#[test]
fn option_enum_try_recv_record() {
    check("leak444_09_try_recv_record", "leak444_09c_try_recv_control");
}

#[test]
fn option_enum_try_recv_option() {
    check("leak444_10_try_recv_option", "leak444_09c_try_recv_control");
}

#[test]
fn option_enum_try_recv_destructured() {
    check("leak444_11_try_recv_destructured", "leak444_09c_try_recv_control");
}

#[test]
fn option_enum_cancel_option_match_arm() {
    check("leak444_12_cancel_option_match_arm", "leak444_12c_cancel_control");
}

#[test]
fn option_enum_cancel_option_is_binder() {
    check("leak444_13_cancel_option_is_binder", "leak444_12c_cancel_control");
}

#[test]
fn option_enum_cancel_enum_match_arm() {
    check("leak444_14_cancel_enum_match_arm", "leak444_12c_cancel_control");
}

/// Pins (D4): nested and or-patterns, and arms that bind nothing, do not leak on the base and must not after the change.
#[test]
fn option_enum_nested_pattern_pin() {
    check("leak444_16_nested_pattern", "leak444_00_control_dropped");
}

#[test]
fn option_enum_or_pattern_pin() {
    check("leak444_17_or_pattern", "leak444_00_control_dropped");
}

#[test]
fn option_enum_arm_binds_nothing_pin() {
    check("leak444_18_arm_binds_nothing", "leak444_00_control_dropped");
}

/// Pins (C2, b12 and b14 forms): a named local `Option` and an enum parameter matched in place with a read-only record binder.
#[test]
fn option_enum_named_local_binder() {
    check("leak444_19_named_local_option_binder", "leak444_00_control_dropped");
}

#[test]
fn option_enum_enum_param_binder() {
    check("leak444_20_enum_param_binder", "leak444_00_control_dropped");
}

/// Pins (C2, 442a N2: the `Result` forms b18 to b20 do not leak on the base): the cancelled `Result` binders equal the control.
#[test]
fn option_enum_cancel_result_match_arm_pin() {
    check("leak444_21_cancel_result_match_arm", "leak444_12c_cancel_control");
}

#[test]
fn option_enum_cancel_result_let_bound_pin() {
    check("leak444_22_cancel_result_let_bound", "leak444_12c_cancel_control");
}

#[test]
fn option_enum_cancel_result_is_binder_pin() {
    check("leak444_23_cancel_result_is_binder", "leak444_12c_cancel_control");
}

/// A binder is registered once. The by-tag free is idempotent (it empties what it frees), so a binder registered twice cannot
/// be seen at run time; it is seen in the emitted C: each program below frees exactly two places by tag (the binder and its
/// owner or scrutinee), and no `(helper, place)` pair is freed twice.
#[test]
fn binder_is_registered_once() {
    for name in ["leak444_01_destructure_record", "leak444_04_option_some_record", "leak444_05_enum_payload_record"] {
        let c = scratch().join(format!("{name}_once.c"));
        let emit = Command::new(BIN).arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("run --emit-c");
        assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
        let text = fs::read_to_string(&c).expect("read the C");
        let frees: Vec<&str> = text
            .lines()
            .map(|l| l.trim())
            .filter(|l| l.starts_with("ddrop") && l.ends_with(", 1);"))
            .collect();
        let mut seen = std::collections::HashSet::new();
        for f in &frees {
            assert!(seen.insert(*f), "{name}: `{f}` is emitted twice (a binder registered twice)");
        }
        assert_eq!(frees.len(), 2, "{name}: expected two by-tag frees, found {frees:?}");
    }
}

// ---- C3: soundness under ASan and UBSan with leak detection ----------------------------------------------------------------

#[test]
fn sanitizers_o0_leak444_programs() {
    for n in names("leak444_") {
        sanitized(&n, SAN_O0);
    }
}

#[test]
fn sanitizers_o2_leak444_programs() {
    for n in names("leak444_") {
        sanitized(&n, SAN_O2);
    }
}

#[test]
fn sanitizers_o0_consuming_twins() {
    for n in names("c444_") {
        sanitized(&n, SAN_O0);
    }
}

#[test]
fn sanitizers_o2_consuming_twins() {
    for n in names("c444_") {
        sanitized(&n, SAN_O2);
    }
}
