//! Lane 427 (B-699, DECISIONS 117.427): a recursive enum value is shared, not copied, at every read. A list of n cells
//! costs O(1) per read, so building and walking it is linear. Each program takes its large count as a program argument
//! (DECISIONS 117.54) and runs a small default with no argument.
//!
//! The AST interpreter, `--run-mir` and `--run-mir` with CAIMAN_MIR_OPT=1 must print the same bytes and the same `ops:` line
//! (CAIMAN_OPS=1). The big runs are under a 3 GiB address-space limit (`prlimit`).

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("interp_deep_value_699").join(name)
}

fn prlimit_available() -> bool {
    Command::new("prlimit").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn tool_available(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// The command that runs the binary: `timeout` as a backstop and `prlimit` for the 3 GiB cap where they exist (Linux); on
/// macOS neither is installed and the probe runs plain.
fn capped_command(backstop_s: u64) -> Command {
    let mut c;
    if tool_available("timeout") {
        c = Command::new("timeout");
        c.arg("-k").arg("5").arg(backstop_s.to_string());
        if prlimit_available() {
            c.arg("prlimit").arg("--as=3221225472");
        }
        c.arg(BIN);
    } else if prlimit_available() {
        c = Command::new("prlimit");
        c.arg("--as=3221225472").arg(BIN);
    } else {
        c = Command::new(BIN);
    }
    c
}

/// One engine run of `file` with the count `n`, under the 3 GiB address-space limit, with the ops count on.
fn run(file: &PathBuf, engine: &str, n: u64, backstop_s: u64) -> (Output, Duration) {
    // `timeout` is a backstop only: on a build that copies the list at every read the run would not finish.
    let mut c = capped_command(backstop_s);
    if engine != "ast" {
        c.arg("--run-mir");
    }
    c.arg(file).arg(n.to_string()).env("CAIMAN_OPS", "1").env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_STACK_MB");
    if engine == "mir-opt" {
        c.env("CAIMAN_MIR_OPT", "1");
    }
    let t = Instant::now();
    let o = c.output().expect("run prlimit");
    (o, t.elapsed())
}

const ENGINES: [&str; 3] = ["ast", "mir", "mir-opt"];

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// Runs the three engines and asserts each exits 0 with `want` on stdout and the three print the same stdout and the same
/// stderr (the `ops:` line). Returns the longest wall time.
fn three_equal(name: &str, n: u64, want: &str, backstop_s: u64) -> Duration {
    let file = program(name);
    let runs: Vec<(&str, Output, Duration)> = ENGINES.iter().map(|e| { let (o, t) = run(&file, e, n, backstop_s); (*e, o, t) }).collect();
    for (e, o, t) in &runs {
        assert_eq!(o.status.code(), Some(0), "{} {} n={}: (124 = backstop timeout after {} s) after {:?}, stderr: {}", name, e, n, backstop_s, t, text(&o.stderr));
        assert_eq!(text(&o.stdout).trim(), want, "{} {} n={}", name, e, n);
        eprintln!("{} {} n={}: {:?}", name, e, n, t);
    }
    for (e, o, _) in &runs[1..] {
        assert_eq!(o.stdout, runs[0].1.stdout, "{} {} n={}: stdout differs from the AST engine", name, e, n);
        assert_eq!(o.stderr, runs[0].1.stderr, "{} {} n={}: stderr (ops line) differs from the AST engine", name, e, n);
    }
    assert!(text(&runs[0].1.stderr).contains("ops: "), "{} n={}: no ops line: {}", name, n, text(&runs[0].1.stderr));
    runs.iter().map(|r| r.2).max().unwrap()
}

#[test]
fn a_list_of_twenty_thousand_cells_is_built_and_walked_in_seconds() {
    let worst = three_equal("list_build_walk.cm", 20_000, "len 20000", 60);
    assert!(worst <= Duration::from_secs(10), "the slowest engine took {:?} (limit 10 s)", worst);
}

#[test]
fn a_list_of_a_million_cells_is_built_and_walked_under_the_cap() {
    three_equal("list_build_walk.cm", 1_000_000, "len 1000000", 120);
}

#[test]
fn a_list_consumed_by_recursion_of_depth_three_thousand_agrees_in_every_engine() {
    // total = 0 + 1 + ... + 2999 = 4498500
    three_equal("list_recursive.cm", 3_000, "len 3000 total 4498500", 60);
}

#[test]
fn the_default_runs_are_small_and_agree() {
    // No argument: 1,000 cells. Same bytes in the three engines.
    let file = program("list_build_walk.cm");
    let outs: Vec<Output> = ENGINES
        .iter()
        .map(|e| {
            let mut c = Command::new(BIN);
            if *e != "ast" {
                c.arg("--run-mir");
            }
            c.arg(&file).env_remove("CAIMAN_MIR_OPT");
            if *e == "mir-opt" {
                c.env("CAIMAN_MIR_OPT", "1");
            }
            c.output().expect("run")
        })
        .collect();
    for o in &outs {
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        assert_eq!(text(&o.stdout).trim(), "len 1000");
        assert_eq!(o.stdout, outs[0].stdout);
    }
}

/// B-883: the quarantined list chain (a 3,000-cell list consumed by `len` and `total`) needed about 3.2 GB when every level
/// held its own copy of the rest. It runs under the 3 GiB cap in the three engines with the same bytes.
#[test]
fn the_quarantined_list_chain_runs_under_the_cap_in_every_engine() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/quarantine/recursive_types/rtype_list_chain.cm");
    let mut first: Option<Output> = None;
    for e in ENGINES {
        let mut c = capped_command(120);
        if e != "ast" {
            c.arg("--run-mir");
        }
        c.arg(&file).env("CAIMAN_OPS", "1").env_remove("CAIMAN_MIR_OPT");
        if e == "mir-opt" {
            c.env("CAIMAN_MIR_OPT", "1");
        }
        let o = c.output().expect("run");
        assert_eq!(o.status.code(), Some(0), "{}: stderr: {}", e, text(&o.stderr));
        assert_eq!(text(&o.stdout), "len 3000 total 4498500\nshort 2 3\ndone\n", "{}", e);
        match &first {
            None => first = Some(o),
            Some(f) => {
                assert_eq!(o.stdout, f.stdout, "{}: stdout differs from the AST engine", e);
                assert_eq!(o.stderr, f.stderr, "{}: stderr differs from the AST engine", e);
            }
        }
    }
}
