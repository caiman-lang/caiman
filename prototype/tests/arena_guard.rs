//! The C arena guard (docs/design/ARENA_SOUNDNESS_DESIGN.md, section 4; runtime/rt_pool.h defines RT_ARENA_GUARD).
//!
//! * `buffer_after_close.cm` is a program the checker accepts (lane 111 rejects every escape lane 113 once used). The test
//!   patches its emitted C so the buffer is read after `rt_arena_free`, which is the use after close. Built with `-O0 -g -DRT_FRAME_POISON` (the
//!   debug profile, no ASan) the program must stop with `arena used after its block ended`.
//! * The same program built at `-O2` without the macro has no guard: the message is not in the binary.
//! * `bytes_eq_after_close.cm` (B-705) is patched the same way, but the read after the close is the generated `==` helper for
//!   Bytes, called with the closed buffer and an empty one (a different length, so an unguarded helper answers false and
//!   goes on). `!=` is the negation of the same helper and is patched in the same way.
//! * `well_formed.cm` (only uses its arenas inside their blocks) runs identically with and without the macro.
//!
//! Generated files go to `scratch/lane113_arena_guard/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const MSG: &str = "arena used after its block ended";

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/lane113_arena_guard"), "run")
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/arena_guard").join(format!("{name}.cm"))
}

fn emit(cm: &PathBuf, c: &PathBuf) {
    let o = Command::new(BIN).arg("--emit-c").arg(cm).arg("-o").arg(c).output().unwrap();
    assert!(o.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
}

/// The emitted C with a read of the buffer added after its arena closed (the free of the buffer itself removed, so the
/// stale block is what the arena close retires).
fn patch_use_after_close(c: &PathBuf) {
    patch_read_after_close(c, |place, _| format!("(void)rt_bytes_get({place}, INT64_C(0));"));
}

/// Like `patch_use_after_close`, with the statement that reads the closed buffer `place` given by `read` (it also gets the
/// emitted C, to find a generated helper).
fn patch_read_after_close(c: &PathBuf, read: impl Fn(&str, &str) -> String) {
    // `main` is a plain body whose pool-frame cleanup lives at column 0 (`main_pdrop` is indented); the places are read from the text.
    let text = fs::read_to_string(c).unwrap();
    let shape = "the emitted C changed shape; update the patch";
    let bufs: Vec<&str> = text.lines().filter(|l| l.starts_with("rt_bytes_free(") && l.ends_with(".p = NULL;")).collect();
    let closes: Vec<&str> = text
        .lines()
        .filter(|l| {
            (l.starts_with("rt_arena_free(") && l.ends_with(");") && !l.contains("h)"))
                || (l.starts_with("if (") && l.contains("rt_arena_free(") && l.ends_with(" = 0; }"))
        })
        .collect();
    assert!(bufs.len() == 1 && closes.len() == 1, "{shape}");
    let place = bufs[0].strip_prefix("rt_bytes_free(").unwrap().split(')').next().unwrap();
    assert!(bufs[0] == format!("rt_bytes_free({place}); {place}.p = NULL;"), "{shape}");
    let patched = text
        .replacen(&format!("{}\n", bufs[0]), "", 1)
        .replacen(&format!("{}\n", closes[0]), &format!("{}\n{}\n", closes[0], read(place, &text)), 1);
    fs::write(c, patched).unwrap();
}

fn build(c: &PathBuf, bin: &PathBuf, flags: &[&str]) {
    let o = Command::new("gcc").args(flags).arg("-w").arg("-o").arg(bin).arg(c).arg("-lm").output().unwrap();
    assert!(o.status.success(), "gcc failed: {}", String::from_utf8_lossy(&o.stderr));
}

fn run(bin: &PathBuf) -> Output {
    Command::new(bin).output().unwrap()
}

/// The binary carries the message text (the guard is compiled in) or not.
fn has_message(bin: &PathBuf) -> bool {
    let bytes = fs::read(bin).unwrap();
    bytes.windows(MSG.len()).any(|w| w == MSG.as_bytes())
}

#[test]
fn a_buffer_read_after_its_arena_closed_stops_loudly_in_the_debug_profile() {
    let s = scratch();
    let c = s.join("buffer_after_close.c");
    emit(&program("buffer_after_close"), &c);
    patch_use_after_close(&c);
    let bin = s.join("buffer_after_close_debug");
    build(&c, &bin, &["-O0", "-g", "-DRT_FRAME_POISON"]);
    let out = run(&bin);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the use after close passed: stdout {:?}", String::from_utf8_lossy(&out.stdout));
    assert!(err.contains(MSG), "wrong failure: {err}");
}

#[test]
fn without_the_macro_the_release_build_has_no_guard_and_the_same_program_passes() {
    let s = scratch();
    let c = s.join("buffer_after_close_rel.c");
    emit(&program("buffer_after_close"), &c);
    patch_use_after_close(&c);
    let bin = s.join("buffer_after_close_release");
    build(&c, &bin, &["-O2"]);
    assert!(!has_message(&bin), "the guard text is in a release binary");
    let out = run(&bin);
    assert!(out.status.success(), "release build failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!String::from_utf8_lossy(&out.stderr).contains(MSG));
}

#[test]
fn a_well_formed_arena_program_runs_the_same_with_and_without_the_macro() {
    let s = scratch();
    let c = s.join("well_formed.c");
    emit(&program("well_formed"), &c);
    let dbg = s.join("well_formed_debug");
    let rel = s.join("well_formed_release");
    build(&c, &dbg, &["-O0", "-g", "-DRT_FRAME_POISON"]);
    build(&c, &rel, &["-O2"]);
    let a = run(&dbg);
    let b = run(&rel);
    assert!(a.status.success(), "debug build failed: {}", String::from_utf8_lossy(&a.stderr));
    assert!(b.status.success(), "release build failed: {}", String::from_utf8_lossy(&b.stderr));
    assert_eq!(a.stdout, b.stdout, "the guard changed the output");
    assert!(has_message(&dbg) && !has_message(&rel));
}

/// The name of the generated structural-equality helper for Bytes (`eqN(rt_bytes a, rt_bytes b)`).
fn bytes_eq_helper(text: &str) -> String {
    let line = text.lines().find(|l| l.starts_with("int eq") && l.contains("(rt_bytes a, rt_bytes b) {")).expect("the emitted C has a Bytes equality helper");
    line.split('(').next().unwrap().rsplit(' ').next().unwrap().to_string()
}

/// A `==` (or `!=`, `negate`) of the closed buffer with an empty one, added after the arena closed.
fn eq_read(negate: bool) -> impl Fn(&str, &str) -> String {
    move |place, text| format!("{{ rt_bytes e_; e_.p = NULL; e_.n = 0; (void)({}{}({place}, e_)); }}", if negate { "!" } else { "" }, bytes_eq_helper(text))
}

#[test]
fn bytes_equality_of_a_closed_buffer_stops_loudly_in_the_debug_profile() {
    for (name, negate) in [("eq", false), ("neq", true)] {
        let s = scratch();
        let c = s.join(format!("bytes_{name}_after_close.c"));
        emit(&program("bytes_eq_after_close"), &c);
        patch_read_after_close(&c, eq_read(negate));
        let bin = s.join(format!("bytes_{name}_after_close_debug"));
        build(&c, &bin, &["-O0", "-g", "-DRT_FRAME_POISON"]);
        let out = run(&bin);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{name}: the comparison after close passed: stdout {:?}", String::from_utf8_lossy(&out.stdout));
        assert!(err.contains(MSG), "{name}: wrong failure: {err}");
    }
}

#[test]
fn without_the_macro_bytes_equality_has_no_guard_and_the_same_program_passes() {
    let s = scratch();
    let c = s.join("bytes_eq_after_close_rel.c");
    emit(&program("bytes_eq_after_close"), &c);
    patch_read_after_close(&c, eq_read(false));
    let bin = s.join("bytes_eq_after_close_release");
    build(&c, &bin, &["-O2"]);
    assert!(!has_message(&bin), "the guard text is in a release binary");
    let out = run(&bin);
    assert!(out.status.success(), "release build failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!String::from_utf8_lossy(&out.stderr).contains(MSG));
}
