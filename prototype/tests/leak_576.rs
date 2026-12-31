//! Lane 576 C1 checks (B-1848, B-1856, B-1888; ruling 118.38, stage TMP-B1): a field or index read of an owned value expression
//! (`r?.buf`, `{ mkq(n) }?.buf`, `h.join().buf`, `mkh(i).a`, `discard mkh(i).w;`) is a hidden `let` before any engine sees it, so the
//! three engines agree on it. Each `tests/programs/tmp576_*.cm` is a program of the studies of lanes 574 and 575 (the `c542_` and
//! `leak542_` programs of B-1848, the `bp/` programs of B-1856 and B-1888, the T60 probes, the holder statement `h1`), and its test
//! asserts, with every failing leg listed in one message:
//!
//! - the C of `--emit-c`, built with gcc at `-O0` and at `-O2` with the diff_c.rs flags (`-DRT_FRAME_POISON
//!   -fsanitize=undefined,address -Wall -Werror`) and run with leak detection, has the interpreter's stdout and exit status and no
//!   sanitizer report (`runtime error:`, `AddressSanitizer`, `LeakSanitizer`);
//! - `--run-mir` at `CAIMAN_MIR_OPT=0` and `=1` prints the interpreter's stdout with its exit status (a program of `NOT_LOWERED` must
//!   say `not lowered to MIR yet` instead), and `--mir-stats` reports `verify_errors=0` (not asked of `NOT_LOWERED`);
//! - for a loop program (a `let n = 200;` line), the live blocks of its C (`gcc -O2 -Wall -Werror`, `CAIMAN_STATS=1`) at n=200 and
//!   n=400 equal each other and equal those of its control (`tmp576_ctl_*.cm`: the same prelude and loop, the temporary bound by a
//!   hand-named `let`), which leaves the runtime's baseline of 6 live blocks.
//!
//! Base (before the pass): a wrong value or a use after free from C, a MIR verifier refusal, or live blocks above the control's.
//! Generated files go to `scratch/leak_576/` (git-ignored) and are removed after each leg.
//!
//! T65 fix round 2 (the findings F1 and F2 of the train's ruling 118.36 pre-merge review, docs/plans/MERGE_TRAINS.md): the
//! `tmp576_f1_*` and `tmp576_f2_*` programs pin main's outputs. Each `tmp576_<name>.expected` was written by main's binary (ffecb056, sha256 prefix 880750cd0ced,
//! with main's std) run on the file with no `CAIMAN_TRACE`, never typed by hand: the stdout of an F1 program, the `error:` line of
//! the F2 program. F1: a holder with a `Cell` lent by an earlier operand is read before a later operand's temporary sets the cell,
//! as written. F2: a run-time index error on a temporary names `Vec`, as main does, not the hidden `tmp#N`. `tmp576_f1_04` (ruling
//! 118.51) and `tmp576_f1_06` are `.cm.in`: main's MIR verifier refuses them (R-VAR-4), so they stay out of the corpus walks and their
//! MIR legs may be that refusal.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 3] = ["runtime error:", "AddressSanitizer", "LeakSanitizer"];
/// Programs whose MIR leg says `not lowered to MIR yet` on the base. `b1888_exit_between` was unlocked by B-692 and now runs `--run-mir`.
const NOT_LOWERED: &[&str] = &["ctl_b1888"];

/// What the interpreter prints for a program, and how it exits.
struct Want {
    stdout: String,
    code: Option<i32>,
}

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/leak_576");
    fs::create_dir_all(&dir).expect("create scratch/leak_576");
    dir
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("tmp576_{name}.cm"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect::<String>().replace('\n', "|")
}

fn tool(args: &[&str], envs: &[(&str, &str)], src: &Path) -> Output {
    Command::new(BIN).env("CAIMAN_TRACE", "on").envs(envs.iter().copied()).args(args).arg(src).output().expect("run caiman-proto")
}

fn interpreter(name: &str) -> Want {
    let out = tool(&[], &[], &program(name));
    assert!(out.status.success(), "{name}: the interpreter failed: {}", head(&text(&out.stderr), 300));
    Want { stdout: text(&out.stdout), code: out.status.code() }
}

/// Emits the C of `src` into `scratch/leak_576/<name>_<tag>.c`, builds it with `flags`, and returns the binary path.
fn build(src: &Path, stem: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let dir = scratch();
    let c = dir.join(format!("{stem}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    if !emit.status.success() {
        return Err(format!("--emit-c failed: {}", head(&text(&emit.stderr), 300)));
    }
    let bin = dir.join(stem);
    let cc = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    let _ = fs::remove_file(&c);
    if cc.status.success() { Ok(bin) } else { Err(format!("gcc failed: {}", head(&text(&cc.stderr), 300))) }
}

/// The C of the program under the diff_c.rs sanitizer flags at `opt`, run with leak detection: stdout and exit status of the
/// interpreter's, no report.
fn c_leg(name: &str, opt: &str, want: &Want) -> Result<(), String> {
    let stem = format!("{name}_san{}", opt.trim_start_matches('-'));
    let flags = [opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"];
    let bin = build(&program(name), &stem, &flags)?;
    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_TRACE", "on")
        .env("CAIMAN_STACK_MB", "1024")
        .output()
        .expect("run the program");
    let _ = fs::remove_file(&bin);
    let stderr = text(&out.stderr);
    if let Some(report) = REPORTS.iter().find(|m| stderr.contains(*m)) {
        return Err(format!("C {opt}: sanitizer report `{report}`: {}", head(&stderr, 200)));
    }
    if text(&out.stdout) != want.stdout || out.status.code() != want.code {
        return Err(format!("C {opt}: stdout or exit differs from the interpreter's (exit {:?}): {}", out.status.code(), head(&text(&out.stdout), 120)));
    }
    Ok(())
}

/// `--run-mir` at `mir_opt` prints the interpreter's stdout and exits as it does, or says `not lowered to MIR yet` (`NOT_LOWERED`).
fn mir_leg(name: &str, mir_opt: &str, want: &Want) -> Result<(), String> {
    let out = tool(&["--run-mir"], &[("CAIMAN_MIR_OPT", mir_opt)], &program(name));
    let stderr = text(&out.stderr);
    if NOT_LOWERED.contains(&name) {
        let said = stderr.contains("not lowered to MIR yet");
        return if said { Ok(()) } else { Err(format!("MIR opt {mir_opt}: no `not lowered to MIR yet` message: {}", head(&stderr, 200))) };
    }
    if text(&out.stdout) != want.stdout || out.status.code() != want.code {
        return Err(format!("MIR opt {mir_opt}: exit {:?}, stdout {}; stderr {}", out.status.code(), head(&text(&out.stdout), 80), head(&stderr, 160)));
    }
    Ok(())
}

/// `--mir-stats` reports `verify_errors=0`.
fn verify_leg(name: &str) -> Result<(), String> {
    if NOT_LOWERED.contains(&name) {
        return Ok(());
    }
    let out = tool(&["--mir-stats"], &[], &program(name));
    let stdout = text(&out.stdout);
    let errors = stdout.split("verify_errors=").nth(1).and_then(|r| r.split(' ').next()).unwrap_or("none").trim().to_string();
    if errors == "0" { Ok(()) } else { Err(format!("--mir-stats: verify_errors={errors}: {}", head(&text(&out.stderr), 120))) }
}

/// The live blocks at exit of the C of the program at `src` with its loop count set to `n` (`gcc -O2 -Wall -Werror`, `CAIMAN_STATS=1`).
fn live(src: &Path, name: &str, n: u32) -> Result<u64, String> {
    let body = fs::read_to_string(src).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{} has no `{COUNT_LINE}` line to set the count", src.display());
    let prog = scratch().join(format!("{name}_{n}.cm"));
    fs::write(&prog, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let bin = build(&prog, &format!("{name}_{n}"), &["-O2", "-Wall", "-Werror"]);
    let _ = fs::remove_file(&prog);
    let out = Command::new(bin?.as_path()).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(scratch().join(format!("{name}_{n}")));
    let stderr = text(&out.stderr);
    if !out.status.success() {
        return Err(format!("{name} at n={n}: exit {:?}: {}", out.status.code(), head(&stderr, 200)));
    }
    let line = stderr.lines().find(|l| l.starts_with("stats:")).ok_or_else(|| format!("{name} at n={n}: no stats line"))?;
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).and_then(|v| v.parse().ok()).ok_or_else(|| format!("{name} at n={n}: no live count"))
}

/// The live blocks of `name` at n=200 and n=400 equal each other and the control's.
fn live_leg(name: &str, control: &str) -> Result<(), String> {
    let (small, large) = (live(&program(name), name, 200)?, live(&program(name), name, 400)?);
    let (ctl_small, ctl_large) = (live(&program(control), &format!("{name}__{control}"), 200)?, live(&program(control), &format!("{name}__{control}"), 400)?);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    if small != large || (small, large) != (ctl_small, ctl_large) {
        return Err(format!("live blocks n=200: {small}, n=400: {large}; control {control}: {ctl_small} and {ctl_large}"));
    }
    Ok(())
}

/// All legs of one program; a loop program (a `let n = 200;` line) names its control. Every failing leg is in the message.
fn legs(name: &str, control: Option<&str>) {
    let is_loop = fs::read_to_string(program(name)).expect("read the program").contains(COUNT_LINE);
    assert_eq!(is_loop, control.is_some(), "{name}: a loop program names its control, and only a loop program does");
    let want = interpreter(name);
    let mut bad: Vec<String> = Vec::new();
    for opt in ["-O0", "-O2"] {
        bad.extend(c_leg(name, opt, &want).err());
    }
    for mir_opt in ["0", "1"] {
        bad.extend(mir_leg(name, mir_opt, &want).err());
    }
    bad.extend(verify_leg(name).err());
    if let Some(ctl) = control {
        bad.extend(live_leg(name, ctl).err());
    }
    assert!(bad.is_empty(), "{name}: {} failing leg(s):\n  {}", bad.len(), bad.join("\n  "));
}

/// Main's output of a fix round 2 program (`tests/programs/tmp576_<name>.expected`, written by main's binary).
fn main_output(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("tmp576_{name}.expected"));
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The compiler on `src` as main's outputs were recorded: no `CAIMAN_TRACE`, and the pass in its default mode (on).
fn plain(args: &[&str], envs: &[(&str, &str)], src: &Path) -> Output {
    Command::new(BIN).env_remove("CAIMAN_TRACE").env_remove("CAIMAN_TEMPS").envs(envs.iter().copied()).args(args).arg(src).output().expect("run caiman-proto")
}

/// The C of `src` built with the diff_c.rs sanitizer flags at `opt` and run with leak detection and no `CAIMAN_TRACE`; a sanitizer
/// report is an error.
fn c_plain(src: &Path, stem: &str, opt: &str) -> Result<Output, String> {
    let flags = [opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"];
    let bin = build(src, &format!("{stem}_plain{}", opt.trim_start_matches('-')), &flags)?;
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env_remove("CAIMAN_TRACE").env("CAIMAN_STACK_MB", "1024").output().expect("run the program");
    let _ = fs::remove_file(&bin);
    let stderr = text(&out.stderr);
    match REPORTS.iter().find(|m| stderr.contains(*m)) {
        Some(report) => Err(format!("C {opt}: sanitizer report `{report}`: {}", head(&stderr, 200))),
        None => Ok(out),
    }
}

/// Review F1: the interpreter prints main's output, exits 0, and every leg of `legs` agrees with it (C at -O0 and -O2, `--run-mir`
/// at both levels, verify_errors=0).
fn main_order_legs(name: &str) {
    let out = plain(&[], &[], &program(name));
    assert!(out.status.success(), "{name}: the interpreter failed: {}", head(&text(&out.stderr), 300));
    assert_eq!(text(&out.stdout), main_output(name), "{name}: the interpreter's stdout is not main's");
    legs(name, None);
}

#[test]
fn f1_cell_set_in_a_later_temporary_reads_the_holder_first() {
    main_order_legs("f1_01_cell_set_in_later_temp");
}

#[test]
fn f1_cell_set_in_five_forms_of_a_later_temporary_keeps_main_order() {
    main_order_legs("f1_02_cell_set_forms");
    // B-2292: passing an arena-allocated Cell holder by value (`rdo(k, ...)`) escapes arena memory and must be rejected with E0202.
    let probe = scratch().join("tmp576_f1_02_rdo_e0202.cm");
    fs::write(
        &probe,
        "unique type W { b: Bytes, c: Int }\n\
unique type R { buf: Bytes, k: Int, w: W }\n\
fn mk(n: Int): R { R { buf: bytes_new(n % 7 + 1), k: n, w: W { b: bytes_new(n % 5 + 2), c: n * 2 } } }\n\
struct K { c: Cell[Int], t: Int }\n\
fn rdo(a: K, b: borrow Bytes): Int { a.c.get() * 10 + bytes_len(b) }\n\
pub fn main() {\n\
    arena a {\n\
        let k = K.new_in(a, c: 1, t: 2);\n\
        print(rdo(k, { k.c.set(4); mk(6) }.buf));\n\
    }\n\
}\n",
    )
    .expect("write rdo E0202 probe");
    for args in [&[][..], &["--emit-c"][..], &["--run-mir"][..]] {
        let out = plain(args, &[], &probe);
        assert_ne!(out.status.code(), Some(0), "rdo(k, ...) must fail with E0202 ({args:?})");
        assert!(text(&out.stderr).contains("error[E0202]"), "expected E0202 ({args:?}), got: {}", text(&out.stderr));
    }
    let _ = fs::remove_file(&probe);
}

#[test]
fn f1_cell_set_in_a_later_temporary_in_a_loop_and_a_match_arm_keeps_main_order() {
    main_order_legs("f1_03_cell_set_in_a_loop");
}

/// Review F1, borrow-parameter holders (`.cm.in`, outside the corpus walks, ruling 118.51): check 2 restores `f` and `g` as written
/// (E0118), and main's MIR verifier refuses the program as written (R-VAR-4), so its MIR legs may be that refusal.
#[test]
fn f1_cell_set_through_borrow_parameter_holders_keeps_main_order() {
    main_order_legs_in("f1_04_cell_set_through_borrow_params");
}

#[test]
fn f1_cell_holder_with_a_middle_set_and_in_out_lends_keeps_main_order() {
    main_order_legs("f1_05_cell_holder_lends");
}

/// Review F1 for a program kept as `.cm.in` (outside the corpus walks): the interpreter and C at -O0 and -O2 print main's output with
/// no sanitizer report, and `--run-mir` at both levels prints it too or is main's own verifier refusal (exit 3, R-VAR-4).
fn main_order_legs_in(name: &str) {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("tmp576_{name}.cm.in"));
    let prog = scratch().join(format!("tmp576_{name}.cm"));
    fs::copy(&src, &prog).expect("copy the program");
    let want = main_output(name);
    let mut bad: Vec<String> = Vec::new();
    let out = plain(&[], &[], &prog);
    if !out.status.success() || text(&out.stdout) != want {
        bad.push(format!("interpreter: exit {:?}, stdout {}", out.status.code(), head(&text(&out.stdout), 80)));
    }
    for opt in ["-O0", "-O2"] {
        match c_plain(&prog, name, opt) {
            Ok(o) if o.status.success() && text(&o.stdout) == want => {}
            Ok(o) => bad.push(format!("C {opt}: exit {:?}, stdout {}", o.status.code(), head(&text(&o.stdout), 80))),
            Err(e) => bad.push(e),
        }
    }
    for mir_opt in ["0", "1"] {
        let o = plain(&["--run-mir"], &[("CAIMAN_MIR_OPT", mir_opt)], &prog);
        let stderr = text(&o.stderr);
        let refused = o.status.code() == Some(3) && stderr.contains("mir verify:") && stderr.contains("(R-VAR-4)");
        if !refused && !(o.status.success() && text(&o.stdout) == want) {
            bad.push(format!("MIR opt {mir_opt}: exit {:?}, stdout {}; stderr {}", o.status.code(), head(&text(&o.stdout), 80), head(&stderr, 160)));
        }
    }
    let _ = fs::remove_file(&prog);
    assert!(bad.is_empty(), "{name}: {} failing leg(s):\n  {}", bad.len(), bad.join("\n  "));
}

/// Review F1, the unique holder (`.cm.in`, outside the corpus walks).
#[test]
fn f1_unique_cell_holder_keeps_main_order() {
    main_order_legs_in("f1_06_unique_cell_holder");
}

/// Review F2: a run-time index error on a temporary prints main's `error:` line (`` `Vec` has N element(s) ``, never the hidden name),
/// from the interpreter and from C at -O0 and -O2, with the interpreter's stdout and exit status.
#[test]
fn f2_index_error_on_a_temporary_names_the_type_as_main_does() {
    let name = "f2_index_error_on_a_temporary";
    let want = main_output(name);
    let errors = |o: &Output| text(&o.stderr).lines().filter(|l| l.starts_with("error:")).map(|l| format!("{l}\n")).collect::<String>();
    let mut bad: Vec<String> = Vec::new();
    let interp = plain(&[], &[], &program(name));
    if interp.status.success() || errors(&interp) != want {
        bad.push(format!("interpreter: exit {:?}, error lines {}", interp.status.code(), head(&errors(&interp), 160)));
    }
    for opt in ["-O0", "-O2"] {
        match c_plain(&program(name), name, opt) {
            Ok(o) if o.status.code() == interp.status.code() && o.stdout == interp.stdout && errors(&o) == want => {}
            Ok(o) => bad.push(format!("C {opt}: exit {:?}, stdout {}, error lines {}", o.status.code(), head(&text(&o.stdout), 80), head(&errors(&o), 160))),
            Err(e) => bad.push(e),
        }
    }
    assert!(bad.is_empty(), "{name}: {} failing leg(s):\n  {}", bad.len(), bad.join("\n  "));
}

#[test]
fn question_mark_field_copy_over_a_local_name() {
    legs("c542_01_local_name", None);
}

#[test]
fn question_mark_field_copy_of_a_block_call_result() {
    legs("c542_02_block", None);
}

#[test]
fn question_mark_field_copy_of_an_if_of_call_results() {
    legs("c542_03_if", None);
}

#[test]
fn question_mark_field_copy_of_a_match_of_call_results() {
    legs("c542_04_match", None);
}

#[test]
fn question_mark_field_copy_of_a_block_with_a_local() {
    legs("c542_05_block_with_local", None);
}

#[test]
fn question_mark_field_copy_of_a_parameter() {
    legs("c542_06_parameter", None);
}

#[test]
fn question_mark_field_of_field_copy_over_a_local_name() {
    legs("c542_07_field_of_field", None);
}

#[test]
fn question_mark_field_chain_of_two_copies() {
    legs("c542_08_chain_of_copies", None);
}

#[test]
fn question_mark_field_copy_read_without_its_source() {
    legs("c542_09_copy_only_read", None);
}

#[test]
fn question_mark_field_copy_of_a_record_with_two_owned_fields() {
    legs("c542_10_two_owned_fields", None);
}

#[test]
fn question_mark_field_copy_over_a_counted_node_local() {
    legs("c542_11_node_local", None);
}

#[test]
fn question_mark_field_copy_of_a_counted_node_block() {
    legs("c542_12_node_block", None);
}

#[test]
fn loop_question_mark_field_copy_over_a_local_name() {
    legs("leak542_01_local_copy_loop", Some("ctl_leak542"));
}

#[test]
fn loop_question_mark_field_copy_of_a_block_call_result() {
    legs("leak542_02_block_copy_loop", Some("ctl_leak542"));
}

#[test]
fn loop_question_mark_field_copy_with_a_continue_between() {
    legs("leak542_03_continue_loop", Some("ctl_leak542"));
}

#[test]
fn loop_question_mark_field_copy_of_a_record_with_two_owned_fields() {
    legs("leak542_04_two_owned_fields_loop", Some("ctl_leak542"));
}

#[test]
fn loop_question_mark_field_copy_over_a_counted_node_local() {
    legs("leak542_05_node_copy_loop", Some("ctl_leak542"));
}

#[test]
fn loop_join_field_of_a_spawned_worker() {
    legs("b1856_join_field", Some("ctl_b1856"));
}

#[test]
fn loop_question_mark_exit_between_a_temporary_field_and_its_call() {
    legs("b1888_exit_between", Some("ctl_b1888"));
}

#[test]
fn loop_holder_field_as_a_borrow_argument() {
    legs("t30_holder_borrow_arg", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_field_in_a_direct_comparison() {
    legs("t31_holder_direct_compare", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_field_taken_by_a_let_then_copied() {
    legs("t32_holder_let_take_then_copy", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_node_field_taken_by_a_let() {
    legs("t35_holder_let_node_field", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_field_taken_then_early_return() {
    legs("t39_holder_take_then_early_return", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_try_after_a_field_read() {
    legs("t41_holder_try_after_read", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_try_root() {
    legs("t43_holder_try_root", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_field_reads_over_value_roots() {
    legs("t44_holder_value_roots", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_field_reads_across_yield_points() {
    legs("t49_holder_riverflow_reads", Some("ctl_t60_spawn"));
}

#[test]
fn loop_holder_three_tag_tests_in_one_condition() {
    legs("t50_holder_three_tag_tests", Some("ctl_t60_holder"));
}

#[test]
fn loop_holder_field_reads_in_the_arguments_of_a_tail_call() {
    legs("t56_holder_tail_call_arg", Some("ctl_t60_holder"));
}

#[test]
fn loop_node_tag_test_with_a_return_in_the_body() {
    legs("u04_node_tag_test_body_return", Some("ctl_t60_node"));
}

#[test]
fn loop_holder_tag_test_then_field_reads_in_one_statement() {
    legs("u07_holder_tag_then_field_same_stmt", Some("ctl_t60_holder"));
}

#[test]
fn loop_discard_of_a_holder_field() {
    legs("h1_holder_discard_loop", Some("ctl_h1"));
}

#[test]
fn b546_temporary_field_and_index_reads_are_flat() {
    let src = r#"
enum Err0 { Bad }
impl Error for Err0 { code: "E0", retryable: false, personal: false }
fn peek(c: borrow Bytes): Int { bytes_len(c) }
fn len_of(b: borrow Bytes): Int { bytes_len(b) }
unique type Inner { b: Bytes }
unique type Q { k: Int, b: Bytes, c: Bytes, in_r: Inner, v: Vec[Int], vs: Vec[Str] }
fn mkq(i: Int): Q {
    Q { k: i, b: bytes_new(8), c: bytes_new(8), in_r: Inner { b: bytes_new(6) }, v: [i, i + 1], vs: [int_str(i), int_str(i + 1)] }
}
unique type R { k: Int, b: Bytes }
fn mk_r(i: Int): R { R { k: i, b: bytes_new(8) } }
fn mk(i: Int, bad: Bool): Result[Err0, R] {
    if bad { Err(Err0::Bad) } else { Ok(R { k: i, b: bytes_new(8) }) }
}
fn step(i: Int): Result[Err0, Int] { Ok(mk(i, i % 2 == 1)?.k) }
pub fn main() {
    let n = 200;
    var i = 0;
    var s = 0;
    while i < n {
        s = s + mkq(5).k + peek(mkq(i).c) + peek(mkq(i).in_r.b);
        s = s + mkq(i).v[1] + len(mkq(i).vs[1]) + len_of(mk_r(5).b);
        s = s + match step(i) { Ok(v) => v, Err(_) => 0 };
        i = i + 1;
    }
    print(s);
}
"#;
    let dir = scratch();
    let prog = dir.join("b546_probe_src.cm");
    fs::write(&prog, src).expect("write");
    let small = live(&prog, "b546_probe", 200).expect("live 200");
    let large = live(&prog, "b546_probe", 400).expect("live 400");
    eprintln!("b546_probe: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b546_probe: expected flat 6/6 live, got ({small}, {large})");

    let want = tool(&[], &[], &prog);
    assert!(want.status.success(), "interp failed: {}", head(&text(&want.stderr), 300));
    for opt in ["-O0", "-O2"] {
        let stem = format!("b546_san_{}", opt.trim_start_matches('-'));
        let bin = build(&prog, &stem, &[opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"]).expect("build san");
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = text(&out.stderr);
        assert!(out.status.success() && !REPORTS.iter().any(|m| stderr.contains(*m)), "b546 {opt}: {}", head(&stderr, 300));
        assert_eq!(text(&out.stdout), text(&want.stdout));
    }
    let _ = fs::remove_file(&prog);
}

#[test]
fn b1579_diverging_call_arg_and_dead_tail_after_return() {
    let dir = scratch();
    let f1 = dir.join("b1579_a.bin");
    let f2 = dir.join("b1579_b.bin");
    let src = format!(
        r#"
fn test_append(): Result[IoError, Int] with Disk {{
    let b = bytes_new(4);
    with h = file_create("{}")? {{
        with x = file_create("{}")? {{
            file_append(h, b, 0, {{ discard x.close(); return Ok(9); }})?
        }}
    }}
    Ok(0)
}}
fn dead_after_ret(k: Int): Bytes {{
    let b = bytes_new(4);
    if k == 0 {{ b }} else {{ return bytes_new(7); print(1); }}
}}
unique type R {{ buf: Bytes }}
fn mk(i: Int): R {{ R {{ buf: bytes_new(8) }} }}
fn tw(b: borrow Bytes, k: Int): Int {{ bytes_len(b) + k }}
fn test_diverge_ops(c: Bool): Int {{
    let a = if c {{ return 11; }} else {{ return 22; }};
    a + 1
}}
pub fn main() with Disk {{
    let n = 200;
    var i = 0;
    var s = 0;
    while i < n {{
        let c = i % 2 == 0;
        i = i + 1;
        let x = tw(mk(i).buf, if c {{ continue; }} else {{ 1 }});
        s = s + x;
    }}
    let r = match test_append() {{ Ok(v) => v, Err(_) => -1 }};
    print(r, bytes_len(dead_after_ret(0)), bytes_len(dead_after_ret(1)), s, test_diverge_ops(true), test_diverge_ops(false));
}}
"#,
        f1.display(),
        f2.display()
    );
    let prog = dir.join("b1579_probe_src.cm");
    fs::write(&prog, src).expect("write");
    let small = live(&prog, "b1579_probe", 200).expect("live 200");
    let large = live(&prog, "b1579_probe", 400).expect("live 400");
    eprintln!("b1579_probe: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b1579_probe: expected flat 6/6 live, got ({small}, {large})");

    let want = tool(&[], &[], &prog);
    assert!(want.status.success(), "interp failed: {}", head(&text(&want.stderr), 300));
    for opt in ["-O0", "-O2"] {
        let stem = format!("b1579_san_{}", opt.trim_start_matches('-'));
        let bin = build(&prog, &stem, &[opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"]).expect("build san");
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = text(&out.stderr);
        assert!(out.status.success() && !REPORTS.iter().any(|m| stderr.contains(*m)), "b1579 {opt}: {}", head(&stderr, 300));
        assert_eq!(text(&out.stdout), text(&want.stdout));
    }
    let _ = fs::remove_file(&prog);
    let _ = fs::remove_file(&f1);
    let _ = fs::remove_file(&f2);
}

#[test]
fn b2060_continue_and_break_in_call_operands_and_let() {
    let dir = scratch();
    let src = r#"
unique type R { buf: Bytes }
fn mk(i: Int): R { R { buf: bytes_new(8) } }
fn tw(b: borrow Bytes, k: Int): Int { bytes_len(b) + k }
fn tw2(a: Int, b: Int): Int { a * 10 + b }
pub fn main() {
    let n = 200;
    var i = 0;
    var s1 = 0;
    while i < n {
        i = i + 1;
        let x = if i % 2 == 0 { continue; } else { 1 };
        s1 = s1 + x + tw2(if i % 3 == 0 { continue; } else { 2 }, i);
    }
    var j = 0;
    var s2 = 0;
    while j < n {
        j = j + 1;
        s2 = s2 + tw(if j % 2 == 0 { continue; } else { mk(j).buf }, 1);
    }
    var k = 0;
    var s3 = 0;
    while k < n {
        k = k + 1;
        let y = tw(mk(if k % 3 == 0 { continue; } else { k }).buf, 2);
        let z = tw(mk(k).buf, if k > 100 { break; } else { 3 });
        s3 = s3 + y + z;
    }
    print(s1, s2, s3);
}
"#;
    let prog = dir.join("b2060_probe_src.cm");
    fs::write(&prog, src).expect("write");
    let small = live(&prog, "b2060_probe", 200).expect("live 200");
    let large = live(&prog, "b2060_probe", 400).expect("live 400");
    eprintln!("b2060_probe: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b2060_probe: expected flat 6/6 live, got ({small}, {large})");

    let want = tool(&[], &[], &prog);
    assert!(want.status.success(), "interp failed: {}", head(&text(&want.stderr), 300));
    for opt in ["-O0", "-O2"] {
        let stem = format!("b2060_san_{}", opt.trim_start_matches('-'));
        let bin = build(&prog, &stem, &[opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"]).expect("build san");
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = text(&out.stderr);
        assert!(out.status.success() && !REPORTS.iter().any(|m| stderr.contains(*m)), "b2060 {opt}: {}", head(&stderr, 300));
        assert_eq!(text(&out.stdout), text(&want.stdout));
    }
    let _ = fs::remove_file(&prog);

    // Also verify `--run-mir` parity on the m08/d03 forms (which pass MIR verification cleanly).
    let mir_src = r#"
unique type R { buf: Bytes }
fn mk(i: Int): R { R { buf: bytes_new(8) } }
fn tw(a: Int, b: borrow Bytes): Int { a + bytes_len(b) }
fn tw2(a: Int, b: Int): Int { a * 10 + b }
pub fn main() {
    var i = 0;
    var s1 = 0;
    while i < 10 {
        i = i + 1;
        let x = if i % 2 == 0 { continue; } else { 1 };
        s1 = s1 + x + tw2(if i % 3 == 0 { continue; } else { 2 }, i) + tw(if i % 5 == 0 { continue; } else { 3 }, mk(i).buf);
    }
    print(s1);
}
"#;
    let mir_prog = dir.join("b2060_mir_src.cm");
    fs::write(&mir_prog, mir_src).expect("write");
    let mi = tool(&[], &[], &mir_prog);
    assert!(mi.status.success());
    let mr = tool(&["--run-mir"], &[], &mir_prog);
    assert!(mr.status.success(), "run-mir failed: {}", head(&text(&mr.stderr), 300));
    assert_eq!(text(&mr.stdout), text(&mi.stdout));
    let _ = fs::remove_file(&mir_prog);
}

#[test]
fn b1754_dyn_match_and_call_inside_index_assign() {
    let dir = scratch();
    let src = r#"
sealed trait Shape {
    fn area(borrow self): Int;
}
struct Sq { n: Int }
struct Ci { r: Int }
impl Shape for Sq { fn area(borrow self): Int { self.n * self.n } }
impl Shape for Ci { fn area(borrow self): Int { self.r * 3 } }
fn area_of(s: dyn Shape): Int { s.area() }
fn id[T](x: T): T { x }
enum E { Bad }
impl Error for E { code: "E", retryable: false, personal: false }
pub fn main() {
    var v = [0, 0, 0];
    let y: dyn Shape = Sq { n: 3 };
    let z: dyn Shape = Ci { r: 5 };
    v[0] = 1 + match y { Shape::Sq(s) => s.n, Shape::Ci(c) => c.r };
    v[1] = 1 + area_of(Sq { n: 3 });
    v[if z is Shape::Ci(c) { 2 } else { 0 }] = id(1) + area_of(Ci { r: 5 });
    let o = None;
    let r = match o {
        x => match x {
            Some(c) => c + 1,
            None => 0,
        },
    };
    let e = Err(E::Bad);
    let r2 = match e {
        x => match x {
            Ok(w) => w + 1,
            Err(_) => 2,
        },
    };
    print(v[0], v[1], v[2], r, r2);
}
"#;
    let prog = dir.join("b1754_probe_src.cm");
    fs::write(&prog, src).expect("write");
    let want = tool(&[], &[], &prog);
    assert!(want.status.success(), "interp failed: {}", head(&text(&want.stderr), 300));
    for opt in ["-O0", "-O2"] {
        let stem = format!("b1754_san_{}", opt.trim_start_matches('-'));
        let bin = build(&prog, &stem, &[opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"]).expect("build san");
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = text(&out.stderr);
        assert!(out.status.success() && !REPORTS.iter().any(|m| stderr.contains(*m)), "b1754 {opt}: {}", head(&stderr, 300));
        assert_eq!(text(&out.stdout), text(&want.stdout));
    }
    let _ = fs::remove_file(&prog);
}

#[test]
fn b1758_whole_option_and_result_binders_on_late_types() {
    let dir = scratch();
    let src = r#"
enum E { Bad }
impl Error for E { code: "E", retryable: false, personal: false }
pub fn main() {
    let n = 200;
    var o = None;
    let a = match o {
        x => match x {
            Some(c) => c + 1,
            None => 0,
        },
    };
    o = Some(7);
    let b = match o {
        x => {
            let y = x;
            match y {
                Some(c) => c + 1,
                None => 0,
            }
        },
    };
    var r = Err(E::Bad);
    let c = match r {
        x => match x {
            Ok(v) => v + 2,
            Err(_) => 3,
        },
    };
    r = Ok(10);
    let d = match r {
        x => match x {
            Ok(v) => v + 2,
            Err(_) => 3,
        },
    };
    var i = 0;
    var ssum = 0;
    while i < n {
        var s = None;
        s = Some(int_str(i));
        ssum = ssum + match s {
            x => match x {
                Some(t) => len(t),
                None => 0,
            },
        };
        i = i + 1;
    }
    print(a, b, c, d, ssum);
}
"#;
    let prog = dir.join("b1758_probe_src.cm");
    fs::write(&prog, src).expect("write");
    let small = live(&prog, "b1758_probe", 200).expect("live 200");
    let large = live(&prog, "b1758_probe", 400).expect("live 400");
    eprintln!("b1758_probe: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b1758_probe: expected flat 6/6 live, got ({small}, {large})");

    let want = tool(&[], &[], &prog);
    assert!(want.status.success(), "interp failed: {}", head(&text(&want.stderr), 300));
    let mir = tool(&["--run-mir"], &[], &prog);
    assert!(mir.status.success(), "run-mir failed: {}", head(&text(&mir.stderr), 300));
    assert_eq!(text(&mir.stdout), text(&want.stdout));

    for opt in ["-O0", "-O2"] {
        let stem = format!("b1758_san_{}", opt.trim_start_matches('-'));
        let bin = build(&prog, &stem, &[opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"]).expect("build san");
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = text(&out.stderr);
        assert!(out.status.success() && !REPORTS.iter().any(|m| stderr.contains(*m)), "b1758 {opt}: {}", head(&stderr, 300));
        assert_eq!(text(&out.stdout), text(&want.stdout));
    }
    let _ = fs::remove_file(&prog);
}

#[test]
fn b1878_split_c_exit_code_builds_with_wall_werror_at_o0() {
    let dir = scratch();
    let progs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let cases = [
        "c528_08_exit_code_after_free.cm",
        "c528_10_exit_from_worker_channel_live.cm",
        "c528_11_exit_from_worker_no_channel.cm",
    ];
    for file in cases {
        let src = progs_dir.join(file);
        let interp = tool(&[], &[], &src);
        let out_dir = dir.join(format!("b1878_{}", file.trim_end_matches(".cm")));
        let _ = fs::remove_dir_all(&out_dir);
        fs::create_dir_all(&out_dir).expect("mkdir out_dir");
        let em = Command::new(BIN)
            .env("CAIMAN_TRACE", "on")
            .arg("--emit-c-split")
            .arg(&src)
            .arg("--out-dir")
            .arg(&out_dir)
            .arg("--chunk-fns")
            .arg("1")
            .output()
            .expect("run --emit-c-split");
        assert!(em.status.success(), "{file} --emit-c-split failed: {}", text(&em.stderr));

        let mut objs = Vec::new();
        let mut saw_step = false;
        let mut step_returns = false;
        for entry in fs::read_dir(&out_dir).expect("read out_dir") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("c") {
                continue;
            }
            let body = fs::read_to_string(&path).expect("read chunk");
            if body.contains("_step(rt_fhdr* hh) {") {
                saw_step = true;
                if body.contains("return RT_RET;") {
                    step_returns = true;
                }
            }
            let obj = path.with_extension("o");
            let cc = Command::new("gcc")
                .args(["-O0", "-Wall", "-Werror", "-Werror=return-type", "-c"])
                .arg(&path)
                .arg("-o")
                .arg(&obj)
                .output()
                .expect("run gcc -c");
            assert!(cc.status.success(), "{file} gcc -O0 -c {} failed: {}", path.display(), text(&cc.stderr));
            objs.push(obj);
        }
        assert!(saw_step && step_returns, "{file}: expected _step function with return RT_RET");

        let bin = out_dir.join("prog");
        let link = Command::new("gcc").arg("-O0").args(&objs).args(["-o"]).arg(&bin).arg("-lm").output().expect("link");
        assert!(link.status.success(), "{file} link failed: {}", text(&link.stderr));
        let run = Command::new(&bin).env("CAIMAN_TRACE", "on").output().expect("run");
        assert_eq!(run.status.code(), interp.status.code(), "{file} exit mismatch");
        assert_eq!(text(&run.stdout), text(&interp.stdout), "{file} stdout mismatch");
        let _ = fs::remove_dir_all(&out_dir);
    }

    // Also verify a plain non-SM helper function ending in exit(code) under --emit-c-split --chunk-fns 1.
    let helper_src = dir.join("b1878_helper.cm");
    fs::write(&helper_src, "fn die(c: Int): Int { exit(c) }\npub fn main() { print(die(4)); }\n").expect("write");
    let out_dir = dir.join("b1878_helper_split");
    let _ = fs::remove_dir_all(&out_dir);
    fs::create_dir_all(&out_dir).expect("mkdir");
    let em = Command::new(BIN)
        .args(["--emit-c-split"])
        .arg(&helper_src)
        .args(["--out-dir"])
        .arg(&out_dir)
        .args(["--chunk-fns", "1"])
        .output()
        .expect("emit helper");
    assert!(em.status.success(), "helper emit failed: {}", text(&em.stderr));
    let mut objs = Vec::new();
    for entry in fs::read_dir(&out_dir).expect("read out_dir") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("c") {
            continue;
        }
        let obj = path.with_extension("o");
        let cc = Command::new("gcc")
            .args(["-O0", "-Wall", "-Werror", "-Werror=return-type", "-c"])
            .arg(&path)
            .arg("-o")
            .arg(&obj)
            .output()
            .expect("gcc -c");
        assert!(cc.status.success(), "helper gcc -O0 -c {} failed: {}", path.display(), text(&cc.stderr));
        objs.push(obj);
    }
    let bin = out_dir.join("prog");
    let link = Command::new("gcc").arg("-O0").args(&objs).args(["-o"]).arg(&bin).arg("-lm").output().expect("link");
    assert!(link.status.success(), "helper link failed");
    let run = Command::new(&bin).output().expect("run");
    assert_eq!(run.status.code(), Some(4));
    let _ = fs::remove_dir_all(&out_dir);
    let _ = fs::remove_file(&helper_src);
}

#[test]
fn b2047_recursive_resource_type_unwinds_and_closes_flat() {
    let dir = scratch();
    let src = r#"
enum Err0 { Bad }
impl Error for Err0 { code: "E0", retryable: false, personal: false }
resource type RR closes Err0 {
    fd: Int,
    next: Option[RR],
    on_unwind(self) {
        let RR { fd, next } = self;
        print("uwrr", fd);
        match next {
            Some(n) => { discard n.close(); },
            None => {},
        }
    }
}
fn close_opt(o: Option[RR]) {
    match o {
        Some(r) => { discard r.close(); },
        None => {},
    }
}
fn worker_five(): Int with Suspend {
    let a = RR { fd: 1, next: None };
    let b = RR { fd: 2, next: Some(a) };
    let c = RR { fd: 3, next: None };
    let d: Option[RR] = Some(RR { fd: 4, next: None });
    let e: Result[Err0, RR] = Ok(RR { fd: 5, next: None });
    let f = RR { fd: 6, next: None };
    let g = RR { fd: 7, next: Some(f) };
    yield();
    discard b.close();
    discard c.close();
    close_opt(d);
    match e { Ok(x) => { discard x.close(); }, Err(_) => {} }
    discard g.close();
    0
}
fn worker_arg(r: RR): Int with Suspend {
    yield();
    discard r.close();
    0
}
fn worker_with(): Result[Err0, Int] with Suspend {
    with r = RR { fd: 88, next: None } {
        yield();
        discard r.close();
    }
    Ok(0)
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    let h = spawn worker_five();
    yield();
    cancel(h);
    var y = 0;
    while y < 6 {
        yield();
        y = y + 1;
    }

    let h2 = spawn worker_arg(RR { fd: 99, next: None });
    cancel(h2);
    yield();
    yield();

    let h3 = spawn worker_with();
    yield();
    cancel(h3);
    yield();
    yield();

    var i = 0;
    while i < n {
        let r = RR { fd: i, next: None };
        let chain = RR { fd: i + 1, next: Some(r) };
        let o: Option[RR] = Some(chain);
        close_opt(o);
        i = i + 1;
    }
    print("done", 5);
}
"#;
    let prog = dir.join("b2047_probe_src.cm");
    fs::write(&prog, src).expect("write");
    let small = live(&prog, "b2047_probe", 200).expect("live 200");
    let large = live(&prog, "b2047_probe", 400).expect("live 400");
    eprintln!("b2047_probe: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "b2047_probe: expected flat live blocks, got ({small}, {large})");
    assert!(small <= 7, "b2047_probe: expected baseline live <= 7, got {small}");

    let want = tool(&[], &[], &prog);
    assert!(want.status.success(), "interp failed: {}", head(&text(&want.stderr), 300));
    for opt in ["-O0", "-O2"] {
        let stem = format!("b2047_san_{}", opt.trim_start_matches('-'));
        let bin = build(&prog, &stem, &[opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"]).expect("build san");
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().expect("run");
        let _ = fs::remove_file(&bin);
        let stderr = text(&out.stderr);
        assert!(out.status.success() && !REPORTS.iter().any(|m| stderr.contains(*m)), "b2047 {opt}: {}", head(&stderr, 300));
        assert_eq!(text(&out.stdout), text(&want.stdout));
    }
    let _ = fs::remove_file(&prog);
}

