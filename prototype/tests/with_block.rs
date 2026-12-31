//! Lane 156 (B-207, DECISIONS 116.155): the `with` block closes its resource on every exit of its block (R-OWN-12), in the
//! three engines: the AST interpreter, the MIR executor (`--run-mir`) and C, twice: `--emit-c`, then gcc -O0 under ASan and
//! UBSan as tests/diff_c.rs builds it, and `--run-c` with the same flags in CAIMAN_CFLAGS; both run with
//! ASAN_OPTIONS=detect_leaks=1, and a sanitizer report fails the test.
//!
//! The close counter is a test hook: with CAIMAN_CLOSE_TRACE=1 every close, written by hand or done by a `with`, writes
//! `close <Type>` to stderr (interp.rs `close_hooks`; cgen.rs emits the line when the variable is set at emit time). With
//! CAIMAN_CLOSE_FAIL=<Type> every close of that resource type returns `Err` (the first variant of its error enum), so the
//! close-error paths run; no close fails otherwise. Generated files go to scratch/with_block/ (git-ignored).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// Seconds for one child process (the front end, gcc or a program), times the load factor.
const LIMIT_SECS: u64 = 120;

struct Run {
    stdout: String,
    stderr: String,
    status: Option<i32>,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn program(name: &str) -> String {
    fs::read_to_string(repo_root().join("prototype/tests/programs").join(format!("{}.cm", name))).expect("the corpus program")
}

fn output(mut cmd: Command, what: &str) -> Run {
    let o = common::output_within(&mut cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|e| panic!("{}", e));
    Run { stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned(), status: o.status.code() }
}

/// The program in the three engines, each with `env` set: the AST interpreter, `--run-mir`, the C build, and `--run-c`. A C
/// program opens real files, so it runs in an empty directory of its own; the other two engines use the simulated disk.
fn engines(name: &str, src: &str, env: &[(&str, &str)]) -> [Run; 4] {
    let dir = common::private_dir(&repo_root().join("scratch/with_block"), name);
    let cm = dir.join(format!("{}.cm", name));
    fs::write(&cm, src).expect("write the program");
    let run = |args: &[&str], what: &str| {
        let mut c = Command::new(BIN);
        c.args(args).arg(&cm).envs(env.iter().copied()).current_dir(&dir);
        output(c, &format!("{}: {}", name, what))
    };
    let interp = run(&[], "the interpreter");
    let mir = run(&["--run-mir"], "--run-mir");
    let c_path = dir.join(format!("{}.c", name));
    let emit = run(&["--emit-c", "-o", c_path.to_str().expect("a UTF-8 path")], "--emit-c");
    assert_eq!(emit.status, Some(0), "{}: --emit-c failed: {}", name, emit.stderr);
    let bin = dir.join(format!("{}.bin", name));
    let mut gcc = Command::new("gcc");
    gcc.args(["-O0", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c_path).arg("-lm");
    let cc = output(gcc, &format!("{}: gcc", name));
    assert_eq!(cc.status, Some(0), "{}: gcc failed: {}", name, cc.stderr);
    let files = dir.join("files");
    fs::create_dir_all(&files).expect("the C program's directory");
    let mut prog = Command::new(&bin);
    prog.env("ASAN_OPTIONS", "detect_leaks=1").current_dir(&files);
    let c = output(prog, &format!("{}: the C program", name));
    assert!(!c.stderr.contains("Sanitizer") && !c.stderr.contains("runtime error:"), "{}: sanitizer report: {}", name, c.stderr);
    let run_c_dir = dir.join("run_c");
    fs::create_dir_all(&run_c_dir).expect("the --run-c directory");
    let mut rc = Command::new(BIN);
    rc.arg("--run-c").arg(&cm).envs(env.iter().copied()).current_dir(&run_c_dir);
    rc.env("CAIMAN_CFLAGS", "-O0 -fsanitize=undefined,address -Wall -Werror").env("ASAN_OPTIONS", "detect_leaks=1");
    let run_c = output(rc, &format!("{}: --run-c", name));
    assert!(!run_c.stderr.contains("Sanitizer") && !run_c.stderr.contains("runtime error:"), "{}: sanitizer report from --run-c: {}", name, run_c.stderr);
    [interp, mir, c, run_c]
}

/// The `close <ty>` lines of a run (the CAIMAN_CLOSE_TRACE=1 counter).
fn closes(r: &Run, ty: &str) -> usize {
    let line = format!("close {}", ty);
    r.stderr.lines().filter(|l| *l == line).count()
}

/// Runs the program in the three engines with the close counter on (and `env`), checks that each prints `want` and exits
/// with status 0, and that each counts `count` closes of `ty`.
fn agree(name: &str, src: &str, env: &[(&str, &str)], want: &str, ty: &str, count: usize) {
    let mut all = vec![("CAIMAN_CLOSE_TRACE", "1")];
    all.extend_from_slice(env);
    let runs = engines(name, src, &all);
    for (engine, r) in ["interpreter", "MIR", "C", "--run-c"].iter().zip(runs.iter()) {
        assert_eq!(r.stdout, want, "{} ({}) printed something else; stderr: {}", name, engine, r.stderr);
        assert_eq!(r.status, Some(0), "{} ({}) exit status; stderr: {}", name, engine, r.stderr);
        assert_eq!(closes(r, ty), count, "{} ({}): `close {}` lines; stderr: {}", name, engine, ty, r.stderr);
    }
}

// ----- C1: the programs of LEND_DEFER_DESIGN.md 7.1 and 7.2 that run; each opened file is closed once -----

#[test]
fn own_12_run_7_1_closes_the_file_on_the_way_out() {
    // One close for the file main writes, one for the `with` of the first call; the second call's open fails.
    agree("own_12_run_with_7_1_file_size", &program("own_12_run_with_7_1_file_size"), &[], "Ok(5)\nErr(IoError::NotFound)\n", "File", 2);
}

#[test]
fn own_12_run_with_ok_1_nested_blocks_close_both_files() {
    // main's file, then src and dst of the first copy, then main's check; the second copy's open fails.
    agree("own_12_run_with_ok_1_nested_blocks", &program("own_12_run_with_ok_1_nested_blocks"), &[], "Ok(12)\nErr(IoError::NotFound)\nOk(12)\n", "File", 4);
}

#[test]
fn own_12_run_with_ok_2_closed_by_hand_is_not_closed_again() {
    agree("own_12_run_with_ok_2_closed_by_hand", &program("own_12_run_with_ok_2_closed_by_hand"), &[], "Ok(())\nOk(3)\n", "File", 2);
}

#[test]
fn own_12_run_with_ok_3_break_closes_the_file() {
    agree("own_12_run_with_ok_3_break_in_a_loop", &program("own_12_run_with_ok_3_break_in_a_loop"), &[], "Ok(0)\nOk(-1)\n", "File", 2);
}

#[test]
fn own_12_run_with_ok_4_inside_try() {
    agree("own_12_run_with_ok_4_inside_try", &program("own_12_run_with_ok_4_inside_try"), &[], "4\n0\n", "File", 2);
}

/// A program whose `body` opens `own12_exit.dat` (three bytes) in a `with` and leaves the block one way.
fn exit_program(body: &str) -> String {
    format!(
        "fn small(n: Int): Result[IoError, Int] with Disk {{\n    let g = file_open_read(\"own12_absent.dat\")?;\n    discard g.close();\n    Ok(n)\n}}\n\
         fn body(p: Str): Result[IoError, Int] with Disk {{\n{}\n}}\n\
         pub fn main() with Disk {{\n    match file_create(\"own12_exit.dat\") {{\n        Ok(f) => {{\n            discard file_append(f, bytes_from_str(\"abc\"), 0, 3);\n            discard f.close();\n        }},\n        Err(e) => print(e),\n    }}\n    print(body(\"own12_exit.dat\"));\n}}\n",
        body
    )
}

#[test]
fn own_12_run_a_file_is_closed_once_on_each_exit_kind() {
    // Each program closes main's file once and the `with` file once per open: a missing close or a second one changes
    // the count.
    let cases = [
        ("fall", "    with f = file_open_read(p)? { Ok(file_size(f)?) }", "Ok(3)\n", 2),
        ("question", "    with f = file_open_read(p)? { let k = small(file_size(f)?)?; Ok(k) }", "Err(IoError::NotFound)\n", 2),
        ("return", "    with f = file_open_read(p)? { if file_size(f)? > 2 { return Ok(100); } Ok(0) }", "Ok(100)\n", 2),
        ("break", "    var r = 0;\n    while true { with f = file_open_read(p)? { r = file_size(f)?; break; } }\n    Ok(r)", "Ok(3)\n", 2),
        ("continue", "    var i = 0;\n    var r = 0;\n    while i < 2 { i = i + 1; with f = file_open_read(p)? { r = r + file_size(f)?; continue; } }\n    Ok(r)", "Ok(6)\n", 3),
    ];
    for (kind, body, want, count) in cases {
        agree(&format!("own12_exit_{}", kind), &exit_program(body), &[], want, "File", count);
    }
}

// ----- C2: cancellation inside a `with` block, and the close error rule -----

#[test]
fn own_12_run_cancelled_inside_with_runs_on_unwind_once_and_no_close() {
    // The `on_unwind` takes the resource apart, so any `close Link` line would be a close the `with` ran.
    agree("own_12_run_cancelled", &program("own_12_run_cancelled_inside_with_unwinds_once"), &[], "unwound 3\nmain done\n", "Link", 0);
}

#[test]
fn own_12_run_close_error_leaves_at_the_end_and_is_dropped_at_a_question_mark() {
    let src = program("own_12_run_close_error_leaves_or_is_dropped");
    agree("own_12_run_close_error_plain", &src, &[], "Ok(1)\nErr(AppError::Worse)\n", "Doc", 2);
    // Every close fails with AppError::Bad: the end of the block gives the close error, and the `?` exit keeps the body's.
    agree("own_12_run_close_error_failing", &src, &[("CAIMAN_CLOSE_FAIL", "Doc")], "Err(AppError::Bad)\nErr(AppError::Worse)\n", "Doc", 2);
}

#[test]
fn own_12_run_every_exit_closes_once_and_a_close_error_leaves_as_question_mark() {
    let src = program("own_12_run_every_exit_closes_once");
    agree("own_12_run_every_exit", &src, &[], "Ok(2)\nOk(1)\nErr(AppError::Worse)\nOk(1)\nOk(100)\nErr(AppError::Worse)\nOk(4)\nOk(7)\n", "Doc", 11);
    // A failing close replaces an `Ok` result and leaves a loop; a `?` exit and a returned `Err` keep their own error.
    agree(
        "own_12_run_every_exit_failing",
        &src,
        &[("CAIMAN_CLOSE_FAIL", "Doc")],
        "Err(AppError::Bad)\nErr(AppError::Bad)\nErr(AppError::Worse)\nErr(AppError::Bad)\nErr(AppError::Bad)\nErr(AppError::Worse)\nErr(AppError::Bad)\nOk(7)\n",
        "Doc",
        8,
    );
}

#[test]
fn own_12_run_a_question_mark_in_a_try_inside_the_block_is_not_an_exit() {
    // The `?` in the inner `try` leaves only the `try`; the block goes on and closes `d` once at its end. A close error of a
    // `with` inside a `try` ends the `try`, even at a `return` (the error leaves as a `?` written at the `with` would).
    let src = "enum AppError { Bad, Worse }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n\
        resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n\
        fn mk(n: Int): Result[AppError, Doc] { if n < 0 { Err(AppError::Worse) } else { Ok(Doc { fd: n }) } }\n\
        fn nested(n: Int): Result[AppError, Int] {\n    with d = mk(n)? {\n        let r = try { let k = mk(0 - 1)?; discard k.close(); Ok(1) };\n        match r { Ok(v) => Ok(v), Err(e) => Ok(d.fd + 10) }\n    }\n}\n\
        fn in_try(n: Int): Int {\n    let r = try { with d = mk(n)? { if n > 1 { return 50; } Ok(d.fd) } };\n    match r { Ok(v) => v, Err(e) => 0 - 1 }\n}\n\
        pub fn main() {\n    print(nested(3));\n    print(in_try(1));\n    print(in_try(2));\n}\n";
    agree("own12_nested_try", src, &[], "Ok(13)\n1\n50\n", "Doc", 3);
    agree("own12_nested_try_failing", src, &[("CAIMAN_CLOSE_FAIL", "Doc")], "Err(AppError::Bad)\n-1\n-1\n", "Doc", 3);
}

#[test]
fn own_12_run_a_close_error_frees_the_value_it_drops() {
    // A failing close replaces the block's value or the returned value: one that owns a buffer is freed then (ASan with
    // detect_leaks=1 in the C run); a `return` inside a `with` inside `try` ends the `try` instead.
    let src = "enum AppError { Bad, Worse }\n\
        impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n\
        resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n\
        fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }\n\
        // the body's value owns a buffer: a failing close drops it\n\
        fn owned_value(n: Int): Result[AppError, Bytes] {\n\
            with d = mk(n)? { var b = bytes_new(4); bytes_set(b, 0, 7); Ok(b) }\n\
        }\n\
        // a returned value that owns a buffer: a failing close drops it\n\
        fn owned_return(n: Int): Result[AppError, Bytes] {\n\
            with d = mk(n)? { if n > 0 { var b = bytes_new(3); return Ok(b); } Ok(bytes_new(1)) }\n\
        }\n\
        fn noop() {}\n\
        // a unit `return` inside a `with` inside `try`, in a function that returns Unit\n\
        fn unit_ret(n: Int) {\n\
            let r = try { with d = mk(n)? { if n > 0 { return noop(); } Ok(1) } };\n\
            match r { Ok(v) => print(v), Err(e) => print(\"err\") }\n\
        }\n\
        // the body's value is a buffer read through a borrow of an outer one\n\
        fn peek(src: borrow Bytes, n: Int): Result[AppError, Int] {\n\
            with d = mk(n)? { Ok(widen(bytes_get(src, 0))) }\n\
        }\n\
        pub fn main() {\n\
            match owned_value(1) { Ok(b) => print(bytes_len(b)), Err(e) => print(e) }\n\
            match owned_return(1) { Ok(b) => print(bytes_len(b)), Err(e) => print(e) }\n\
            unit_ret(1);\n\
            unit_ret(0);\n\
            var s = bytes_new(2);\n\
            bytes_set(s, 0, 9);\n\
            print(peek(s, 1));\n\
        }\n\
        ";
    agree("own12_drops_plain", src, &[], "4\n3\n1\nOk(9)\n", "Doc", 5);
    agree("own12_drops_failing", src, &[("CAIMAN_CLOSE_FAIL", "Doc")], "AppError::Bad\nAppError::Bad\nerr\nerr\nErr(AppError::Bad)\n", "Doc", 5);
}

#[test]
fn own_12_run_a_resource_moved_out_as_a_block_or_branch_tail_is_not_closed_again() {
    // The adversarial review (scratch/review156/i1.cm): `let e = { d }`, an `if` or a `match` arm whose value is `d` moves it,
    // so the `with` has nothing to close; the interpreter once closed it a second time. `eat` closes each resource once.
    let src = "enum AppError { Bad, Worse }\n\
        impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n\
        resource type Doc closes AppError { fd: Int, on_unwind(self) deadline 50 { print(\"unwound\", self.fd); let Doc { fd } = self; } }\n\
        fn mk(n: Int): Result[AppError, Doc] { if n < 0 { Err(AppError::Worse) } else { Ok(Doc { fd: n }) } }\n\
        fn fails(n: Int): Result[AppError, Int] { if n > 5 { Err(AppError::Worse) } else { Ok(n) } }\n\
        fn eat(d: Doc): Result[AppError, Int] { let k = d.fd; d.close()?; Ok(k) }\n\
        // interpreter: a move of the with resource as the tail of an `if` branch does not empty its binding, so the with\n\
        // closes it a second time (MIR and C close once)\n\
        fn f(n: Int): Result[AppError, Int] { with d = mk(5)? { let e = if n > 0 { d } else { d }; eat(e) } }\n\
        fn g(): Result[AppError, Int] { with d = mk(6)? { let e = { d }; eat(e) } }\n\
        fn h(n: Int): Result[AppError, Int] { with d = mk(7)? { let e = match n { 0 => d, _ => d }; eat(e) } }\n\
        pub fn main() { print(f(1)); print(g()); print(h(0)); }\n\
        ";
    agree("own12_moved_tail", src, &[], "Ok(5)\nOk(6)\nOk(7)\n", "Doc", 3);
    agree("own12_moved_tail_failing", src, &[("CAIMAN_CLOSE_FAIL", "Doc")], "Err(AppError::Bad)\nErr(AppError::Bad)\nErr(AppError::Bad)\n", "Doc", 3);
}
