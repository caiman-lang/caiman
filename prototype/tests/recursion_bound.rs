//! Lane 289 (DECISIONS 116.289): one recursion depth rule in `Interp::enter`, shared by the AST interpreter and the MIR
//! executor. A plain call past L counted frames fails with `recursion too deep in `<callee>``, exit 1, no stdout; L comes from
//! CAIMAN_STACK_MB. A tail call that the AST engine lowers to a jump is not counted by the MIR executor either.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("recursion_bound");
    fs::create_dir_all(&d).expect("scratch dir");
    d
}

fn prlimit_available() -> bool {
    Command::new("prlimit").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// Runs the program at `file` under a 3 GiB address-space limit, with the AST engine or `--run-mir`. CAIMAN_STACK_MB and
/// CAIMAN_MIR_OPT come from the environment of the test only when `stack_mb` / `mir_opt` ask for them.
fn run(file: &PathBuf, mir: bool, mir_opt: bool, stack_mb: Option<&str>) -> Output {
    // Linux caps the address space with prlimit; where prlimit is absent (macOS) the same probe runs without the cap.
    let mut c = if prlimit_available() {
        let mut c = Command::new("prlimit");
        c.arg("--as=3221225472").arg(BIN);
        c
    } else {
        Command::new(BIN)
    };
    if mir {
        c.arg("--run-mir");
    }
    c.arg(file).env_remove("CAIMAN_STACK_MB").env_remove("CAIMAN_MIR_OPT");
    if let Some(mb) = stack_mb {
        c.env("CAIMAN_STACK_MB", mb);
    }
    if mir_opt {
        c.env("CAIMAN_MIR_OPT", "1");
    }
    c.output().expect("run prlimit")
}

fn write(name: &str, src: &str) -> PathBuf {
    let cm = scratch().join(format!("{}.cm", name));
    fs::write(&cm, src).expect("write program");
    cm
}

fn count_program(n: u64) -> String {
    format!("fn count(n: Int): Int {{ if n == 0 {{ 0 }} else {{ 1 + count(n - 1) }} }}\npub fn main() {{ print(count({})) }}\n", n)
}

#[test]
fn probes_stop_with_the_depth_error_in_every_engine() {
    let probes = [("p01_deep_recursion", "count"), ("p02_mutual_recursion", "ping")];
    for (probe, callee) in probes {
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("tools").join("security").join("probes").join(format!("{}.cm", probe));
        let runs = [
            ("ast", run(&file, false, false, None)),
            ("mir", run(&file, true, false, None)),
            ("mir-opt", run(&file, true, true, None)),
        ];
        let mut first: Option<Vec<u8>> = None;
        for (engine, r) in &runs {
            let err = String::from_utf8_lossy(&r.stderr).to_string();
            assert_eq!(r.status.code(), Some(1), "{} {}: stderr: {}", probe, engine, err);
            assert!(r.stdout.is_empty(), "{} {}: stdout is not empty", probe, engine);
            let want = format!("runtime error in `main`: recursion too deep in `{}` (stack exhausted; CAIMAN_STACK_MB raises it)", callee);
            let names_callee = err.contains(&want) || (callee == "ping" && err.contains("recursion too deep in `pong` (stack exhausted"));
            assert!(names_callee, "{} {}: stderr: {}", probe, engine, err);
            match &first {
                None => first = Some(r.stderr.clone()),
                Some(s) => assert_eq!(s, &r.stderr, "{} {}: stderr differs from the AST engine", probe, engine),
            }
        }
    }
}

#[test]
fn a_million_deep_linear_recursion_returns_in_both_engines() {
    let file = write("count_1m", &count_program(1_000_000));
    for mir in [false, true] {
        let r = run(&file, mir, false, None);
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(r.status.success(), "mir={}: stderr: {}", mir, err);
        assert_eq!(String::from_utf8_lossy(&r.stdout), "1000000\n", "mir={}", mir);
    }
}

#[test]
fn a_hundred_thousand_deep_recursion_stops_at_8_mb_and_returns_at_16_mb() {
    let file = write("count_100k", &count_program(100_000));
    for mir in [false, true] {
        let small = run(&file, mir, false, Some("8"));
        let err = String::from_utf8_lossy(&small.stderr).to_string();
        assert_eq!(small.status.code(), Some(1), "mir={}: stderr: {}", mir, err);
        assert!(err.contains("recursion too deep in `count`"), "mir={}: stderr: {}", mir, err);

        let big = run(&file, mir, false, Some("16"));
        let err = String::from_utf8_lossy(&big.stderr).to_string();
        assert!(big.status.success(), "mir={}: stderr: {}", mir, err);
        assert_eq!(String::from_utf8_lossy(&big.stdout), "100000\n", "mir={}", mir);
    }
}

#[test]
fn a_mutual_tail_chain_stays_under_the_bound_in_both_engines() {
    // 200000 calls under L = 63,456 (CAIMAN_STACK_MB=8): the AST engine replaces frames, the MIR executor does not count
    // the frames a lowered tail call enters (DECISIONS 116.289).
    let file = write(
        "ping_pong",
        "fn ping(n: Int): Int { if n == 0 { 0 } else { pong(n - 1) } }\n\
         fn pong(n: Int): Int { if n == 0 { 0 } else { ping(n - 1) } }\n\
         pub fn main() { print(ping(200000)) }\n",
    );
    for mir in [false, true] {
        let r = run(&file, mir, false, Some("8"));
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(r.status.success(), "mir={}: stderr: {}", mir, err);
        assert_eq!(String::from_utf8_lossy(&r.stdout), "0\n", "mir={}", mir);
    }
}
