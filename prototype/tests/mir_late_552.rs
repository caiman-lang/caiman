//! Lane 552 (540x FINDING 3, the late-operand family of lanes 354, 512 and 527): the MIR lowering read a late-typed local (`var o = None;`,
//! a local the facts layer could not type, class `Unknown`) where its argument stands, after a later argument that overwrites it ran.
//!
//! `late_` tests: each program of `tests/mir_late_552/late_*.cm` prints the interpreter's stdout and exit status across the engines: the
//! interpreter, `--run-mir` at `CAIMAN_MIR_OPT=0` and `1`, the AST C (`--run-c`) at gcc -O0 and -O2, and the MIR C (`--run-c --from-mir`)
//! at both MIR levels and both gcc levels, all C runs with ASan and UBSan, leak detection on, no report. With `CAIMAN_OPS=1` the
//! interpreter and `--run-mir` at both levels write the same output; every program prints `verify_errors=0` under `--mir-stats`. The loop
//! runs at n=200 and n=400 with live blocks (gcc -O2, CAIMAN_TRACE=on, CAIMAN_STATS=1) equal at the two sizes.
//! `pin_` tests: the forms that agree on the base keep their bytes and their `--emit-mir` text (an FNV-1a hash of the base's text).
//!
//! Generated files go to `scratch/mir_late_552/` (git-ignored).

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
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_late_552").join(format!("{name}.cm"))
}

fn scratch() -> PathBuf {
    let dir = root().join("scratch/mir_late_552");
    fs::create_dir_all(&dir).expect("create scratch/mir_late_552");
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

#[allow(dead_code)] // train T58: lane 552 left this helper unused and `cargo build --all-targets` (gate step 1) counts a test target warning
fn fails(err: &'static str) -> Want {
    Want { out: "", code: 1, err: Some(err) }
}

/// Every engine of `engines` prints `want` (the interpreter's bytes, which must be those), and the C engines write no sanitizer report.
fn check(name: &str, want: &Want, engines: &[Engine]) {
    let file = program(name);
    for &e in engines {
        let r = run(&file, e);
        let (out, err) = (text(&r.stdout), text(&r.stderr));
        assert_eq!(out, want.out, "{name} [{e:?}]: stdout (stderr: {err})");
        assert_eq!(r.status.code(), Some(want.code), "{name} [{e:?}]: status (stderr: {err})");
        if let Some(line) = want.err {
            assert!(err.contains(line), "{name} [{e:?}]: stderr lacks `{line}`: {err}");
        }
        if matches!(e, Engine::C(_) | Engine::CMir(..)) {
            // A removed check the interpreter keeps is a signed overflow in the C, which the sanitizer reports.
            for rep in REPORTS {
                assert!(!err.contains(rep), "{name} [{e:?}]: sanitizer report `{rep}`: {err}");
            }
        }
    }
}

fn agree(name: &str, want: Want) {
    check(name, &want, &six());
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


const ALL: [&str; 9] = [
    "late_a_f2", "late_b_print_only", "late_c_struct_field", "late_d_method_argument", "late_e_result_local", "late_g_option_int", "late_h_loop", "late_i_loop_record", "late_j_loop_intstr",
];

#[test]
fn late_a_f2_by_value_argument_print_and_struct_field() {
    agree("late_a_f2", ok("7001\nSome(Tag { name: 7x, n: 7 }) 3\n7004\n"));
    same_ops("late_a_f2");
}

#[test]
fn late_b_print_arguments_are_read_in_order() {
    agree("late_b_print_only", ok("Some(Tag { name: 7x, n: 7 }) 3 Some(Tag { name: 3x, n: 3 })\n"));
}

#[test]
fn late_c_struct_literal_field() {
    agree("late_c_struct_field", ok("7004\nSome(Tag { name: 4x, n: 4 })\n"));
}

#[test]
fn late_d_method_argument() {
    agree("late_d_method_argument", ok("107002\nSome(Tag { name: 2x, n: 2 })\n"));
}

#[test]
fn late_e_result_locals_ok_and_err() {
    agree("late_e_result_local", ok("503\n1004\n"));
}

#[test]
fn late_g_option_of_a_scalar() {
    agree("late_g_option_int", ok("7001\nSome(1)\n"));
}

#[test]
fn late_h_loop_of_a_late_option_with_a_str_field_has_flat_live_blocks() {
    agree("late_h_loop", ok("59302 200\n"));
    loop_live("late_h", "late_h_loop", "59302 200\n", "238602 400\n");
}

#[test]
fn late_j_loop_with_an_int_str_field_agrees() {
    // 540x a12: the AST C holds one block per `int_str(i) + ".."` in any loop (live=207 and 407 at n=200 and 400 with no late local at all, on the
    // base too), so only the output is compared; `late_h_loop` is the same loop with a literal `Str` and its live blocks are flat.
    agree("late_j_loop_intstr", ok("59302 200\n"));
}

/// B-1757: recursive enum with NO `Option` field (`Chain`) agrees across all 5 engines and keeps flat live blocks.
#[test]
fn late_k_rec_enum_no_option_agrees_across_engines() {
    let dir = scratch();
    let src = "enum Chain { End(Int), Link(Int, Chain) }\nfn sum_chain(c: Chain): Int { match c { Chain::End(v) => v, Chain::Link(v, rest) => v + sum_chain(rest) } }\nfn bump(o: var Option[Chain], i: Int): Int { o = Some(Chain::Link(i, Chain::End(i + 1))); i }\nfn two(a: Option[Chain], k: Int): Int { match a { Some(c) => sum_chain(c) + k, None => k } }\npub fn main() {\n    let n = 200;\n    var i = 0;\n    var s = 0;\n    var o: Option[Chain] = None;\n    o = Some(Chain::End(0));\n    while i < n {\n        s = s + two(o, bump(o, i));\n        i = i + 1;\n    }\n    print(s, i);\n}\n";
    let f = dir.join("late_k_rec_enum_no_option.cm");
    fs::write(&f, src).expect("write late_k_rec_enum_no_option.cm");
    for e in six() {
        let r = run(&f, e);
        let (out, err) = (text(&r.stdout), text(&r.stderr));
        assert_eq!(out, "59501 200\n", "late_k_rec_enum [{e:?}]: stdout (stderr: {err})");
        assert_eq!(r.status.code(), Some(0), "late_k_rec_enum [{e:?}]: status (stderr: {err})");
        if matches!(e, Engine::C(_) | Engine::CMir(..)) {
            for rep in REPORTS {
                assert!(!err.contains(rep), "late_k_rec_enum [{e:?}]: sanitizer `{rep}`: {err}");
            }
        }
    }
    let mut lives = Vec::new();
    for n in [200u32, 400] {
        let p = dir.join(format!("late_k_live_{n}.cm"));
        fs::write(&p, src.replace(COUNT_LINE, &format!("let n = {n};"))).unwrap();
        let c = dir.join(format!("late_k_live_{n}.c"));
        let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").env("CAIMAN_STD_ROOT", root().join("std")).arg("--emit-c").arg(&p).arg("-o").arg(&c).output().unwrap();
        assert!(emit.status.success(), "--emit-c: {}", text(&emit.stderr));
        let bin = dir.join(format!("late_k_live_{n}"));
        let cc = Command::new("gcc").args(["-O2", "-Wall", "-o"]).arg(&bin).arg(&c).arg("-lm").output().unwrap();
        assert!(cc.status.success(), "gcc: {}", text(&cc.stderr));
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().unwrap();
        assert!(out.status.success());
        let err = text(&out.stderr);
        let line = err.lines().find(|l| l.starts_with("stats:")).unwrap();
        let live: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).unwrap().parse().unwrap();
        lives.push(live);
    }
    assert_eq!(lives[0], lives[1], "live blocks grew across loop counts: {lives:?}");
}

/// B-1757 (M4 kill): an unannotated `var o = None;` holding a recursive enum with NO `Option` field (`Chain`) depends on
/// `is_node` inside `inert`; AST and MIR run it while C must refuse it with the late-Option-payload diagnostic.
#[test]
fn late_k_rec_enum_no_option_depends_on_is_node_in_inert() {
    let dir = scratch();
    let src = "enum Chain { End(Int), Link(Int, Chain) }\nfn val(c: Chain): Int { match c { Chain::End(v) => v, Chain::Link(v, rest) => v + val(rest) } }\npub fn main() {\n    var o = None;\n    var i = 0;\n    while i < 2 {\n        match o {\n            Some(c) => print(val(c)),\n            None => print(0),\n        }\n        o = Some(Chain::Link(7, Chain::End(i)));\n        i = i + 1;\n    }\n}\n";
    let f = dir.join("late_k_rec_enum_refusal.cm");
    fs::write(&f, src).expect("write late_k_rec_enum_refusal.cm");
    for e in [Engine::Ast, Engine::Mir(0), Engine::Mir(1)] {
        let r = run(&f, e);
        assert_eq!(text(&r.stdout), "0\n7\n", "[{e:?}]: {}", text(&r.stderr));
        assert_eq!(r.status.code(), Some(0));
    }
    let c = dir.join("late_k_rec_enum_refusal.c");
    let _ = fs::remove_file(&c);
    let emit = Command::new(BIN).env("CAIMAN_STD_ROOT", root().join("std")).arg("--emit-c").arg(&f).arg("-o").arg(&c).output().unwrap();
    let err = text(&emit.stderr);
    assert!(!emit.status.success(), "--emit-c accepted unannotated recursive enum without Option field (inert missing is_node?)");
    assert!(err.contains("a late Option payload that owns a value is not supported here"), "unexpected refusal: {err}");
    assert!(!c.exists(), "refused --emit-c left output file");
}

#[test]
fn late_i_loop_of_a_late_record_read_has_flat_live_blocks() {
    agree("late_i_loop_record", ok("59302 200\n"));
    loop_live("late_i", "late_i_loop_record", "59302 200\n", "238602 400\n");
}

#[test]
fn late_ops_counts_agree_between_the_interpreter_and_the_mir() {
    for n in ALL {
        same_ops(n);
    }
}

#[test]
fn late_every_program_verifies() {
    for n in ALL.iter().chain(["pin_a_typed", "pin_b_pure_later", "pin_c_other_local"].iter()) {
        for level in ["0", "1"] {
            let r = Command::new(BIN).env("CAIMAN_MIR_OPT", level).env("CAIMAN_STD_ROOT", root().join("std")).arg("--mir-stats").arg(program(n)).output().expect("run --mir-stats");
            let out = text(&r.stdout) + &text(&r.stderr);
            assert!(out.contains("verify_errors=0"), "{n} at level {level}: no `verify_errors=0` in: {out}");
        }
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

/// The loop program prints `at200` and `at400` in the AST C, and its live blocks are equal at the two sizes.
fn loop_live(tag: &str, name: &str, at200: &str, at400: &str) {
    let mut lives = Vec::new();
    for from_mir in [None] {
        let (o2, l2) = live(tag, name, 200, from_mir);
        let (o4, l4) = live(tag, name, 400, from_mir);
        assert_eq!(o2, at200, "{name} at n=200 [{from_mir:?}]");
        assert_eq!(o4, at400, "{name} at n=400 [{from_mir:?}]");
        assert_eq!(l2, l4, "{name} [{from_mir:?}]: live blocks grew with the count (n=200: {l2}, n=400: {l4})");
        lives.push(l2);
    }
    eprintln!("{name}: live blocks (AST C) {lives:?}");
}


// Controls: they agree on the base and on the head, and the MIR the lowering emits for them does not change.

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
// FNV-1a of `--emit-mir` at levels 0 and 1 on the base caa92020 (release build, CAIMAN_STD_ROOT set).
// Train T58 (lanes 544 and 552 together): lane 544 reads a Counted local by value as `copy`, so the two Counted operands of pin_a_typed (`call two(copy _2, ..)`
// and `Wrap { a: copy _15, .. }`) read `copy` where the base d9e9d540 reads `move`; the hashes below are the base d9e9d540 plus lane 544 (the diff is those two lines at each level).
// Lane 889 (C3, B-1895): the pin temp of `Tag` (a counted record) is dropped after its call, one `drop` line more than the hashes above.
const PIN_A: [u64; 2] = [0x1833c730a19fa4d6, 0x83b9492c68cc7934];
const PIN_B: [u64; 2] = [0xea0f5009ad796997, 0xf511d797d8538e5c];
const PIN_C: [u64; 2] = [0x50eaf2afd50fedbb, 0x8d04bc8640c1b978];

fn pin_emit(name: &str, base: [u64; 2]) {
    for (level, want) in base.iter().enumerate() {
        assert_eq!(emit_hash(name, level as u8), *want, "{name}: --emit-mir text at level {level} changed from the base's");
    }
}

#[test]
fn pin_a_typed_form_is_pinned_by_lane_527_already() {
    agree("pin_a_typed", ok("7001\nSome(Tag { name: 7x, n: 7 }) 3\n7004\n"));
    pin_emit("pin_a_typed", PIN_A);
}

#[test]
fn pin_b_pure_later_operands_need_no_temp() {
    agree("pin_b_pure_later", ok("7005\nSome(Tag { name: 7x, n: 7 }) 5\n"));
    pin_emit("pin_b_pure_later", PIN_B);
}

#[test]
fn pin_c_a_later_var_argument_that_names_another_local_needs_no_temp() {
    agree("pin_c_other_local", ok("7001\nSome(Tag { name: 7x, n: 7 })\n"));
    pin_emit("pin_c_other_local", PIN_C);
}
