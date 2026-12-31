//! Lane 470 (B-838 second attempt under ruling 118.11, B-1655; goal lanes/queue/470-wake-one-sender-per-freed-channel-slot-keeping-printed-order.md):
//! a receive from a full channel wakes ONE blocked sender (the one that has waited longest), and every program prints what it printed when a
//! receive woke them all. The programs `tests/programs/chan470_*.cm`: a stolen slot (`stolen_order`), two receivers (`two_receivers`), capacity 2 with senders that block again (`cap2_reblock`), and the three lost wake-ups of
//! lanes/done/453a-VALIDATION.md: a woken sender that its on_unwind deadline abandons (`bd1_deadline_abandon`), a channel freed while a woken
//! sender waits and a second sender is on its list (`bd2_freed_channel`), and a woken sender cancelled twice (`bd3_double_cancel`).
//!
//! The expected printed lines are the BASE's (the binary of the commit before the lane, run once; `EXPECT` below is that output as literals,
//! per engine where the base's own engines disagree: a seeded run on a freed channel, 453 FINDING 5). The interpreter, the MIR executor and the
//! C program (gcc -O0 and -O2, ASan, UBSan, leak detection) print them, with no `deadlock` line and no sanitizer report, and a seeded run
//! (`--seed 1` to `4` against `CAIMAN_SEED`) prints the base's lines in each engine.
//!
//! Generated files go to `scratch/chan_470/` (git-ignored).

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const PROGRAMS: [&str; 6] = [
    "chan470_stolen_order",
    "chan470_two_receivers",
    "chan470_cap2_reblock",
    "chan470_bd1_deadline_abandon",
    "chan470_bd2_freed_channel",
    "chan470_bd3_double_cancel",
];

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/chan_470"), "run"))
}

fn program(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

struct Ran {
    stdout: String,
    code: i32,
}

fn run(cmd: &mut Command, what: &str) -> Ran {
    let o = common::output_within(cmd, common::scaled(120), what).unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:") && !stderr.contains("LeakSanitizer"), "{what}: sanitizer report: {stderr}");
    Ran { stdout: String::from_utf8_lossy(&o.stdout).to_string(), code: o.status.code().unwrap_or(-1) }
}

fn interp(name: &str, seed: Option<u64>) -> Ran {
    let mut cmd = Command::new(BIN);
    match seed {
        Some(s) => cmd.arg("--seed").arg(s.to_string()),
        None => cmd.env("CAIMAN_TRACE", "on"),
    };
    run(cmd.arg(program(name)), &format!("{name}: the interpreter"))
}

fn mir(name: &str) -> Ran {
    run(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--run-mir").arg(program(name)), &format!("{name}: the MIR executor"))
}

/// The program as C under gcc with ASan and UBSan at the given optimisation level; returns the binary. Each (program, level) is built once
/// per test run, under a lock: the tests run in parallel and one must not rewrite a binary that another is executing ("Text file busy").
fn build_c(name: &str, opt: &str) -> PathBuf {
    static BUILT: OnceLock<Mutex<HashMap<(String, String), PathBuf>>> = OnceLock::new();
    let mut built = BUILT.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bin) = built.get(&(name.to_string(), opt.to_string())) {
        return bin.clone();
    }
    let bin = build_c_once(name, opt);
    built.insert((name.to_string(), opt.to_string()), bin.clone());
    bin
}

fn build_c_once(name: &str, opt: &str) -> PathBuf {
    let c = scratch().join(format!("{name}{opt}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "{name}: --emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(format!("{name}{opt}"));
    let cc = Command::new("gcc")
        .arg(opt)
        .args(["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"])
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "{name}: gcc {opt} failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn c_run(name: &str, opt: &str, seed: Option<u64>) -> Ran {
    let bin = build_c(name, opt);
    let mut cmd = Command::new(&bin);
    cmd.env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1");
    if let Some(s) = seed {
        cmd.env("CAIMAN_SEED", s.to_string());
    }
    run(&mut cmd, &format!("{name}: C {opt}"))
}

/// The lines the program printed (`prints: ` trace lines), without their step prefix. A seeded interpreter run prints its trace too.
fn printed(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.split_once(" prints: ").map(|(_, p)| p.to_string())).collect()
}

fn expected(name: &str, key: &str) -> (i32, Vec<String>, bool) {
    let e = EXPECT.iter().find(|e| e.0 == name && e.1 == key).unwrap_or_else(|| panic!("no expected output for {name} {key}"));
    (e.2, e.3.iter().map(|s| s.to_string()).collect(), e.4)
}

fn check(name: &str, key: &str, r: &Ran, what: &str) -> Result<(), String> {
    let (code, lines, deadlock) = expected(name, key);
    if printed(&r.stdout) != lines {
        return Err(format!("{name}: {what} ({key}) prints other lines than the base:\n  got  {:?}\n  base {:?}", printed(&r.stdout), lines));
    }
    if r.code != code {
        return Err(format!("{name}: {what} ({key}) exit status {} against the base's {code}", r.code));
    }
    if r.stdout.contains("deadlock") != deadlock {
        return Err(format!("{name}: {what} ({key}) deadlock line (base {deadlock}):\n{}", r.stdout));
    }
    Ok(())
}

/// Every program is checked before the test fails, so one run names all of them.
fn report(bad: Vec<String>) {
    assert!(bad.is_empty(), "{} check(s) differ from the base:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn every_engine_prints_the_lines_the_base_printed() {
    let mut bad = Vec::new();
    for name in PROGRAMS {
        let i = interp(name, None);
        bad.extend(check(name, "interp", &i, "the interpreter").err());
        let m = mir(name);
        if m.stdout != i.stdout {
            bad.push(format!("{name}: the MIR executor's trace differs from the interpreter's"));
        }
        for opt in ["-O0", "-O2"] {
            bad.extend(check(name, "c", &c_run(name, opt, None), &format!("C {opt}")).err());
        }
    }
    report(bad);
}

#[test]
fn the_engines_agree_on_the_unseeded_trace() {
    let mut bad = Vec::new();
    for name in PROGRAMS {
        let i = interp(name, None);
        for opt in ["-O0", "-O2"] {
            if c_run(name, opt, None).stdout != i.stdout {
                bad.push(format!("{name}: the C program at {opt} traces a different schedule from the interpreter's"));
            }
        }
    }
    report(bad);
}

#[test]
fn seeded_runs_print_the_lines_the_base_printed_in_each_engine() {
    let mut bad = Vec::new();
    for name in PROGRAMS {
        for seed in 1..=4u64 {
            bad.extend(check(name, &format!("interp-seed{seed}"), &interp(name, Some(seed)), "the interpreter").err());
            bad.extend(check(name, &format!("c-seed{seed}"), &c_run(name, "-O2", Some(seed)), "C -O2").err());
        }
    }
    report(bad);
}

// Generated from the base binary (lane 470): (program, engine key, exit status, the printed lines, a deadlock line in the trace).
const EXPECT: &[(&str, &str, i32, &[&str], bool)] = &[
    ("chan470_stolen_order", "interp", 0, &["got 0", "got 99", "sent 1", "got 1", "sent 2", "got 2"], false),
    ("chan470_stolen_order", "c", 0, &["got 0", "got 99", "sent 1", "got 1", "sent 2", "got 2"], false),
    ("chan470_stolen_order", "interp-seed1", 0, &["got 0", "sent 1", "got 1", "sent 2", "got 2", "got 99"], false),
    ("chan470_stolen_order", "c-seed1", 0, &["got 0", "sent 1", "got 1", "sent 2", "got 2", "got 99"], false),
    ("chan470_stolen_order", "interp-seed2", 0, &["got 0", "got 99", "sent 1", "got 1", "sent 2", "got 2"], false),
    ("chan470_stolen_order", "c-seed2", 0, &["got 0", "got 99", "sent 1", "got 1", "sent 2", "got 2"], false),
    ("chan470_stolen_order", "interp-seed3", 0, &["got 0", "sent 1", "got 1", "sent 2", "got 2", "got 99"], false),
    ("chan470_stolen_order", "c-seed3", 0, &["got 0", "sent 1", "got 1", "sent 2", "got 2", "got 99"], false),
    ("chan470_stolen_order", "interp-seed4", 0, &["got 0", "got 99", "sent 2", "got 2", "sent 1", "got 1"], false),
    ("chan470_stolen_order", "c-seed4", 0, &["got 0", "got 99", "sent 2", "got 2", "sent 1", "got 1"], false),
    ("chan470_two_receivers", "interp", 0, &["rx 1 1", "rx 1 2", "rx 1 10", "rx 2 20", "rx 2 100", "rx 2 200"], false),
    ("chan470_two_receivers", "c", 0, &["rx 1 1", "rx 1 2", "rx 1 10", "rx 2 20", "rx 2 100", "rx 2 200"], false),
    ("chan470_two_receivers", "interp-seed1", 0, &["rx 1 1", "rx 2 10", "rx 2 100", "rx 2 20", "rx 1 2", "rx 1 200"], false),
    ("chan470_two_receivers", "c-seed1", 0, &["rx 1 1", "rx 2 10", "rx 2 100", "rx 2 20", "rx 1 2", "rx 1 200"], false),
    ("chan470_two_receivers", "interp-seed2", 0, &["rx 2 1", "rx 1 10", "rx 2 2", "rx 2 100", "rx 1 200", "rx 1 20"], false),
    ("chan470_two_receivers", "c-seed2", 0, &["rx 2 1", "rx 1 10", "rx 2 2", "rx 2 100", "rx 1 200", "rx 1 20"], false),
    ("chan470_two_receivers", "interp-seed3", 0, &["rx 2 10", "rx 1 20", "rx 1 1", "rx 1 100", "rx 2 200", "rx 2 2"], false),
    ("chan470_two_receivers", "c-seed3", 0, &["rx 2 10", "rx 1 20", "rx 1 1", "rx 1 100", "rx 2 200", "rx 2 2"], false),
    ("chan470_two_receivers", "interp-seed4", 0, &["rx 2 1", "rx 1 2", "rx 1 100", "rx 1 200", "rx 2 10", "rx 2 20"], false),
    ("chan470_two_receivers", "c-seed4", 0, &["rx 2 1", "rx 1 2", "rx 1 100", "rx 1 200", "rx 2 10", "rx 2 20"], false),
    ("chan470_cap2_reblock", "interp", 0, &["got 0", "got 0", "got 1", "got 2", "got 10", "got 20", "got 100", "got 200"], false),
    ("chan470_cap2_reblock", "c", 0, &["got 0", "got 0", "got 1", "got 2", "got 10", "got 20", "got 100", "got 200"], false),
    ("chan470_cap2_reblock", "interp-seed1", 0, &["got 0", "got 0", "got 1", "got 2", "got 10", "got 20", "got 100", "got 200"], false),
    ("chan470_cap2_reblock", "c-seed1", 0, &["got 0", "got 0", "got 1", "got 2", "got 10", "got 20", "got 100", "got 200"], false),
    ("chan470_cap2_reblock", "interp-seed2", 0, &["got 0", "got 0", "got 100", "got 200", "got 10", "got 20", "got 1", "got 2"], false),
    ("chan470_cap2_reblock", "c-seed2", 0, &["got 0", "got 0", "got 100", "got 200", "got 10", "got 20", "got 1", "got 2"], false),
    ("chan470_cap2_reblock", "interp-seed3", 0, &["got 0", "got 0", "got 10", "got 20", "got 100", "got 200", "got 1", "got 2"], false),
    ("chan470_cap2_reblock", "c-seed3", 0, &["got 0", "got 0", "got 10", "got 20", "got 100", "got 200", "got 1", "got 2"], false),
    ("chan470_cap2_reblock", "interp-seed4", 0, &["got 0", "got 0", "got 10", "got 20", "got 1", "got 2", "got 100", "got 200"], false),
    ("chan470_cap2_reblock", "c-seed4", 0, &["got 0", "got 0", "got 10", "got 20", "got 1", "got 2", "got 100", "got 200"], false),
    ("chan470_bd1_deadline_abandon", "interp", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "c", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "interp-seed1", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "c-seed1", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "interp-seed2", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "c-seed2", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "interp-seed3", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "c-seed3", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "interp-seed4", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd1_deadline_abandon", "c-seed4", 0, &["got 0", "sent 2", "got 2", "done"], false),
    ("chan470_bd2_freed_channel", "interp", 0, &["creator got 0", "cancelled 1", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "c", 0, &["creator got 0", "cancelled 1", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "interp-seed1", 0, &["creator got 0", "cancelled 1", "reported 1", "done"], false),
    ("chan470_bd2_freed_channel", "c-seed1", 0, &["creator got 0", "cancelled 1", "reported 1", "done"], false),
    ("chan470_bd2_freed_channel", "interp-seed2", 0, &["cancelled 1", "creator got 0", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "c-seed2", 0, &["cancelled 1", "creator got 0", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "interp-seed3", 0, &["creator got 0", "cancelled 1", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "c-seed3", 0, &["creator got 0", "cancelled 1", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "interp-seed4", 0, &["cancelled 1", "creator got 0", "reported 2", "done"], false),
    ("chan470_bd2_freed_channel", "c-seed4", 0, &["cancelled 1", "creator got 0", "reported 2", "done"], false),
    ("chan470_bd3_double_cancel", "interp", 0, &["got 0", "sent 2", "got 2", "sent 3", "got 3", "sent 4", "got 4", "done"], false),
    ("chan470_bd3_double_cancel", "c", 0, &["got 0", "sent 2", "got 2", "sent 3", "got 3", "sent 4", "got 4", "done"], false),
    ("chan470_bd3_double_cancel", "interp-seed1", 0, &["got 0", "sent 3", "got 3", "sent 2", "got 2", "sent 4", "got 4", "done"], false),
    ("chan470_bd3_double_cancel", "c-seed1", 0, &["got 0", "sent 3", "got 3", "sent 2", "got 2", "sent 4", "got 4", "done"], false),
    ("chan470_bd3_double_cancel", "interp-seed2", 0, &["got 0", "sent 2", "got 2", "sent 4", "got 4", "sent 3", "got 3", "done"], false),
    ("chan470_bd3_double_cancel", "c-seed2", 0, &["got 0", "sent 2", "got 2", "sent 4", "got 4", "sent 3", "got 3", "done"], false),
    ("chan470_bd3_double_cancel", "interp-seed3", 0, &["got 0", "sent 4", "got 4", "sent 2", "got 2", "sent 3", "got 3", "done"], false),
    ("chan470_bd3_double_cancel", "c-seed3", 0, &["got 0", "sent 4", "got 4", "sent 2", "got 2", "sent 3", "got 3", "done"], false),
    ("chan470_bd3_double_cancel", "interp-seed4", 0, &["got 0", "sent 4", "got 4", "sent 3", "got 3", "sent 2", "got 2", "done"], false),
    ("chan470_bd3_double_cancel", "c-seed4", 0, &["got 0", "sent 4", "got 4", "sent 3", "got 3", "sent 2", "got 2", "done"], false),
];
