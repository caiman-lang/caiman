//! Lane 350 leak checks (DECISIONS 117.350 D1 to D5, B-700, B-928): a counted `Str` in C. Each program
//! `tests/programs/str350_*.cm` runs one shape in a loop; it is emitted as C, built with `gcc -O2 -Wall -Werror`, run with
//! `CAIMAN_STATS=1`, and the live blocks at exit are read at n=200 and n=400. Stage-1 shapes leave the same count at both sizes
//! (C1); the shapes that stay pinned (a Str in a struct field, a decoded view, a tail-call argument) leave at most 1, 1 and 4
//! blocks per round (C3). Every program also runs under ASan and UBSan with leak detection on, and the interpreter and C print
//! the same lines. The cancel and failure twins are in `flow_cancel.rs`.
//!
//! Generated files go to `scratch/leak_350/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/leak_350");
    fs::create_dir_all(&dir).expect("create scratch/leak_350");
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

/// Live blocks at exit (gcc -O2).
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

/// The program runs under ASan and UBSan with leak detection on: no report, same stdout as the interpreter.
fn clean_under_asan(program: &str) {
    let (prog, c) = emit(program, 200);
    let bin = build(&c, &["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{program}: sanitizer report: {err}");
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program}: interpreter and C differ");
}

/// C1: equal live blocks at n=200 and n=400, and a clean ASan run.
fn flat(program: &str) {
    let small = live(program, 200);
    let large = live(program, 400);
    eprintln!("{program}: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "{program}: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
    clean_under_asan(program);
}

/// C3: at most `per_round` more blocks per round (n=400 minus n=200 at most 200 times that), and a clean ASan run.
fn bounded(program: &str, per_round: u64) {
    let small = live(program, 200);
    let large = live(program, 400);
    eprintln!("{program}: n=200 live={small}; n=400 live={large}");
    assert!(large.saturating_sub(small) <= 200 * per_round, "{program}: more than {per_round} blocks per round (n=200: {small}, n=400: {large})");
    clean_under_asan(program);
}

#[test]
fn a_str_returned_by_a_function_with_pad_and_concat_temporaries_is_freed() {
    flat("str350_s1_std_return");
}

#[test]
fn a_str_from_bytes_result_returned_and_compared_is_freed() {
    flat("str350_s2_from_bytes_return");
}

#[test]
fn a_binding_that_holds_a_literal_or_a_heap_str_by_round_is_freed() {
    flat("str350_s4_literal_mix");
}

#[test]
fn a_str_returned_from_a_borrowed_parameter_is_retained_and_freed() {
    flat("str350_borrowed_param_returned");
}

#[test]
fn an_option_str_result_discarded_once_and_bound_once_is_freed() {
    flat("str350_option_discard_bound");
}

#[test]
fn a_str_in_two_bindings_a_field_and_a_call_is_never_freed_early() {
    bounded("str350_s3_shared_holders", 1);
}

#[test]
fn a_decoded_view_outlives_the_binding_of_its_raw_text() {
    bounded("str350_s6_decode_view", 1);
}

#[test]
fn a_str_passed_through_a_lowered_tail_call_is_never_freed_early() {
    // Lane 927 (B-2209, B-2214): the tail call's count is released by its slot; this was bounded at 4 blocks per round (B-2011) and is flat now.
    flat("str350_s7_tail_call");
}

#[test]
fn counted_str_bindings_held_across_a_cancel_or_a_failure_unwind_are_clean() {
    clean_under_asan("str350_cancel_held");
    clean_under_asan("str350_fail_held");
}

#[test]
fn a_str_in_a_struct_is_read_after_the_binding_that_made_it_ended() {
    bounded("str350_struct_field_after_scope", 1);
}

#[test]
fn a_str_sent_on_a_channel_or_captured_by_spawn_is_read_after_the_sender_ended() {
    bounded("str350_channel_and_spawn", 8);
}

#[test]
fn a_str_stored_into_a_second_binding_then_the_first_reassigned_is_released_once() {
    flat("str350_second_binding_reassign");
}

#[test]
fn a_result_binder_returned_and_a_question_mark_on_a_counted_result_are_clean() {
    bounded("str350_result_err_str", 1);
}

#[test]
fn an_option_str_made_by_std_text_code_is_freed() {
    flat("str350_text_slice_option");
}

#[test]
fn a_decoded_view_of_a_named_str_lent_through_raw_input_outlives_the_name() {
    bounded("str350_raw_input_decode_named", 3);
}

#[test]
fn a_borrowed_field_assigned_through_a_var_parameter_is_held_by_the_caller() {
    bounded("str350_var_param_borrowed_store", 1);
}

#[test]
fn the_ok_payload_of_a_question_mark_kept_by_a_struct_or_a_view_outlives_its_temporary() {
    bounded("str350_try_ok_into_struct", 3);
}

#[test]
fn a_copy_made_while_an_option_type_is_unresolved_is_retained() {
    bounded("str350_late_type_option", 3);
}

fn emit_inline(tag: &str, source: &str, n: u32, env: &[(&str, &str)]) -> (PathBuf, PathBuf) {
    let dir = scratch();
    let prog = dir.join(format!("{tag}_{n}.cm"));
    let text = source.replace(COUNT_LINE, &format!("let n = {n};"));
    fs::write(&prog, text).expect("write inline program");
    let c = dir.join(format!("{tag}_{n}.c"));
    let e = Command::new(BIN).envs(env.iter().copied()).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn flat_inline(tag: &str, source: &str, env: &[(&str, &str)]) {
    let live_at = |n: u32| -> u64 {
        let (_, c) = emit_inline(tag, source, n, env);
        let bin = build(&c, &["-O2"]);
        let out = Command::new(&bin).envs(env.iter().copied()).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success(), "{tag} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number")
    };
    let small = live_at(200);
    let large = live_at(400);
    eprintln!("{tag}: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "{tag}: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
    let (prog, c) = emit_inline(tag, source, 200, env);
    let bin = build(&c, &["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    let out = Command::new(&bin).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{tag}: sanitizer report: {err}");
    let interp = Command::new(BIN).envs(env.iter().copied()).arg(&prog).output().expect("interpreter");
    assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{tag}: interpreter and C differ");
}

#[test]
fn b1529_try_block_str_and_err_payload_are_freed() {
    let src = r#"
enum AppError { Msg(Str) }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
fn mk_ok(i: Int): Result[AppError, Str] { Ok(int_str(i) + "ok") }
fn mk_err(i: Int): Result[AppError, Int] { Err(AppError::Msg(int_str(i) + "err")) }
fn step_ok(i: Int): Int {
    let r = try {
        let s = mk_ok(i)?;
        Ok(s + "!")
    };
    match r { Ok(s) => len(s), Err(_) => 0 }
}
fn step_err(i: Int): Int {
    let r = try {
        let _x = mk_err(i)?;
        Ok(1)
    };
    match r { Ok(v) => v, Err(AppError::Msg(s)) => len(s) }
}
fn step_discard(i: Int) {
    discard try {
        let s = mk_ok(i)?;
        Ok(s + "d")
    };
}
pub fn main() {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        tot = tot + step_ok(i) + step_err(i);
        step_discard(i);
        i = i + 1;
    }
    print(tot)
}
"#;
    flat_inline("b1529_try", src, &[]);
}

#[test]
fn b1529_with_block_str_and_early_return_on_close_fail_are_freed() {
    let src = r#"
enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }
fn step_let(i: Int): Result[AppError, Int] {
    let s = { with x = mk(i)? {
        let a = int_str(i) + "w";
        a + "!"
    } };
    Ok(len(s))
}
fn step_early_ret(i: Int): Result[AppError, Str] {
    { with x = mk(i)? {
        let s = int_str(i) + "er";
        return Ok(s);
    } };
    Ok("never")
}
pub fn main() {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        match step_let(i) { Ok(v) => { tot = tot + v; }, Err(_) => {} }
        match step_early_ret(i) { Ok(s) => { tot = tot + len(s); }, Err(_) => {} }
        i = i + 1;
    }
    print(tot)
}
"#;
    flat_inline("b1529_with_ok", src, &[]);
    flat_inline("b1529_with_fail", src, &[("CAIMAN_CLOSE_FAIL", "Doc")]);
}

#[test]
fn b1529_join_race_and_unjoined_spawn_str_are_freed() {
    let src = r#"
fn worker(i: Int): Str with Suspend {
    yield();
    int_str(i) + "joined"
}
fn r_fast(): Str with Suspend {
    yield();
    int_str(42) + "fast"
}
fn r_slow(): Str with Suspend {
    yield();
    yield();
    yield();
    int_str(99) + "slow"
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    var tot = 0;
    while i < n {
        let h1 = spawn worker(i);
        let s1 = h1.join();
        tot = tot + len(s1);
        let h2 = spawn worker(i + 1);
        discard h2.join();
        let h3 = spawn worker(i + 2);
        tot = tot + len(h3.join());
        let _h4 = spawn worker(i + 3);
        yield();
        yield();
        let rs = race(r_fast, r_slow);
        tot = tot + len(rs);
        i = i + 1;
    }
    print(tot)
}
"#;
    flat_inline("b1529_join", src, &[]);
}

#[test]
fn b1529_cancelled_frames_with_try_with_and_join_str_are_flat() {
    let src = r#"
enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }
fn sub(i: Int): Str with Suspend {
    yield();
    int_str(i) + "sub"
}
fn w_try(c: Channel[Int], i: Int): Result[AppError, Str] with Suspend {
    try {
        let s = int_str(i) + "tr";
        let _v = recv(c);
        Ok(s)
    }
}
fn w_with(c: Channel[Int], i: Int): Result[AppError, Str] with Suspend {
    let s = { with x = mk(i)? {
        let a = int_str(i) + "wt";
        let _v = recv(c);
        a + "!"
    } };
    Ok(s)
}
fn w_join(c: Channel[Int], i: Int): Str with Spawn, Suspend {
    let h = spawn sub(i);
    let s = h.join();
    let _v = recv(c);
    s
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let c1 = channel(1, Block);
        let h1 = spawn w_try(c1, i);
        yield();
        cancel(h1);
        yield();
        let c2 = channel(1, Block);
        let h2 = spawn w_with(c2, i);
        yield();
        cancel(h2);
        yield();
        let c3 = channel(1, Block);
        let h3 = spawn w_join(c3, i);
        yield();
        yield();
        cancel(h3);
        yield();
        i = i + 1;
    }
    print(i)
}
"#;
    flat_inline("b1529_cancel", src, &[]);
}
