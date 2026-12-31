//! Lane 428 (check C2; B-1080, B-1079; DECISIONS 117.428): `acl_sod_check` is linear in the records.
//! The test writes one scratch program that builds a valid log (records of kinds 1, 2 and 3 over distinct subjects, so every
//! approve and act record must find its earlier record) from the arguments (record count, left shift of the subject, mode),
//! and runs it with the interpreter under CAIMAN_OPS=1. Mode `build` only builds the log; mode `check` builds it and calls
//! `acl_sod_check`, so the difference of the two `ops:` lines is the operations of the check alone.
//! Generated files go to `scratch/acl_428/` (git-ignored).

mod common;

use common::{output_within, scaled};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const PROGRAM: &str = "import std.acl;\n\
fn num(s: Str): Int {\n    match parse_int(s) {\n        Ok(v) => v,\n        Err(_) => 0,\n    }\n}\n\
pub fn main() {\n    let n = num(arg(0));\n    let shift = num(arg(1));\n    let mode = arg(2);\n    let m = (n + 2) / 3;\n    var log = bytes_new(0);\n    var r = 0;\n    while r < n {\n        let kind = r / m + 1;\n        let subject = ((r % m) + 1) << shift;\n        acl_rec_push(log, r + 1, kind, kind, subject, 0);\n        r = r + 1;\n    }\n    if mode == \"check\" {\n        print(acl_sod_check(log));\n    } else {\n        print(bytes_len(log));\n    }\n}\n";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

/// Writes the scratch program `<name>.cm` (one name per test). Lane 496 (T47 gate flake): a program file belongs to one test. Tests run on parallel
/// threads, and `fs::write` truncates before it writes, so a compiler that opens a file another test is rewriting can read an
/// empty program (`error: no `main` function`). The first thread to write a name owns it; a second thread writing the same name
/// panics with both test names.
fn program(name: &str) -> PathBuf {
    static OWNERS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    let me = std::thread::current().name().map_or_else(|| "?".to_string(), str::to_string);
    {
        let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        let owner = owners.entry(name.to_string()).or_insert_with(|| me.clone());
        if *owner != me {
            let owner = owner.clone();
            drop(owners);
            panic!("the program file {name}.cm is written by two tests, `{owner}` and `{me}`: they run in parallel and one can read it half written (lane 496); give each test its own file name");
        }
    }
    let dir = repo().join("scratch/acl_428");
    std::fs::create_dir_all(&dir).expect("scratch/acl_428");
    let path = dir.join(format!("{name}.cm"));
    std::fs::write(&path, PROGRAM).expect("write the scratch program");
    path
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Runs the program; returns (stdout trimmed, the number on the `ops:` line of stderr).
fn run(file: &str, n: u64, shift: u32, mode: &str) -> (String, u64) {
    let mut cmd = Command::new(BIN);
    cmd.arg(program(file))
        .arg(n.to_string())
        .arg(shift.to_string())
        .arg(mode)
        .env("CAIMAN_OPS", "1")
        .current_dir(env!("CARGO_MANIFEST_DIR"));
    let out = output_within(&mut cmd, scaled(900), &format!("acl_428 {n} {shift} {mode}")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let err = text(&out.stderr);
    let ops = err
        .lines()
        .find_map(|l| l.strip_prefix("ops: "))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or_else(|| panic!("no ops: line\n{}", report(&out)));
    (text(&out.stdout).trim().to_string(), ops)
}

/// Valid logs of 2,500 and 10,000 records answer -1; the operations of the 10,000-record run are at most 4.4 times those of
/// the 2,500-record run (the ratio of a quadratic scan is about 16) and at most 10,000,000. The numbers are printed.
#[test]
fn acl_sod_check_operations_grow_in_step_with_the_records() {
    let (a_out, a_ops) = run("sod_log_grow", 2500, 0, "check");
    let (b_out, b_ops) = run("sod_log_grow", 10000, 0, "check");
    let (_, a_build) = run("sod_log_grow", 2500, 0, "build");
    let (_, b_build) = run("sod_log_grow", 10000, 0, "build");
    let ratio = b_ops as f64 / a_ops as f64;
    let net_ratio = (b_ops - b_build) as f64 / (a_ops - a_build) as f64;
    println!("2500 records: ops {a_ops} (build alone {a_build}); 10000 records: ops {b_ops} (build alone {b_build})");
    println!("ratio of the total ops {ratio:.2}; ratio of the check alone {net_ratio:.2}; ops a record at 10000: {}", b_ops / 10000);
    assert_eq!(a_out, "-1", "the 2,500-record log is valid");
    assert_eq!(b_out, "-1", "the 10,000-record log is valid");
    assert!(ratio <= 4.4, "ops grew {ratio:.2} times for 4 times the records (the bar is 4.4): {a_ops} then {b_ops}");
    assert!(b_ops <= 10_000_000, "10,000 records took {b_ops} ops (the bar is 10,000,000)");
}

/// A log of 20,000 records whose subjects all collide in the low 20 bits still answers correctly (no time bar).
#[test]
fn colliding_subjects_still_answer_correctly() {
    let (out, ops) = run("sod_log_collide", 20000, 20, "check");
    println!("20000 records, subjects equal in the low 20 bits: answer {out}, ops {ops}");
    assert_eq!(out, "-1");
}
