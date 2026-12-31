//! Lane 931 output, sanitizer, debug-heap and live-block checks for the escaping tails of block-local call-result field lets
//! (B-2248, finding N1 of lanes/done/a2b2-MERGE-REVIEW.md; the pin harness of lane 887, copied).
//!
//! Each program of `tests/programs/c917_*.cm` runs its shapes in a loop of `n` rounds (`let n = 200;`): a block-local `let t = mk(i).buf;`
//! whose value leaves a `match` arm through a nested block or a `let w = { t }` copy. Lane 884's take and lane 923's kept owner must
//! free each buffer exactly once; before the fix the take left the buffer unowned in these shapes (live 206/406 and 73/140).
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c917_c3_bound_twin`'s;
//! - `mir_`: `--run-mir` prints the interpreter's lines;
//! - `pin_`: the controls `c917_c1` to `c917_c4` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report,
//!   and from the debug-heap build with no `not live` line.
//! - `refused_`: checker contract pins (B-2249, B-2250) ensuring owning consumers of an N1-escaped block-local call-result field
//!   stay refused (`y01` E0103, `y03` E0106, `y05` E0106, `z06` E0105, `z07` E0103).
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_917/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c917_c3_bound_twin";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_917");
    fs::create_dir_all(&dir).expect("create scratch/leak_917");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn head(s: &str, n: usize) -> &str {
    // The core map reads every identifier of a test file as a std name (tools/core_map.py), so this file avoids the names of std functions.
    let mut k = if s.len() < n { s.len() } else { n };
    while !s.is_char_boundary(k) {
        k -= 1;
    }
    &s[..k]
}

/// The interpreter's stdout for `src` (the reference every C run is compared with).
fn interp(src: &Path) -> String {
    let out = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(out.status.success(), "{}: the interpreter failed: {}", src.display(), text(&out.stderr));
    text(&out.stdout)
}

fn emit(src: &Path, c: &Path, flags: &[&str], trace: bool) {
    let mut cmd = Command::new(BIN);
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    let out = cmd.arg("--emit-c").args(flags).arg(src).arg("-o").arg(c).output().expect("run --emit-c");
    assert!(out.status.success(), "--emit-c {flags:?} failed for {}: {}", src.display(), text(&out.stderr));
}

fn cc(c: &Path, exe: &Path, flags: &[&str]) {
    let out = Command::new("cc").args(flags).arg("-o").arg(exe).arg(c).arg("-lm").output().expect("run cc");
    assert!(out.status.success(), "cc {flags:?} failed for {}: {}", c.display(), text(&out.stderr));
}

/// One sanitized run of `name` at -O0 and at -O2: (opt, exit status, stdout, stderr) each. `tag` keeps the files of two tests apart.
fn sanitized_runs(tag: &str, name: &str) -> Vec<(&'static str, Option<i32>, String, String)> {
    let src = program(name);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}.c"));
    emit(&src, &c, &[], false);
    let mut runs = Vec::new();
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("{tag}__{name}{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run the program");
        if let Some(msg) = common::sanitizer_setup_error(&text(&out.stderr)) {
            panic!("{name} {opt}: {msg}");
        }
        let _ = fs::remove_file(&exe);
        runs.push((opt, out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    runs
}

/// `out_`: the C of `name` built at -O0 and -O2 with the sanitizers prints the interpreter's lines.
fn same_output(name: &str) {
    let want = interp(&program(name));
    for (opt, _, stdout, _) in sanitized_runs("out", name) {
        let first = stdout.lines().zip(want.lines()).find(|(a, b)| a != b);
        assert_eq!(stdout, want, "{name} {opt}: C prints other lines than the interpreter (first differing line, C then interpreter: {first:?})");
    }
}

/// `san_`: the C of `name` built at -O0 and -O2 with the sanitizers exits 0 and writes no report.
fn no_report(name: &str) {
    for (opt, code, _, err) in sanitized_runs("san", name) {
        let first = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m)));
        if let Some(line) = first {
            panic!("{name} {opt}: a sanitizer report: {line}\n{}", head(&err, 1500));
        }
        assert_eq!(code, Some(0), "{name} {opt}: exit {code:?}: {}", head(&err, 800));
    }
}

/// `heap_`: the `--debug-heap` build of `name` at -O0 frees no block that is not live, exits 0 and prints the interpreter's lines.
fn debug_heap(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("heap__{name}.c"));
    emit(&src, &c, &["--debug-heap"], false);
    let exe = dir.join(format!("heap__{name}"));
    cc(&c, &exe, &["-O0", "-g", "-Wall", "-Werror"]);
    // The dump and the report a debug-heap run writes at exit go to the scratch directory, never to the current directory.
    let out = Command::new(&exe)
        .current_dir(&dir)
        .env("CAIMAN_HEAP_DUMP", dir.join(format!("heap__{name}.dump.jsonl")))
        .env("CAIMAN_ALLOC_REPORT", dir.join(format!("heap__{name}.report.json")))
        .output()
        .expect("run the debug-heap build");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    let not_live = err.lines().find(|l| l.contains("not live"));
    if let Some(line) = not_live {
        panic!("{name}: the debug heap: {line}");
    }
    assert!(out.status.success(), "{name}: the debug-heap build exits {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(text(&out.stdout), want, "{name}: the debug-heap build prints other lines than the interpreter");
}

/// The values the program printed, one per line, from a run with `CAIMAN_TRACE=on` (which wraps each printed line in a `step` line).
fn printed(trace_out: &str) -> String {
    trace_out.lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|v| format!("{v}\n")).collect()
}

/// Runs `name` with its loop count set to `n`: the C is built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; the printed
/// lines must equal the interpreter's at that count. Returns the live blocks at exit. `tag` (the calling test's name) is in every
/// generated file name, so two tests that run the same program (the control) never write or run the same file in parallel.
fn live_at(tag: &str, name: &str, n: u32) -> u64 {
    let body = fs::read_to_string(program(name)).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line to set the count");
    let dir = scratch();
    let src = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&src, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    emit(&src, &c, &[], true);
    let exe = dir.join(format!("{tag}__{name}_{n}"));
    cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
    let out = Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    assert!(out.status.success(), "{name} at n={n}: exit {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(printed(&text(&out.stdout)), interp(&src), "{name} at n={n}: C prints other lines than the interpreter");
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    live.parse().expect("live is a number")
}

/// The live blocks of `name` at n=200 and n=400.
fn lives(tag: &str, name: &str) -> (u64, u64) {
    (live_at(tag, name, 200), live_at(tag, name, 400))
}

/// `live_`: equal live blocks at both counts, equal to the control's.
fn live_like(tag: &str, name: &str, reference: &str) {
    let (small, large) = lives(tag, name);
    let (ref_small, ref_large) = lives(tag, reference);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; reference {reference}: n=200 live={ref_small}; n=400 live={ref_large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ref_small, ref_large), "{name}: live blocks differ from the reference {reference}");
}

/// `pin_`: a control is right from C (the interpreter's lines, no sanitizer report) and from the debug-heap build.
fn pinned(name: &str) {
    same_output(name);
    no_report(name);
    debug_heap(name);
}


/// The `--run-mir` stdout for `src`, compared with the interpreter's.
fn mir_lines(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let out = Command::new(BIN).arg("--run-mir").arg(&src).output().expect("run --run-mir");
    assert!(out.status.success(), "{name}: --run-mir failed: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), want, "{name}: --run-mir prints other lines than the interpreter");
}

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $mir:ident, $name:expr;)*) => {
        $(
            #[test]
            fn $out() {
                same_output($name);
            }

            #[test]
            fn $san() {
                no_report($name);
            }

            #[test]
            fn $heap() {
                debug_heap($name);
            }

            #[test]
            fn $live() {
                live_like(stringify!($live), $name, CONTROL);
            }

            #[test]
            fn $mir() {
                mir_lines($name);
            }
        )*
    };
}

// ---- B-2248: the four N1 shapes (merge review probes q08, m1, m2, m7) ----
shapes! {
    out_01_nested_escape_tails, san_01_nested_escape_tails, heap_01_nested_escape_tails, live_01_nested_escape_tails, mir_01_nested_escape_tails, "c917_01_nested_escape_tails";
    out_02_match_plain_and_nested_alias, san_02_match_plain_and_nested_alias, heap_02_match_plain_and_nested_alias, live_02_match_plain_and_nested_alias, mir_02_match_plain_and_nested_alias, "c917_02_match_plain_and_nested_alias";
    out_03_match_plain_and_let_block, san_03_match_plain_and_let_block, heap_03_match_plain_and_let_block, live_03_match_plain_and_let_block, mir_03_match_plain_and_let_block, "c917_03_match_plain_and_let_block";
    out_04_match_both_nested_alias, san_04_match_both_nested_alias, heap_04_match_both_nested_alias, live_04_match_both_nested_alias, mir_04_match_both_nested_alias, "c917_04_match_both_nested_alias";
}

// ---- the controls: a match with a plain and a nested arm (c1), a block match on the owner (c2), the bound twin (c3, CONTROL), an if with a nested alias (c4) ----
#[test]
fn pin_c1_match_plain_and_nested() {
    pinned("c917_c1_match_plain_and_nested");
}

#[test]
fn pin_c2_block_match_on_owner() {
    pinned("c917_c2_block_match_on_owner");
}

#[test]
fn pin_c3_bound_twin() {
    pinned(CONTROL);
}

#[test]
fn pin_c4_if_plain_and_nested_alias() {
    pinned("c917_c4_if_plain_and_nested_alias");
}

#[test]
fn b2236_vec_push_runtime_str_probes_are_flat() {
    let src = r#"
enum AppError { Fail }
impl Error for AppError { code: "E_FAIL", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn mk_doc(i: Int): Result[AppError, Doc] { Ok(Doc { fd: i }) }
unique type Holder { tag: Int, xs: Vec[Str] }
fn make_vec(i: Int): Vec[Str] {
    var v: Vec[Str] = vec_new();
    vec_push(v, "p0_" + int_str(i));
    vec_push(v, "p1_" + int_str(i));
    v
}
fn run(n: Int): Result[AppError, Int] with Suspend {
    let ch = channel(2, Block);
    var i = 0;
    var acc = 0;
    while i < n {
        let v0 = if i % 2 == 0 {
            var tmp: Vec[Str] = vec_new();
            vec_push(tmp, "if_" + int_str(i));
            tmp
        } else {
            make_vec(i)
        };
        acc = acc + len(v0[0]);
        let v1 = { with d = mk_doc(i)? { make_vec(i) } };
        discard send(ch, v1);
        let got = recv(ch);
        acc = acc + vec_len(got);
        let h = Holder { tag: i, xs: make_vec(i) };
        acc = acc + h.tag + len(h.xs[1]);
        arena a {
            var av: Vec[Str] = vec_new();
            vec_push(av, "ar_" + int_str(i));
            acc = acc + len(av[0]);
        };
        i = i + 1;
    }
    var leftover: Vec[Str] = vec_new();
    vec_push(leftover, "queued_" + int_str(n));
    discard send(ch, leftover);
    Ok(acc)
}
pub fn main() with Suspend {
    let n = 200;
    match run(n) { Ok(v) => print(v), Err(_) => print(-1) }
}
"#;
    let dir = scratch();
    let measure = |n: u32| -> (PathBuf, PathBuf, String, u64) {
        let prog = dir.join(format!("b2236_{n}.cm"));
        fs::write(&prog, src.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let want = interp(&prog);
        let c = dir.join(format!("b2236_{n}.c"));
        emit(&prog, &c, &[], true);
        let exe = dir.join(format!("b2236_{n}"));
        cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
        let out = Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        let _ = fs::remove_file(&exe);
        let err = text(&out.stderr);
        assert!(out.status.success(), "b2236 n={n} failed: {}", head(&err, 800));
        assert_eq!(printed(&text(&out.stdout)), want);
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
        (prog, c, want, lv)
    };
    let (prog200, _, want, small) = measure(200);
    let (_, _, _, large) = measure(400);
    eprintln!("b2236: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "b2236: live blocks grew ({small} vs {large})");

    let c_san = dir.join("b2236_san.c");
    emit(&prog200, &c_san, &[], false);
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("b2236_san_{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c_san, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run san");
        let _ = fs::remove_file(&exe);
        let err = text(&out.stderr);
        if let Some(msg) = common::sanitizer_setup_error(&err) {
            panic!("b2236 {opt}: {msg}");
        }
        assert!(out.status.success(), "b2236 san {opt}: {}", head(&err, 800));
        assert!(!REPORTS.iter().any(|m| err.contains(m)), "b2236 san {opt}: {}", head(&err, 800));
        assert_eq!(text(&out.stdout), want);
    }

    let c_dh = dir.join("b2236_dh.c");
    emit(&prog200, &c_dh, &["--debug-heap"], false);
    let exe_dh = dir.join("b2236_dh");
    cc(&c_dh, &exe_dh, &["-O0", "-g", "-Wall", "-Werror"]);
    let out_dh = Command::new(&exe_dh)
        .current_dir(&dir)
        .env("CAIMAN_HEAP_DUMP", dir.join("b2236_dh.dump.jsonl"))
        .env("CAIMAN_ALLOC_REPORT", dir.join("b2236_dh.report.json"))
        .output()
        .expect("run debug-heap");
    let _ = fs::remove_file(&exe_dh);
    let _ = fs::remove_file(dir.join("b2236_dh.dump.jsonl"));
    let _ = fs::remove_file(dir.join("b2236_dh.report.json"));
    let err_dh = text(&out_dh.stderr);
    assert!(out_dh.status.success() && !err_dh.contains("not live"), "b2236 debug-heap: {}", head(&err_dh, 800));
    assert_eq!(text(&out_dh.stdout), want);
}

// ---- B-2250 (lane 931 N1 soundness contract, B-2249): owning consumers of an escaped block-local call-result field stay refused ----

fn refused_n1(tag: &str, src: &str, code: &str) {
    let path = scratch().join(format!("refused_{tag}.cm"));
    fs::write(&path, src).expect("write refusal probe");
    let out = Command::new(BIN).arg(&path).output().expect("run checker");
    let _ = fs::remove_file(&path);
    let err = text(&out.stderr);
    assert!(
        !out.status.success(),
        "{tag}: program ran/compiled, but must be refused with error[{code}] to preserve kept-owner soundness (B-2249, B-2250)"
    );
    let want = format!("error[{code}]");
    assert!(err.contains(&want), "{tag}: missing {want} in stderr:\n{}", head(&err, 800));
}

#[test]
fn refused_y01_return_escaped_e0103() {
    refused_n1(
        "y01_return_escaped",
        r#"unique type R { buf: Bytes, k: Int }
fn mk(i: Int): R { R { buf: bytes_new(i % 5 + 1), k: i } }
fn f(): Bytes {
    let v = match 0 { 0 => { let t = mk(1).buf; t }, 1 => { let t = mk(2).buf; { let q = t; q } }, _ => { let t = mk(3).buf; let w = { t }; w } };
    v
}
pub fn main() { print(bytes_len(f())); }
"#,
        "E0103",
    );
}

#[test]
fn refused_y03_cell_set_escaped_e0106() {
    refused_n1(
        "y03_cell_set_escaped",
        r#"unique type R { buf: Bytes, k: Int }
unique type U { c: Cell[Bytes], t: Int }
fn mk(i: Int): R { R { buf: bytes_new(i % 5 + 1), k: i } }
pub fn main() {
    arena a {
        let u = U.new_in(a, t: 7);
        let v = match 0 { 0 => { let t = mk(1).buf; t }, 1 => { let t = mk(2).buf; { let q = t; q } }, _ => { let t = mk(3).buf; let w = { t }; w } };
        u.c.set(v);
    }
}
"#,
        "E0106",
    );
}

#[test]
fn refused_y05_owned_param_escaped_e0106() {
    refused_n1(
        "y05_owned_param",
        r#"unique type R { buf: Bytes, k: Int }
fn mk(i: Int): R { R { buf: bytes_new(i % 5 + 1), k: i } }
fn eat(b: Bytes): Int { bytes_len(b) }
pub fn main() {
    let v = match 0 { 0 => { let t = mk(1).buf; t }, 1 => { let t = mk(2).buf; { let q = t; q } }, _ => { let t = mk(3).buf; let w = { t }; w } };
    print(eat(v));
}
"#,
        "E0106",
    );
}

#[test]
fn refused_z06_ok_wrap_escaped_e0105() {
    refused_n1(
        "z06_ok_wrap",
        r#"enum E { Fail }
impl Error for E { code: "E_FAIL", retryable: false, personal: false }
unique type R { buf: Bytes, k: Int }
fn mk(i: Int): R { R { buf: bytes_new(i % 5 + 1), k: i } }
fn f(): Result[E, Bytes] {
    let v = match 0 { 0 => { let t = mk(1).buf; t }, 1 => { let t = mk(2).buf; { let q = t; q } }, _ => { let t = mk(3).buf; let w = { t }; w } };
    Ok(v)
}
pub fn main() { match f() { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } }
"#,
        "E0105",
    );
}

#[test]
fn refused_z07_spawn_arg_escaped_e0103() {
    refused_n1(
        "z07_spawn_arg",
        r#"unique type R { buf: Bytes, k: Int }
fn mk(i: Int): R { R { buf: bytes_new(i % 5 + 1), k: i } }
fn wk(b: Bytes) with Suspend { print(bytes_len(b)); }
pub fn main() with Spawn, Suspend {
    let v = match 0 { 0 => { let t = mk(1).buf; t }, 1 => { let t = mk(2).buf; { let q = t; q } }, _ => { let t = mk(3).buf; let w = { t }; w } };
    let h = spawn wk(v);
    discard h.join();
}
"#,
        "E0103",
    );
}
