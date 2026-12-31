//! Lane 065 K1 (DECISIONS 103.68 update 10): a counted (recursive-type) temporary inside the argument of a tail call
//! used to leak one block per call, because its release came after the jump (`goto tc_top` or the musttail return).
//! tailcall.rs now keeps such a call an ordinary call. The leak cases (x1, w1, x2, y3, w3, x4) must have the same
//! live-block count at exit for n = 10 and n = 1000; the controls (x3, x5, w1b) must stay flat; every program prints
//! the interpreter's value; and the recursion still returns at n = 100000 (a non-tail call uses the C stack: the
//! default 8 MiB budget holds 100000 levels of these small frames; the interpreter's own depth limit is checked
//! separately in `deep_value_agrees`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/k1_counted_temp")
}

fn scratch() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("k1_counted_temp");
    fs::create_dir_all(&d).unwrap();
    d
}

static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// Each build gets its own executable name (process id and a counter), so parallel tests and parallel
// runs never write or execute the same file ("Text file busy").
fn build(name: &str) -> PathBuf {
    let uniq = format!("{name}_{}_{}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let cm = dir().join(format!("{name}.cm"));
    let c = scratch().join(format!("{uniq}.c"));
    let r = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().unwrap();
    assert!(r.status.success(), "emit {name}: {}", String::from_utf8_lossy(&r.stderr));
    let exe = scratch().join(&uniq);
    let g = Command::new("gcc").args(["-std=gnu11", "-w", "-O1", "-o"]).arg(&exe).arg(&c).args(["-lm", "-pthread"]).output().unwrap();
    assert!(g.status.success(), "gcc {name}: {}", String::from_utf8_lossy(&g.stderr));
    exe
}

fn live(exe: &PathBuf, n: u64) -> (u64, String) {
    let o = Command::new(exe).arg(n.to_string()).env("CAIMAN_STATS", "1").output().unwrap();
    assert!(o.status.success(), "{}: {}", exe.display(), String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    (v, String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn interp(name: &str, n: u64) -> String {
    let o = Command::new(BIN).arg(dir().join(format!("{name}.cm"))).arg(n.to_string()).output().unwrap();
    assert!(o.status.success(), "interpreter {name}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

const LEAKS: &[&str] = &["x1_borrow_temp", "w1_temp_tree_arg", "x2_struct_temp", "y3_ifarg_temp", "w3_mutual_temp_tree", "x4_mutual_borrow_temp"];
const CONTROLS: &[&str] = &["x3_bytes_temp", "x5_borrow_bytes_vec_temp", "w1b_nontail"];

#[test]
fn live_blocks_stay_flat_and_values_agree() {
    for name in LEAKS.iter().chain(CONTROLS.iter()) {
        let exe = build(name);
        let (a, va) = live(&exe, 10);
        let (b, vb) = live(&exe, 1000);
        assert_eq!(a, b, "{name}: live blocks at exit grow with n ({a} at 10, {b} at 1000)");
        assert_eq!(va, interp(name, 10), "{name}: C and interpreter differ at 10");
        assert_eq!(vb, interp(name, 1000), "{name}: C and interpreter differ at 1000");
    }
}

#[test]
fn the_refusal_is_reported_as_the_existing_warnings() {
    for (name, code) in [("x1_borrow_temp", "W1610"), ("w3_mutual_temp_tree", "W1611"), ("x4_mutual_borrow_temp", "W1611")] {
        let o = Command::new(BIN).arg(dir().join(format!("{name}.cm"))).arg("3").output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(err.contains(code) && err.contains("counted"), "{name}: {err}");
    }
    // a scalar argument with plain calls stays lowered: no warning
    let o = Command::new(BIN).arg(dir().join("x3_bytes_temp.cm")).arg("3").output().unwrap();
    assert!(!String::from_utf8_lossy(&o.stderr).contains("W161"), "x3 must stay a tail call");
}

#[test]
fn deep_value_agrees() {
    // x1 at n = 100000: the non-tail call nests 100000 levels of a small frame; C returns the value.
    let exe = build("x1_borrow_temp");
    let (l, v) = live(&exe, 100_000);
    assert_eq!(v, "100000");
    assert_eq!(l, live(&exe, 10).0, "live blocks at exit grow at n = 100000");
    // the interpreter's value, where its depth limit allows (documented: it may end with the recursion-too-deep error)
    let o = Command::new(BIN).arg(dir().join("x1_borrow_temp.cm")).arg("100000").output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(out == "100000" || err.contains("too deep"), "interpreter at 100000: {out} {err}");
}
