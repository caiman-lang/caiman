//! Lane 065 (reduced by 065d, fixed by 065e): the tick parity of tail calls. A mutual tail call and a self tail call
//! charge the on_unwind deadline what the plain call they replace charged on main: the call itself when it is made, and the
//! operations the caller would have run after the callee (its jumps, pops and return) when the replaced frame returns. So a
//! deadline cuts a handler at the same place in C, in the interpreter and on main (Opus re-reviews 2 and 5). The earlier
//! text said so while both new engines charged one operation less than main; `tests/tail_sweep.rs` compares every deadline
//! with main's build.
//!
//! Generated files go to `scratch/tail_ticks/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/tail_ticks");
    fs::create_dir_all(&dir).expect("create the scratch directory");
    dir
}

fn build(src: &Path, name: &str, flags: &[&str]) -> PathBuf {
    let dir = scratch();
    let c = dir.join(format!("{name}.c"));
    let e = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(e.status.success(), "--emit-c failed for {name}: {}", String::from_utf8_lossy(&e.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed for {name}: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// The program of the re-review's deadline sweep: a resource whose `on_unwind` (deadline D operations) calls `ev` (mutual tail
/// calls) or `cnt` (a self tail call) at depth 6. It lives here, not in `tests/programs/`, as in 065d. (065e: the MIR
/// executor equals main; the interpreter and C had moved, and now equal main again, see `tests/tail_sweep.rs`.)
const TICK_PROGRAM: &str = r#"resource type Link closes AppError { fd: Int, on_unwind(self) deadline 60 {
    print("start");
    let a = CALL;
    print(a);
    discard self.close();
} }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
fn ev(n: Int): Bool { if n == 0 { true } else { od(n - 1) } }
fn od(n: Int): Bool { if n == 0 { false } else { ev(n - 1) } }
fn cnt(n: Int, acc: Int): Int { if n == 0 { acc } else { cnt(n - 1, acc + 1) } }
fn holder() with Suspend {
    let c = Link{fd: 6};
    yield();
    discard c.close();
}
pub fn main() with Spawn, Suspend {
    let h = spawn holder();
    yield();
    cancel(h);
    yield();
    print("main done")
}
"#;

/// a mutual tail call counts the same operation as the plain call, so an `on_unwind` deadline cuts the handler
/// at the same place in both engines. D = 56 to 64 contains the deadlines (58 to 63) that diverged. (The sweep D = 1 to 70
/// was run by hand for the handoff: 140 of 140 agree.)
#[test]
fn mutual_and_self_tail_calls_tick_alike_under_on_unwind_deadlines() {
    let dir = scratch();
    for (kind, call) in [("m", "ev(self.fd)"), ("s", "cnt(self.fd, 0)")] {
        for d in 56..=64 {
            let src = dir.join(format!("tick_{kind}_{d}.cm"));
            fs::write(&src, TICK_PROGRAM.replace("deadline 60", &format!("deadline {d}")).replace("CALL", call)).expect("write the program");
            let bin = build(&src, &format!("tick_{kind}_{d}"), &["-O0"]);
            let c = Command::new(&bin).output().expect("run the C program");
            let i = Command::new(BIN).arg(&src).output().expect("run the interpreter");
            assert_eq!(String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&i.stdout), "{kind} deadline {d}: C and the interpreter cut the handler at different places");
        }
    }
}
