//! Lane 883 output, sanitizer, debug-heap, live-block and pin checks (B-2101; checks C2 and C3 of the goal).
//!
//! A `let` of a field of a block, `if` or `match` whose tails are calls or owned names (a block-local `let`, a moved name, a match
//! binder), e.g. `let t = { let x = mkn(i); x }.buf;`, is a consuming read: the field is taken out of the node that the statement's
//! counted temporary releases, so the buffer is kept by the binding. Each program `tests/programs/c883_*.cm` runs its shapes in a loop
//! of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `gcc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c883_c1_named_twin`'s;
//! - `pin_`: the controls `c883_c1` to `c883_c5` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, and
//!   from the debug-heap build with no `not live` line.
//!
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_883/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c883_c1_named_twin";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_883");
    fs::create_dir_all(&dir).expect("create scratch/leak_883");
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

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $name:expr;)*) => {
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
        )*
    };
}

// ---- B-2101: a block, `if` or `match` yielding a block-local node, a binder or a moved name, read through a field ----
shapes! {
    out_01_block_local_buf, san_01_block_local_buf, heap_01_block_local_buf, live_01_block_local_buf, "c883_01_block_local_buf";
    out_02_match_binder, san_02_match_binder, heap_02_match_binder, live_02_match_binder, "c883_02_match_binder";
    out_03_mixed_match, san_03_mixed_match, heap_03_mixed_match, live_03_mixed_match, "c883_03_mixed_match";
    out_04_mixed_if, san_04_mixed_if, heap_04_mixed_if, live_04_mixed_if, "c883_04_mixed_if";
    out_05_two_arm_block_local, san_05_two_arm_block_local, heap_05_two_arm_block_local, live_05_two_arm_block_local, "c883_05_two_arm_block_local";
    out_06_nested_block, san_06_nested_block, heap_06_nested_block, live_06_nested_block, "c883_06_nested_block";
}

// ---- the controls: the named twin, a moved name, an Int field, borrow arms and a shared copy, right on the base and on the head ----
#[test]
fn pin_c1_named_twin() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_moved_name_block() {
    pinned("c883_c2_moved_name_block");
}

#[test]
fn pin_c3_int_field() {
    pinned("c883_c3_int_field");
}

#[test]
fn pin_c4_borrow_arms() {
    pinned("c883_c4_borrow_arms");
}

#[test]
fn pin_c5_shared_copy() {
    pinned("c883_c5_shared_copy");
}

#[test]
fn b683_block_yielded_owned_temp_to_borrow_param_keeps_flat_live_and_bounded_rss() {
    let block_src = r#"
fn h(b: borrow Bytes): Int { bytes_len(b) }
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        t = t + h({ var b = bytes_new(4096); b });
        i = i + 1;
    }
    print(t);
}
"#;
    let mixed_src = r#"
fn h(b: borrow Bytes): Int { bytes_len(b) }
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        t = t + h({ var b = bytes_new(4096); b });
        t = t + h({ let b = bytes_new(4096); b });
        t = t + h(if i % 2 == 0 { bytes_new(4096) } else { var b = bytes_new(4096); b });
        i = i + 1;
    }
    print(t);
}
"#;
    let ctl_src = r#"
fn h(b: borrow Bytes): Int { bytes_len(b) }
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        t = t + h(bytes_new(4096));
        i = i + 1;
    }
    print(t);
}
"#;
    let dir = scratch();
    let run_stats = |tag: &str, body: &str, n: u32, check_interp: bool| -> (PathBuf, u64, u64) {
        let prog = dir.join(format!("{tag}_{n}.cm"));
        fs::write(&prog, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = dir.join(format!("{tag}_{n}.c"));
        emit(&prog, &c, &[], true);
        let exe = dir.join(format!("{tag}_{n}"));
        cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
        let out = Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        let _ = fs::remove_file(&exe);
        let err = text(&out.stderr);
        assert!(out.status.success(), "{tag} n={n}: {}", head(&err, 800));
        if check_interp {
            assert_eq!(printed(&text(&out.stdout)), interp(&prog), "{tag} n={n}: interp mismatch");
        }
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
        let pk: u64 = line.split(" peak_live_bytes=").nth(1).and_then(|r| r.split(' ').next()).expect("peak").parse().expect("u64");
        (prog, lv, pk)
    };
    let (_, b200, _) = run_stats("b683_blk", block_src, 200, true);
    let (_, b400, _) = run_stats("b683_blk", block_src, 400, true);
    let (mprog, m200, _) = run_stats("b683_mix", mixed_src, 200, true);
    let (_, m400, _) = run_stats("b683_mix", mixed_src, 400, true);
    assert_eq!((b200, b400), (6, 6), "b683_blk live grew: ({b200}, {b400})");
    assert_eq!((m200, m400), (6, 6), "b683_mix live grew: ({m200}, {m400})");

    let (_, b200k, pk_blk) = run_stats("b683_blk200k", block_src, 200_000, false);
    let (_, c200k, pk_ctl) = run_stats("b683_ctl200k", ctl_src, 200_000, false);
    eprintln!("b683 200k: block live={b200k} peak_live_bytes={pk_blk}; ctl live={c200k} peak_live_bytes={pk_ctl}");
    assert_eq!((b200k, c200k), (6, 6));
    assert!(pk_blk <= pk_ctl * 2, "peak_live_bytes {pk_blk} exceeded 2x control {pk_ctl}");

    let c_san = dir.join("b683_san.c");
    emit(&mprog, &c_san, &[], false);
    let want = interp(&mprog);
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("b683_san_{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c_san, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("san");
        let _ = fs::remove_file(&exe);
        let err = text(&out.stderr);
        if let Some(msg) = common::sanitizer_setup_error(&err) {
            panic!("b683 {opt}: {msg}");
        }
        assert!(out.status.success() && !REPORTS.iter().any(|m| err.contains(m)), "b683 {opt}: {}", head(&err, 800));
        assert_eq!(text(&out.stdout), want);
    }
}

/// B-2160: pin the wider lane 883 `y`-probe shapes (owned parameter `y12`, early `return` `y07`, `?` `y08`, and nested `match` `y10`).
#[test]
fn pin_y_probes_return_question_mark_and_nested_match() {
    let y07_y12_src = r#"
fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }
unique type N { buf: Bytes, k: Int, next: Option[N] }
fn mkn(i: Int): N { var b = bytes_new(64); bytes_set(b, 1, 3); N { buf: b, k: i, next: None } }
fn early_ret(i: Int, m: N): Int {
    let t = {
        let x = mkn(i);
        if i % 7 == 0 { return peek(m.buf) + i; }
        x
    }.buf;
    peek(t) + i
}
fn owned_param_if(i: Int, m: N): Int {
    let t = (if i % 2 == 0 { m } else { mkn(i) }).buf;
    peek(t) + i
}
pub fn main() {
    let n = 200;
    var i = 0;
    var total = 0;
    while i < n {
        total = total + early_ret(i, mkn(i + 1)) + owned_param_if(i, mkn(i + 2));
        i = i + 1;
    }
    print(i, total);
}
"#;
    let y08_y10_src = r#"
fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }
unique type N { buf: Bytes, k: Int, next: Option[N] }
fn mkn(i: Int): N { var b = bytes_new(64); bytes_set(b, 1, 3); N { buf: b, k: i, next: None } }
struct E { code: Int }
impl Error for E { code: "E_Q", retryable: false, personal: false }
fn mkq(i: Int): Result[E, N] { if i % 5 == 0 { Err(E { code: 1 }) } else { Ok(mkn(i)) } }
fn try_arm(i: Int): Result[E, Int] {
    let t = (if i % 2 == 0 { let w = mkq(i)?; w } else { mkn(i) }).buf;
    Ok(peek(t) + i)
}
fn nested_match_arm(i: Int, m: N): Int {
    let k = i % 3;
    let t = (match k {
        0 => { let a = { let b = m; b }; a },
        1 => mkn(i),
        _ => { let x = mkn(i); x },
    }).buf;
    peek(t) + i
}
pub fn main() {
    let n = 200;
    var i = 0;
    var total = 0;
    while i < n {
        let q = match try_arm(i) { Ok(v) => v, Err(_) => i };
        total = total + q + nested_match_arm(i, mkn(i + 1));
        i = i + 1;
    }
    print(i, total);
}
"#;
    let dir = scratch();
    for (tag, body) in [("y07_y12", y07_y12_src), ("y08_y10", y08_y10_src)] {
        let mut live_counts = Vec::new();
        for n in [200u32, 400u32] {
            let src = dir.join(format!("pin_{tag}_{n}.cm"));
            fs::write(&src, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write y probe");
            let want = interp(&src);
            let c_live = dir.join(format!("pin_{tag}_{n}_live.c"));
            emit(&src, &c_live, &[], true);
            let exe_live = dir.join(format!("pin_{tag}_{n}_live"));
            cc(&c_live, &exe_live, &["-O2", "-Wall", "-Werror"]);
            let out = Command::new(&exe_live).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run live");
            let _ = fs::remove_file(&exe_live);
            let err = text(&out.stderr);
            assert!(out.status.success(), "{tag} n={n} live: {}", head(&err, 800));
            assert_eq!(printed(&text(&out.stdout)), want, "{tag} n={n}: interp mismatch");
            let line = err.lines().find(|l| l.starts_with("stats:")).expect("stats line");
            let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
            live_counts.push(lv);
        }
        assert_eq!(live_counts[0], live_counts[1], "{tag}: live blocks grew: ({}, {})", live_counts[0], live_counts[1]);
        assert_eq!(live_counts[0], 6, "{tag}: expected flat live=6, got {}", live_counts[0]);

        let src200 = dir.join(format!("pin_{tag}_200.cm"));
        let want200 = interp(&src200);
        let c_san = dir.join(format!("pin_{tag}_san.c"));
        emit(&src200, &c_san, &[], false);
        for opt in ["-O0", "-O2"] {
            let exe = dir.join(format!("pin_{tag}_san_{opt}"));
            let mut flags = vec![opt];
            flags.extend(SAN_FLAGS);
            cc(&c_san, &exe, &flags);
            let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run san");
            let _ = fs::remove_file(&exe);
            let err = text(&out.stderr);
            if let Some(msg) = common::sanitizer_setup_error(&err) {
                panic!("{tag} {opt}: {msg}");
            }
            assert!(out.status.success() && !REPORTS.iter().any(|m| err.contains(m)), "{tag} {opt}: {}", head(&err, 800));
            assert_eq!(text(&out.stdout), want200, "{tag} {opt}: stdout mismatch");
        }

        let c_heap = dir.join(format!("pin_{tag}_heap.c"));
        emit(&src200, &c_heap, &["--debug-heap"], false);
        let exe_heap = dir.join(format!("pin_{tag}_heap"));
        cc(&c_heap, &exe_heap, &["-O0", "-g", "-Wall", "-Werror"]);
        let out = Command::new(&exe_heap)
            .current_dir(&dir)
            .env("CAIMAN_HEAP_DUMP", dir.join(format!("pin_{tag}_heap.dump.jsonl")))
            .env("CAIMAN_ALLOC_REPORT", dir.join(format!("pin_{tag}_heap.report.json")))
            .output()
            .expect("run heap");
        let _ = fs::remove_file(&exe_heap);
        let err = text(&out.stderr);
        assert!(!err.lines().any(|l| l.contains("not live")), "{tag} debug-heap: {}", head(&err, 800));
        assert!(out.status.success(), "{tag} debug-heap exit: {}", head(&err, 800));
        assert_eq!(text(&out.stdout), want200, "{tag} debug-heap stdout mismatch");
    }
}
