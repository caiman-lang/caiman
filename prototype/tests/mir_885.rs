//! Lane 885 (B-1859): a `let` bound to a field of a block-local alias of a place is a view, not an owner, in the MIR.
//!
//! For each program `tests/programs/c885_1*.cm` (the five B-1859 pins, C-clean on the base):
//! (i) `--emit-mir` has no owned `a` local (a line ending `Unique  // a`), and
//! (ii) `--run-mir` at `CAIMAN_MIR_OPT=0` and `=1` exits 0 and prints the interpreter's lines.
//! The base binary fails (ii) with `mir verify: use of moved local` on c885_14 and fails (i) on c885_10 to c885_13.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const PINS: [&str; 5] = [
    "c885_10_block_alias_field_let",
    "c885_11_block_alias_field_plain_tail",
    "c885_12_block_alias_chain_field_let",
    "c885_13_block_view_field_let",
    "c885_14_block_alias_field_let_read_twice",
];

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

fn run_with(args: &[&str], file: &PathBuf, level: Option<&str>) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(file);
    if let Some(l) = level {
        cmd.env("CAIMAN_MIR_OPT", l);
    }
    cmd.output().expect("run caiman-proto")
}

fn stdout_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn interp(file: &PathBuf) -> String {
    let o = run_with(&[], file, None);
    assert!(o.status.success(), "the interpreter failed on {}", file.display());
    stdout_of(&o)
}

fn owned_a_lines(name: &str) {
    let o = run_with(&["--emit-mir"], &program(name), None);
    let text = stdout_of(&o);
    let owned = text.lines().filter(|l| l.trim_end().ends_with("Unique  // a")).count();
    assert_eq!(owned, 0, "{name}: the MIR still owns `a` (a Unique local with a drop):\n{text}");
}

fn run_mir_matches(name: &str) {
    let file = program(name);
    let want = interp(&file);
    for level in ["0", "1"] {
        let o = run_with(&["--run-mir"], &file, Some(level));
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(o.status.success(), "{name} at CAIMAN_MIR_OPT={level}: exit {:?}: {err}", o.status.code());
        assert_eq!(stdout_of(&o), want, "{name} at CAIMAN_MIR_OPT={level}: the MIR prints other lines than the interpreter");
    }
}

#[test]
fn mir_10_block_alias_field_let_no_owned_a() {
    owned_a_lines(PINS[0]);
}

#[test]
fn mir_11_block_alias_field_plain_tail_no_owned_a() {
    owned_a_lines(PINS[1]);
}

#[test]
fn mir_12_block_alias_chain_field_let_no_owned_a() {
    owned_a_lines(PINS[2]);
}

#[test]
fn mir_13_block_view_field_let_no_owned_a() {
    owned_a_lines(PINS[3]);
}

#[test]
fn mir_14_block_alias_field_let_read_twice_no_owned_a() {
    owned_a_lines(PINS[4]);
}

#[test]
fn mir_10_to_14_run_mir_matches_interpreter() {
    for name in PINS {
        run_mir_matches(name);
    }
}
