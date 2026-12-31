//! Lane 455 checks (BACKLOG B-898): a lane 120 node type that implements a sealed trait and is used as a `unique dyn`.
//!
//! `ends_*`: `--emit-c` of every program ends with status 0 in at most 10 s under `ulimit -v 2000000` and `timeout 20` (on the
//! base of the lane 293 review it ran for more than 60 s and died of memory: the by-tag walk `owned_code` followed the node
//! type `next` field without end; lane 445 stopped that with `owns_bytes_outside_nodes`, lane 455 adds the visited-path guard).
//! `agree_*`: the C of each program is built with `-fsanitize=address,undefined` at `-O0` and `-O2`, run with leak detection,
//! and its stdout must equal the interpreter's with no report.
//! `live_*`: the leak_290.rs method: the loop program `leak455_NN_*.cm` leaves the same live blocks at n=200 and n=400 as its
//! control `leak455_NN_*_ctl.cm` (the same node without the dyn).
//!
//! Generated files go to `scratch/leak_455/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];
/// The shapes of D3 and of the review (step 6): the file ids after `c455_`, `leak455_` (and `_ctl` for the control).
const SHAPES: [&str; 12] = [
    "01_take_out",
    "02_no_take_out",
    "03_dropped",
    "04_by_value",
    "05_chain3",
    "06_two_impl",
    "07_in_field",
    "08_riverflow",
    "09_cancel",
    "10_two_nodes",
    "11_lent_twice",
    "12_wildcard",
];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_455");
    fs::create_dir_all(&dir).expect("create scratch/leak_455");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// `--emit-c` of `src` under `ulimit -v 2000000` and `timeout 20`; returns the exit status, the seconds and the stderr.
fn emit_capped(src: &Path, c: &Path) -> (Option<i32>, f64, String) {
    let start = Instant::now();
    let out = Command::new("sh")
        .args(["-c", "ulimit -v 2000000; exec timeout 20 \"$0\" --emit-c \"$1\" -o \"$2\""])
        .arg(BIN)
        .arg(src)
        .arg(c)
        .output()
        .expect("run the capped --emit-c");
    (out.status.code(), start.elapsed().as_secs_f64(), String::from_utf8_lossy(&out.stderr).to_string())
}

/// `--emit-c` of the program ends with status 0 within 10 seconds, capped at 2 GB of address space.
fn ends(tag: &str, name: &str) {
    let c = scratch().join(format!("{tag}__{name}.c"));
    let (code, secs, err) = emit_capped(&program(name), &c);
    eprintln!("{name}: --emit-c status {code:?} in {secs:.2} s");
    assert!(secs <= 10.0, "{name}: --emit-c took {secs:.1} s (status {code:?}): {}", &err[..err.len().min(300)]);
    assert_eq!(code, Some(0), "{name}: --emit-c did not end with status 0 (124 is the timeout, 134 an abort): {}", &err[..err.len().min(300)]);
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    let src = program(name);
    let dir = scratch();
    let interp = Command::new(BIN).arg(&src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let (code, _, err) = emit_capped(&src, &c);
    assert_eq!(code, Some(0), "{name}: --emit-c did not end with status 0: {}", &err[..err.len().min(300)]);
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}",
        out.status.code(),
        &stderr[..stderr.len().min(500)]
    );
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), &stderr[..stderr.len().min(500)]);
}

fn agree(tag: &str, names: &[String]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let (code, _, err) = emit_capped(&prog, &c);
    assert_eq!(code, Some(0), "--emit-c of {name} did not end with status 0: {}", &err[..err.len().min(300)]);
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The live blocks of the shape at n=200 and n=400: equal to each other and to the control's, and the output follows the count.
fn live(tag: &str, shape: &str) {
    let (name, control) = (format!("leak455_{shape}"), format!("leak455_{shape}_ctl"));
    let (out_small, live_small) = run(&program(&name), tag, &name, 200);
    let (out_large, live_large) = run(&program(&name), tag, &name, 400);
    let (_, ctl_small) = run(&program(&control), tag, &control, 200);
    let (_, ctl_large) = run(&program(&control), tag, &control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

#[test]
fn ends_the_f1_program_of_the_goal() {
    ends("ends_the_f1_program_of_the_goal", "c455_00_f1");
}

#[test]
fn ends_every_shape_of_the_lane() {
    let tag = "ends_every_shape_of_the_lane";
    for s in SHAPES {
        for name in [format!("c455_{s}"), format!("leak455_{s}"), format!("leak455_{s}_ctl")] {
            ends(tag, &name);
        }
    }
}

#[test]
fn agree_the_f1_program_of_the_goal() {
    agree("agree_the_f1_program_of_the_goal", &["c455_00_f1".to_string()]);
}

macro_rules! shape {
    ($agree:ident, $live:ident, $id:literal) => {
        #[test]
        fn $agree() {
            agree(stringify!($agree), &[format!("c455_{}", $id), format!("leak455_{}", $id), format!("leak455_{}_ctl", $id)]);
        }

        #[test]
        fn $live() {
            live(stringify!($live), $id);
        }
    };
}

shape!(agree_take_out, live_take_out, "01_take_out");
shape!(agree_no_take_out, live_no_take_out, "02_no_take_out");
shape!(agree_dropped, live_dropped, "03_dropped");
shape!(agree_by_value, live_by_value, "04_by_value");
shape!(agree_chain_of_three_nodes, live_chain_of_three_nodes, "05_chain3");
shape!(agree_two_implementors, live_two_implementors, "06_two_impl");
shape!(agree_dyn_in_a_field, live_dyn_in_a_field, "07_in_field");
shape!(agree_dyn_in_a_riverflow, live_dyn_in_a_riverflow, "08_riverflow");
shape!(agree_dyn_in_a_cancelled_riverflow, live_dyn_in_a_cancelled_riverflow, "09_cancel");
shape!(agree_two_node_implementors, live_two_node_implementors, "10_two_nodes");
shape!(agree_dyn_lent_twice, live_dyn_lent_twice, "11_lent_twice");
shape!(agree_wildcard_match, live_wildcard_match, "12_wildcard");
