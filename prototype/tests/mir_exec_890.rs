//! Lane 890 (B-2030, B-1583; B-1743 not reproduced, see the lane handoff): the MIR executor's unwind, temp and op-count shapes.
//!
//! `c1_`: the tag test of an `if` copies a resource into a temp (`#match`) that no arm reads; the owner is moved into `shut` in both
//! arms. The cancel that follows must not run the `on_unwind` of the moved resource (B-2030, Option and Result forms). On the base the
//! `--run-mir` engine prints `uw 7` first; the interpreter prints only `done`.
//! `c2_`: the probe loop with a `continue` in a later argument prints the interpreter's line under `--run-mir` (output only; the timing
//! of the B-1583 shape is measured by hand, see the lane handoff, and is not a cargo test).
//!
//! `b1743_`: the op-count guard of B-1743 (`apply(r, recv(inbox))` with a `var Bytes` parameter, in a spawned task): the stdout and
//! the `ops:` line (CAIMAN_OPS=1) are the same in the interpreter and under `--run-mir` at levels 0 and 1.
//!
//! Probes live in `tests/mir_exec_890/`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_exec_890").join(format!("{name}.cm"))
}

fn run_with(file: &Path, flag: Option<&str>, opt: u8) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_CFLAGS").env_remove("CAIMAN_OPS").env("CAIMAN_STD_ROOT", root().join("std")).env("CAIMAN_MIR_OPT", opt.to_string());
    if let Some(f) = flag {
        c.arg(f);
    }
    c.arg(file).output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// The interpreter and `--run-mir` at levels 0 and 1 print `want`, and exit 0.
fn agree(name: &str, want: &str) {
    let file = program(name);
    let interp = run_with(&file, None, 0);
    assert_eq!(text(&interp.stdout), want, "{name}: the interpreter's stdout (stderr: {})", text(&interp.stderr));
    for m in [0u8, 1] {
        let r = run_with(&file, Some("--run-mir"), m);
        assert_eq!(text(&r.stdout), want, "{name}: --run-mir at level {m} (stderr: {})", text(&r.stderr));
        assert_eq!(r.status.code(), Some(0), "{name}: --run-mir at level {m} status");
    }
}

#[test]
fn c1_option_tag_test_then_move_in_both_arms_runs_no_unwind() {
    agree("c1_option_shut", "done\n");
}

#[test]
fn c1_result_tag_test_then_move_in_both_arms_runs_no_unwind() {
    agree("c1_result_shut", "done\n");
}

#[test]
fn c2_continue_in_a_later_argument_of_a_var_bytes_call_prints_the_interpreters_line() {
    agree("c2_small", "1000 500000\n");
}

/// The `ops:` line of a run (stderr, CAIMAN_OPS=1).
fn ops_line(o: &Output) -> String {
    text(&o.stderr).lines().find(|l| l.starts_with("ops: ")).unwrap_or_else(|| panic!("no ops line: {}", text(&o.stderr))).to_string()
}

/// The interpreter and `--run-mir` at levels 0 and 1 print the same stdout, print the same `ops:` line and exit 0.
fn agree_with_ops(name: &str, want: &str) {
    let file = program(name);
    let run = |flag: Option<&str>, m: u8| {
        let mut c = Command::new(BIN);
        c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_CFLAGS").env("CAIMAN_STD_ROOT", root().join("std")).env("CAIMAN_OPS", "1").env("CAIMAN_MIR_OPT", m.to_string());
        if let Some(f) = flag {
            c.arg(f);
        }
        let o = c.arg(&file).output().expect("run caiman-proto");
        assert_eq!(o.status.code(), Some(0), "{name}: {flag:?} at level {m} status (stderr: {})", text(&o.stderr));
        (text(&o.stdout), ops_line(&o))
    };
    let (out, ops) = run(None, 0);
    assert_eq!(out, want, "{name}: the interpreter's stdout");
    assert!(ops.starts_with("ops: ") && ops != "ops: 0", "{name}: the interpreter's ops line is {ops:?}");
    for m in [0u8, 1] {
        let (o2, ops2) = run(Some("--run-mir"), m);
        assert_eq!(o2, want, "{name}: --run-mir at level {m} stdout");
        assert_eq!(ops2, ops, "{name}: --run-mir at level {m} ops line");
    }
}

#[test]
fn b1743_apply_of_recv_in_a_spawned_task_has_the_interpreters_op_count() {
    agree_with_ops("b1743_spawn", "op 56\nend\n");
}

#[test]
fn b1743_apply_of_recv_in_the_obs_serve_loop_has_the_interpreters_op_count() {
    agree_with_ops("b1743_loop", "op 8\nop 10\nop 12\nop 4\nend\n");
}
