//! Lane 527 (B-1837, B-1838; 498x FINDINGS 1 and 2, 512x FINDING 2): the MIR lowering read a by-value operand that names a local after a
//! later operand of the same operation had written it, and MIR-O1 kept the facts of a local across a `take_var` of it.
//!
//! `late_` tests: each program of `tests/mir_late_527/late_*.cm` prints the interpreter's stdout and exit status in six engines: the
//! interpreter, `--run-mir` at `CAIMAN_MIR_OPT=0` and `1`, the AST C (`--run-c`) and the MIR C (`--run-c --from-mir`) at both levels, the
//! two C engines built with `-O0` and with `-O2`, both with ASan and UBSan, leak detection on, no report. The forms the MIR C refuses
//! (a `Str` join, a `var Str`, `new_in`) assert the refusal (exit 2, the names) and run the other four engines. With `CAIMAN_OPS=1` the
//! interpreter and `--run-mir` at both levels write the same output. The loops run at n=200 and n=400 with live blocks (gcc -O2,
//! CAIMAN_TRACE=on, CAIMAN_STATS=1) equal at the two sizes.
//! `pin_` tests: the forms that agree on the base keep their bytes and their `--emit-mir` text (an FNV-1a hash of the base's text).
//! `opt_` tests: a `take_var` is a definition of its local for MIR-O1; the programs run in the six engines, and the three whose C ran past
//! a removed overflow check print the interpreter's error.
//!
//! Generated files go to `scratch/mir_late_527/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O0: &str = "-O0 -g -fsanitize=address,undefined -fno-sanitize-recover=all";
const O2: &str = "-O2 -g -fsanitize=address,undefined -fno-sanitize-recover=all";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];
const COUNT_LINE: &str = "let n = 200;";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_late_527").join(format!("{name}.cm"))
}

fn scratch() -> PathBuf {
    let dir = root().join("scratch/mir_late_527");
    fs::create_dir_all(&dir).expect("create scratch/mir_late_527");
    dir
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Engine {
    Ast,
    Mir(u8),
    C(&'static str),
    CMir(u8, &'static str),
}

fn command(file: &Path, engine: Engine) -> Command {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_CFLAGS").env("ASAN_OPTIONS", "detect_leaks=1");
    c.env("CAIMAN_STD_ROOT", root().join("std"));
    match engine {
        Engine::Ast => {}
        Engine::Mir(m) => {
            c.arg("--run-mir").env("CAIMAN_MIR_OPT", m.to_string());
        }
        Engine::C(flags) => {
            c.arg("--run-c").env("CAIMAN_CFLAGS", flags);
        }
        Engine::CMir(m, flags) => {
            c.arg("--run-c").arg("--from-mir").env("CAIMAN_MIR_OPT", m.to_string()).env("CAIMAN_CFLAGS", flags);
        }
    }
    c.arg(file);
    c
}

fn run(file: &Path, engine: Engine) -> Output {
    command(file, engine).output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn six() -> Vec<Engine> {
    let mut v = vec![Engine::Ast, Engine::Mir(0), Engine::Mir(1)];
    for f in [O0, O2] {
        v.extend([Engine::C(f), Engine::CMir(0, f), Engine::CMir(1, f)]);
    }
    v
}

/// What the interpreter prints: stdout, exit status and, for a failing program, the stderr line.
struct Want {
    out: &'static str,
    code: i32,
    err: Option<&'static str>,
}

fn ok(out: &'static str) -> Want {
    Want { out, code: 0, err: None }
}

fn fails(err: &'static str) -> Want {
    Want { out: "", code: 1, err: Some(err) }
}

/// Every engine of `engines` prints `want` (the interpreter's bytes, which must be those), and the C engines write no sanitizer report.
fn check_result(name: &str, want: &Want, engines: &[Engine]) -> Result<(), String> {
    let file = program(name);
    for &e in engines {
        let r = run(&file, e);
        let (out, err) = (text(&r.stdout), text(&r.stderr));
        if out != want.out {
            return Err(format!("{name} [{e:?}]: stdout `{out}` != want `{}` (stderr: {err})", want.out));
        }
        if r.status.code() != Some(want.code) {
            return Err(format!("{name} [{e:?}]: status {:?} != {:?} (stderr: {err})", r.status.code(), Some(want.code)));
        }
        if let Some(line) = want.err {
            if !err.contains(line) {
                return Err(format!("{name} [{e:?}]: stderr lacks `{line}`: {err}"));
            }
        }
        if matches!(e, Engine::C(_) | Engine::CMir(..)) {
            // A removed check the interpreter keeps is a signed overflow in the C, which the sanitizer reports.
            for rep in REPORTS {
                if err.contains(rep) {
                    return Err(format!("{name} [{e:?}]: sanitizer report `{rep}`: {err}"));
                }
            }
        }
    }
    Ok(())
}

fn check(name: &str, want: &Want, engines: &[Engine]) {
    if let Err(e) = check_result(name, want, engines) {
        panic!("{e}");
    }
}

fn agree(name: &str, want: Want) {
    check(name, &want, &six());
}

fn collect_group_failures<F>(items: &[&str], mut f: F) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    let mut errs = Vec::new();
    for &item in items {
        if let Err(e) = f(item) {
            errs.push(e);
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(format!("{} program(s) failed:\n{}", errs.len(), errs.join("\n")))
    }
}

/// The MIR C refuses the program by name (exit 2, every name in stderr); the other four engines print `want`.
#[allow(dead_code)]
fn agree_but_mir_c_refuses(name: &str, want: Want, names: &[&str]) {
    let mut engines = vec![Engine::Ast, Engine::Mir(0), Engine::Mir(1)];
    engines.extend([Engine::C(O0), Engine::C(O2)]);
    check(name, &want, &engines);
    for f in [O0, O2] {
        for m in [0u8, 1] {
            let r = run(&program(name), Engine::CMir(m, f));
            let err = text(&r.stderr);
            assert_eq!(r.status.code(), Some(2), "{name}: the MIR C refuses at level {m}: {err}");
            for n in names {
                assert!(err.contains(n), "{name}: the refusal at level {m} lacks `{n}`: {err}");
            }
        }
    }
}

/// With `CAIMAN_OPS=1` the interpreter and `--run-mir` at both levels write the same output.
fn same_ops(name: &str) {
    let file = program(name);
    let mut outs = Vec::new();
    for e in [Engine::Ast, Engine::Mir(0), Engine::Mir(1)] {
        let r = command(&file, e).env("CAIMAN_OPS", "1").output().expect("run");
        outs.push((e, text(&r.stdout), text(&r.stderr), r.status.code()));
    }
    for o in &outs[1..] {
        assert_eq!((&o.1, &o.2, o.3), (&outs[0].1, &outs[0].2, outs[0].3), "{name}: CAIMAN_OPS=1 output of {:?} against the interpreter", o.0);
    }
}

// F1 a to e: the left operand of a binary operation.

#[test]
fn late_a_binary_reads_its_left_operand_before_the_call() {
    agree("late_a_binary", ok("2 21\n"));
    same_ops("late_a_binary");
}

#[test]
fn late_b_assign_and_add() {
    agree("late_b_assign_add", ok("20\n32\n"));
}

#[test]
fn late_c_comparisons() {
    agree("late_c_compare", ok("true 6\nfalse 6\n"));
}

#[test]
fn late_d_while_condition() {
    agree("late_d_while_cond", ok("4 4\n"));
}

#[test]
fn late_e_float_and_bool_operands() {
    agree("late_e_float_bool", ok("3.5 2.5\ntrue false\n"));
}

// F1 f to i: by-value arguments, receivers, struct literals and variants.

#[test]
fn late_f_by_value_argument() {
    agree("late_f_byvalue_arg", ok("1020 2\n"));
}

#[test]
fn late_g_by_value_struct_argument() {
    agree("late_g_struct_arg", ok("1003 9\n"));
}

#[test]
fn late_h_receiver() {
    agree("late_h_receiver", ok("1001 9\n"));
}

#[test]
fn late_i_struct_literal_and_variant() {
    agree("late_i_struct_lit", ok("1 20 2\n"));
    agree("late_i_variant", ok("1 20 2\n"));
}

// F1 j: no `var` at all, a later block or `if` arm assigns the local.

#[test]
fn late_j1_later_block_assigns_the_left_operand() {
    agree("late_j1_novar_block", ok("2 5\n"));
}

#[test]
fn late_j2_later_block_assigns_an_argument() {
    agree("late_j2_novar_arg", ok("3 2\n"));
}

#[test]
fn late_j3_later_if_arm_assigns_an_argument() {
    agree("late_j3_novar_if", ok("1002 7\n"));
}

// F1 k to n.

#[test]
fn late_k_var_self_method_as_later_argument() {
    agree("late_k_var_self", ok("102 2\n"));
}

#[test]
fn late_l_bytes_set_other_arguments() {
    agree("late_l_bytes_set", ok("7 0 1\n"));
}

#[test]
fn late_m_var_parameter_of_the_caller() {
    agree("late_m_var_param", ok("2 21\n"));
}

#[test]
fn late_n_spawn_arguments_and_nested_forms() {
    let cases = [("late_n_spawn", "1020 2\n"), ("late_n_nested", "21 2\n"), ("late_n_match", "3 2\n")];
    let names: Vec<&str> = cases.iter().map(|(n, _)| *n).collect();
    let res = collect_group_failures(&names, |name| {
        let want = cases.iter().find(|(n, _)| *n == name).unwrap().1;
        check_result(name, &ok(want), &six())
    });
    if let Err(msg) = res {
        panic!("{msg}");
    }
}

#[test]
fn late_group_failure_collector_reports_all_failures() {
    let err = collect_group_failures(&["late_n_spawn", "late_n_nested", "late_n_match"], |name| {
        if name == "late_n_nested" {
            Ok(())
        } else {
            Err(format!("{name}: simulated divergence"))
        }
    })
    .expect_err("expected multi-failure error");
    assert!(err.contains("late_n_spawn") && err.contains("late_n_match"), "{err}");
}

// F1 o: `Str`.

// Function names retained for `tools/macos/expectations.tsv` compatibility (`tools/` is gate-closure protected).
#[test]
fn late_o_str_join_is_refused_by_the_mir_c_and_agrees_elsewhere() {
    agree("late_o_str_join", ok("ab! zz\n"));
    agree("late_o_str_join_novar", ok("ab! zz\n"));
}

#[test]
fn late_o_str_argument_with_var_is_refused_by_the_mir_c() {
    // Function name retained for `tools/macos/expectations.tsv` compatibility; B-2148 unlocked `var` parameters for Str and owning types in `cgen_mir`.
    agree("late_o_str_arg", ok("old new\n"));
}

#[test]
fn late_o_str_argument_without_var_agrees_in_six_engines() {
    // The base printed `new new` in the MIR C.
    agree("late_o_str_arg_novar", ok("old new\n"));
}

// F1 q: `new_in`.

#[test]
fn late_q_new_in_agrees_in_six_engines() {
    // The MIR C refused both (`local:unknown`, `rvalue:ArenaCharge`, `stmt:ArenaEnd`) until lane 892 emitted arenas and Cell.
    agree("late_q_new_in", ok("1 20 2\n"));
    agree("late_q_new_in_novar", ok("1 2 5\n"));
}

// CAIMAN_OPS=1 on all 27 `late_` shapes.

#[test]
fn late_ops_counts_agree_between_the_interpreter_and_the_mir() {
    let all_late = [
        "late_a_binary", "late_b_assign_add", "late_c_compare", "late_d_while_cond", "late_e_float_bool", "late_f_byvalue_arg",
        "late_g_struct_arg", "late_h_receiver", "late_i_struct_lit", "late_i_variant", "late_j1_novar_block", "late_j2_novar_arg",
        "late_j3_novar_if", "late_k_var_self", "late_l_bytes_set", "late_m_var_param", "late_n_match", "late_n_nested",
        "late_n_spawn", "late_o_str_arg", "late_o_str_arg_novar", "late_o_str_join", "late_o_str_join_novar", "late_p1_loop",
        "late_p2_loop", "late_q_new_in", "late_q_new_in_novar",
    ];
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_late_527");
    let mut disk_late: Vec<String> = fs::read_dir(&dir)
        .expect("mir_late_527 dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with("late_") && n.ends_with(".cm"))
        .map(|n| n.trim_end_matches(".cm").to_string())
        .collect();
    disk_late.sort();
    let expected: Vec<String> = all_late.iter().map(|s| s.to_string()).collect();
    assert_eq!(disk_late, expected, "all_late must cover every late_*.cm file");
    for n in all_late {
        same_ops(n);
    }
}

// Loops, with live blocks.

/// Runs `name` with its loop count set to `n` as C built with gcc -O2 (`from_mir`: the MIR C at `level`); returns its stdout and the live
/// blocks at exit. `tag` is the calling test's name, in every generated file name.
fn live(tag: &str, name: &str, n: u32, from_mir: Option<u8>) -> (String, u64) {
    let src = fs::read_to_string(program(name)).expect("read the program");
    assert!(src.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line");
    let dir = scratch();
    let stem = format!("{tag}__{name}_{n}_{}", from_mir.map_or("ast".to_string(), |m| format!("mir{m}")));
    let prog = dir.join(format!("{stem}.cm"));
    fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{stem}.c"));
    let mut emit = Command::new(BIN);
    emit.env_remove("CAIMAN_MIR_OPT").env("CAIMAN_TRACE", "on").env("CAIMAN_STD_ROOT", root().join("std")).arg("--emit-c");
    if let Some(m) = from_mir {
        emit.arg("--from-mir").env("CAIMAN_MIR_OPT", m.to_string());
    }
    let emit = emit.arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let bin = dir.join(&stem);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", text(&out.stderr));
    let err = text(&out.stderr);
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    // With CAIMAN_TRACE=on the program's prints come as `step N: <actor> prints: <text>` lines.
    let printed: String = text(&out.stdout).lines().filter_map(|l| l.split_once(" prints: ").map(|x| format!("{}\n", x.1))).collect();
    (printed, live.parse().expect("live is a number"))
}

/// The loop program prints `at200` and `at400` in both C engines at both levels, and its live blocks are equal at the two sizes.
fn loop_live(tag: &str, name: &str, at200: &str, at400: &str) {
    let mut lives = Vec::new();
    for from_mir in [None, Some(0), Some(1)] {
        let (o2, l2) = live(tag, name, 200, from_mir);
        let (o4, l4) = live(tag, name, 400, from_mir);
        assert_eq!(o2, at200, "{name} at n=200 [{from_mir:?}]");
        assert_eq!(o4, at400, "{name} at n=400 [{from_mir:?}]");
        assert_eq!(l2, l4, "{name} [{from_mir:?}]: live blocks grew with the count (n=200: {l2}, n=400: {l4})");
        lives.push(l2);
    }
    eprintln!("{name}: live blocks (AST C, MIR C level 0, MIR C level 1) {lives:?}");
}

#[test]
fn late_p1_loop_of_a_late_scalar_read_has_flat_live_blocks() {
    agree("late_p1_loop", ok("40000 200\n"));
    loop_live("late_p1", "late_p1_loop", "40000 200\n", "160000 400\n");
}

#[test]
fn late_p2_loop_of_a_late_record_read_has_flat_live_blocks() {
    agree("late_p2_loop", ok("20100 200\n"));
    loop_live("late_p2", "late_p2_loop", "20100 200\n", "80200 400\n");
}

// F2 pins: they agree on the base and on the head, and the MIR the lowering emits for them does not change.

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// The FNV-1a hash of `--emit-mir` at `level` (the base's hash is the pin).
fn emit_hash(name: &str, level: u8) -> u64 {
    let r = Command::new(BIN)
        .env("CAIMAN_MIR_OPT", level.to_string())
        .env("CAIMAN_STD_ROOT", root().join("std"))
        .arg("--emit-mir")
        .arg(program(name))
        .output()
        .expect("run --emit-mir");
    assert!(r.status.success(), "--emit-mir {name}: {}", text(&r.stderr));
    fnv(&text(&r.stdout))
}

// FNV-1a of `--emit-mir` at levels 0 and 1 on the base d4ef7d96 (release build, CAIMAN_STD_ROOT set).
const PIN_A: [u64; 2] = [0xbce0d32c03fd68b8, 0x19fe5f931732e675];
const PIN_B: [u64; 2] = [0x9281181d5c92a662, 0xa6096246e08adb31];
const PIN_C: [u64; 2] = [0x4b47515d444f4019, 0x88e28e245aa928d3];
const PIN_E: [u64; 2] = [0x8424f40b10cc3131, 0x4ab51ff087e300df];
const PIN_F: [u64; 2] = [0x6497c1ba4341f1fd, 0x43ed1285114b302f];
const PIN_G: [u64; 2] = [0x675d5be3c3d7f7c9, 0x016165e4167e6d52];

fn pin_emit(name: &str, base: [u64; 2]) {
    for (level, want) in base.iter().enumerate() {
        assert_eq!(emit_hash(name, level as u8), *want, "{name}: --emit-mir text at level {level} changed from the base's");
    }
}

#[test]
fn pin_a_field_read_into_a_temp_at_once() {
    agree("pin_a_field_read", ok("2 21\n"));
    pin_emit("pin_a_field_read", PIN_A);
}

#[test]
fn pin_b_print_arguments_use_the_b908_arm() {
    agree("pin_b_print_args", ok("1 20\n"));
    pin_emit("pin_b_print_args", PIN_B);
}

#[test]
fn pin_c_pure_later_operands_need_no_temp() {
    agree("pin_c_pure_later", ok("22 2020\n303 3300 46 4\n"));
    pin_emit("pin_c_pure_later", PIN_C);
}

#[test]
fn pin_d_rebinding_block_keeps_its_bytes() {
    // A pin of the outer `a` is allowed here (a rebound name may count as written), so the MIR text is not pinned.
    agree("pin_d_rebind_block", ok("81 1\n"));
}

#[test]
fn pin_e_two_calls() {
    agree("pin_e_two_calls", ok("3 50\n3 70\n"));
    pin_emit("pin_e_two_calls", PIN_E);
}

#[test]
fn pin_f_forms_that_need_no_temp() {
    agree("pin_f_no_pin_needed", ok("19 2\n21 2 1\n"));
    // B-2156 emits `switch:non-enum`, so a `match` with a binder agrees in all six engines.
    agree("pin_g_match_binder", ok("21 2\n"));
    pin_emit("pin_f_no_pin_needed", PIN_F);
    pin_emit("pin_g_match_binder", PIN_G);
}

// F3 and F4: the facts across a `take_var`.

const OVERFLOW: &str = "error: runtime error in `main`: integer overflow";
const RANGE: &str = "error: runtime error in `main`: bytes index out of range";

/// The interpreter and the MIR executor at level 0 stop with `err`, and so do all the C engines; at level 1 the executor must
/// not stop with `internal: unchecked operation failed`.
fn stops_with(name: &str, err: &'static str) {
    check(name, &fails(err), &six());
    let r = run(&program(name), Engine::Mir(1));
    assert!(!text(&r.stderr).contains("internal:"), "{name}: --run-mir at level 1 reached a removed check: {}", text(&r.stderr));
}

#[test]
fn opt_b01_a_var_call_breaks_the_loop_fact() {
    stops_with("opt_b01", OVERFLOW);
}

#[test]
fn opt_o05_the_var_call_is_one_level_down() {
    stops_with("opt_o05_through_mid", OVERFLOW);
}

#[test]
fn opt_o08_nested_loop() {
    stops_with("opt_o08_nested", OVERFLOW);
}

#[test]
fn opt_b01_mir_c_at_level_one_keeps_the_overflow_check() {
    // The base printed `-9223372036854775806 6` and exited 0 (the sanitizers: `runtime error: signed integer overflow`).
    for name in ["opt_b01", "opt_o05_through_mid", "opt_o08_nested"] {
        for flags in [O0, O2, "-O0", "-O2"] {
            let r = Command::new("timeout").arg("120").arg(BIN).env("CAIMAN_MIR_OPT", "1").env("CAIMAN_STD_ROOT", root().join("std")).env("CAIMAN_CFLAGS", flags).arg("--run-c").arg("--from-mir").arg(program(name)).output().expect("run");
            let err = text(&r.stderr);
            assert_eq!(r.status.code(), Some(1), "{name} [{flags}]: status, stdout `{}`, stderr {err}", text(&r.stdout));
            assert!(err.contains(OVERFLOW), "{name} [{flags}]: {err}");
            assert!(!err.contains("signed integer overflow"), "{name} [{flags}]: {err}");
            assert_eq!(text(&r.stdout), "", "{name} [{flags}]");
        }
    }
}

#[test]
fn opt_bounds_checks_survive_a_var_call_on_the_index_or_the_bound() {
    stops_with("opt_o02_neg_index", RANGE);
    stops_with("opt_o03_grown_bound", RANGE);
    stops_with("opt_o04_back", RANGE);
    stops_with("opt_o09_bound_in_loop", RANGE);
}

#[test]
fn opt_o06_pin_the_counter_param_stops_in_every_engine() {
    check("opt_o06_step", &fails(OVERFLOW), &six());
}

#[test]
fn opt_o10_o11_o12_agree_in_six_engines() {
    // Their level-1 counts may differ before and after the lane (a kept check is allowed): only the bytes are pinned.
    agree("opt_o10_copy_index", ok("0 8\n"));
    agree("opt_o11_for_bound", ok("0 808\n"));
    agree("opt_o12_reader", ok("28\n"));
}

#[test]
fn opt_o07_loop_keeps_its_bytes_and_flat_live_blocks() {
    // `bump(k)` touches only `k`: the program prints the interpreter's bytes, the live blocks are those of n=200 at n=400.
    loop_live("opt_o07", "opt_o07_loop", "0 200 200\n", "0 400 400\n");
}
