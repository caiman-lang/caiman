//! Lane 453 (B-874, and the guard that B-838 left behind; goal lanes/queue/453-channel-wake-one-sender-and-size-class-copies.md): a channel
//! element is copied by a constant-size move for 8, 16 and 24 bytes (`rt_chan_copy`) and by memcpy for other sizes. The goal's other
//! decision, B-838 (wake one blocked sender), was dropped by its STOP RULE (DECISIONS 117.453): it changed the printed output of
//! `sched_fifo_1_blocked_senders_wake_in_block_order.cm`, so the receive still wakes every blocked sender and this file pins that
//! program's base output.
//!
//! Programs: `tests/programs/chan453_sizes.cm` (also in the diff_c corpus) and the sched_fifo program above. For each of them the
//! interpreter, the MIR executor and the C program (gcc -O0 and -O2, ASan, UBSan, leak detection) print the same traced stdout and
//! exit 0, with no `deadlock` line, and the printed lines are pinned. A seeded run (`--seed 1` to `8` against `CAIMAN_SEED`) gives the
//! same stdout in both engines.
//!
//! Generated files go to `scratch/chan_453/` (git-ignored).

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SIZES: &str = "chan453_sizes";
const FIFO: &str = "sched_fifo_1_blocked_senders_wake_in_block_order";
const PROGRAMS: [&str; 2] = [SIZES, FIFO];

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/chan_453"), "run"))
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

fn interp(name: &str) -> Ran {
    run(Command::new(BIN).env("CAIMAN_TRACE", "on").arg(program(name)), &format!("{name}: the interpreter"))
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

fn c_run(name: &str, opt: &str, env: &[(&str, &str)]) -> Ran {
    let bin = build_c(name, opt);
    run(Command::new(&bin).env("CAIMAN_TRACE", "on").envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("{name}: C {opt}"))
}

/// The lines the program printed (`prints: ` trace lines), without their step prefix.
fn printed(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.split_once(" prints: ").map(|(_, p)| p.to_string())).collect()
}

fn expect_clean(name: &str, r: &Ran, what: &str) {
    assert_eq!(r.code, 0, "{name}: {what} exited {}: {}", r.code, r.stdout.lines().last().unwrap_or(""));
    assert!(!r.stdout.contains("deadlock"), "{name}: {what} reports a deadlock:\n{}", r.stdout);
}

#[test]
fn the_engines_print_the_same_trace_for_every_program() {
    for name in PROGRAMS {
        let i = interp(name);
        expect_clean(name, &i, "the interpreter");
        let m = mir(name);
        assert_eq!(m.stdout, i.stdout, "{name}: the MIR executor's trace differs from the interpreter's");
        for opt in ["-O0", "-O2"] {
            let c = c_run(name, opt, &[]);
            expect_clean(name, &c, &format!("C {opt}"));
            assert_eq!(c.stdout, i.stdout, "{name}: the C program at {opt} prints a different trace from the interpreter's");
        }
    }
}

#[test]
fn the_printed_lines_do_not_change() {
    // B-874: records of 8, 16, 24, 32 and 48 bytes cross a ring that wraps; the size classes (8, 16, 24) and memcpy (the rest) agree.
    let sums = ["sums 55 27665 3877665 608877665 9422108877665"];
    assert_eq!(printed(&interp(SIZES).stdout), sums);
    for opt in ["-O0", "-O2"] {
        assert_eq!(printed(&c_run(SIZES, opt, &[]).stdout), sums, "sizes: C {opt}");
    }
}

#[test]
fn blocked_senders_still_wake_in_the_order_they_blocked_and_print_the_base_order() {
    // Lane 453's wake-one (B-838) printed `1 2 10 100 20 200` here and was dropped for it (DECISIONS 117.453). Every receive wakes all
    // the blocked senders, so a sender that blocks again goes to the tail, and the base prints this.
    let lines = ["1", "2", "10", "20", "100", "200"];
    assert_eq!(printed(&interp(FIFO).stdout), lines, "the interpreter");
    assert_eq!(printed(&mir(FIFO).stdout), lines, "the MIR executor");
    for opt in ["-O0", "-O2"] {
        assert_eq!(printed(&c_run(FIFO, opt, &[]).stdout), lines, "C {opt}");
    }
}

/// `caiman-proto --seed N` output without its last `trace-hash:` line.
fn interp_seeded(name: &str, seed: u64) -> String {
    let o = common::output_within(Command::new(BIN).arg("--seed").arg(seed.to_string()).arg(program(name)), common::scaled(120), "caiman-proto --seed")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(o.status.success(), "{name} seed {seed}: {}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let mut lines: Vec<&str> = text.lines().collect();
    let last = lines.pop().expect("a trace-hash line");
    assert!(last.starts_with("trace-hash: "), "the interpreter's last line is the hash, got {last:?}");
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

#[test]
fn seeded_runs_agree_between_the_engines() {
    for name in PROGRAMS {
        let bin = build_c(name, "-O2");
        for seed in 1..=8u64 {
            let c = run(
                Command::new(&bin).env("CAIMAN_SEED", seed.to_string()).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1"),
                &format!("{name} seed {seed}: C"),
            );
            assert_eq!(c.code, 0, "{name} seed {seed}: C exit status");
            assert_eq!(c.stdout, interp_seeded(name, seed), "{name} seed {seed}: the C program's seeded trace differs from the interpreter's");
        }
    }
}
