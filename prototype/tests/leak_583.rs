//! Lane 583 leak checks (B-2022, the rest of B-2021; T61 review B3 and B2): a `Str` that leaves an `arena` block as its value, the
//! `Str` part of an arena record (`Hs.new_in`), and an `own(..)` whose value a statement discards, in C.
//! `tests/programs/leak583_aN.cm` is one shape of an arena value in a loop of `n` rounds, measured against the control
//! `leak583_ctl_a.cm` (the same fresh `Str` with no arena); `leak583_dN.cm` is one discarded or statement `own`, measured against
//! `leak583_ctl_d.cm` (`discard int_str(i);`). Each program is emitted as C (`CAIMAN_TRACE=on`), built with `gcc -O2 -Wall -Werror`,
//! run with `CAIMAN_STATS=1` and `CAIMAN_TRACE=on`, and the live blocks at exit are read at n=200 and n=400 (`live_`); the stdout of
//! the C is compared with the interpreter's at both sizes. `san_` runs every leak583 and c583 program under ASan and UBSan at -O0 and
//! -O2 against the interpreter. `pin_` holds the B-2021 shapes lane 545 already made flat (leak583_p01 to p10) and the programs whose
//! C the lane leaves as it was (c583_p1 to p3): no more live blocks than the base measured (base 76eb7d45, gcc 16.2.1 -O2).
//!
//! Generated files go to `scratch/leak_583/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/leak_583");
    fs::create_dir_all(&dir).expect("create scratch/leak_583");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Writes `text` with its count set to `n` and emits it; `tag` keeps the files of one mode apart from another's (tests run in
/// parallel). Returns the .cm and .c paths.
fn emit_text(program: &str, text: &str, n: u32, tag: &str) -> (PathBuf, PathBuf) {
    let dir = scratch();
    let prog = dir.join(format!("{program}_{n}{tag}.cm"));
    let text = if text.contains(COUNT_LINE) { text.replace(COUNT_LINE, &format!("let n = {};", n)) } else { text.to_string() };
    fs::write(&prog, text).expect("write the program");
    let c = dir.join(format!("{program}_{n}{tag}.c"));
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "{program}: --emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn emit(program: &str, n: u32, tag: &str) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(src(program)).expect("read the program");
    emit_text(program, &text, n, tag)
}

fn build(c: &Path, flags: &[&str], tag: &str) -> PathBuf {
    let stem = c.file_stem().and_then(|s| s.to_str()).expect("a file stem");
    let bin = c.with_file_name(format!("{stem}{tag}"));
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Live blocks at exit (gcc -O2), after checking that the C prints the interpreter's lines.
fn live(program: &str, n: u32) -> u64 {
    let (prog, c) = emit(program, n, "_live");
    let bin = build(&c, &["-O2"], "");
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    // The program's lines: the C binary run without the trace (the trace goes to stdout) against the interpreter's.
    let plain = Command::new(&bin).output().expect("run without the trace");
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "{program} at n={n}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&plain.stdout), "{program} at n={n}: interpreter and C differ");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    v.parse().expect("number")
}

/// The first sanitizer report line of a run, if any.
fn report(err: &str) -> Option<String> {
    err.lines().find(|l| l.contains("ERROR:") || l.contains("runtime error:")).map(|l| l.trim().to_string())
}

/// `text` runs under ASan and UBSan with leak detection on, at -O0 and -O2: no report, the interpreter's stdout.
fn clean_text_under_asan(program: &str, text: &str) {
    let (prog, c) = emit_text(program, text, 200, "_san");
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "{program}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    for opt in ["-O0", "-O2"] {
        let bin = build(&c, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"], opt);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && report(&err).is_none(), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
}

fn clean_under_asan(program: &str) {
    let text = fs::read_to_string(src(program)).expect("read the program");
    clean_text_under_asan(program, &text);
}

/// The live blocks of a control at n=200 and n=400, measured once for every test that compares with it.
fn control(ctl: &'static str, cell: &'static OnceLock<(u64, u64)>) -> (u64, u64) {
    *cell.get_or_init(|| {
        let (s, l) = (live(ctl, 200), live(ctl, 400));
        eprintln!("{ctl}: n=200 live={s}; n=400 live={l}");
        assert_eq!(s, l, "{ctl}: the control's live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
        (s, l)
    })
}

static CTL_A: OnceLock<(u64, u64)> = OnceLock::new();
static CTL_D: OnceLock<(u64, u64)> = OnceLock::new();

/// C1: the live blocks of `program` are equal at n=200 and n=400 and equal to the control's at each size.
fn like_control(program: &str, ctl: &'static str, cell: &'static OnceLock<(u64, u64)>) {
    let (cs, cl) = control(ctl, cell);
    let (s, l) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={s}; n=400 live={l}; {ctl} n=200 live={cs}; n=400 live={cl}");
    assert_eq!(s, l, "{program}: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    assert_eq!((s, l), (cs, cl), "{program}: live blocks differ from {ctl}'s (n=200: {s} against {cs}, n=400: {l} against {cl})");
}

fn like_control_a(program: &str) {
    like_control(program, "leak583_ctl_a", &CTL_A);
}

fn like_control_d(program: &str) {
    like_control(program, "leak583_ctl_d", &CTL_D);
}

// B-2022 (D1, D2): an `arena` value and the `Str` part of an arena record. On the base every one of these has 206 live blocks at
// n=200 and 406 at n=400 (one block a round); the control has 6 and 6.

#[test]
fn live_a1_a_fresh_str_as_the_arena_value_is_freed() {
    like_control_a("leak583_a1");
}

#[test]
fn live_a2_a_concatenation_of_a_borrow_as_the_arena_value_is_freed() {
    like_control_a("leak583_a2");
}

#[test]
fn live_a3_the_str_field_of_an_arena_record_as_the_arena_value_is_freed() {
    like_control_a("leak583_a3");
}

#[test]
fn live_a4_a_whole_match_binder_of_a_borrow_as_the_arena_value_is_freed() {
    like_control_a("leak583_a4");
}

#[test]
fn live_a5_a_whole_match_binder_of_an_arena_record_part_as_the_arena_value_is_freed() {
    like_control_a("leak583_a5");
}

#[test]
fn live_a6_an_arena_value_bound_by_let_is_freed() {
    like_control_a("leak583_a6");
}

#[test]
fn live_a7_an_arena_value_given_to_a_borrow_parameter_is_freed() {
    like_control_a("leak583_a7");
}

#[test]
fn live_a8_an_arena_value_as_a_match_scrutinee_is_freed() {
    like_control_a("leak583_a8");
}

#[test]
fn live_a9_an_arena_record_of_a_named_str_read_after_the_block_is_freed() {
    like_control_a("leak583_a9");
}

#[test]
fn live_a10_an_inner_arena_value_as_the_outer_arena_value_is_freed() {
    like_control_a("leak583_a10");
}

#[test]
fn live_mix_heap_two_arena_records_beside_a_heap_node_record_are_freed() {
    // c583_mix (below) with its node record built on the heap: two blocks a round on the base (406 and 806).
    like_control_a("c583_mix_heap");
}

// B-2021's rest (D3): an `own(..)` whose value a statement discards. On the base each has 206 and 406 live blocks; the control 6 and 6.

#[test]
fn live_d1_discard_own_of_a_borrow_str_parameter_is_freed() {
    like_control_d("leak583_d1");
}

#[test]
fn live_d2_discard_own_of_a_producer_is_freed() {
    like_control_d("leak583_d2");
}

#[test]
fn live_d3_the_statement_own_of_a_borrow_str_is_freed() {
    like_control_d("leak583_d3");
}

#[test]
fn live_d4_discard_own_of_a_borrow_record_with_a_str_part_is_freed() {
    like_control_d("leak583_d4");
}

#[test]
fn san_every_leak583_and_c583_program_matches_the_interpreter_under_asan_and_ubsan() {
    let mut names: Vec<String> = fs::read_dir(proto().join("tests/programs"))
        .expect("read tests/programs")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .filter(|n| (n.starts_with("leak583_") || n.starts_with("c583_")) && n.ends_with(".cm"))
        .map(|n| n.trim_end_matches(".cm").to_string())
        .collect();
    names.sort();
    assert!(names.len() >= 30, "expected at least 30 lane 583 programs, found {}", names.len());
    for n in names {
        clean_under_asan(&n);
    }
}

// D5, D6: c583_mix, one arena that holds goal 582's node record `W { t: Tree, k: Int }` and an `Hs` record, both read, so that the
// second of lanes 582 and 583 to land runs with the other's `new_in` hunk. It is not a corpus program: on a base without goal 582 every
// `W.new_in` with a node field bound by `let` releases the node twice (B-2020: the record temporary and the node temporary each
// release the one count), a heap-use-after-free even when only `w.k` is read, so as a .cm under tests/programs it would fail diff_c,
// engines_agree and this file's `san_` sweep for a reason that is not this lane's. The test probes B-2020 first with `B2020_PROBE`:
// while that probe reports a heap-use-after-free the mixed program is checked in the interpreter and the MIR only and the test says
// so; once the probe is clean (goal 582 merged) the mixed program must be clean under ASan and UBSan at -O0 and -O2.

const MIX: &str = "// Lane 583 c583_mix: one arena holding a node record and two `Hs` records, all read.
enum Tree { Leaf(Int), Node(Tree, Tree) }
fn sum(t: borrow Tree): Int { match t { Tree::Leaf(n) => n, Tree::Node(a, b) => sum(a) + sum(b) } }
fn mk(i: Int): Tree { Tree::Node(Tree::Node(Tree::Leaf(i), Tree::Leaf(1)), Tree::Leaf(2)) }
fn ln(s: borrow Str): Int { bytes_len(bytes_from_str(s)) }
fn mks(i: Int): Str { int_str(i) + \"s\" }
struct W { t: Tree, k: Int }
struct Hs { s: Str, k: Int }
fn f(i: Int): Str {
    arena a budget 4096 {
        let w = W.new_in(a, t: mk(i), k: 1);
        let h = Hs.new_in(a, s: mks(i), k: sum(w.t));
        let u = Hs.new_in(a, s: h.s, k: w.k);
        u.s + int_str(h.k + u.k)
    }
}
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        t = t + ln(f(i));
        i = i + 1;
    }
    print(t);
}
";

const B2020_PROBE: &str = "enum Tree { Leaf(Int), Node(Tree, Tree) }
fn mk(i: Int): Tree { Tree::Node(Tree::Node(Tree::Leaf(i), Tree::Leaf(1)), Tree::Leaf(2)) }
struct W { t: Tree, k: Int }
fn f(i: Int): Int { arena a budget 4096 { let w = W.new_in(a, t: mk(i), k: 1); w.k } }
pub fn main() {
    print(f(1));
}
";

#[test]
fn san_mix_one_arena_holding_a_node_record_and_str_records_once_b2020_is_fixed() {
    let (prog, _) = emit_text("c583_mix", MIX, 200, "_mix");
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "c583_mix: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    for opt in ["0", "1"] {
        let mir = Command::new(BIN).env("CAIMAN_MIR_OPT", opt).arg("--run-mir").arg(&prog).output().expect("--run-mir");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&mir.stdout), "c583_mix: interpreter and MIR (OPT {opt}) differ");
    }
    let (_, pc) = emit_text("c583_b2020_probe", B2020_PROBE, 200, "_probe");
    let pbin = build(&pc, &["-O0", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"], "");
    let pout = Command::new(&pbin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the B-2020 probe");
    if let Some(r) = report(&String::from_utf8_lossy(&pout.stderr)).filter(|r| r.contains("heap-use-after-free")) {
        eprintln!("c583_mix: B-2020 is open on this build (its probe: {r}); the mixed program ran in the interpreter and the MIR only");
        return;
    }
    clean_text_under_asan("c583_mix", MIX);
}

// The B-2021 shapes that lane 545 made flat (D4: 6 and 6 live blocks on the base) stay flat, and the programs whose C the lane leaves
// as it was keep the base's numbers. The numbers are the base's live blocks at n=200 and n=400.

/// C2: no more live blocks than the base measured, at both sizes; with `flat`, also equal at the two sizes.
fn no_worse_than_base(program: &str, base200: u64, base400: u64, flat: bool) {
    let (s, l) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={s} (base {base200}); n=400 live={l} (base {base400})");
    assert!(s <= base200 && l <= base400, "{program}: more live blocks than the base (n=200: {s} against {base200}, n=400: {l} against {base400})");
    if flat {
        assert_eq!(s, l, "{program}: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    }
}

#[test]
fn pin_p01_own_of_a_borrow_str_returned_stays_flat() {
    no_worse_than_base("leak583_p01", 6, 6, true);
}

#[test]
fn pin_p02_own_of_a_borrow_record_returned_stays_flat() {
    no_worse_than_base("leak583_p02", 6, 6, true);
}

#[test]
fn pin_p03_own_bound_by_let_stays_flat() {
    no_worse_than_base("leak583_p03", 6, 6, true);
}

#[test]
fn pin_p04_match_own_as_the_function_value_stays_flat() {
    no_worse_than_base("leak583_p04", 6, 6, true);
}

#[test]
fn pin_p05_match_own_of_an_enum_into_some_stays_flat() {
    no_worse_than_base("leak583_p05", 6, 6, true);
}

#[test]
fn pin_p06_own_as_a_record_literal_field_stays_flat() {
    no_worse_than_base("leak583_p06", 6, 6, true);
}

#[test]
fn pin_p07_own_as_an_operand_of_eq_stays_flat() {
    no_worse_than_base("leak583_p07", 6, 6, true);
}

#[test]
fn pin_p08_own_of_a_record_given_to_a_borrow_parameter_stays_flat() {
    no_worse_than_base("leak583_p08", 6, 6, true);
}

#[test]
fn pin_p09_own_as_the_field_of_a_temporary_record_stays_flat() {
    no_worse_than_base("leak583_p09", 6, 6, true);
}

#[test]
fn pin_p10_the_controls_match_binder_and_own_of_a_tree_stay_flat() {
    no_worse_than_base("leak583_p10", 6, 6, true);
}

#[test]
fn pin_c583_p1_an_arena_record_with_scalar_fields_only_keeps_the_base_count() {
    no_worse_than_base("c583_p1", 6, 6, true);
}

#[test]
fn pin_c583_p2_a_heap_hs_record_keeps_the_base_count() {
    no_worse_than_base("c583_p2", 6, 6, true);
}

#[test]
fn pin_c583_p3_own_sent_on_a_channel_inside_an_arena_stays_pinned() {
    // The channel element holds the `Str` uncounted, so `own(s)` stays pinned (lane 545): one block a round, as on the base.
    no_worse_than_base("c583_p3", 206, 406, false);
}
