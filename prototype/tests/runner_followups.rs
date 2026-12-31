//! Lane 186: the lane 144 follow-ups that are plain runs (no test runner).
//! B-749: outside a test build a reached `fn f(..) = todo;` prints `not implemented: f` (stderr) and exits 70 in the
//! interpreter, the MIR executor and C; no `@@` frame text. B-753: `--run-mir --timeout-ms N` stops a run that loops
//! forever with an error naming the timeout, and leaves a run that finishes unchanged.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const TODO: &str = "fn later(x: Int): Int = todo;\npub fn main() { print(1); print(later(2)); }\n";
const FOREVER: &str = "pub fn main() {\n    var i = 0;\n    while true { i = i + 1; }\n}\n";
const FINISHES: &str = "pub fn main() {\n    var i = 0;\n    var s = 0;\n    while i < 20000 { s = s + i; i = i + 1; }\n    print(s);\n    exit(3);\n}\n";

fn scratch(name: &str, src: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/runner_followups");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{}.cm", name));
    std::fs::write(&p, src).unwrap();
    p
}

fn run(args: &[&str], path: &PathBuf) -> Output {
    Command::new(BIN).args(args).arg(path).env_remove("CAIMAN_TRACE").output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

#[test]
fn todo_says_not_implemented_and_exits_70_on_every_engine() {
    let p = scratch("todo", TODO);
    for mode in [&[][..], &["--run-mir"][..], &["--run-c"][..]] {
        let o = run(mode, &p);
        let (out, err) = (text(&o.stdout), text(&o.stderr));
        let both = format!("{}{}", out, err);
        assert!(out.starts_with('1'), "{:?}: stdout {:?}", mode, out);
        assert!(both.contains("not implemented: later"), "{:?}: {:?}", mode, both);
        assert!(!both.contains("@@"), "{:?}: no frame text: {:?}", mode, both);
        assert_eq!(o.status.code(), Some(70), "{:?}: {:?}", mode, both);
    }
}

#[test]
fn run_mir_timeout_stops_a_loop_and_names_the_timeout() {
    let p = scratch("forever", FOREVER);
    let t = Instant::now();
    let o = run(&["--run-mir", "--timeout-ms", "1000"], &p);
    let secs = t.elapsed().as_secs_f64();
    let err = text(&o.stderr);
    assert!(!o.status.success(), "a run past the limit fails: {:?}", o.status);
    assert!(err.contains("timeout") || err.contains("timed out"), "the message names the timeout: {:?}", err);
    assert!(secs < 3.0, "stopped in {:.2} s (limit 3 s)", secs);
}

#[test]
fn run_mir_timeout_leaves_a_finishing_run_unchanged() {
    let p = scratch("finishes", FINISHES);
    let plain = run(&["--run-mir"], &p);
    let limited = run(&["--run-mir", "--timeout-ms", "60000"], &p);
    assert_eq!(plain.status.code(), Some(3), "{}", text(&plain.stderr));
    assert_eq!(text(&plain.stdout), "199990000\n");
    assert_eq!(text(&limited.stdout), text(&plain.stdout));
    assert_eq!(limited.status.code(), plain.status.code());
}
