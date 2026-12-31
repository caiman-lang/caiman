//! Lane 424 (B-1100) C2: the C-only checks of the stream matcher of std/regex.cm. (a) The program prototype/tests/regex/mem_424.cm
//! feeds a generated stream of 1 MiB and of 16 MiB through one state in chunks of 4,096 bytes (one chunk buffer, rewritten), for
//! the patterns `x(a|b)*y` and `(a+)(b+)c` on texts that never decide early; the `peak_live_bytes` of the two runs differ by at
//! most 4,096 (CAIMAN_STATS_JSON, docs/spec/STATS_JSON.md); the program itself asserts that the state is at most the scratch size
//! plus 64 bytes and that rx_steps is at most 4 * m * (N + 1). (b) The seeded fuzz program prototype/tests/regex/fuzz_424.cm runs
//! 20,000 pairs in the C build, and 2,000 pairs in both engines, which print the same lines; each pair is a generated pattern, a
//! generated text and a random cut into 1 to 5 chunks, compared with rx_find on the whole text (it prints `diffs 0` and
//! `bound_violations 0`). Both C builds use gcc -O0 with ASan and UBSan and ASAN_OPTIONS=detect_leaks=1; no timing is claimed.
//! Generated files go to `scratch/regex_424/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    let dir = root().join("scratch/regex_424");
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

/// Runs the executable with its arguments; returns stdout and the stats record (if `stats` is set).
fn run(exe: &Path, args: &[&str], stats: Option<&Path>) -> String {
    let mut cmd = Command::new(exe);
    cmd.args(args).env("ASAN_OPTIONS", "detect_leaks=1");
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
fn regex424_stream_memory_does_not_depend_on_the_length_of_the_text() {
    let exe = build(&root().join("prototype/tests/regex/mem_424.cm"), "mem_424");
    for pat in ["0", "1"] {
        let (j1, j2) = (scratch().join(format!("mem_1m_{pat}.json")), scratch().join(format!("mem_16m_{pat}.json")));
        let o1 = run(&exe, &["1048576", pat, "4096"], Some(&j1));
        let o2 = run(&exe, &["16777216", pat, "4096"], Some(&j2));
        let (p1, p2) = (peak_live_bytes(&j1), peak_live_bytes(&j2));
        eprintln!("regex_424 mem pattern {pat}: 1 MiB peak_live_bytes={p1} ({}); 16 MiB peak_live_bytes={p2} ({})", o1.trim().replace('\n', " | "), o2.trim().replace('\n', " | "));
        assert!(o1.contains("asserts 1") && o2.contains("asserts 1"), "an assertion of mem_424 failed: {o1} {o2}");
        assert!(o1.contains("early 0") && o2.contains("early 0"), "the stream decided early: {o1} {o2}");
        assert!(p1.abs_diff(p2) <= 4096, "peak_live_bytes grew with the length of the text: {p1} against {p2}");
    }
}

#[test]
fn regex424_fuzz_20000_pairs_in_the_c_build_equal_rx_find_and_stay_within_the_step_bound() {
    let exe = build(&root().join("prototype/tests/regex/fuzz_424.cm"), "fuzz_424");
    let out = run(&exe, &["20000"], None);
    eprintln!("regex_424 fuzz (C, ASan+UBSan, 20000 pairs):\n{out}");
    assert!(out.contains("pairs 20000"), "unexpected output: {out}");
    assert!(out.contains("diffs 0"), "the stream differs from rx_find: {out}");
    assert!(out.contains("bound_violations 0"), "the step bound was broken: {out}");
}

#[test]
fn regex424_fuzz_2000_pairs_print_the_same_on_both_engines() {
    let src = root().join("prototype/tests/regex/fuzz_424.cm");
    let exe = build(&src, "fuzz_424_small");
    let c_out = run(&exe, &["2000"], None);
    let i = Command::new(BIN).arg(&src).arg("2000").output().expect("run the interpreter");
    assert!(i.status.success(), "interpreter failed: {}", String::from_utf8_lossy(&i.stderr));
    let i_out = String::from_utf8_lossy(&i.stdout).to_string();
    assert_eq!(i_out, c_out, "the engines print different fuzz results");
    assert!(c_out.contains("diffs 0") && c_out.contains("bound_violations 0"), "{c_out}");
}

/// fuzz_424.cm and mem_424.cm take their counts from the arguments and run a small default (3 pairs, 128 bytes in chunks of 64) with none, so
/// the whole-corpus walk of tests/mir_diff.rs (B-884, B-1186) still compiles and runs both. Each program runs with no argument
/// under `timeout 10` on the AST engine, `--run-mir`, and `--run-mir` with `CAIMAN_MIR_OPT=1` (debug binary, stdin null):
/// exit 0 (124 is the timeout) and the same stdout on all three.
#[test]
fn fuzz_424_and_mem_424_have_a_small_default_with_no_arguments() {
    let runs: [(&str, &[&str], &[(&str, &str)]); 3] = [("AST", &[], &[]), ("MIR", &["--run-mir"], &[]), ("MIR-O0", &["--run-mir"], &[("CAIMAN_MIR_OPT", "1")])];
    for name in ["fuzz_424", "mem_424"] {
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
