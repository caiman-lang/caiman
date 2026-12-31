//! Lane 323 leak check (BACKLOG B-373): a riverflow cancelled while it waits inside an `arena` block frees the arena in the
//! C backend (the leak_133.rs pattern). `tests/programs/leak373_arena_cancel.cm` and its control (the same program with a
//! plain block in place of the `arena` block) are emitted as C, built with `gcc -O2 -Wall -Werror`, run with
//! `CAIMAN_STATS=1` at n=200 and n=400; the live blocks at exit must be equal for the two programs (the difference to the
//! control is the arena's leak: on main it was 400 and 800), and the interpreter and C stdout must agree.
//!
//! Generated files go to `scratch/leak_373/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_373");
    fs::create_dir_all(&dir).expect("create scratch/leak_373");
    dir
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
fn run(src: &Path, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The interpreter's stdout for `prog`.
fn interp(prog: &Path) -> String {
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(prog).output().expect("run the interpreter");
    assert!(out.status.success(), "the interpreter failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn a_cancelled_riverflow_in_an_arena_block_frees_the_arena() {
    let dir = repo_prototype().join("tests/programs");
    for n in [200, 400] {
        let (arena_out, arena_live) = run(&dir.join("leak373_arena_cancel.cm"), "leak373_arena_cancel", n);
        let (control_out, control_live) = run(&dir.join("leak373_arena_cancel_control.cm"), "leak373_arena_cancel_control", n);
        eprintln!("n={n}: arena live={arena_live}, control live={control_live}");
        assert_eq!(arena_live, control_live, "n={n}: cancelled riverflows leaked their arena (live blocks differ from the control by {})", arena_live as i64 - control_live as i64);
        assert_eq!(arena_out, control_out, "n={n}: the two programs print the same");
        // The interpreter prints the same as C.
        let prog = scratch().join(format!("leak373_arena_cancel_{n}.cm"));
        assert_eq!(interp(&prog), arena_out, "n={n}: interpreter and C stdout differ");
    }
}
