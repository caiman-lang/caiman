//! Lane 443 leak and sanitizer checks (BACKLOG B-832, B-833, B-835): the leak_290.rs method at n=200 and n=400, with a control.
//!
//! A `let` bound to a field read of a place is a borrow in every engine (R-OWN-11): a lane 120 node keeps its field and frees it
//! once (B-832); a `let` bound to a field of an owned call result takes that field and frees the rest of the result at once (B-835).
//! Each loop program `tests/programs/leak443_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`,
//! and its live blocks at exit must be equal for the two counts and equal to its control's. The sanitizer tests build the C of every
//! `c443_*` and `leak443_*` program with `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare
//! stdout with the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_443/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_443");
    fs::create_dir_all(&dir).expect("create scratch/leak_443");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (a shared control)
/// never write or run the same file in parallel (443a B1 and B4: one gcc read a half-written C file, one run hit "Text file busy").
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the control's.
fn check(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// Fix round 443f (lane 350's counted Str): the live blocks of `name` at n=200 and n=400 equal the control's at both counts. The node's own
/// Str is a stage-1 leak that grows with n (lane 350, 117.350), so the counts are not n-independent; a binding that frees or leaks a
/// Str on top of that moves them off the control (a release without a retain is an ASan report in `sanitized`).
fn check_like_control(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    sanitized_at(tag, name, &program(name), opt);
}

/// `sanitized` for the program at `src` (a generated one, for the table of arm kinds).
fn sanitized_at(tag: &str, name: &str, src: &Path, opt: &str) {
    let dir = scratch();
    let interp = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}",
        out.status.code(),
        &stderr[..stderr.len().min(500)]
    );
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), &stderr[..stderr.len().min(500)]);
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

const NODE_PROGRAMS: [&str; 19] =
    ["c443_01_node_field_let", "c443_02_node_field_read_twice", "c443_03_node_field_let_loop", "c443_04_field_of_field", "c443_05_consuming_twin", "c443_07_let_then_consume", "c443_08_result_field_let_take_out", "c443_09_block_tail_of_a_lent_field", "c443_10_nested_block_tail_of_a_lent_field", "c443_11_vec_field_tail_under_a_shadowed_name", "c443_12_match_tail_in_block", "c443_13_if_tail_in_block", "c443_14_variant_match_tail_in_block", "c443_15_two_fields_variant_match", "c443_16_vec_nested_block_under_outer_t", "leak443_10_vec_nested_block_tail", "leak443_1_node_field_let", "leak443_7_block_tail_of_a_lent_field", "leak443_11_variant_match_loop"];
/// Fix round 443f: a `let` bound to a Str field of a node, with lane 350's counted Str (the programs are also in diff_c).
const STR_PROGRAMS: [&str; 6] = ["c443_17_str_field_let_shapes", "c443_18_str_field_let_exits", "leak443_12_str_field_let_loop", "leak443_13_str_field_control", "leak443_14_str_field_return_loop", "leak443_15_str_field_return_control"];
const CALL_PROGRAMS: [&str; 4] = ["leak443_3_two_buffers", "leak443_4_two_buffers_control", "leak443_5_three_fields", "leak443_6_three_fields_control"];

#[test]
fn b832_node_field_let_leaves_live_blocks_equal_to_the_control() {
    check("b832_node_field_let_leaves_live_blocks_equal_to_the_control", "leak443_1_node_field_let", "leak443_2_node_control");
}

#[test]
fn b832_block_tail_of_a_lent_node_field_leaves_live_blocks_equal_to_the_control() {
    check("b832_block_tail_of_a_lent_node_field_leaves_live_blocks_equal_to_the_control", "leak443_7_block_tail_of_a_lent_field", "leak443_2_node_control");
}

#[test]
fn b832_variant_match_tail_of_a_lent_node_field_leaves_live_blocks_equal_to_the_control() {
    check("b832_variant_match_tail_of_a_lent_node_field_leaves_live_blocks_equal_to_the_control", "leak443_11_variant_match_loop", "leak443_2_node_control");
}

#[test]
fn b832_vec_slice_block_under_a_shadowed_name_is_freed_like_its_control() {
    check("b832_vec_slice_block_under_a_shadowed_name_is_freed_like_its_control", "leak443_8_slice_block_under_a_shadowed_name", "leak443_9_slice_control");
}

#[test]
fn b832_node_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("b832_node_programs_agree_with_the_interpreter_under_sanitizers", &NODE_PROGRAMS);
    sanitized_both("b832_node_programs_agree_with_the_interpreter_under_sanitizers", &["leak443_2_node_control", "c443_06_plain_field_let", "leak443_8_slice_block_under_a_shadowed_name", "leak443_9_slice_control"]);
}

#[test]
fn b835_two_buffer_call_result_field_let_leaves_live_blocks_equal_to_the_control() {
    check("b835_two_buffer_call_result_field_let_leaves_live_blocks_equal_to_the_control", "leak443_3_two_buffers", "leak443_4_two_buffers_control");
}

#[test]
fn b835_three_field_call_result_field_let_leaves_live_blocks_equal_to_the_control() {
    check("b835_three_field_call_result_field_let_leaves_live_blocks_equal_to_the_control", "leak443_5_three_fields", "leak443_6_three_fields_control");
}

#[test]
fn b835_call_result_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("b835_call_result_programs_agree_with_the_interpreter_under_sanitizers", &CALL_PROGRAMS);
}

/// Fix round 443d: one program per kind of `match` arm, each a block `{ let t = nd.<field>; <match> }` whose arms yield the lent node
/// field (or, for the shadowing rows, an owned binder of the same name). Each is run in C under the sanitizers at -O0 and -O2 and
/// compared with the interpreter: no report, same stdout. The language has no arm guards, so there is no guard row.
const ARM_HEAD: &str = "fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }
fn vs(x: borrow Vec[Int]): Int { vec_len(x) + x[0] }
fn fresh(): Bytes { bytes_new(5) }
unique type N { buf: Bytes, next: Option[N] }
unique type VN { v: Vec[Int], next: Option[VN] }
enum Color { Red, Blue }
pub fn main() {
    let k = 1;
    let o = Some(3);
    let c = Color::Blue;
";
const ARM_BYTES: &str = "    let nd = N { buf: bytes_new(4), next: None };
    let a = { let t = nd.buf; BODY };
    print(peek(a));
    print(peek(nd.buf));
}
";
const ARM_VEC: &str = "    let nd = VN { v: [4, 5, 6], next: None };
    let a = { let t = nd.v; BODY };
    print(vs(a));
    print(vs(nd.v));
}
";
const ARM_SHADOW: &str = "    let nd = N { buf: bytes_new(4), next: None };
    let ob = Some(bytes_new(6));
    let a = { let t = nd.buf; BODY };
    print(peek(a));
    print(peek(nd.buf));
}
";

#[test]
fn b832_every_kind_of_match_arm_agrees_with_the_interpreter_under_sanitizers() {
    let tag = "b832_every_kind_of_match_arm_agrees_with_the_interpreter_under_sanitizers";
    let rows: [(&str, &str, &str); 14] = [
        ("wild", ARM_BYTES, "match k { _ => t }"),
        ("lit", ARM_BYTES, "match k { 0 => t, 1 => t, _ => t }"),
        ("bind", ARM_BYTES, "match k { m => t }"),
        ("variant_bind", ARM_BYTES, "match o { Some(x) => t, None => t }"),
        ("variant_nobind", ARM_BYTES, "match o { Some(_) => t, None => t }"),
        ("unit_enum", ARM_BYTES, "match c { Color::Red => t, Color::Blue => t }"),
        ("variant_block_body", ARM_BYTES, "match o { Some(_) => { if k > 0 { t } else { t } }, None => t }"),
        ("match_in_match", ARM_BYTES, "match k { _ => match o { Some(_) => t, None => t } }"),
        ("variant_in_if", ARM_BYTES, "if k > 0 { match o { Some(_) => t, None => t } } else { t }"),
        ("variant_vec", ARM_VEC, "match o { Some(_) => t, None => t }"),
        ("unit_enum_vec", ARM_VEC, "match c { Color::Red => t, Color::Blue => t }"),
        ("binder_shadows_the_name", ARM_SHADOW, "match ob { Some(t) => t, None => fresh() }"),
        ("binder_shadows_in_a_block", ARM_SHADOW, "match ob { Some(t) => { let u = t; u }, None => fresh() }"),
        ("binder_shadows_the_name_inside_a_variant_arm", ARM_SHADOW, "match o { Some(_) => match ob { Some(t) => t, None => fresh() }, None => fresh() }"),
    ];
    let dir = scratch();
    for (label, tail, body) in rows {
        let text = format!("{ARM_HEAD}{}", tail.replace("BODY", body));
        let src = dir.join(format!("{tag}__arm_{label}.cm"));
        fs::write(&src, text).expect("write the arm program");
        for opt in ["-O0", "-O2"] {
            sanitized_at(tag, &format!("arm_{label}"), &src, opt);
        }
    }
}

#[test]
fn str_node_field_let_agrees_with_the_interpreter_under_sanitizers() {
    sanitized_both("str_node_field_let_agrees_with_the_interpreter_under_sanitizers", &STR_PROGRAMS);
}

#[test]
fn str_node_field_let_loop_leaves_the_live_blocks_of_its_control() {
    check_like_control("str_node_field_let_loop_leaves_the_live_blocks_of_its_control", "leak443_12_str_field_let_loop", "leak443_13_str_field_control");
}

#[test]
fn str_node_field_returned_from_a_let_leaves_the_live_blocks_of_its_control() {
    check_like_control("str_node_field_returned_from_a_let_leaves_the_live_blocks_of_its_control", "leak443_14_str_field_return_loop", "leak443_15_str_field_return_control");
}
