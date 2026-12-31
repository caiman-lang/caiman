//! Lane 140, checks C2 and C3: the programs of the shapes the unzeroed levers cover (host read, push growth, copy, slice, the
//! with_cap plus push loop) run in C with the frame tail poisoned (`-DRT_FRAME_POISON`) under ASan+UBSan and at -O2 with the pool on,
//! and print what the interpreter prints; a read at len stops with the existing run-time error in both. The frame layout
//! (only the dropped places are zeroed) is covered by frames29.rs and by the corpus of diff_c.rs, which is poisoned too.
//!
//! Generated files go to `scratch/zeroing140/` at the repository root (git-ignored).

use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/zeroing140"), "run")
}

fn printed(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_once("prints: ").map(|x| x.1.to_string())).collect()
}

/// (program, expected exit status of success, number of lines it prints)
const SHAPES: &[(&str, bool, usize)] = &[
    ("z140_host_read", true, 3),
    ("z140_push_growth", true, 1),
    ("z140_copy", true, 1),
    ("z140_slice", true, 1),
    ("z140_fill_loop", true, 1),
    ("z140_read_at_len", false, 1),
];

#[test]
fn unzeroed_shapes_run_like_the_interpreter_with_poison_under_asan_and_with_the_pool_on() {
    let s = scratch();
    for (name, ok, lines) in SHAPES {
        let cm = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"));
        let c = s.join(format!("{name}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().unwrap();
        assert!(e.status.success(), "{name}: --emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let interp = Command::new(BIN).env("CAIMAN_TRACE", "on").current_dir(&s).arg(&cm).output().unwrap();
        let want = printed(&interp);
        assert_eq!(want.len(), *lines, "{name}: the interpreter printed {want:?}");
        assert_eq!(interp.status.success(), *ok, "{name}: interpreter status {:?}", interp.status.code());
        for (tag, flags) in [("asan", vec!["-O1", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]), ("pool", vec!["-O2", "-DRT_FRAME_POISON"])] {
            let bin = s.join(format!("{name}_{tag}"));
            let g = Command::new("gcc").args(&flags).arg("-w").arg("-o").arg(&bin).arg(&c).arg("-lm").output().unwrap();
            assert!(g.status.success(), "{name} [{tag}]: gcc failed: {}", String::from_utf8_lossy(&g.stderr));
            let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").current_dir(&s).output().unwrap();
            let err = String::from_utf8_lossy(&run.stderr).to_string();
            assert!(!err.contains("Sanitizer"), "{name} [{tag}]: {err}");
            assert_eq!(run.status.success(), *ok, "{name} [{tag}]: status {:?}: {err}", run.status.code());
            assert_eq!(printed(&run), want, "{name} [{tag}]");
        }
    }
}
