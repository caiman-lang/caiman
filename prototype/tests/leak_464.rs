//! Lane 464 leak and sanitizer checks (BACKLOG B-1601 first half, B-1602): the leak_464.rs method at n=200 and n=400, with a control.
//!
//! The C backend judges whether a block, `if` or `match` tail is lent or owned from the reads it recorded when it generated them (D1),
//! for a let-bound field of a plain record (`record_tail`), a field of an owned call result (`call_field`) and the owned direction of a
//! name that shadows a lent one (`owned_tail`). Each loop program `tests/programs/leak464_*.cm` is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and equal to its
//! control's. The sanitizer tests build the C of every `c464_*` and `leak464_*` program with `-fsanitize=address,undefined` at `-O0` and
//! `-O2`, run it with leak detection, and compare stdout with the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_464/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_464");
    fs::create_dir_all(&dir).expect("create scratch/leak_464");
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

const RECORD_PROGRAMS: [&str; 9] = ["c464_01_record_if_tail", "c464_02_record_match_wild_tail", "c464_03_record_variant_match_tail", "c464_04_record_vec_variant_tail", "c464_05_record_node_declared_after", "c464_06_record_tail_forms", "c464_07_owned_tail_consumed", "c464_08_pins_from_the_backlog", "c464_11_tail_read_before_the_first_borrow"];
const OWNED_PROGRAMS: [&str; 5] = ["c464_10_owned_shadow_over_lent", "leak464_01_owned_shadow_node", "leak464_03_owned_shadow_record", "leak464_05_shadow_if", "leak464_07_shadow_three_levels"];
const CALL_PROGRAMS: [&str; 3] = ["c464_09_call_result_fields_three_passes", "leak464_08_call_field_node", "leak464_09_call_field_nested"];

#[test]
fn record_tail_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("record_tail_programs_agree_with_the_interpreter_under_sanitizers", &RECORD_PROGRAMS);
}

#[test]
fn record_tail_variant_match_loop_leaves_the_live_blocks_of_its_control() {
    check("record_tail_variant_match_loop_leaves_the_live_blocks_of_its_control", "leak464_11_record_tail_loop", "leak464_12_record_tail_control");
}

/// One program per kind of `match` arm over a let-bound field of a PLAIN record (the node table is leak_443's ARM_HEAD): each is a block
/// `{ let t = r.<field>; <tail> }`, run in C under the sanitizers at -O0 and -O2 and compared with the interpreter.
const ARM_HEAD: &str = "fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }
fn vs(x: borrow Vec[Int]): Int { vec_len(x) + x[0] }
fn fresh(): Bytes { bytes_new(5) }
unique type R { buf: Bytes }
unique type RV { v: Vec[Int] }
enum Color { Red, Blue }
pub fn main() {
    let k = 1;
    let o = Some(3);
    let c = Color::Blue;
";
const ARM_BYTES: &str = "    let r = R { buf: bytes_new(4) };
    let a = { let t = r.buf; BODY };
    print(peek(a));
    print(peek(r.buf));
}
";
const ARM_VEC: &str = "    let r = RV { v: [4, 5, 6] };
    let a = { let t = r.v; BODY };
    print(vs(a));
    print(vs(r.v));
}
";
const ARM_SHADOW: &str = "    let r = R { buf: bytes_new(4) };
    let ob = Some(bytes_new(6));
    let a = { let t = r.buf; BODY };
    print(peek(a));
    print(peek(r.buf));
}
";

#[test]
fn record_tail_every_kind_of_match_arm_agrees_with_the_interpreter_under_sanitizers() {
    let tag = "record_tail_every_kind_of_match_arm_agrees_with_the_interpreter_under_sanitizers";
    let rows: [(&str, &str, &str); 15] = [
        ("wild", ARM_BYTES, "match k { _ => t }"),
        ("lit", ARM_BYTES, "match k { 0 => t, 1 => t, _ => t }"),
        ("bind", ARM_BYTES, "match k { m => t }"),
        ("variant_bind", ARM_BYTES, "match o { Some(x) => t, None => t }"),
        ("variant_nobind", ARM_BYTES, "match o { Some(_) => t, None => t }"),
        ("unit_enum", ARM_BYTES, "match c { Color::Red => t, Color::Blue => t }"),
        ("nested_block", ARM_BYTES, "{ { t } }"),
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
fn call_field_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("call_field_programs_agree_with_the_interpreter_under_sanitizers", &CALL_PROGRAMS);
    sanitized_both("call_field_programs_agree_with_the_interpreter_under_sanitizers", &["leak464_10_call_field_control"]);
}

#[test]
fn call_field_node_let_leaves_the_live_blocks_of_its_control() {
    check("call_field_node_let_leaves_the_live_blocks_of_its_control", "leak464_08_call_field_node", "leak464_10_call_field_control");
}

#[test]
fn call_field_nested_let_leaves_the_live_blocks_of_its_control() {
    check("call_field_nested_let_leaves_the_live_blocks_of_its_control", "leak464_09_call_field_nested", "leak464_10_call_field_control");
}

#[test]
fn owned_tail_programs_agree_with_the_interpreter_under_sanitizers() {
    sanitized_both("owned_tail_programs_agree_with_the_interpreter_under_sanitizers", &OWNED_PROGRAMS);
    sanitized_both("owned_tail_programs_agree_with_the_interpreter_under_sanitizers", &["leak464_02_control", "leak464_04_record_control", "leak464_06_shadow_nested_block"]);
}

#[test]
fn owned_tail_under_a_lent_node_field_leaves_the_live_blocks_of_its_control() {
    check("owned_tail_under_a_lent_node_field_leaves_the_live_blocks_of_its_control", "leak464_01_owned_shadow_node", "leak464_02_control");
}

#[test]
fn owned_tail_under_a_lent_record_field_leaves_the_live_blocks_of_its_control() {
    check("owned_tail_under_a_lent_record_field_leaves_the_live_blocks_of_its_control", "leak464_03_owned_shadow_record", "leak464_04_record_control");
}

#[test]
fn owned_tail_shadow_in_an_if_leaves_the_live_blocks_of_its_control() {
    check("owned_tail_shadow_in_an_if_leaves_the_live_blocks_of_its_control", "leak464_05_shadow_if", "leak464_02_control");
}

#[test]
fn owned_tail_shadow_in_a_nested_block_leaves_the_live_blocks_of_its_control() {
    check("owned_tail_shadow_in_a_nested_block_leaves_the_live_blocks_of_its_control", "leak464_06_shadow_nested_block", "leak464_02_control");
}

#[test]
fn owned_tail_shadow_three_levels_deep_leaves_the_live_blocks_of_its_control() {
    check("owned_tail_shadow_three_levels_deep_leaves_the_live_blocks_of_its_control", "leak464_07_shadow_three_levels", "leak464_02_control");
}
