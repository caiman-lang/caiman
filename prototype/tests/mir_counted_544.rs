//! Lane 544: the MIR lowering reads a counted local by value as a copy, so a view of it stays valid. Every program of
//! `tests/mir_counted_544/` is accepted by the checker; the first line names the lines the interpreter prints
//! (`// lane 544: expect: a|b|c`). The interpreter, `--run-mir` (CAIMAN_MIR_OPT unset and 1) and `--emit-mir` agree on it,
//! and `--mir-stats` reports `verify_errors=0` (on the base every one of the views printed a verifier error and exit 3).

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn programs() -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_counted_544");
    let mut v: Vec<PathBuf> = std::fs::read_dir(&dir).expect("program directory").map(|e| e.expect("entry").path()).filter(|p| p.extension().is_some_and(|x| x == "cm")).collect();
    v.sort();
    v
}

fn expected(file: &PathBuf) -> String {
    let text = std::fs::read_to_string(file).expect("program");
    let first = text.lines().next().expect("first line");
    let lines = first.strip_prefix("// lane 544: expect: ").unwrap_or_else(|| panic!("{}: first line names lane 544 and the expected lines", file.display()));
    lines.split('|').map(|l| format!("{}\n", l)).collect()
}

fn run(file: &PathBuf, args: &[&str], opt: Option<&str>) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT");
    if let Some(o) = opt {
        c.env("CAIMAN_MIR_OPT", o);
    }
    c.args(args).arg(file).output().expect("run caiman-proto")
}

fn name(file: &PathBuf) -> String {
    file.file_name().expect("name").to_string_lossy().to_string()
}

#[test]
fn engines_programs_exist() {
    let progs = programs();
    assert!(progs.len() >= 13, "{} programs", progs.len());
    let x08 = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mir_counted_544/x08_variant_argument.cm"),
    )
    .expect("x08_variant_argument.cm");
    assert!(x08.contains("E::A(") && x08.contains("Some("), "x08 must cover both user variant E::A and Option::Some");
}

#[test]
fn engines_interpreter_prints_the_expected_lines() {
    for f in programs() {
        let r = run(&f, &[], None);
        assert!(r.status.success(), "{}: status {:?}: {}", name(&f), r.status.code(), String::from_utf8_lossy(&r.stderr));
        assert_eq!(String::from_utf8_lossy(&r.stdout), expected(&f), "{} [interpreter]", name(&f));
    }
}

#[test]
fn engines_run_mir_prints_the_same_lines_at_both_levels() {
    for f in programs() {
        for opt in [None, Some("1")] {
            let r = run(&f, &["--run-mir"], opt);
            assert!(r.status.success(), "{} [OPT {:?}]: status {:?}: {}", name(&f), opt, r.status.code(), String::from_utf8_lossy(&r.stderr));
            assert_eq!(String::from_utf8_lossy(&r.stdout), expected(&f), "{} [--run-mir OPT {:?}]", name(&f), opt);
        }
    }
}

#[test]
fn engines_emit_mir_and_mir_stats_verify() {
    for f in programs() {
        for opt in [None, Some("1")] {
            let r = run(&f, &["--emit-mir"], opt);
            assert!(r.status.success(), "{} [--emit-mir OPT {:?}]: status {:?}: {}", name(&f), opt, r.status.code(), String::from_utf8_lossy(&r.stderr));
            let s = run(&f, &["--mir-stats"], opt);
            let text = String::from_utf8_lossy(&s.stdout).to_string();
            assert!(text.contains("verify_errors=0"), "{} [--mir-stats OPT {:?}]: {}", name(&f), opt, text);
        }
    }
}
