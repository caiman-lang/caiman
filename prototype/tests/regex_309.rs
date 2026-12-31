//! Lane 309 (B-965) C4: the C-only checks of std/regex.cm. (1) A run of `rx_find` allocates nothing after the scratch: the
//! program prototype/tests/regex/mem_309.cm makes one scratch and calls `rx_find` N times over a 1,024-byte text; the
//! `peak_live_bytes` of the runs with N = 1,000 and N = 100,000 (CAIMAN_STATS_JSON, docs/spec/STATS_JSON.md) differ by at
//! most 4,096. (2) The seeded fuzz program prototype/tests/regex/fuzz_309.cm runs 20,000 pairs in the C build, and 2,000
//! pairs in both engines, which print the same lines; the step bound of D4 is asserted inside the program on every run
//! (it prints `bound_violations 0`). Both C builds use gcc -O0 with ASan and UBSan and ASAN_OPTIONS=detect_leaks=1; no
//! timing is claimed. Generated files go to `scratch/regex_309/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    let dir = root().join("scratch/regex_309");
    fs::create_dir_all(&dir).expect("scratch");
    dir
}

/// Emits and builds `src` as C with ASan and UBSan; returns the executable.
fn build(src: &Path, name: &str) -> PathBuf {
    let dir = scratch();
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let exe = dir.join(name);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    exe
}

/// Runs the executable with one argument; returns stdout and the stats record (if `stats` is set).
fn run(exe: &Path, arg: &str, stats: Option<&Path>) -> String {
    let mut cmd = Command::new(exe);
    cmd.arg(arg).env("ASAN_OPTIONS", "detect_leaks=1");
    if let Some(p) = stats {
        cmd.env("CAIMAN_STATS_JSON", p);
    }
    let o = cmd.output().expect("run the program");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("runtime error"), "sanitizer report: {err}");
    assert!(o.status.success(), "program failed: {err}");
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn peak_live_bytes(json: &Path) -> u64 {
    let text = fs::read_to_string(json).expect("stats record");
    let key = "\"peak_live_bytes\":";
    let at = text.find(key).expect("peak_live_bytes in the record") + key.len();
    text[at..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().expect("a number")
}

#[test]
fn regex309_a_run_allocates_nothing_after_the_scratch() {
    let exe = build(&root().join("prototype/tests/regex/mem_309.cm"), "mem_309");
    let (j1, j2) = (scratch().join("mem_1000.json"), scratch().join("mem_100000.json"));
    let o1 = run(&exe, "1000", Some(&j1));
    let o2 = run(&exe, "100000", Some(&j2));
    let (p1, p2) = (peak_live_bytes(&j1), peak_live_bytes(&j2));
    eprintln!("regex_309 mem: 1000 runs peak_live_bytes={p1} ({}); 100000 runs peak_live_bytes={p2} ({})", o1.trim(), o2.trim());
    assert!(p1.abs_diff(p2) <= 4096, "peak_live_bytes grew with the run count: {p1} against {p2}");
}

#[test]
fn regex309_fuzz_20000_pairs_in_the_c_build_stay_within_the_step_bound() {
    let exe = build(&root().join("prototype/tests/regex/fuzz_309.cm"), "fuzz_309");
    let out = run(&exe, "20000", None);
    eprintln!("regex_309 fuzz (C, ASan+UBSan, 20000 pairs):\n{out}");
    assert!(out.contains("pairs 20000"), "unexpected output: {out}");
    assert!(out.contains("bound_violations 0"), "the step bound was broken: {out}");
}

#[test]
fn regex309_fuzz_2000_pairs_print_the_same_on_both_engines() {
    let src = root().join("prototype/tests/regex/fuzz_309.cm");
    let exe = build(&src, "fuzz_309_small");
    let c_out = run(&exe, "2000", None);
    let i = Command::new(BIN).arg(&src).arg("2000").output().expect("run the interpreter");
    assert!(i.status.success(), "interpreter failed: {}", String::from_utf8_lossy(&i.stderr));
    let i_out = String::from_utf8_lossy(&i.stdout).to_string();
    assert_eq!(i_out, c_out, "the engines print different fuzz results");
    assert!(c_out.contains("bound_violations 0"), "the step bound was broken: {c_out}");
}

/// B-884 and B-1186 (DECISIONS 117.54, lane 329): fuzz_309.cm and mem_309.cm take their count from the first argument and
/// run a small default (3 pairs, 3 runs) with none, so the whole-corpus walk of tests/mir_diff.rs, which runs every .cm
/// file on three executors, still compiles and runs both. The three tests above pass today's counts explicitly. Each
/// program runs with no argument under `timeout 10` on the AST engine, `--run-mir`, and `--run-mir` with
/// `CAIMAN_MIR_OPT=1` (debug binary, stdin null): exit 0 (124 is the timeout) and the same stdout on all three.
#[test]
fn fuzz_309_and_mem_309_have_a_small_default_with_no_arguments() {
    let runs: [(&str, &[&str], &[(&str, &str)]); 3] = [("AST", &[], &[]), ("MIR", &["--run-mir"], &[]), ("MIR-O0", &["--run-mir"], &[("CAIMAN_MIR_OPT", "1")])];
    for name in ["fuzz_309", "mem_309"] {
        let src = root().join(format!("prototype/tests/regex/{}.cm", name));
        let mut first: Option<String> = None;
        for (label, args, env) in runs {
            let mut c = Command::new("timeout");
            c.arg("10").arg(BIN).args(args).arg(&src).stdin(std::process::Stdio::null());
            for (k, v) in env {
                c.env(k, v);
            }
            let r = c.output().expect("run timeout");
            assert_eq!(r.status.code(), Some(0), "{} on {}: exit code (124 is the timeout)\n{}", name, label, String::from_utf8_lossy(&r.stderr));
            let out = String::from_utf8_lossy(&r.stdout).to_string();
            match &first {
                None => first = Some(out),
                Some(f) => assert_eq!(&out, f, "{}: {} prints something else than AST", name, label),
            }
        }
    }
}
