//! Lane 070, check C2: `main` and `on_unwind` functions with no suspend point are emitted as plain C bodies behind a trivial
//! step wrapper (`<name>__body` + `<name>_step`); every other shape stays a state machine. One program per excluded shape
//! (a channel op, a spawn, a call to a state machine, a join, an on_unwind that suspends, an on_unwind that owns a buffer,
//! a dyn call whose method suspends). Each program's C output (ASan+UBSan at -O1, and -O2) equals the interpreter's.
//!
//! The rule (`qualifies_wrap` in cgen.rs): `main` or the on_unwind function of a resource type, with no suspend operation of
//! its own (`Scan::base`), no spawn, no call to a state machine, not recursive; an on_unwind function must also own no buffer.
//! Cancellation: a plain body has no cancellation checkpoint (no `rt_forced` poll), as lane 063 documented for plain
//! functions; `main` is never cancelled from outside (it is the root), and an on_unwind function that owns nothing loses
//! nothing when the deadline abandons it. Generated files go to `scratch/wrap070/` (git-ignored).

use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/wrap070"), "run")
}

fn printed(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_once("prints: ").map(|x| x.1.to_string())).collect()
}

/// (program, wrapped functions expected). `ok_main` wraps `main` and the on_unwind function of `Link`.
const CASES: &[(&str, usize)] = &[
    ("w070_ok_main", 2),
    ("w070_ok_unwind_runs", 1),
    ("cgen_dl_d_try_block", 1),
    ("w070_ok_main_dyn_plain", 1),
    ("w070_ok_main_body_name", 1),
    ("w070_x_main_dyn_direct", 0),
    ("w070_x_main_chan", 0),
    ("w070_x_main_spawn", 0),
    ("w070_x_main_calls_sm", 0),
    ("w070_x_main_join", 0),
    ("w070_x_main_dyn_suspend", 0),
    ("w070_x_unwind_suspends", 1),
    ("w070_x_unwind_owns", 1),
];

#[test]
fn only_suspend_free_roots_are_wrapped_and_every_shape_runs_like_the_interpreter() {
    let s = scratch();
    for (name, wrapped) in CASES {
        let cm = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"));
        let c = s.join(format!("{name}.c"));
        let o = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().unwrap();
        assert!(o.status.success(), "{name}: --emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
        let text = std::fs::read_to_string(&c).unwrap();
        let defs = text.lines().filter(|l| l.starts_with("static ") && l.contains("__body(")).count();
        assert_eq!(defs, *wrapped, "{name}: wrapped functions");
        let want = printed(&Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&cm).output().unwrap());
        assert!(!want.is_empty(), "{name}: the interpreter printed nothing");
        for (tag, flags) in [("asan", vec!["-O1", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]), ("o2", vec!["-O2"])] {
            let bin = s.join(format!("{name}_{tag}"));
            let g = Command::new("gcc").args(&flags).args(["-Wall", "-Werror"]).arg("-o").arg(&bin).arg(&c).arg("-lm").output().unwrap();
            assert!(g.status.success(), "{name} [{tag}]: gcc failed: {}", String::from_utf8_lossy(&g.stderr));
            let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
            assert!(run.status.success(), "{name} [{tag}]: exit {:?}: {}", run.status.code(), String::from_utf8_lossy(&run.stderr));
            assert_eq!(printed(&run), want, "{name} [{tag}]");
        }
    }
}

/// Review finding (lane 070 Opus review): the allocation-profile build numbers its sites in emission order, so an on_unwind
/// function that is first generated as a plain body and then (it owns a buffer) again as a state machine used to make the
/// profile fail with "no site for bytes_new". An on_unwind function is not wrapped in a profile build.
#[test]
fn the_allocation_profile_build_still_works_for_an_unwinder_that_owns_a_buffer() {
    let s = scratch();
    let cm = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs/w070_x_unwind_owns.cm");
    let o = Command::new(BIN).arg("--emit-c").arg("--alloc-profile").arg(&cm).arg("-o").arg(s.join("profile_owns.c")).output().unwrap();
    assert!(o.status.success(), "--alloc-profile failed: {}", String::from_utf8_lossy(&o.stderr));
}
