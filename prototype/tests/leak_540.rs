//! Lane 540 leak checks (DECISIONS 117.540 D1 to D5, B-1528, B-700): a counted `Str` held in a plain record or enum field in C.
//! `tests/programs/rec540_rNN.cm` is one shape of the first holder family in a loop; `rec540_rNN_ctl.cm` is its control (the same
//! shape with an `Int` where the `Str` was). Each program is emitted as C, built with `gcc -O2 -Wall -Werror`, run with
//! `CAIMAN_STATS=1` and `CAIMAN_TRACE=on`, and the live blocks at exit are read at n=200 and n=400 (`live_`). `san_` runs every
//! rec540 and c540 program under ASan and UBSan at -O0 and -O2 against the interpreter. `pin_` holds the holders that stay
//! pinned (a pin is "no worse than the base", checked by number against the numbers measured on the base).
//!
//! Generated files go to `scratch/leak_540/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/leak_540");
    fs::create_dir_all(&dir).expect("create scratch/leak_540");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Emits the program with its count set to `n`; returns the .cm and .c paths.
fn emit(program: &str, n: u32) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(src(program)).expect("read the program");
    let dir = scratch();
    let prog = dir.join(format!("{program}_{n}.cm"));
    let text = if text.contains(COUNT_LINE) { text.replace(COUNT_LINE, &format!("let n = {};", n)) } else { text };
    fs::write(&prog, text).expect("write the program");
    let c = dir.join(format!("{program}_{n}.c"));
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn build(c: &Path, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension("");
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Live blocks at exit (gcc -O2), and the program's stdout.
fn live(program: &str, n: u32) -> u64 {
    let (_, c) = emit(program, n);
    let bin = build(&c, &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    v.parse().expect("number")
}

/// The program runs under ASan and UBSan with leak detection on, at -O0 and -O2: no report, the interpreter's stdout.
fn clean_under_asan(program: &str) {
    let (prog, c) = emit(program, 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
}

/// C1: the live blocks of `program` at n=200 and n=400 equal its control's at each size; unless `grows`, the two sizes are equal.
fn like_control(program: &str, grows: bool) {
    let ctl = format!("{program}_ctl");
    let (s, l) = (live(program, 200), live(program, 400));
    let (cs, cl) = (live(&ctl, 200), live(&ctl, 400));
    eprintln!("{program}: n=200 live={s}; n=400 live={l}; control n=200 live={cs}; n=400 live={cl}");
    assert_eq!((s, l), (cs, cl), "{program}: live blocks differ from the control's (n=200: {s} against {cs}, n=400: {l} against {cl})");
    if !grows {
        assert_eq!(s, l, "{program}: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    }
}

/// C2: no more live blocks than the base measured, at both sizes.
fn no_worse_than_base(program: &str, base200: u64, base400: u64) {
    let (s, l) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={s} (base {base200}); n=400 live={l} (base {base400})");
    assert!(s <= base200 && l <= base400, "{program}: more live blocks than the base (n=200: {s} against {base200}, n=400: {l} against {base400})");
    clean_under_asan(program);
}

#[test]
fn live_r01_a_plain_record_that_holds_a_str_is_freed() {
    like_control("rec540_r01", false);
}

#[test]
fn live_r02_a_plain_enum_payload_str_is_freed() {
    like_control("rec540_r02", false);
}

#[test]
fn live_r03_the_ss_dir_shape_of_three_plus_results_is_freed() {
    like_control("rec540_r03", false);
}

#[test]
fn live_r04_a_copy_of_a_record_and_a_by_value_call_are_freed_once() {
    like_control("rec540_r04", false);
}

#[test]
fn live_r05_nested_records_and_an_option_field_are_freed() {
    like_control("rec540_r05", false);
}

#[test]
fn live_r06_a_field_overwrite_of_a_var_record_releases_the_old_value() {
    like_control("rec540_r06", false);
}

#[test]
fn live_r07_a_result_record_a_var_record_and_a_var_parameter_store_are_freed() {
    like_control("rec540_r07", false);
}

#[test]
fn live_r08_values_kept_from_a_let_bound_str_and_from_arms_are_freed() {
    like_control("rec540_r08", false);
}

#[test]
fn live_r09_a_cancelled_worker_holding_a_record_and_an_enum_leaves_only_the_channel() {
    // The control grows by one block a round (the root-task channel, B-473, by design).
    like_control("rec540_r09", true);
}

#[test]
fn live_twins_of_the_d3_sites_leave_no_block_that_grows_with_the_count() {
    for p in ["c540_holders", "c540_assign", "c540_flow"] {
        let (s, l) = (live(p, 200), live(p, 400));
        eprintln!("{p}: n=200 live={s}; n=400 live={l}");
        assert_eq!(s, l, "{p}: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    }
}

#[test]
fn live_the_cancel_and_failure_twins_equal_their_control() {
    like_control("c540_cancel_held", true);
}

/// B-1947: enum variants E::A(s) and E::B(t.name, 2) built from borrowed Str values stay flat at 6/6
/// (mutant X4 — expr_mv instead of expr_cs for variant payloads — leaks 206/406).
#[test]
fn live_x4_variant_name_loop_is_flat() {
    flat_like_6("c540_x4_variant_name_loop");
}

#[test]
fn san_every_rec540_and_c540_program_matches_the_interpreter_under_asan_and_ubsan() {
    let mut names: Vec<String> = fs::read_dir(proto().join("tests/programs"))
        .expect("read tests/programs")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .filter(|n| (n.starts_with("rec540_") || n.starts_with("c540_")) && n.ends_with(".cm"))
        .map(|n| n.trim_end_matches(".cm").to_string())
        .collect();
    names.sort();
    assert!(names.len() >= 30, "expected at least 30 lane 540 programs, found {}", names.len());
    for n in names {
        clean_under_asan(&n);
    }
}

#[test]
fn san_a_late_typed_var_passed_to_a_var_parameter_is_pinned_before_the_call() {
    // Opus validation: the callee releases the value it overwrites; the caller's late-typed slot was no counted holder, so a match arm that
    // still reads a view of the old payload read freed text (new for Option[Tag]). The `Option[Str]` form of the same program is a use after
    // free on the base too (lane 350, B-1530) and is left as a finding.
    clean_under_asan("c540_late_varparam");
}

#[test]
fn live_a_late_typed_var_passed_to_a_var_parameter_in_a_loop_leaves_no_growing_block() {
    let (s, l) = (live("c540_late_varparam_loop", 200), live("c540_late_varparam_loop", 400));
    eprintln!("c540_late_varparam_loop: n=200 live={s}; n=400 live={l}");
    assert_eq!(s, l, "live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    clean_under_asan("c540_late_varparam_loop");
}

// The holders that stay pinned (D2, F2). The numbers are the live blocks the base measured at n=200 and n=400.

#[test]
fn pin_a_record_sent_on_a_channel_and_given_to_spawn_is_read_after_the_sender_ended() {
    no_worse_than_base("c540_pin_channel_spawn", 808, 1608);
}

#[test]
fn pin_a_decoded_record_kept_in_an_option_outlives_its_raw_text() {
    no_worse_than_base("c540_pin_decode", 206, 406);
}

#[test]
fn pin_a_record_in_a_cell_is_read_after_the_cell_was_set_again() {
    no_worse_than_base("c540_pin_cell", 206, 406);
}

/// B-1948: `c540_pin_tail_call` lowers as a true self tail call (no W1610, emits `goto tc_top;`) and
/// measures flat (6, 6) live blocks at n=200 and n=400 (historical base before Lane 927 was 806/1606).
#[test]
fn pin_a_record_passed_through_a_tail_call_is_read_after_the_call() {
    let dir = scratch();
    let prog = dir.join("c540_pin_tail_call_check.cm");
    fs::write(&prog, fs::read_to_string(src("c540_pin_tail_call")).expect("read c540_pin_tail_call")).expect("write");
    let c = dir.join("c540_pin_tail_call_check.c");
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let emit_err = String::from_utf8_lossy(&emit.stderr);
    assert!(!emit_err.contains("W1610"), "c540_pin_tail_call must lower without W1610, got: {emit_err}");
    let c_text = fs::read_to_string(&c).expect("read emitted C");
    assert!(c_text.contains("goto tc_top;"), "c540_pin_tail_call must lower as a true self tail call (`goto tc_top;`)");
    let (s, l) = (live("c540_pin_tail_call", 200), live("c540_pin_tail_call", 400));
    eprintln!("c540_pin_tail_call: n=200 live={s}; n=400 live={l} (historical base 806/1606)");
    assert_eq!((s, l), (6, 6), "c540_pin_tail_call: expected flat (6, 6) live blocks, got ({s}, {l})");
    clean_under_asan("c540_pin_tail_call");
}

#[test]
fn pin_a_unique_record_with_a_str_moved_to_a_function() {
    no_worse_than_base("c540_pin_unique_str", 206, 406);
}

#[test]
fn pin_a_unique_record_with_bytes_and_a_str_moved_to_a_function() {
    no_worse_than_base("c540_pin_unique_bytes_str", 206, 406);
}

#[test]
fn pin_a_counted_node_that_holds_a_str() {
    no_worse_than_base("c540_pin_node", 406, 806);
}

#[test]
fn pin_a_recursive_enum_that_holds_a_str() {
    no_worse_than_base("c540_pin_rec_enum", 406, 806);
}

#[test]
fn pin_a_record_in_an_option_whose_type_is_known_late_is_never_freed_twice() {
    no_worse_than_base("c540_late", 506, 1006);
}

#[test]
fn pin_a_destructuring_let_copies_a_field_into_a_local() {
    let (s, l) = (live("c540_destructure", 200), live("c540_destructure", 400));
    assert_eq!((s, l), (6, 6), "c540_destructure: expected flat 6/6 live blocks, got ({s}, {l})");
    clean_under_asan("c540_destructure");
}

#[test]
fn b1530_late_var_counted_record_is_flat() {
    let src = r#"
struct Rec { s: Str, k: Int }
fn sets(o: var Option[Rec], i: Int): Int { o = Some(Rec { s: int_str(i) + "rec", k: i }); i }
fn sr(a: Option[Rec], k: Int): Int { match a { Some(r) => len(r.s) + r.k + k, None => k } }
fn per_round(i: Int): Int {
    var o = None;
    let a = o;
    let t = sr(a, sets(o, i));
    o = Some(Rec { s: int_str(i) + "two", k: i + 1 });
    var r = Err(IoError::NotFound);
    r = Ok(Rec { s: int_str(i) + "res", k: i });
    let u = match r { Ok(x) => len(x.s), Err(_) => 0 };
    t + u + sr(o, 0)
}
pub fn main() {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        tot = tot + per_round(i);
        i = i + 1;
    }
    print(tot)
}
"#;
    let dir = scratch();
    let run_at = |n: u32| -> (u64, PathBuf, PathBuf) {
        let prog = dir.join(format!("b1530_rec_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("b1530_rec_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success());
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number");
        (lv, prog, c)
    };
    let (s, prog200, c200) = run_at(200);
    let (l, _, _) = run_at(400);
    eprintln!("b1530_rec: n=200 live={s}; n=400 live={l}");
    assert_eq!(s, l, "b1530_rec: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    assert_eq!(s, 6, "b1530_rec: expected flat 6 live blocks, got {s}");
    let interp = Command::new(BIN).arg(&prog200).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c200, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "b1530_rec {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout));
    }
}

fn flat_like_6(program: &str) {
    let (s, l) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={s}; n=400 live={l}");
    assert_eq!((s, l), (6, 6), "{program}: expected flat 6/6 live blocks, got ({s}, {l})");
    clean_under_asan(program);
}

#[test]
fn b1945_unique_str_node_and_recursive_enum_equal_control() {
    for p in ["c540_pin_unique_str", "c540_pin_unique_bytes_str", "c540_pin_node", "c540_pin_rec_enum"] {
        flat_like_6(p);
    }
}

#[test]
fn b1945_node_record_str_field_read_and_unique_destruct_are_flat() {
    let src = r#"
unique type W3 { b: Bytes, s: Str }
unique type Nn { k: Int, w3: W3, next: Option[Nn] }
fn mkn(i: Int): Nn { Nn { k: i, w3: W3 { b: bytes_new(4), s: int_str(i) + "s" }, next: None } }
unique type U { s: Str, b: Bytes, k: Int }
fn mku(i: Int): U { U { s: int_str(i) + "u", b: bytes_new(3), k: i } }
unique enum EU { A(Str), B(Bytes) }
fn mke(i: Int): EU { if i % 2 == 0 { EU::A(int_str(i) + "e") } else { EU::B(bytes_new(2)) } }
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        t = t + mkn(i).k;
        t = t + len(mku(i).s);
        let U { s, .. } = mku(i);
        t = t + len(s);
        t = t + match mke(i) { EU::A(x) => len(x), EU::B(b) => bytes_len(b) };
        i = i + 1;
    }
    print(t);
}
"#;
    let dir = scratch();
    let run_at = |n: u32| -> (u64, PathBuf, PathBuf) {
        let prog = dir.join(format!("b1945_b2004_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("b1945_b2004_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success());
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number");
        (lv, prog, c)
    };
    let (s, prog200, c200) = run_at(200);
    let (l, _, _) = run_at(400);
    eprintln!("b1945_b2004: n=200 live={s}; n=400 live={l}");
    assert_eq!((s, l), (6, 6), "b1945_b2004: expected flat 6/6 live blocks, got ({s}, {l})");
    let interp = Command::new(BIN).arg(&prog200).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c200, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "b1945_b2004 {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout));
    }
}

#[test]
fn b1945_copyable_holder_node_destruct_and_plain_rest_are_clean() {
    let src = r#"
struct N { k: Int, next: Option[N] }
struct Holder { s: Str, n: Option[N] }
fn bar(h: Holder): Int { len(h.s) }
unique type ND { s: Str, next: Option[ND] }
fn mknd(i: Int): ND { ND { s: int_str(i) + "d", next: None } }
struct Plain { k: Int, s: Str }
fn mkp(i: Int): Plain { Plain { k: i, s: int_str(i) + "p" } }
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        let h = Holder { s: int_str(i) + "h", n: Some(N { k: i, next: None }) };
        let h2 = h;
        t = t + bar(h) + bar(h2);
        let nd = mknd(i);
        let ND { s, next } = nd;
        t = t + len(s) + match next { Some(_) => 1, None => 0 };
        let Plain { k, .. } = mkp(i);
        t = t + k;
        i = i + 1;
    }
    print(t);
}
"#;
    let dir = scratch();
    let run_at = |n: u32| -> (u64, PathBuf, PathBuf) {
        let prog = dir.join(format!("b1945_copy_nd_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("b1945_copy_nd_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success());
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number");
        (lv, prog, c)
    };
    let (s, prog200, c200) = run_at(200);
    let (l, _, _) = run_at(400);
    eprintln!("b1945_copy_nd: n=200 live={s}; n=400 live={l}");
    assert_eq!((s, l), (6, 6), "b1945_copy_nd: expected flat 6/6 live blocks, got ({s}, {l})");
    let interp = Command::new(BIN).arg(&prog200).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c200, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "b1945_copy_nd {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout));
    }
}

#[test]
fn b2004_node_nested_record_and_two_runtime_strs_are_flat() {
    let src = r#"
unique type W3 { b: Bytes, s: Str }
struct PW { s1: Str, opt: Option[Str] }
enum EV { A(Str), B(Int) }
unique type Nn { k: Int, w3: W3, pw: PW, ev: EV, s2: Str, next: Option[Nn] }
fn mk_w3(i: Int): W3 { W3 { b: bytes_new(4), s: int_str(i) + "s" } }
fn mkn_two(i: Int): Nn {
    let child = Nn {
        k: i + 1,
        w3: mk_w3(i + 1),
        pw: PW { s1: int_str(i) + "c1", opt: Some(int_str(i) + "c2") },
        ev: EV::A(int_str(i) + "ca"),
        s2: int_str(i) + "cs2",
        next: None,
    };
    let w = mk_w3(i);
    Nn {
        k: i,
        w3: w,
        pw: PW { s1: int_str(i) + "p1", opt: Some(int_str(i) + "p2") },
        ev: if i % 2 == 0 { EV::A(int_str(i) + "a") } else { EV::B(i) },
        s2: int_str(i) + "s2",
        next: Some(child),
    }
}
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        t = t + mkn_two(i).k;
        let held = mkn_two(i);
        t = t + held.k + len(held.s2) + len(held.pw.s1);
        i = i + 1;
    }
    print(t);
}
"#;
    let dir = scratch();
    let run_at = |n: u32| -> (u64, PathBuf, PathBuf) {
        let prog = dir.join(format!("b2004_two_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("b2004_two_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success());
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number");
        (lv, prog, c)
    };
    let (s, prog200, c200) = run_at(200);
    let (l, _, _) = run_at(400);
    eprintln!("b2004_two: n=200 live={s}; n=400 live={l}");
    assert_eq!((s, l), (6, 6), "b2004_two: expected flat 6/6 live blocks, got ({s}, {l})");
    let interp = Command::new(BIN).arg(&prog200).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c200, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "b2004_two {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout));
    }
}

#[test]
fn b1946_destructure_plain_counted_and_arena_records_are_flat() {
    let src = r#"
struct Tag { name: Str, n: Int }
struct Hs { s: Str, s2: Str, k: Int }
fn mk_tag(i: Int): Tag { Tag { name: int_str(i) + "tag", n: i } }
fn mk_hs(i: Int): Hs { Hs { s: int_str(i) + "s", s2: int_str(i + 1) + "s2", k: i } }
fn arena_destruct(i: Int): Int {
    arena a budget 4096 {
        let h = Hs.new_in(a, s: int_str(i) + "a", s2: int_str(i + 1) + "b", k: i);
        let Hs { s, k, .. } = h;
        let Hs { s2, .. } = Hs.new_in(a, s: int_str(i) + "c", s2: int_str(i + 2) + "d", k: i);
        len(s) + len(s2) + k + len(h.s)
    }
}
pub fn main() {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        let g = mk_tag(i);
        if true {
            let Tag { name, n } = g;
            tot = tot + len(name) + n;
        }
        let Tag { n, .. } = g;
        let t2 = { let Tag { n, .. } = mk_tag(i + 1); n };
        let Hs { k, .. } = mk_hs(i);
        tot = tot + n + t2 + k + len(g.name) + arena_destruct(i);
        i = i + 1;
    }
    print(tot);
}
"#;
    let dir = scratch();
    let run_at = |n: u32| -> (u64, PathBuf, PathBuf) {
        let prog = dir.join(format!("b1946_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("b1946_{n}.c"));
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success());
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number");
        (lv, prog, c)
    };
    let (s, prog200, c200) = run_at(200);
    let (l, _, _) = run_at(400);
    eprintln!("b1946: n=200 live={s}; n=400 live={l}");
    assert_eq!((s, l), (6, 6), "b1946: expected flat 6/6 live blocks, got ({s}, {l})");
    let interp = Command::new(BIN).arg(&prog200).output().expect("interpreter");
    assert!(interp.status.success());
    let mir = Command::new(BIN).arg("--run-mir").arg(&prog200).output().expect("--run-mir");
    assert!(mir.status.success(), "--run-mir failed: {}", String::from_utf8_lossy(&mir.stderr));
    assert_eq!(interp.stdout, mir.stdout);
    for opt in ["-O0", "-O2"] {
        let bin = build(&c200, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "b1946 {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout));
    }
}
