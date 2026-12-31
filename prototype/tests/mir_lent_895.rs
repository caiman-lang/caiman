//! Lane 895 (B-1881, DECISIONS 117.895): a join or a block value passed to a user `borrow` parameter whose result borrows that parameter.
//! The base MIR moves the temporary into the call and nothing drops it (a leak). The lending lowering passes a copy and drops the
//! temporary once at the early points of R-TMP-2; every shape that would need a drop flag stays on the base move.
//!
//! Programs: `tests/mir_lent_895/NAME.cm`, each starting with the header H (the same functions in every program).
//! `a01`..`a08`, `a11`..`a16` (group A, durable): the whole table of the lane 548 tests (the interpreter, `--run-mir` and `--mir-stats`
//! at both MIR levels, the AST C and the MIR C under the sanitizers), the live blocks of `--run-c --from-mir` equal to the control `a00`,
//! and the MIR of the named function copies the lent temporary into the call and drops it once.
//! `b01`..`b04`, `b06` (group B): functions restored as written (`CAIMAN_TEMPS=report` says `as written (E0104`); the MIR-only table
//! (the AST C is a use after free on these, B-1854 family), the same MIR and live-block checks.
//! `a09`, `a10`, `b05`: residual shapes that keep the base move (C4): the MIR is byte-identical with `CAIMAN_MIR_LEND=off`.
//! `the_test_compiler_defines_the_sanitizer_macro` is the canary: a sanitizer run is only evidence when the test compiler defines
//! `__SANITIZE_ADDRESS__` (Apple `cc` does not, and then the runtime's block pool hides a use after free from ASan).
//! `matrix_*`: 665 generated programs (forms x positions x contexts) in `scratch/mir_lent_895/matrix/`. The base-lowering side is
//! `CAIMAN_MIR_LEND=off`, the lending side is the default; `CAIMAN_TEMPS=off` gives the second pass (functions as written).
//!
//! Generated files go to `scratch/mir_lent_895/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

/// The header H of every program of this lane.
const HEADER: &str = "unique type R { buf: Bytes }\n\
fn mk(i: Int): Bytes { bytes_new(i) }\n\
fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
fn at(b: borrow Bytes): Int { widen(bytes_get(b, 1)) + bytes_len(b) }\n\
fn mkr(i: Int): R { var b = bytes_new(4 + i); bytes_set(b, 1, 7); R { buf: b } }\n\
fn keepR(r: borrow R): borrow[r] R { r }\n\
fn keepR2(r: borrow R, k: Int): borrow[r] R { r }\n\
fn idb(b: borrow Bytes): borrow[b] Bytes { b }\n\
fn idb2(b: borrow Bytes, k: Int): borrow[b] Bytes { b }\n";

/// The header of the generated matrix: H plus an error type and a function that may fail (for the `?` positions).
fn matrix_header() -> String {
    format!(
        "{HEADER}unique enum AppError {{ Bad }}\n\
impl Error for AppError {{ code: \"E_APP\", retryable: false, personal: false }}\n\
fn gi(c: Int): Result[AppError, Int] {{ if c > 7 {{ Err(AppError::Bad) }} else {{ Ok(2) }} }}\n"
    )
}

fn prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = prototype().join("../scratch/mir_lent_895");
    fs::create_dir_all(&dir).expect("create scratch/mir_lent_895");
    dir
}

/// A program of this lane (`tests/mir_lent_895/NAME.cm`).
fn prog(name: &str) -> PathBuf {
    prototype().join("tests/mir_lent_895").join(format!("{name}.cm"))
}

fn caiman() -> Command {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env("CAIMAN_STD_ROOT", prototype().join("../std"));
    c
}

fn text(o: &[u8]) -> String {
    String::from_utf8_lossy(o).to_string()
}

fn interp(src: &Path) -> String {
    let r = caiman().arg(src).output().expect("run the interpreter");
    assert!(r.status.success(), "{}: the interpreter failed: {}", src.display(), text(&r.stderr));
    text(&r.stdout)
}

/// Emits the C of `src`: the AST emitter's (`level` None) or the MIR emitter's at CAIMAN_MIR_OPT `level`.
fn emit(src: &Path, tag: &str, level: Option<u8>, trace: bool) -> PathBuf {
    let stem = src.file_stem().unwrap().to_string_lossy().to_string();
    let c = scratch().join(format!("{tag}__{stem}_{}.c", level.map_or("ast".to_string(), |l| format!("mir{l}"))));
    let mut cmd = caiman();
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    cmd.arg("--emit-c");
    if let Some(l) = level {
        cmd.arg("--from-mir").env("CAIMAN_MIR_OPT", l.to_string());
    }
    let r = cmd.arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(r.status.success(), "{} --emit-c (level {:?}) failed: {}", src.display(), level, text(&r.stderr));
    c
}

fn gcc(c: &Path, args: &[&str]) -> PathBuf {
    let bin = c.with_extension("");
    let bin = PathBuf::from(format!("{}_{}", bin.display(), args.iter().filter(|a| a.starts_with("-O") || a.starts_with("-fsan")).map(|a| a.trim_start_matches('-').replace(['=', ','], "")).collect::<Vec<_>>().join("_")));
    let cc = Command::new("gcc").args(args).arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed on {}: {}", c.display(), text(&cc.stderr));
    bin
}

fn sanitized_build(c: &Path, opt: &str) -> PathBuf {
    gcc(c, &[opt, "-g", "-DRT_FRAME_POISON", "-Wall", "-Werror", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"])
}

fn run_san(bin: &Path) -> Output {
    Command::new(bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program")
}

/// The program's C stdout under the sanitizers: no report, exit 0, stdout equal to `expected`.
fn check_san(what: &str, o: &Output, expected: &str) {
    let stderr = text(&o.stderr);
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{what}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(text(&o.stdout), expected, "{what}: C stdout differs from the interpreter's (exit {:?}): {}", o.status.code(), &stderr[..stderr.len().min(500)]);
    assert!(o.status.success(), "{what}: exit {:?}: {}", o.status.code(), &stderr[..stderr.len().min(500)]);
}

/// The whole table of one program: interpreter == `expected`; `--run-mir` at both levels equal; `--mir-stats` verify_errors=0 at both
/// levels; the AST C (gcc -O0, sanitizers) equal; the MIR C at CAIMAN_MIR_OPT 0 and 1, gcc -O0 and -O2, sanitizers, equal.
fn full_table(tag: &str, src: &Path, expected: &str) {
    mir_only_table(tag, src, expected);
    let ast = emit(src, tag, None, false);
    check_san(&format!("{tag} [AST C -O0]"), &run_san(&sanitized_build(&ast, "-O0")), expected);
}

/// The table without the AST C: for the group B programs (the AST C is a use after free on them, B-1854 family).
fn mir_only_table(tag: &str, src: &Path, expected: &str) {
    assert_eq!(interp(src), expected, "{tag}: the interpreter prints other bytes than the test expects");
    for level in ["0", "1"] {
        let r = caiman().env("CAIMAN_MIR_OPT", level).arg("--run-mir").arg(src).output().expect("run --run-mir");
        assert!(r.status.success(), "{tag}: --run-mir (level {level}) failed: {}", text(&r.stderr));
        assert_eq!(text(&r.stdout), expected, "{tag}: --run-mir (level {level})");
        let st = caiman().env("CAIMAN_MIR_OPT", level).arg("--mir-stats").arg(src).output().expect("run --mir-stats");
        let line = text(&st.stdout);
        assert!(line.contains("verify_errors=0"), "{tag}: --mir-stats (level {level}): {line}");
    }
    for level in [0u8, 1] {
        let c = emit(src, tag, Some(level), false);
        for opt in ["-O0", "-O2"] {
            check_san(&format!("{tag} [MIR C, CAIMAN_MIR_OPT={level}, {opt}]"), &run_san(&sanitized_build(&c, opt)), expected);
        }
    }
}

/// `--emit-mir` of `src` at `level`; `lend_off` sets CAIMAN_MIR_LEND=off (the base lowering).
fn dump(src: &Path, flag: &str, level: u8, lend_off: bool, temps_off: bool) -> Output {
    let mut c = caiman();
    c.env("CAIMAN_MIR_OPT", level.to_string());
    if lend_off {
        c.env("CAIMAN_MIR_LEND", "off");
    }
    if temps_off {
        c.env("CAIMAN_TEMPS", "off");
    }
    c.arg(flag).arg(src).output().expect("run caiman-proto")
}

fn emit_mir(src: &Path, level: u8) -> String {
    let r = dump(src, "--emit-mir", level, false, false);
    assert!(r.status.success(), "--emit-mir {} (level {level}): {}", src.display(), text(&r.stderr));
    text(&r.stdout)
}

/// The text of the function `name` in a `--emit-mir` dump (up to the next blank line before `fn`).
fn fn_section(mir: &str, name: &str) -> String {
    let start = mir.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name} in the MIR:\n{mir}"));
    let rest = &mir[start..];
    rest.find("\n\nfn ").map_or(rest, |e| &rest[..e]).to_string()
}

/// The `stats:` line of the C engine (`--run-c --from-mir`, `CAIMAN_STATS=1`): allocs, frees and live blocks.
fn c_blocks(name: &str, level: u8) -> (u64, u64, u64) {
    let r = Command::new(BIN)
        .env_remove("CAIMAN_CFLAGS")
        .env("CAIMAN_STD_ROOT", prototype().join("../std"))
        .env("CAIMAN_MIR_OPT", level.to_string())
        .env("CAIMAN_TRACE", "on")
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_CFLAGS", "-O2 -g")
        .args(["--run-c", "--from-mir"])
        .arg(prog(name))
        .output()
        .expect("run --run-c --from-mir");
    let err = text(&r.stderr);
    assert!(r.status.success(), "{name}: --run-c --from-mir at level {level}: {err}");
    let line = err.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("{name}: no stats line: {err}"));
    let field = |k: &str| -> u64 {
        line.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{name}: {k} in {line}"))
    };
    (field("allocs="), field("frees="), field("live="))
}

/// The live blocks of `name` equal the control `a00`'s at both MIR levels (the control prints 0 and keeps 6 blocks).
fn live_equal_control(name: &str) {
    for level in [0u8, 1] {
        let (_, _, live) = c_blocks(name, level);
        let (_, _, control) = c_blocks("a00", level);
        eprintln!("{name} level {level}: live={live}, control a00 live={control}");
        assert_eq!(live, control, "{name} level {level}: live blocks differ from the control a00");
    }
}

/// The lent temporary: in every function of `fns`, each `call CALLEE(copy _N` is followed by drops of `_N` (one per path that leaves the
/// temporary's scope, so at least one). Checked at both MIR levels.
fn lent_shape(name: &str, callee: &str, fns: &[&str]) {
    let key = format!("call {callee}(copy _");
    for level in [0u8, 1] {
        let mir = emit_mir(&prog(name), level);
        for f in fns {
            let sec = fn_section(&mir, f);
            let mut seen = 0;
            for (at, _) in sec.match_indices(&key) {
                seen += 1;
                let n: String = sec[at + key.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
                let drops = sec.lines().filter(|l| l.trim() == format!("drop _{n}")).count();
                assert!(drops >= 1, "{name} level {level} fn {f}: the lent `_{n}` is never dropped:\n{sec}");
            }
            assert!(seen > 0, "{name} level {level} fn {f}: no `{key}` in the MIR:\n{sec}");
        }
    }
}

/// A group A fixing pin: the whole table, the lent shape, the live blocks of the control.
fn fixing_a(name: &str, expected: &str, callee: &str, fns: &[&str]) {
    full_table(name, &prog(name), expected);
    lent_shape(name, callee, fns);
    live_equal_control(name);
}

/// A group B fixing pin: as written (the checker's report says so), the MIR-only table, the lent shape, the live blocks of the control.
fn fixing_b(name: &str, expected: &str, callee: &str, fns: &[&str]) {
    let rep = Command::new(BIN).env("CAIMAN_TEMPS", "report").arg(prog(name)).output().expect("run caiman-proto");
    assert!(text(&rep.stderr).contains("as written (E0104"), "{name}: the functions are not as written: {}", text(&rep.stderr));
    mir_only_table(name, &prog(name), expected);
    lent_shape(name, callee, fns);
    live_equal_control(name);
}

// ---- group A: a value a block, `if` or `match` made, passed to a `borrow`-returning callee ----

#[test]
fn a00_control_keeps_the_six_blocks_of_the_header() {
    assert_eq!(interp(&prog("a00")), "0\n");
    for level in [0u8, 1] {
        assert_eq!(c_blocks("a00", level).2, 6, "the control's live blocks at level {level}");
    }
}

#[test]
fn a01_join_of_a_named_owner() {
    fixing_a("a01", "12\n", "keepR", &["main"]);
}

#[test]
fn a02_the_lane_888_stop_shape_in_a_returning_branch() {
    fixing_a("a02", "12\n12\n1\n", "keepR", &["f"]);
}

#[test]
fn a03_statement_consumer_and_nested_views() {
    fixing_a("a03", "12\n13\n", "keepR", &["main"]);
}

#[test]
fn a04_let_bound_view_in_a_loop_with_continue_and_break() {
    fixing_a("a04", "24\n", "keepR", &["main"]);
}

#[test]
fn a05_lazy_operands_on_both_paths() {
    fixing_a("a05", "true\nfalse\nfalse\ntrue\ntrue\n", "keepR", &["t", "u"]);
}

#[test]
fn a06_while_condition() {
    fixing_a("a06", "3\n", "keepR", &["main"]);
}

#[test]
fn a07_variant_match_arm_with_a_plain_value() {
    fixing_a("a07", "12\n0\n", "keepR", &["m"]);
}

#[test]
fn a08_exit_in_a_later_argument_is_accepted_and_the_control_is_kept() {
    // The base refuses this program (bb2: an owned local is neither moved nor dropped on a path to the return); with the lending it is
    // accepted, verified, and runs the control's live blocks. The table checks the output at both levels.
    full_table("a08", &prog("a08"), "12\n0\n");
    live_equal_control("a08");
}

#[test]
fn a09_a_view_leaving_an_if_arm_is_residual_and_keeps_the_base_move() {
    full_table("a09", &prog("a09"), "12\n");
    residual("a09");
}

#[test]
fn a10_a_view_arm_of_a_match_is_residual_and_keeps_the_base_move() {
    full_table("a10", &prog("a10"), "12\n11\n");
    residual("a10");
}

#[test]
fn a11_field_of_a_view_bound_by_let() {
    fixing_a("a11", "12\n12\n", "keepR", &["main"]);
}

#[test]
fn a12_block_tail_bound_by_let_with_a_later_allocation() {
    fixing_a("a12", "12\n12\n", "keepR", &["main"]);
}

#[test]
fn a13_assignment_with_a_plain_value_in_a_loop() {
    fixing_a("a13", "36\n", "keepR", &["main"]);
}

#[test]
fn a14_return_inside_a_loop_after_a_let_bound_view() {
    fixing_a("a14", "0\n13\n", "keepR", &["f"]);
}

#[test]
fn a15_join_inside_a_variant_arm_block() {
    fixing_a("a15", "12\n0\n", "keepR", &["m"]);
}

#[test]
fn a16_simplest_let_bound_view() {
    fixing_a("a16", "12\n", "keepR", &["main"]);
}

// ---- group B: functions restored as written (E0104 at check 2 once the lane 580 reaches them) ----

#[test]
fn b01_block_tail_of_a_field_with_a_join_argument() {
    fixing_b("b01", "12\n12\n", "idb", &["main"]);
}

#[test]
fn b02_the_exact_stop_shape_as_written() {
    fixing_b("b02", "12\n12\n1\n", "idb", &["f"]);
}

#[test]
fn b03_loop_with_continue_and_break_as_written() {
    fixing_b("b03", "24\n", "idb", &["main"]);
}

#[test]
fn b04_exit_in_a_later_argument_as_written() {
    fixing_b("b04", "12\n0\n", "idb2", &["f"]);
}

#[test]
fn b05_residual_join_of_two_let_bound_owners_keeps_the_base_move() {
    mir_only_table("b05", &prog("b05"), "12\n");
    residual("b05");
}

#[test]
fn b06_block_argument_and_a_later_allocation_as_written() {
    fixing_b("b06", "12\n14\n", "idb", &["main"]);
}

/// C4: the residual shape lowers to the base MIR: no lent copy of a `keepR` or `idb` argument, no drop of a moved argument, the MIR is
/// byte-identical with and without CAIMAN_MIR_LEND=off, and it is accepted at both levels.
fn residual(name: &str) {
    for level in [0u8, 1] {
        let on = dump(&prog(name), "--emit-mir", level, false, false);
        let off = dump(&prog(name), "--emit-mir", level, true, false);
        assert!(on.status.success() && off.status.success(), "{name} level {level}: --emit-mir: {}", text(&on.stderr));
        let (on, off) = (text(&on.stdout), text(&off.stdout));
        assert_eq!(on, off, "{name} level {level}: the MIR differs with CAIMAN_MIR_LEND=off");
        for callee in ["keepR", "idb"] {
            assert!(!on.contains(&format!("call {callee}(copy _")), "{name} level {level}: a lent copy of the {callee} argument:\n{on}");
            let moved = format!("call {callee}(move _");
            for (at, _) in on.match_indices(&moved) {
                let n: String = on[at + moved.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
                assert!(!n.is_empty(), "{name} level {level}: no local after `{moved}`");
                let drops = on.lines().filter(|l| l.trim() == format!("drop _{n}")).count();
                assert_eq!(drops, 0, "{name} level {level}: the moved `_{n}` of {callee} is dropped:\n{on}");
            }
        }
        let run = dump(&prog(name), "--run-mir", level, false, false);
        assert!(run.status.success(), "{name} level {level}: --run-mir: {}", text(&run.stderr));
    }
}

// ---- canary ----

#[test]
fn the_test_compiler_defines_the_sanitizer_macro() {
    let o = Command::new("gcc").args(["-fsanitize=address", "-dM", "-E", "-x", "c", "/dev/null"]).output().expect("run gcc");
    assert!(o.status.success(), "gcc -fsanitize=address -dM -E: {}", text(&o.stderr));
    assert!(
        text(&o.stdout).contains("__SANITIZE_ADDRESS__"),
        "the test compiler does not define __SANITIZE_ADDRESS__: the sanitizer runs of this lane are blind (run the tests with tools/macos_check.sh)"
    );
}

// ---- matrix: 665 generated programs ----

const ALL5: &[&str] = &["flat", "loop", "br", "own", "tailc"];
const ALL6: &[&str] = &["flat", "loop", "br", "own", "tailc", "res"];
const RETP: &[&str] = &["flat", "loop", "br", "tailc"];
const LOOP: &[&str] = &["loop"];
const RES: &[&str] = &["res"];

/// (form, prelude, callee, two-argument callee, argument, reader): the reader is `rec` (`.buf` then `at`) or `bytes` (`at`).
const FORMS: [(&str, &str, &str, &str, &str, &str); 7] = [
    ("blk", "", "keepR", "keepR2", "{ let r = mkr(c); r }", "rec"),
    ("join", "let r = mkr(c);", "keepR", "keepR2", "if c > 0 { r } else { r }", "rec"),
    ("mjoin", "let r = mkr(c); let jo = Some(c);", "keepR", "keepR2", "match jo { Some(q) => r, None => r }", "rec"),
    ("nest", "", "keepR", "keepR2", "keepR({ let r = mkr(c); r })", "rec"),
    ("cjoin", "let r = mkr(c);", "keepR", "keepR2", "if c > 0 { r } else { mkr(2) }", "rec"),
    ("bjoin", "let w = mkr(c).buf;", "idb", "idb2", "if c > 0 { w } else { w }", "bytes"),
    ("bblk", "", "idb", "idb2", "{ let w = mkr(c).buf; w }", "bytes"),
];

/// (position, statement, later argument (empty when none), contexts).
const POSITIONS: [(&str, &str, &str, &[&str]); 22] = [
    ("stmt", "print(@RV@);", "", ALL5),
    ("letp", "let n = @RV@; t = t + n;", "", ALL5),
    ("letv", "let x = @V@; t = t + @RX@;", "", ALL5),
    ("letf", "let b = @VF@; t = t + at(b);", "", ALL5),
    ("asg", "t = t + @RV@;", "", ALL5),
    ("two", "t = t + @RV@ + @RV@;", "", ALL5),
    ("tail", "let x = { @V@ }; t = t + @RX@;", "", ALL5),
    ("ifc", "if @RV@ > 0 { t = t + 1; }", "", ALL5),
    ("whc", "var i = 0; while @RV@ > i * 100 { i = i + 1; } t = t + i;", "", ALL5),
    ("and", "if c > 0 && @RV@ > 0 { t = t + 1; }", "", ALL5),
    ("or", "if c > 5 || @RV@ > 0 { t = t + 1; }", "", ALL5),
    ("scr", "match Some(@RV@) { Some(q) => { t = t + q; }, None => {} }", "", ALL5),
    ("arm", "let o = Some(c); t = t + match o { Some(q) => @RV@, None => 0 };", "", ALL5),
    ("armv", "let o = Some(c); let x = match o { Some(q) => @V@, None => @V@ }; t = t + @RX@;", "", ALL5),
    ("ifv", "let x = if c > 0 { @V@ } else { @V@ }; t = t + @RX@;", "", ALL5),
    ("retp", "if c > 7 { return @RV@; }", "", RETP),
    ("vret", "let x = @V@; if c > 7 { return @RETT@; } t = t + @RX@;", "", ALL6),
    ("xret", "t = t + @RV2@;", "if c > 7 { return @RET0@; } else { 2 }", ALL6),
    ("xbrk", "t = t + @RV2@;", "if c > 7 { break; } else { 2 }", LOOP),
    ("xcon", "t = t + @RV2@;", "if c > 7 { j = j + 1; continue; } else { 2 }", LOOP),
    ("xtry", "t = t + @RV2@;", "gi(c)?", RES),
    ("vtry", "let x = @V@; t = t + gi(c)? + @RX@;", "", RES),
];

/// (context, function text with @BODY@, @RET0@, @RETT@, main body).
const CONTEXTS: [(&str, &str, &str, &str, &str); 6] = [
    ("flat", "fn f(c: Int): Int { var t = 0; @BODY@ t }", "0", "t", "print(f(1)); print(f(9));"),
    ("loop", "fn f(c: Int): Int { var t = 0; var j = 0; while j < 2 { @BODY@ j = j + 1; } t }", "0", "t", "print(f(1)); print(f(9));"),
    ("br", "fn f(c: Int): Int { var t = 0; if c > 0 { @BODY@ return t; } t }", "0", "t", "print(f(1)); print(f(9));"),
    ("own", "fn f(c: Int): Bytes { var t = 0; @BODY@ bytes_new(t) }", "bytes_new(0)", "bytes_new(t)", "print(bytes_len(f(1))); print(bytes_len(f(9)));"),
    ("tailc", "fn f(c: Int, d: Int): Int { var t = 0; @BODY@ if d > 0 { f(c, d - 1) } else { t } }", "0", "t", "print(f(1, 1)); print(f(9, 1));"),
    ("res", "fn f(c: Int): Result[AppError, Int] { var t = 0; @BODY@ Ok(t) }", "Ok(0)", "Ok(t)", "match f(1) { Ok(v) => print(v), Err(e) => print(0 - 1) } match f(9) { Ok(v) => print(v), Err(e) => print(0 - 1) }"),
];

/// The program of one matrix cell: the header, the function of its context with the statement of the position, and the context's `main`.
fn matrix_program(form: usize, pos: usize, ctx: usize) -> String {
    let (_, prelude, callee, callee2, arg, reader) = FORMS[form];
    let (_, stmt, later, _) = POSITIONS[pos];
    let (_, fn_text, ret0, rett, main_body) = CONTEXTS[ctx];
    let rec = reader == "rec";
    let v = format!("{callee}({arg})");
    let rv = if rec { format!("at({v}.buf)") } else { format!("at({v})") };
    let rx = if rec { "at(x.buf)" } else { "at(x)" };
    let vf = if rec { format!("{v}.buf") } else { v.clone() };
    let rv2 = if rec { format!("at({callee2}({arg}, {later}).buf)") } else { format!("at({callee2}({arg}, {later}))") };
    let body = stmt.replace("@RV2@", &rv2).replace("@RV@", &rv).replace("@RX@", rx).replace("@VF@", &vf).replace("@V@", &v).replace("@RET0@", ret0).replace("@RETT@", rett);
    let body = if prelude.is_empty() { body } else { format!("{prelude} {body}") };
    let func = fn_text.replace("@BODY@", &body);
    format!("{}{func}\npub fn main() {{ {main_body} }}\n", matrix_header())
}

/// Writes the 665 matrix programs (form x position x context, the contexts of each position) to `scratch/mir_lent_895/matrix/`.
/// Returns (name, path) in name order.
fn write_matrix() -> Vec<(String, PathBuf)> {
    let dir = scratch().join("matrix");
    fs::create_dir_all(&dir).expect("create the matrix folder");
    let mut out = Vec::new();
    for (f, form) in FORMS.iter().enumerate() {
        for (p, pos) in POSITIONS.iter().enumerate() {
            for (c, ctx) in CONTEXTS.iter().enumerate() {
                if !pos.3.contains(&ctx.0) {
                    continue;
                }
                let name = format!("{}_{}_{}", form.0, pos.0, ctx.0);
                let path = dir.join(format!("{name}.cm"));
                fs::write(&path, matrix_program(f, p, c)).expect("write a matrix program");
                out.push((name, path));
            }
        }
    }
    out.sort();
    out
}

/// What one matrix program showed in one pass.
#[derive(Default)]
struct Outcome {
    name: String,
    /// The interpreter refuses it (the checker refuses the program): not counted.
    skipped: bool,
    /// The lending lowering verifies and runs it at both levels.
    accepted: bool,
    /// The lending lowering passes a copy of a lent argument (at level 0).
    lent: bool,
    /// The base lowering refuses it and the lending one accepts it.
    gain: bool,
    /// Both lowerings refuse it.
    both_refuse: bool,
    failures: Vec<String>,
}

const LENT_CALLS: [&str; 4] = ["call keepR(copy _", "call keepR2(copy _", "call idb(copy _", "call idb2(copy _"];

fn matrix_check(file: &Path, name: &str, temps_off: bool) -> Outcome {
    let mut o = Outcome { name: name.to_string(), ..Outcome::default() };
    let mut interp_cmd = caiman();
    if temps_off {
        interp_cmd.env("CAIMAN_TEMPS", "off");
    }
    let run = interp_cmd.arg(file).output().expect("run the interpreter");
    if !run.status.success() {
        o.skipped = true;
        return o;
    }
    let want = text(&run.stdout);
    let mut accepted = true;
    for level in [0u8, 1] {
        let off = dump(file, "--emit-mir", level, true, temps_off);
        let on = dump(file, "--emit-mir", level, false, temps_off);
        let (off_ok, on_ok) = (off.status.success(), on.status.success());
        if off_ok && !on_ok {
            o.failures.push(format!("{name} level {level}: the base lowering accepts it and the lending one refuses it: {}", text(&on.stderr)));
        }
        if !off_ok && on_ok && level == 0 {
            o.gain = true;
        }
        if !off_ok && !on_ok && level == 0 {
            o.both_refuse = true;
        }
        if !on_ok {
            accepted = false;
            continue;
        }
        let run = dump(file, "--run-mir", level, false, temps_off);
        if !run.status.success() || text(&run.stdout) != want {
            o.failures.push(format!("{name} level {level}: --run-mir {:?} prints {:?}, the interpreter {:?}: {}", run.status.code(), text(&run.stdout), want, text(&run.stderr)));
        }
        let (a, b) = (text(&off.stdout), text(&on.stdout));
        let lent_here = LENT_CALLS.iter().any(|k| b.contains(k));
        if level == 0 {
            o.lent = lent_here;
        }
        if off_ok && a != b {
            if !LENT_CALLS.iter().any(|k| b.contains(k)) {
                o.failures.push(format!("{name} level {level}: the MIR differs with the lending and no lent copy is passed"));
            }
            let pos = name.rsplit('_').nth(1).unwrap_or("");
            if pos == "ifv" || pos == "armv" {
                o.failures.push(format!("{name} level {level}: the MIR differs at a position whose view leaves an arm (it must keep the base move)"));
            }
        }
    }
    o.accepted = accepted;
    o
}

/// Runs `matrix_check` over `files` on a few threads; the outcomes come back in the order of `files`.
fn matrix_pass(files: &[(String, PathBuf)], temps_off: bool) -> Vec<Outcome> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let chunk = files.len().div_ceil(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|part| s.spawn(move || part.iter().map(|(n, p)| matrix_check(p, n, temps_off)).collect::<Vec<Outcome>>()))
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("a matrix thread")).collect()
    })
}

#[test]
fn matrix_lending_never_loses_a_program() {
    let files = write_matrix();
    assert_eq!(files.len(), 665, "the matrix has 665 programs");
    for temps_off in [false, true] {
        let outcomes = matrix_pass(&files, temps_off);
        let pass = if temps_off { "CAIMAN_TEMPS=off" } else { "default" };
        let accepted = outcomes.iter().filter(|o| !o.skipped && o.accepted).count();
        let lent = outcomes.iter().filter(|o| !o.skipped && o.lent).count();
        let skipped = outcomes.iter().filter(|o| o.skipped).count();
        let refused = outcomes.iter().filter(|o| !o.skipped && !o.accepted).count();
        eprintln!("matrix {pass}: {} programs, skipped {skipped}, accepted {accepted}, lent copy {lent}, refused {refused}", outcomes.len());
        for o in outcomes.iter().filter(|o| o.gain) {
            eprintln!("matrix {pass}: gain (the base refuses, the lending accepts): {}", o.name);
        }
        for o in outcomes.iter().filter(|o| o.both_refuse) {
            eprintln!("matrix {pass}: both refuse: {}", o.name);
        }
        let failures: Vec<&String> = outcomes.iter().flat_map(|o| o.failures.iter()).collect();
        assert!(failures.is_empty(), "matrix {pass}: {} failures, first: {:?}", failures.len(), failures.iter().take(5).collect::<Vec<_>>());
        if !temps_off {
            assert!(accepted >= 500, "matrix {pass}: {accepted} programs accepted, want at least 500");
            assert!(lent >= 200, "matrix {pass}: {lent} programs with a lent copy, want at least 200");
        }
    }
}

/// The sanitized subset: the MIR C of the lent shapes (forms blk, join, bblk; positions letv, letf, tail, two, scr, arm, vret; contexts
/// flat, loop; the default pass) is clean under the sanitizers at both levels and prints the interpreter's stdout.
#[test]
fn matrix_lent_views_are_clean_in_mir_c() {
    let files = write_matrix();
    let forms = ["blk", "join", "bblk"];
    let positions = ["letv", "letf", "tail", "two", "scr", "arm", "vret"];
    let contexts = ["flat", "loop"];
    let mut checked = 0;
    for form in forms {
        for pos in positions {
            for ctx in contexts {
                let name = format!("{form}_{pos}_{ctx}");
                let Some((_, path)) = files.iter().find(|(n, _)| *n == name) else {
                    panic!("no matrix program {name}");
                };
                let run = caiman().arg(path).output().expect("run the interpreter");
                if !run.status.success() {
                    continue;
                }
                let want = text(&run.stdout);
                let verifies = [0u8, 1].iter().all(|l| dump(path, "--emit-mir", *l, false, false).status.success());
                if !verifies {
                    continue;
                }
                checked += 1;
                for level in [0u8, 1] {
                    let c = emit(path, &format!("matrix_{name}"), Some(level), false);
                    let stats = dump(path, "--mir-stats", level, false, false);
                    assert!(text(&stats.stdout).contains("verify_errors=0"), "{name} level {level}: {}", text(&stats.stdout));
                    check_san(&format!("{name} [MIR C, level {level}, -O0]"), &run_san(&sanitized_build(&c, "-O0")), &want);
                }
            }
        }
    }
    assert!(checked >= 30, "only {checked} of the 42 sanitized programs ran");
}
