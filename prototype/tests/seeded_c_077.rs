//! Lane 077 (DECISIONS 103.76 AD1; goal lanes/queue/077-seeded-sched-c.md): seeded schedules in the C runtime.
//!
//! A compiled program started with `CAIMAN_SEED=<n>` runs the interpreter's seeded model and prints the trace
//! `caiman-proto --seed <n>` prints (without the interpreter's last `trace-hash:` line).
//!
//! * C1 `repeat`: the same seed gives byte-equal output over 100 runs; a bad seed is refused with status 2 before main runs.
//! * C2 `spread`: seeds 1 to 20 give at least 10 distinct traces.
//! * C3 `engines`: for seeds 1 to 20 the interpreter and the compiled program print the same trace (step numbers and virtual
//!   clock values included); the simulated disk is refused in a seeded C run.
//!
//! Programs: `tests/seeded_c_077/*.cm`. Generated files go to `scratch/seeded_c_077/` (git-ignored).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/seeded_c_077"), "run"))
}

fn program(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/seeded_c_077").join(format!("{name}.cm"))
}

/// Emit `tests/seeded_c_077/<name>.cm` as C and compile it the way tests/host_c.rs does (gcc -O0, sanitizers, -Wall -Werror).
fn build(name: &str) -> PathBuf {
    let c = scratch().join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(name);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"])
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn spread_bin() -> &'static Path {
    static BIN_PATH: OnceLock<PathBuf> = OnceLock::new();
    BIN_PATH.get_or_init(|| build("spread"))
}

struct Ran {
    stdout: String,
    stderr: String,
    code: i32,
}

/// The argument every run passes: spread.cm prints its clock lines only when it has an argument (DECISIONS 117.56, B-1258).
const CLOCKS: &str = "clocks";

/// Run a compiled program with the given environment, a limit, and leak detection; a sanitizer report fails the test.
fn run_c(bin: &Path, env: &[(&str, &str)]) -> Ran {
    let out = common::output_within(
        Command::new(bin).arg(CLOCKS).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1"),
        common::scaled(60),
        &format!("{} {:?}", bin.display(), env),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"), "sanitizer report: {stderr}");
    Ran { stdout: String::from_utf8_lossy(&out.stdout).to_string(), stderr, code: out.status.code().unwrap_or(-1) }
}

fn seeded_c(bin: &Path, seed: u64) -> Ran {
    run_c(bin, &[("CAIMAN_SEED", &seed.to_string()), ("CAIMAN_TRACE", "on")])
}

/// `caiman-proto --seed N` output without its last `trace-hash:` line.
fn interp(name: &str, seed: u64) -> String {
    let o = common::output_within(
        Command::new(BIN).arg("--seed").arg(seed.to_string()).arg(program(name)).arg(CLOCKS),
        common::scaled(120),
        "caiman-proto --seed",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let mut lines: Vec<&str> = text.lines().collect();
    let last = lines.pop().expect("a trace-hash line");
    assert!(last.starts_with("trace-hash: "), "the interpreter's last line is the hash, got {last:?}");
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

#[test]
fn repeat() {
    let bin = spread_bin();
    let first = seeded_c(bin, 7);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert!(first.stdout.contains("riverflow 0 runs"), "a seeded run prints its trace: {}", first.stdout);
    let (mut equal, mut ok) = (0, 0);
    for _ in 0..100 {
        let r = seeded_c(bin, 7);
        if r.stdout == first.stdout {
            equal += 1;
        }
        if r.code == 0 {
            ok += 1;
        }
    }
    println!("seeded c repeat: seed 7, {equal} of 100 runs byte-equal, exit status 0 in {ok} of 100");
    assert_eq!((equal, ok), (100, 100));
    let bad = run_c(bin, &[("CAIMAN_SEED", "x1"), ("CAIMAN_TRACE", "on")]);
    let refused = bad.code == 2 && bad.stderr.contains("error: CAIMAN_SEED expects a number, got x1") && !bad.stdout.contains("runs");
    println!(
        "seeded c bad seed: CAIMAN_SEED=x1 refused with status {} and the text \"error: CAIMAN_SEED expects a number, got x1\", main {}",
        bad.code,
        if bad.stdout.is_empty() { "did not run" } else { "RAN" }
    );
    assert!(refused, "stdout {:?} stderr {:?} status {}", bad.stdout, bad.stderr, bad.code);
    // Not a decimal u64: empty, signed negative, too large, spaces, hex.
    for v in ["", "-1", "18446744073709551616", " 7", "0x10", "7 "] {
        let r = run_c(bin, &[("CAIMAN_SEED", v), ("CAIMAN_TRACE", "on")]);
        assert_eq!(r.code, 2, "CAIMAN_SEED={v:?}: {}", r.stderr);
        assert!(r.stderr.contains(&format!("error: CAIMAN_SEED expects a number, got {v}")), "CAIMAN_SEED={v:?}: {}", r.stderr);
    }
    // The largest u64 is a seed.
    let max = run_c(bin, &[("CAIMAN_SEED", "18446744073709551615"), ("CAIMAN_TRACE", "on")]);
    assert_eq!(max.code, 0, "{}", max.stderr);
}

#[test]
fn spread() {
    let bin = spread_bin();
    let c: BTreeSet<String> = (1..=20).map(|s| seeded_c(bin, s).stdout).collect();
    let i: BTreeSet<String> = (1..=20).map(|s| interp("spread", s)).collect();
    println!("seeded c spread: seeds 1 to 20, distinct traces {}, required at least 10", c.len());
    println!("seeded c interpreter spread: seeds 1 to 20, distinct traces {}", i.len());
    assert!(c.len() >= 10, "{} distinct traces", c.len());
}

/// The other scheduler paths (tests/seeded_c_077/mixed.cm: the three full-channel policies, join, race, the cancel of a blocked
/// riverflow, a failing riverflow, a freed local channel; freed.cm: messages left in channels freed with their creator): the traces
/// are equal in 30 and 60 seeds and the exit status is 0 in both.
#[test]
fn paths() {
    let mut same = 0;
    for (name, seeds, failing) in [("mixed", 30u64, true), ("freed", 60u64, false)] {
        let bin = build(name);
        for seed in 1..=seeds {
            let want = interp(name, seed);
            let got = seeded_c(&bin, seed);
            assert_eq!(got.stdout, want, "{name} seed {seed}: the C trace differs from the interpreter's");
            assert_eq!(got.code, 0, "{name} seed {seed}: {}", got.stderr);
            if failing {
                assert!(got.stderr.contains("division by zero"), "the failing riverflow reports on stderr: {}", got.stderr);
            }
            same += 1;
        }
    }
    println!("seeded paths: mixed seeds 1 to 30 and freed seeds 1 to 60, c equals interpreter {same} of 90 (policies, join, race, cancel, failure, freed channels)");
}

#[test]
fn engines() {
    let bin = spread_bin();
    let (mut same, mut delayed, mut advances, mut clocks) = (0, 0, 0, 0);
    for seed in 1..=20u64 {
        let want = interp("spread", seed);
        let got = seeded_c(bin, seed);
        assert_eq!(got.code, 0, "seed {seed}: {}", got.stderr);
        assert_eq!(got.stdout, want, "seed {seed}: the C trace differs from the interpreter's");
        same += 1;
        if want.contains("delayed ") {
            delayed += 1;
        }
        if want.contains("clock advances to tick") {
            advances += 1;
        }
        if ["clocks at start", "clocks mid", "clocks at end"].iter().all(|k| want.contains(&format!("prints: {k}"))) {
            clocks += 1;
        }
    }
    println!("seeded engines: seeds 1 to 20, c equals interpreter {same} of 20 (whole trace except the trace-hash line, step numbers included)");
    println!("seeded engines: delayed-message lines in {delayed} seeds, clock-advance lines in {advances} seeds, virtual clock values printed and equal in {clocks} of 20");
    assert_eq!(same, 20);
    assert!(delayed >= 1 && advances >= 1, "the delay path and the clock advance must both occur");
    assert_eq!(clocks, 20);
    // The simulated disk is interpreter only: a seeded C run that uses it stops with a runtime error. This is the test of `rt_disk_refuse`
    // (runtime/rt_sim.h), which prints the refusal below and which only a seeded program reaches; tools/core_map.py credits a Rust test
    // file that names the function (as it does for `rt_on_usr1` in profile_usr1.rs).
    let disk = build("disk");
    let r = run_c(&disk, &[("CAIMAN_SEED", "3"), ("CAIMAN_TRACE", "on")]);
    assert_eq!(r.code, 1, "stdout {} stderr {}", r.stdout, r.stderr);
    assert!(r.stderr.contains("disk simulation is interpreter only"), "{}", r.stderr);
    // Unseeded, the same program runs (the refusal is a seeded-run rule).
    let plain = run_c(&disk, &[("CAIMAN_TRACE", "on")]);
    assert_eq!(plain.code, 0, "{}", plain.stderr);
}

fn write_and_build(name: &str, src: &str) -> (PathBuf, PathBuf) {
    let cm = scratch().join(format!("{name}.cm"));
    std::fs::write(&cm, src).expect("write .cm");
    let c = scratch().join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed for {name}: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(name);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"])
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed for {name}: {}", String::from_utf8_lossy(&cc.stderr));
    (cm, bin)
}

fn interp_path(cm: &Path, seed: u64) -> String {
    let o = common::output_within(
        Command::new(BIN).arg("--seed").arg(seed.to_string()).arg(cm).arg(CLOCKS),
        common::scaled(120),
        "caiman-proto --seed",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let mut lines: Vec<&str> = text.lines().collect();
    let last = lines.pop().expect("a trace-hash line");
    assert!(last.starts_with("trace-hash: "), "the interpreter's last line is the hash, got {last:?}");
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

/// B-1660: a sender blocked on a local channel that its creator later frees with free room left (`rt_dead_tab[c].room > 0`)
/// stays runnable in seeded runs (`rt_runnable` in `runtime/rt_queue.h`), matching the interpreter across all 20 seeds
/// without changing unseeded runs or R-CHN-2 wake order.
#[test]
fn freed_channel_blocked_senders() {
    let shapes: [(&str, &str); 4] = [
        (
            "doc_bd2",
            r#"struct R { id: Int }
fn sender(c: Channel[Int], r: Channel[R], id: Int) with Suspend {
    discard send(c, id);
    discard send(r, R { id: id });
}
fn middle(c: Channel[Int], r: Channel[R]) with Spawn, Suspend {
    let h1 = spawn sender(c.clone(), r.clone(), 1);
    spawn sender(c.clone(), r.clone(), 2);
    yield();
    yield();
    cancel(h1);
    print("cancelled 1");
}
fn creator(r: Channel[R]) with Spawn, Suspend {
    let c = channel(1, Block);
    discard send(c, 0);
    spawn middle(c.clone(), r.clone());
    yield();
    yield();
    print("creator got", recv(c));
}
pub fn main() with Spawn, Suspend {
    let r = channel(4, Block);
    spawn creator(r.clone());
    print("reported", recv(r).id);
    print("done");
}
"#,
        ),
        (
            "f2_deadlock",
            r#"fn sender(c: Channel[Int], done: Channel[Int], id: Int) with Suspend {
    discard send(c, id);
    discard send(done, id);
}
fn middle(c: Channel[Int], done: Channel[Int]) with Spawn, Suspend {
    let h1 = spawn sender(c.clone(), done.clone(), 1);
    spawn sender(c.clone(), done.clone(), 2);
    yield();
    yield();
    cancel(h1);
    print("cancelled 1");
}
fn creator(done: Channel[Int]) with Spawn, Suspend {
    let c = channel(1, Block);
    discard send(c, 0);
    spawn middle(c.clone(), done.clone());
    yield();
    yield();
    print("creator got", recv(c));
}
pub fn main() with Spawn, Suspend {
    let done = channel(2, Block);
    spawn creator(done.clone());
    print("got", recv(done));
    print("ok");
}
"#,
        ),
        (
            "f2_abandon_cancel",
            r#"fn sender(c: Channel[Int], id: Int) with Suspend {
    discard send(c, id);
    print("sent", id);
}
fn middle(c: Channel[Int]) with Spawn, Suspend {
    let h1 = spawn sender(c.clone(), 1);
    spawn sender(c.clone(), 2);
    yield();
    yield();
    cancel(h1);
    print("cancelled 1");
}
fn creator() with Spawn, Suspend {
    let c = channel(1, Block);
    discard send(c, 0);
    spawn middle(c.clone());
    yield();
    yield();
    print("creator got", recv(c));
}
pub fn main() with Spawn, Suspend {
    spawn creator();
    var i = 0;
    while i < 10 { yield(); i = i + 1; }
    print("done");
}
"#,
        ),
        (
            "freed_trials",
            r#"fn sender(c: Channel[Int], id: Int) with Suspend {
    discard send(c, id);
    print("sent", id);
}
fn creator(cap: Int, take: Int) with Spawn, Suspend {
    let c = channel(cap, Block);
    var i = 0;
    while i < 4 {
        spawn sender(c.clone(), i);
        i = i + 1;
    }
    yield();
    yield();
    var k = 0;
    while k < take {
        print("got", recv(c));
        k = k + 1;
    }
}
pub fn main() with Spawn, Suspend {
    spawn creator(1, 0);
    spawn creator(1, 1);
    spawn creator(2, 0);
    spawn creator(2, 1);
    spawn creator(2, 2);
    var i = 0;
    while i < 20 { yield(); i = i + 1; }
    print("done");
}
"#,
        ),
    ];

    let built: Vec<(&str, PathBuf, PathBuf)> = shapes
        .iter()
        .map(|&(name, src)| {
            let (cm, bin) = write_and_build(name, src);
            (name, cm, bin)
        })
        .collect();

    std::thread::scope(|s| {
        for (name, cm, bin) in &built {
            s.spawn(move || {
                // Unseeded run stays clean and matches interpreter output.
                let ui = common::output_within(Command::new(BIN).arg(cm), common::scaled(60), "interp unseeded")
                    .unwrap_or_else(|e| panic!("{name} unseeded interp: {e}"));
                let uc = run_c(bin, &[]);
                assert!(ui.status.success(), "{name} unseeded interp failed: {}", String::from_utf8_lossy(&ui.stderr));
                assert_eq!(uc.code, 0, "{name} unseeded c failed: {}", uc.stderr);
                assert_eq!(uc.stdout, String::from_utf8_lossy(&ui.stdout), "{name}: unseeded C stdout differs from interp");

                for seed in 1..=20u64 {
                    let want = interp_path(cm, seed);
                    let got = run_c(bin, &[("CAIMAN_SEED", &seed.to_string()), ("CAIMAN_TRACE", "on")]);
                    assert_eq!(got.code, 0, "{name} seed {seed}: {}", got.stderr);
                    assert_eq!(got.stdout, want, "{name} seed {seed}: the C trace differs from the interpreter's");
                }
            });
        }
    });
}
