//! Lane 213 C2 (BACKLOG B-293, B-032): a riverflow that holds a Bytes across its suspension points is cancelled at each
//! of them and frees the buffer. The programs are `tests/programs/cancel213_*.cm`: (a) a unique struct holding a Bytes,
//! (b1, b2) a `var Bytes` parameter that pushes before and after each suspension point, without growth (capacity 4) and
//! with growth before each one (capacity 1), (c) the bound form of B-293, and the no-Bytes baseline cancel213_0. Each
//! worker suspends three times (yield, yield, recv); main cancels it after k = 0, 1, 2 or 3 yields of its own, so the
//! cancel lands before the worker's first statement (k = 0) or at its k-th suspension point.
//!
//! For every program, k and n in {200, 2000}: the interpreter, the MIR executor and C via gcc -O2 print the same traced
//! stdout and exit 0, and the worker printed exactly k stage lines; the C build under ASan and UBSan
//! (`ASAN_OPTIONS=detect_leaks=1`) prints the same stdout, exits 0 and writes no sanitizer report; the live blocks at
//! exit of the gcc -O2 build (`CAIMAN_STATS=1`) equal the baseline's for the same n and k, and its allocations equal the
//! baseline's at k = 0 (the worker never ran) and exceed them by at least n at k >= 1 (each worker made its buffer).
//!
//! Generated files go to `scratch/cancel_213/` (git-ignored).

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const N_LINE: &str = "let n = 200;";
const K_LINE: &str = "let k = 1;";
const NS: [u32; 2] = [200, 2000];
const KS: [u32; 4] = [0, 1, 2, 3];
const BASELINE: &str = "cancel213_0_ok_baseline_no_bytes";
const LIMIT_SECS: u64 = 300;
const SAN: [&str; 6] = ["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer", "-DRT_FRAME_POISON"];

fn programs() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs")
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/cancel_213"), "run"))
}

fn output(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

/// The program with its loop count set to n and its yield count to k, written to the scratch directory.
fn variant(name: &str, n: u32, k: u32) -> PathBuf {
    let text = fs::read_to_string(programs().join(format!("{name}.cm"))).expect("read the program");
    assert!(text.contains(N_LINE) && text.contains(K_LINE), "{name} has no `{N_LINE}` or `{K_LINE}` line");
    let path = scratch().join(format!("{name}_n{n}_k{k}.cm"));
    fs::write(&path, text.replace(N_LINE, &format!("let n = {n};")).replace(K_LINE, &format!("let k = {k};"))).expect("write the program");
    path
}

/// `src` emitted as C and built by gcc with `flags`; returns the binary.
fn build(src: &Path, tag: &str, flags: &[&str]) -> PathBuf {
    let c = src.with_extension(format!("{tag}.c"));
    let emit = output(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c), "--emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = src.with_extension(tag);
    let cc = output(Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm"), "gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// The allocations and the live blocks at exit from the stats line.
fn counts(stderr: &[u8]) -> (u64, u64) {
    let text = String::from_utf8_lossy(stderr).to_string();
    let line = text.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let get = |key: &str| -> u64 { line.split(key).nth(1).and_then(|r| r.split(' ').next()).expect("a count").parse().expect("a number") };
    (get("stats: allocs="), get(" live="))
}

/// One program at one n and k: the engines agree, the worker stopped at stage k, the sanitizer build is clean. Returns
/// the allocations and the live blocks at exit of the gcc -O2 build.
fn measure(name: &str, n: u32, k: u32) -> (u64, u64) {
    let src = variant(name, n, k);
    let what = format!("{name} n={n} k={k}");
    let ast = output(Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&src), "the interpreter");
    assert!(ast.status.success(), "{what}: the interpreter failed: {}", String::from_utf8_lossy(&ast.stderr));
    let text = String::from_utf8_lossy(&ast.stdout).to_string();
    assert_eq!(text.matches("prints: stage ").count(), k as usize, "{what}: the cancel did not land at stage {k}");
    assert!(text.contains(&format!("prints: done {n} {k}\n")), "{what}: main did not finish");
    let mir = output(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--run-mir").arg(&src), "the MIR executor");
    assert!(mir.status.code() == ast.status.code() && mir.stdout == ast.stdout, "{what}: the MIR executor differs from the interpreter");
    let o2 = build(&src, "o2", &["-O2"]);
    let run = output(Command::new(&o2).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1"), "the C program");
    assert!(run.status.code() == ast.status.code() && run.stdout == ast.stdout, "{what}: C (gcc -O2) differs from the interpreter");
    let san = build(&src, "san", &SAN);
    let srun = output(Command::new(&san).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
    let serr = String::from_utf8_lossy(&srun.stderr).to_string();
    for report in ["runtime error: ", "AddressSanitizer", "LeakSanitizer"] {
        assert!(!serr.contains(report), "{what}: sanitizer report: {}", serr.lines().next().unwrap_or(""));
    }
    assert!(srun.status.code() == ast.status.code() && srun.stdout == ast.stdout, "{what}: the sanitizer build differs from the interpreter");
    counts(&run.stderr)
}

/// The baseline's allocations and live blocks at exit for every n and k, measured once.
fn baseline() -> &'static HashMap<(u32, u32), (u64, u64)> {
    static BASE: OnceLock<HashMap<(u32, u32), (u64, u64)>> = OnceLock::new();
    BASE.get_or_init(|| {
        let mut m = HashMap::new();
        for n in NS {
            for k in KS {
                m.insert((n, k), measure(BASELINE, n, k));
            }
        }
        m
    })
}

/// Every n and k of one Bytes program against the baseline.
fn check(name: &str) {
    let mut got = Vec::new();
    for n in NS {
        for k in KS {
            got.push((n, k, measure(name, n, k)));
        }
    }
    let base = baseline();
    for (n, k, (allocs, with)) in got {
        let (base_allocs, without) = base[&(n, k)];
        eprintln!("{name}: n={n} k={k} live={with} (baseline {without}) allocs={allocs} (baseline {base_allocs})");
        assert_eq!(with, without, "{name}: n={n} k={k}: a cancelled riverflow leaked (live {with}, baseline {without})");
        if k == 0 {
            assert_eq!(allocs, base_allocs, "{name}: n={n} k=0: the worker allocated before its first statement");
        } else {
            assert!(allocs >= base_allocs + n as u64, "{name}: n={n} k={k}: the workers did not make their buffers (allocs {allocs}, baseline {base_allocs})");
        }
    }
}

#[test]
fn a_unique_struct_holding_bytes_is_freed_at_every_cancel_point() {
    check("cancel213_a_ok_struct_holds_bytes_across_suspension");
}

#[test]
fn a_var_bytes_parameter_is_freed_once_at_every_cancel_point() {
    check("cancel213_b1_ok_var_bytes_param_pushes_across_suspension");
}

#[test]
fn a_var_bytes_parameter_grown_by_the_callee_is_freed_once_at_every_cancel_point() {
    check("cancel213_b2_ok_var_bytes_param_grows_across_suspension");
}

#[test]
fn the_bound_form_of_b293_is_freed_at_every_cancel_point() {
    check("cancel213_c_ok_bound_bytes_across_suspension");
}

/// The expression form of B-293 stays rejected (lane 027): a Bytes temporary that would be held across the suspension of
/// a later operand is E0119.
#[test]
fn the_expression_form_of_b293_is_e0119() {
    let src = scratch().join("b293_expression_form.cm");
    fs::write(
        &src,
        "fn take(b: unique Bytes, v: Int): Int { bytes_len(b) + v }\n\
         fn worker(c: Channel[Int]) with Suspend {\n    print(take(bytes_new(8), recv(c)))\n}\n\
         pub fn main() with Spawn, Suspend {\n    let c = channel(1, Block);\n    let h = spawn worker(c);\n    yield();\n    cancel(h);\n}\n",
    )
    .expect("write the program");
    let out = output(Command::new(BIN).arg(&src), "the front end");
    assert!(!out.status.success(), "the expression form was accepted");
    assert!(String::from_utf8_lossy(&out.stderr).contains("E0119"), "not E0119: {}", String::from_utf8_lossy(&out.stderr));
}
