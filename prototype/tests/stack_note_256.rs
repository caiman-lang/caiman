//! Lane 256 (B-515, D2): with CAIMAN_TRACE on, stdout or stderr, a C program writes one `trace: stack N MiB (path)` line to
//! stderr at start: `128 MiB (big)` normally and `4 MiB (fallback)` when the big stack could not be made (`ulimit -v 120000`
//! at -O0). The quiet default and CAIMAN_TRACE=off write no such line, and stdout is the same in every mode.
//!
//! Generated files go to `scratch/stack_note_256/` (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run(bin: &PathBuf, trace: Option<&str>, limit: bool) -> Output {
    let mut c = Command::new("sh");
    // macOS cannot lower the address-space limit: an unmappable stack request forces the fallback instead.
    let mac_limit = limit && cfg!(target_os = "macos");
    c.arg("-c").arg(if limit && !mac_limit { "ulimit -v 120000; exec \"$0\"" } else { "exec \"$0\"" }).arg(bin).env_remove("CAIMAN_STACK_MB");
    if mac_limit {
        c.env("CAIMAN_STACK_MB", "1000000000");
    }
    match trace {
        Some(t) => c.env("CAIMAN_TRACE", t),
        None => c.env_remove("CAIMAN_TRACE"),
    };
    c.output().unwrap()
}

fn lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stderr).lines().filter(|l| l.starts_with("trace: stack ")).map(|l| l.to_string()).collect()
}

#[test]
fn the_stack_capacity_is_printed_once_under_trace_and_never_otherwise() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dir = root.join("../scratch/stack_note_256");
    fs::create_dir_all(&dir).unwrap();
    let (c, bin) = (dir.join("depth.c"), dir.join("depth"));
    let emit = Command::new(BIN).arg("--emit-c").arg(root.join("tests/repros_256/depth_stack.cm")).arg("-o").arg(&c).output().unwrap();
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc").args(["-O0", "-w", "-o"]).arg(&bin).arg(&c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    let base = run(&bin, None, false);
    assert_eq!(String::from_utf8_lossy(&base.stdout), "200000\n");
    let quiet = run(&bin, Some("off"), false); // `off` prints no `print` text either
    assert!(lines(&quiet).is_empty() && quiet.stdout.is_empty(), "{}", String::from_utf8_lossy(&quiet.stderr));
    assert!(lines(&base).is_empty(), "{}", String::from_utf8_lossy(&base.stderr));
    for t in ["on", "stdout", "stderr"] {
        let o = run(&bin, Some(t), false);
        assert_eq!(lines(&o), vec!["trace: stack 128 MiB (big)".to_string()], "{}", t);
        assert!(o.status.success(), "{}", t);
    }
    let small = run(&bin, Some("on"), true);
    assert_eq!(lines(&small), vec!["trace: stack 4 MiB (fallback)".to_string()]);
    assert!(String::from_utf8_lossy(&small.stderr).contains("recursion too deep in `depth`"), "{}", String::from_utf8_lossy(&small.stderr));
    assert!(lines(&run(&bin, None, true)).is_empty());
}
