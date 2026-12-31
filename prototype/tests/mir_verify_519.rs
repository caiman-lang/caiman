//! Lane 519 (B-212, lane 502 FINDING 9; DECISIONS 117.519): a drop of an untyped local that holds an owned value on one path and a
//! lent value on another is refused at `CAIMAN_MIR_OPT=0` and `1`, by the four commands that verify (`--run-mir`, `--emit-mir`,
//! `--emit-c --from-mir`, `--mir-stats`). The programs are written under the target directory, not tracked: a tracked `.cm` that
//! exits 3 would fail `mir_diff` and `diff_c_mir`, which run every tracked program (D4). The method is lane 517's test target.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const HEAD: &str = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
unique type R { buf: Bytes }\n\
fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n";

const PHRASE: &str = "holds an owned value on one path and a lent value on another";

/// A program written to the scratch directory of this test target; returns its path.
fn write(name: &str, body: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mir_verify_519");
    std::fs::create_dir_all(&dir).expect("scratch directory");
    let p = dir.join(format!("{}.cm", name));
    std::fs::write(&p, format!("{}{}\n", HEAD, body)).expect("write probe");
    p
}

fn run(args: &[&str], file: &PathBuf, level: &str) -> Output {
    Command::new(BIN).args(args).arg(file).env("CAIMAN_MIR_OPT", level).output().expect("run caiman-proto")
}

fn verify_lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stderr).lines().filter(|l| l.starts_with("mir verify: ")).map(str::to_string).collect()
}

fn stats_errors(file: &PathBuf, level: &str) -> u32 {
    let o = run(&["--mir-stats"], file, level);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let tail = out.split("verify_errors=").nth(1).unwrap_or_else(|| panic!("no verify_errors in: {}", out));
    tail.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().expect("number")
}

const COMMANDS: [&[&str]; 3] = [&["--run-mir"], &["--emit-mir"], &["--emit-c", "--from-mir"]];

/// Every command exits 3 at both levels with a `mir verify:` line that names the mixed local, and `--mir-stats` counts errors.
fn refused(name: &str, body: &str, names: &[&str]) {
    let file = write(name, body);
    for cmd in COMMANDS {
        for level in ["0", "1"] {
            let o = run(cmd, &file, level);
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            assert_eq!(o.status.code(), Some(3), "{} {:?} at CAIMAN_MIR_OPT={}: stderr {}", name, cmd, level, err);
            let lines = verify_lines(&o);
            for n in names {
                assert!(lines.iter().any(|l| l.contains(PHRASE) && l.contains(&format!("({})", n))), "{} {:?} at {}: no line naming `{}`: {}", name, cmd, level, n, err);
            }
            assert!(o.stdout.is_empty(), "{} {:?} at {}: wrote to stdout", name, cmd, level);
        }
    }
    for level in ["0", "1"] {
        assert!(stats_errors(&file, level) > 0, "{} --mir-stats at CAIMAN_MIR_OPT={}: verify_errors is 0", name, level);
    }
}

#[test]
fn mixed_m01_a_buffer_lent_on_one_path_and_owned_on_the_other() {
    refused("m01", "pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = if c > 0 { let u = t0; u } else { mkr(3).buf }; print(ln(w), ln(t0)); }", &["w"]);
}

#[test]
fn mixed_m02_the_value_is_moved_on_and_read_after_the_move() {
    refused("m02", "pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = if c > 0 { let u = t0; u } else { mkr(3).buf }; let x = w; print(ln(w), ln(t0), ln(x)); }", &["w", "x"]);
}

#[test]
fn mixed_m03_a_match_join() {
    refused("m03", "pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = match c { 1 => { let u = t0; u }, _ => mkr(3).buf }; print(ln(w), ln(t0)); }", &["w"]);
}

#[test]
fn mixed_m05_a_join_in_a_loop() {
    refused("m05", "pub fn main() { var i = 0; let t0 = mkr(1).buf; while i < 3 { let w = if i % 2 == 0 { let u = t0; u } else { mkr(i).buf }; print(ln(w)); i = i + 1; } print(ln(t0)); }", &["w"]);
}

#[test]
fn mixed_m06_the_owned_arm_is_the_one_taken() {
    refused("m06", "pub fn main() { let c = 0; let t0 = mkr(1).buf; let w = if c > 0 { let u = t0; u } else { mkr(3).buf }; let x = w; print(ln(w), ln(t0), ln(x)); }", &["w", "x"]);
}
