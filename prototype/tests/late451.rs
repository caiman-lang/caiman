//! Lane 451 checks (B-931, B-932): the C backend types an unannotated `var o = None;` and a channel by their later use.
//! Programs `tests/programs/c451_*.cm` (runnable twins) and `tests/repros_451/*.cm` (programs C must refuse).
//!
//! `var_none_*` (C1) and `channel_*` (C2): each program prints the same stdout and exits with the same status in the interpreter
//! and in C built with `-fsanitize=address,undefined` at -O0 and -O2, run with leak detection on, and no sanitizer report
//! appears. The `*_loop_live_*` tests (C3) run the late loop and its annotated control at n = 200 and n = 400 and compare the
//! live blocks at exit (gcc -O2, `CAIMAN_STATS=1`): the difference is 0 at both sizes.
//! `refuse_*` (C3): the interpreter runs the repro, and C refuses it with the D2 message, a non-zero exit and no C file. When C
//! emits one instead (a check that answers "inert" for an owning payload), the test builds it under ASan and UBSan and shows
//! the sanitizer output of its run in the failure.
//!
//! Generated files go to `scratch/late451/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REFUSAL: &str = "cgen: unsupported: a late Option payload that owns a value is not supported here (annotate the type)";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/late451");
    fs::create_dir_all(&dir).expect("create scratch/late451");
    dir
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// Copies the program to scratch with its count set to `n` (when it has a count line); returns the copy. Each caller passes its
/// own `tag`, so tests that run in parallel never write the same file.
fn copy(src: &Path, tag: &str, n: u32) -> PathBuf {
    let body = fs::read_to_string(src).unwrap_or_else(|e| panic!("read {}: {e}", src.display()));
    let body = if body.contains(COUNT_LINE) { body.replace(COUNT_LINE, &format!("let n = {};", n)) } else { body };
    let prog = scratch().join(format!("{tag}_{n}.cm"));
    fs::write(&prog, body).expect("write the program");
    prog
}

fn emit(prog: &Path, c: &Path) -> Output {
    let _ = fs::remove_file(c);
    Command::new(BIN).arg("--emit-c").arg(prog).arg("-o").arg(c).output().expect("emit")
}

fn build(c: &Path, tag: &str, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension(tag);
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc {flags:?} failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

const SAN: &[&str] = &["-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"];

fn san_run(c: &Path, opt: &str) -> Output {
    let mut flags = vec![opt];
    flags.extend_from_slice(SAN);
    let bin = build(c, &format!("asan_{}", opt.trim_start_matches('-')), &flags);
    Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run")
}

/// C1, C2: the interpreter and C (-O0 and -O2, ASan and UBSan, leak detection on) print the same stdout and exit the same way.
fn agree(program: &str) {
    let prog = copy(&proto().join("tests/programs").join(format!("{program}.cm")), &format!("agree_{program}"), 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "{program}: the interpreter does not run it: {}", text(&interp));
    let c = prog.with_extension("c");
    let e = emit(&prog, &c);
    assert!(e.status.success(), "{program}: --emit-c failed: {}", text(&e));
    for opt in ["-O0", "-O2"] {
        let out = san_run(&c, opt);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(out.status.code(), interp.status.code(), "{program} {opt}: exit status differs from the interpreter: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
}

/// Live blocks at exit (gcc -O2, `CAIMAN_STATS=1`).
fn live(program: &str, n: u32) -> u64 {
    let prog = copy(&proto().join("tests/programs").join(format!("{program}.cm")), &format!("live_{program}"), n);
    let c = prog.with_extension("c");
    let e = emit(&prog, &c);
    assert!(e.status.success(), "{program}: --emit-c failed: {}", text(&e));
    let bin = build(&c, "o2", &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", text(&out));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("{program}: no stats line: {err}"));
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    v.parse().expect("number")
}

/// C3: the late loop leaves the live blocks of its annotated control at both sizes.
fn live_equal(late: &str, control: &str) {
    live_equal_by(late, control, 0);
}

/// `live_equal` with a fixed difference `d` at both sizes (lane 492 fix round 492b, ruling 118.29 a: a control whose channel is now freed).
fn live_equal_by(late: &str, control: &str, d: u64) {
    for n in [200, 400] {
        let (a, b) = (live(late, n), live(control, n));
        eprintln!("{late} n={n}: live={a}; {control}: live={b}; difference {}", a as i64 - b as i64);
        assert_eq!(a, b + d, "{late} at n={n}: live blocks {a}, its annotated control {b} (difference {d} expected)");
    }
}

/// Live blocks at exit of an emitted C file (gcc -O2, `CAIMAN_STATS=1`), or None when it does not run.
fn live_of(c: &Path) -> Option<u64> {
    let bin = build(c, "o2", &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_STATS", "1").output().ok()?;
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:"))?;
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).and_then(|v| v.parse().ok())
}

/// C3: the interpreter runs the repro; C refuses it with the D2 message and a non-zero exit, and writes no C file. `annotate`
/// lists the text replacements that make the annotated twin, which C accepts: when C emits the repro instead of refusing it,
/// the failure shows the sanitizer output of its run and its live blocks next to those of the annotated twin (the leak).
fn refuse(name: &str, annotate: &[(&str, &str)]) {
    let src = proto().join("tests/repros_451").join(format!("{name}.cm"));
    let prog = copy(&src, &format!("refuse_{name}"), 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "{name}: the interpreter does not run it: {}", text(&interp));
    let c = prog.with_extension("c");
    let e = emit(&prog, &c);
    if e.status.success() {
        // Emitted with a guess: show what its run does under the sanitizers and what it leaves live against the annotated twin.
        let out = san_run(&c, "-O0");
        let mut body = fs::read_to_string(&prog).expect("read the copy");
        for (from, to) in annotate {
            body = body.replace(from, to);
        }
        let twin = scratch().join(format!("refuse_{name}_annotated.cm"));
        fs::write(&twin, body).expect("write the twin");
        let tc = twin.with_extension("c");
        let te = emit(&twin, &tc);
        let control = if te.status.success() { live_of(&tc) } else { None };
        panic!(
            "{name}: C emitted a late payload that owns a value instead of refusing it; live blocks at exit {:?}, annotated twin {:?}; its ASan run (exit {:?}): {}",
            live_of(&c),
            control,
            out.status.code(),
            text(&out)
        );
    }
    let msg = text(&e);
    assert!(msg.contains(REFUSAL) && msg.contains(" at line "), "{name}: --emit-c fails without the D2 message: {msg}");
    assert!(!c.exists(), "{name}: a C file was written for a refused program");
    let run = Command::new(BIN).arg("--run-c").arg(&prog).output().expect("run-c");
    assert!(!run.status.success(), "{name}: --run-c exits 0");
    assert!(text(&run).contains(REFUSAL), "{name}: --run-c fails without the D2 message: {}", text(&run));
}

macro_rules! agree_tests {
    ($($name:ident => $program:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                agree($program);
            }
        )*
    };
}

agree_tests! {
    var_none_enum => "c451_01_var_enum",
    var_none_int => "c451_02_var_int",
    var_none_struct => "c451_03_var_struct",
    var_none_int_with_node_type => "c451_07_var_int_with_node_type",
    var_none_loop_agrees => "c451_L1_var_loop",
    var_none_loop_control_agrees => "c451_L2_var_loop_annotated",
    var_none_b449_annotated => "b449_153_01_annotated_var_none",
    channel_enum => "c451_04_chan_enum",
    channel_int => "c451_05_chan_int",
    channel_recv_control => "c451_06_chan_recv_control",
    channel_loop_agrees => "c451_L3_chan_loop",
    channel_loop_control_agrees => "c451_L4_chan_loop_annotated",
    channel_b449_annotated => "b449_153_02_annotated_channel",
}

#[test]
fn var_none_loop_live_equals_annotated_control() {
    live_equal("c451_L1_var_loop", "c451_L2_var_loop_annotated");
}

#[test]
fn channel_loop_live_equals_annotated_control() {
    // B-473: the control's `let ch` channel is counted and freed (`live == 6`, matching the late loop).
    live_equal_by("c451_L3_chan_loop", "c451_L4_chan_loop_annotated", 0);
}

macro_rules! refuse_tests {
    ($($name:ident => $program:expr, [$($from:expr => $to:expr),*]),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                refuse($program, &[$(($from, $to)),*]);
            }
        )*
    };
}

const CH: &str = "let (tx, rx) = channel(4, Block);";

refuse_tests! {
    refuse_chan_bytes => "chan_bytes", [CH => "let ch: Channel[Bytes] = channel(4, Block);", "try_recv(rx)" => "try_recv(ch)", "send(tx," => "send(ch,"],
    refuse_chan_str => "chan_str", [CH => "let ch: Channel[Str] = channel(4, Block);", "try_recv(rx)" => "try_recv(ch)", "send(tx," => "send(ch,"],
    refuse_var_struct_str => "var_struct_str", ["var o = None;" => "var o: Option[Named] = None;"],
    refuse_chan_node => "chan_node", [CH => "let ch: Channel[Node] = channel(4, Block);", "try_recv(rx)" => "try_recv(ch)", "send(tx," => "send(ch,"],
    refuse_var_node => "var_node", ["var o = None;" => "var o: Option[Node] = None;"],
    refuse_chan_is_some => "chan_is_some", [CH => "let ch: Channel[Bytes] = channel(4, Block);", "try_recv(rx)" => "try_recv(ch)", "send(tx," => "send(ch,"],
}

// Lane 524 (B-1755, mutant M5b of cgen.rs `call`, the late `try_recv` arm): a late channel read None after Some. Every late program
// above sends in every round, so a None is read only in round 0, while the option is still zero; a late arm that does not empty its
// option before each receive keeps the previous round's Some and prints `0 42 42` for `0 42 0`. The `agree` tests of the programs
// below fail under that mutant; the live test is a guard (the late arm leaves no block), and the pin asserts the interpreter's own
// lines, so no test passes with both engines wrong the same way.
agree_tests! {
    channel_int_none_after_some => "c451_08_chan_int_none_after_some",
    channel_enum_none_after_some => "c451_09_chan_enum_none_after_some",
    channel_struct_none_after_some => "c451_10_chan_struct_none_after_some",
    channel_loop_none_after_some_agrees => "c451_L5_chan_none_after_some_loop",
    channel_loop_none_after_some_control_agrees => "c451_L6_chan_none_after_some_loop_annotated",
}

#[test]
fn channel_loop_none_after_some_live_equals_annotated_control() {
    // B-473: the control's `let ch` channel is counted and freed (`live == 6`, matching the late loop).
    live_equal_by("c451_L5_chan_none_after_some_loop", "c451_L6_chan_none_after_some_loop_annotated", 0);
}

/// The interpreter's own stdout for a program (count set to `n`), not C's: the value C must print.
fn interp_stdout(program: &str, n: u32) -> String {
    let prog = copy(&proto().join("tests/programs").join(format!("{program}.cm")), &format!("pin_{program}"), n);
    let out = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(out.status.success(), "{program}: the interpreter does not run it: {}", text(&out));
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn channel_none_after_some_pins_the_interpreters_lines() {
    for (program, want) in [
        ("c451_08_chan_int_none_after_some", "0\n42\n0\n"),
        ("c451_09_chan_enum_none_after_some", "0\n2\n0\n"),
        ("c451_10_chan_struct_none_after_some", "0\n7\n0\n"),
        ("c451_L5_chan_none_after_some_loop", "110000\n"),
        ("c451_L6_chan_none_after_some_loop_annotated", "110000\n"),
    ] {
        assert_eq!(interp_stdout(program, 200), want, "{program}: the interpreter's lines changed");
    }
}
