//! Lane 065e (Opus review round 5, finding 2): a tail call charges the `on_unwind` deadline exactly what the plain call it
//! replaces charged on main, in the interpreter, the MIR executor and C (-O0 and -O2). `tools/tail_sweep.py` runs twelve
//! shapes (self, mutual, nested blocks, a Float cycle, tail chains that print, two chains in one handler) at every deadline
//! from 1 past the end of the run and compares with the outputs of main's build (`tests/tail_sweep/golden_main.json`,
//! recorded from `git archive 2730a40`). With `CAIMAN_BASELINE_BIN` set to a build of main, the comparison is live.

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

#[test]
fn every_deadline_of_every_shape_prints_what_mains_build_prints() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut cmd = Command::new("python3");
    cmd.arg(root.join("tools/tail_sweep.py")).args(["--new", BIN]);
    match std::env::var("CAIMAN_BASELINE_BIN") {
        Ok(base) => cmd.args(["--base", &base]),
        Err(_) => cmd.arg("--golden").arg(root.join("prototype/tests/tail_sweep/golden_main.json")),
    };
    let r = cmd.output().expect("run tools/tail_sweep.py");
    let out = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success(), "a deadline differs from main:\n{out}\n{}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(out.matches("MATCH").count(), 12, "all twelve shapes ran:\n{out}");
}
