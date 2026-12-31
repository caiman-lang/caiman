//! Lane 889 (B-2085, B-1839, B-1895, B-1961): the MIR lowering reads a late `var` local or a late-typed local before a later operand of
//! the same call writes it, pins a late-typed local the later call cannot write, and drops the pin temps.
//!
//! `c1_`: `var r: Result[..] = Ok(..)` read by an argument before a later `var` argument rewrites it (B-2085). On the base this already
//! prints the interpreter's line; the test is a guard.
//! `c2_`: `f(x, x)` with a `var` first argument (B-1839): the read argument is copied before the `var` argument is taken.
//! `c4_`: a late-typed local read by the borrowed `print` arm while the later call does not write it is not pinned (B-1961).
//! `c3_`: the pin temps of a counted record are dropped after their call (B-1895): the lowered MIR has the drop, and the live block count
//! of the C engine equals the count of a control program with no pin.
//!
//! Generated files go to `scratch/mir_late_889/` (git-ignored).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_late_889").join(format!("{name}.cm"))
}

fn run_with(file: &Path, flag: Option<&str>, opt: u8) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_CFLAGS").env("CAIMAN_STD_ROOT", root().join("std")).env("CAIMAN_MIR_OPT", opt.to_string());
    if let Some(f) = flag {
        c.arg(f);
    }
    c.arg(file).output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// The interpreter, `--run-mir` at levels 0 and 1 print `want`.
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

fn emit_mir(name: &str, level: u8) -> String {
    let r = run_with(&program(name), Some("--emit-mir"), level);
    assert!(r.status.success(), "--emit-mir {name}: {}", text(&r.stderr));
    text(&r.stdout)
}

/// The text of the `fn main` section of a `--emit-mir` dump.
fn main_section(mir: &str) -> String {
    let start = mir.find("fn main(").expect("main in the MIR");
    let rest = &mir[start..];
    rest.find("\n\nfn ").map_or(rest, |e| &rest[..e]).to_string()
}

#[test]
fn c1_a_result_read_before_a_later_var_argument_rewrites_it() {
    agree("c1_result_local", "12\n");
}

#[test]
fn c2_a_read_argument_of_the_local_a_var_argument_takes_is_copied_first() {
    agree("c2_var_and_read", "1110\n11\n");
}

#[test]
fn c4_a_late_typed_local_is_not_pinned_when_the_later_call_does_not_write_it() {
    // The values are the interpreter's; the pin is the `copy` of the local into a temp before the later call (the base's text).
    agree("c4_print_unwritten", "Some(7) 4 Some(7)\n");
    for m in [0u8, 1] {
        let main = main_section(&emit_mir("c4_print_unwritten", m));
        assert!(!main.contains("= copy _0\n"), "level {m}: the late-typed local is pinned before a call that does not write it:\n{main}");
    }
}

/// The `stats:` line of the C engine (`--run-c --from-mir`, `CAIMAN_STATS=1`): allocs, frees and live blocks.
fn c_blocks(name: &str, level: u8) -> (u64, u64, u64) {
    let r = Command::new(BIN)
        .env_remove("CAIMAN_CFLAGS")
        .env("CAIMAN_STD_ROOT", root().join("std"))
        .env("CAIMAN_MIR_OPT", level.to_string())
        .env("CAIMAN_TRACE", "on")
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_CFLAGS", "-O2 -g")
        .args(["--run-c", "--from-mir"])
        .arg(program(name))
        .output()
        .expect("run --run-c --from-mir");
    let err = text(&r.stderr);
    assert!(r.status.success(), "{name}: --run-c --from-mir at level {level}: {err}");
    let line = err.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("{name}: no stats line: {err}"));
    let field = |k: &str| -> u64 {
        line.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{name}: {k} in {line}"))
    };
    (field("allocs="), field("frees="), field("live="))
}

#[test]
fn c3_a_pin_temp_is_dropped_after_the_call_that_reads_it() {
    for m in [0u8, 1] {
        let main = main_section(&emit_mir("c3_pin", m));
        let pin = main
            .lines()
            .find_map(|l| l.trim().strip_suffix(" = copy _0").map(|s| s.to_string()))
            .unwrap_or_else(|| panic!("level {m}: no pin of `_0` in main:\n{main}"));
        let call = main.find("call g(").unwrap_or_else(|| panic!("level {m}: no call of g:\n{main}"));
        let drop_at = main.find(&format!("drop {pin}\n")).unwrap_or_else(|| panic!("level {m}: the pin {pin} is never dropped:\n{main}"));
        assert!(drop_at > call, "level {m}: the pin {pin} is dropped before the call that reads it:\n{main}");
    }
}

#[test]
fn c3_b_pin_temps_with_every_exit_run_and_verify() {
    agree("c3_exits", "3 0 44 2 16\n");
    let r = run_with(&program("c3_exits"), Some("--mir-stats"), 1);
    assert!(text(&r.stdout).contains("verify_errors=0"), "c3_exits: {}", text(&r.stdout));
}

#[test]
fn c3_c_the_live_blocks_of_a_pin_equal_the_control_program() {
    for m in [0u8, 1] {
        let pin = c_blocks("c3_pin", m);
        let control = c_blocks("c3_control", m);
        assert_eq!(pin, control, "level {m}: allocs/frees/live of the pin program against the control");
    }
}
