//! Spawns the binary: the seeded trace hash must match across two process runs (N4).

use std::process::Command;

const PC: &str = "examples/producer_consumer.cm";

fn run_seed(seed: &str) -> (String, String) {
    let dir = env!("CARGO_MANIFEST_DIR");
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .args(["--seed", seed, PC])
        .current_dir(dir)
        .output()
        .expect("spawn caiman-proto");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).expect("utf-8 trace");
    let hash = stdout
        .lines()
        .last()
        .and_then(|l| l.strip_prefix("trace-hash: "))
        .expect("last line is trace-hash")
        .to_string();
    (stdout, hash)
}

#[test]
fn same_seed_gives_the_same_hash_in_two_process_runs() {
    let (t1, h1) = run_seed("1");
    let (t2, h2) = run_seed("1");
    assert_eq!(t1, t2);
    assert_eq!(h1, h2);
    assert_eq!(h1.len(), 16);
}

#[test]
fn unseeded_run_prints_no_hash_line() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .arg(PC)
        .current_dir(dir)
        .output()
        .expect("spawn caiman-proto");
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("trace-hash"));
}

#[test]
fn seed_knobs_need_a_seed() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .args(["--loss", "100", PC])
        .current_dir(dir)
        .output()
        .expect("spawn caiman-proto");
    assert_eq!(out.status.code(), Some(2));
}
