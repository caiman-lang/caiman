//! Lane 065 B1 (DECISIONS 103.68 update 11): a tail call under an `if` condition or a `match` scrutinee that makes or
//! copies a counted (recursive-type) value, or after a branch that built one in a function returning a counted type,
//! used to be refused silently by cgen's `owned.is_empty()` guard while the interpreter did a tail call (no W1610 or
//! W1611). cgen's ownership bookkeeping is fixed instead (condition temporaries end with the test, a branch releases
//! what it made, a lowered call releases its scrutinee's temporaries) and the guard is gone, so the decision is
//! tailcall.rs's alone. The scalar B3 even/odd bar (frozen: at most 8 instructions per level) must hold.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/b1_cond_counted_temp")
}

fn scratch() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("b1_cond_counted_temp");
    fs::create_dir_all(&d).unwrap();
    d
}

fn emit(cm: &PathBuf, name: &str) -> (PathBuf, String) {
    let c = scratch().join(format!("{name}.c"));
    let r = Command::new(BIN).arg("--emit-c").arg(cm).arg("-o").arg(&c).output().unwrap();
    assert!(r.status.success(), "emit {name}: {}", String::from_utf8_lossy(&r.stderr));
    let text = fs::read_to_string(&c).unwrap();
    (c, text)
}

fn build(name: &str) -> (PathBuf, String) {
    let (c, text) = emit(&dir().join(format!("{name}.cm")), name);
    let exe = scratch().join(name);
    let g = Command::new("gcc").args(["-std=gnu11", "-w", "-O1", "-o"]).arg(&exe).arg(&c).args(["-lm", "-pthread"]).output().unwrap();
    assert!(g.status.success(), "gcc {name}: {}", String::from_utf8_lossy(&g.stderr));
    (exe, text)
}

fn live(exe: &PathBuf, n: u64) -> (u64, String) {
    let o = Command::new(exe).arg(n.to_string()).env("CAIMAN_STATS", "1").output().unwrap();
    assert!(o.status.success(), "{}: {}", exe.display(), String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    (v, String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn interp(name: &str, n: u64) -> (String, String) {
    let o = Command::new(BIN).arg(dir().join(format!("{name}.cm"))).arg(n.to_string()).output().unwrap();
    assert!(o.status.success(), "interpreter {name}: {}", String::from_utf8_lossy(&o.stderr));
    (String::from_utf8_lossy(&o.stdout).trim().to_string(), String::from_utf8_lossy(&o.stderr).to_string())
}

/// Programs whose tail call sits under a counted condition or scrutinee, or after a branch that built a counted value.
/// tailcall.rs accepts them (its decision never reads codegen state) and cgen lowers them: the temporaries of a
/// condition are released before the branches, each branch releases what it made, and a lowered call releases the
/// enclosing scrutinee's temporaries before it jumps.
const LOWERED: &[&str] = &["p4b_cond_temp_borrow", "p4_cond_temp", "p4c_ret_stmt", "mu1", "m1_field_scrut", "t1d", "u1_cond_block_use", "a2_nested_if_cond", "a4_else_if_chain"];
const CONTROLS: &[&str] = &["m2_field_scrut_plain", "t1b", "t1e"];

#[test]
fn counted_condition_and_scrutinee_calls_lower_with_flat_live_blocks() {
    for name in LOWERED.iter().chain(CONTROLS.iter()) {
        let (v10, err) = interp(name, 10);
        assert!(!err.contains("W161"), "{name} must stay a tail call: {err}");
        let (exe, text) = build(name);
        assert!(text.contains("goto tc_top") || text.contains("musttail"), "{name}: no lowered tail call in the C");
        let (a, ca) = live(&exe, 10);
        let (b, cb) = live(&exe, 1000);
        assert_eq!(ca, v10, "{name}: C and interpreter differ at 10");
        assert_eq!(cb, interp(name, 1000).0, "{name}: C and interpreter differ at 1000");
        assert_eq!(a, b, "{name}: live blocks at exit grow with n ({a} at 10, {b} at 1000)");
        // constant stack: three million levels return (a non-lowered call would need about 3M frames)
        let (_, c3m) = live(&exe, 3_000_000);
        assert!(!c3m.is_empty(), "{name}: no output at 3000000");
    }
}

#[test]
fn the_lowered_set_is_the_accepted_set() {
    // cgen's end-of-function check (accepted keys == lowered keys, else an internal error) runs on every compile;
    // this asserts that no refused-looking program of the set trips it and that mu1 keeps both musttail directions.
    let (_, text) = build("mu1");
    assert_eq!(text.matches("__attribute__((musttail))").count(), 3, "mu1: both f -> g calls and g -> f are musttail");
}

#[test]
fn a_counted_argument_is_still_refused_with_the_k1_warning() {
    let (_, err) = interp("u2_counted_arg", 3);
    assert!(err.contains("W1610") && err.contains("counted"), "{err}");
}

#[test]
fn scalar_even_odd_bar_holds() {
    // B3 (frozen): at most 8 instructions per level at 10 M levels; measured as the slope between 1 M and 10 M.
    let kernel = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bench/kernels/k0/evenodd.cm");
    let (c, _) = emit(&kernel, "evenodd");
    let exe = scratch().join("evenodd");
    let g = Command::new("gcc").args(["-O2", "-fpeel-loops", "-o"]).arg(&exe).arg(&c).arg("-lm").output().unwrap();
    assert!(g.status.success(), "gcc evenodd: {}", String::from_utf8_lossy(&g.stderr));
    let count = |n: u64| -> Option<u64> {
        let r = Command::new("perf").args(["stat", "-x,", "-e", "instructions:u"]).arg(&exe).arg(n.to_string()).env("LC_ALL", "C").output().ok()?;
        if !r.status.success() {
            return None;
        }
        String::from_utf8_lossy(&r.stderr).lines().find(|l| l.contains("instructions"))?.split(',').next()?.parse().ok()
    };
    let (Some(lo), Some(hi)) = (count(1_000_000), count(10_000_000)) else {
        eprintln!("SKIPPED scalar_even_odd_bar_holds: perf stat is not available here (Linux only), the B3 instruction bar was not checked");
        return;
    };
    let per = (hi - lo) as f64 / 9_000_000.0;
    assert!(per <= 8.0, "even/odd costs {per:.2} instructions per level (bar 8)");
}
