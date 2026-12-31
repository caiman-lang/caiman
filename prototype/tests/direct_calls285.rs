//! Lane 285: direct step calls between state machines (`cgen.rs` `call_user`). A call from a state machine to another state machine
//! whose height in the state-machine call graph is at most `DIRECT_CALL_DEPTH` (256) is emitted as
//! `f->h.state = k; { int rt_r = X_step(f->h.child); if (rt_r != RT_RET) return rt_r; rt_tasks[rt_cur]->nframes--; } Rk: ;`
//! instead of `return RT_CALL;` through the scheduler. `CAIMAN_DIRECT_CALLS=0` (read by the compiler at emit time) restores the
//! old lowering, so each test can also compare the two lowerings.
//!
//! * `chain_of_three_has_no_rt_call`: a 3-deep chain that never suspends has no `return RT_CALL;` and its `steps` counter does not
//!   grow with the loop count (the old lowering charges two scheduler steps per call).
//! * `cancel_while_callee_suspended`, `cancel_during_direct_chain`: a worker cancelled at every yield position of a chain a -> b -> c
//!   (c yields; b holds a resource with `on_unwind`; every level holds a Bytes) prints what the interpreter prints, under ASan, UBSan
//!   and LeakSanitizer.
//! * `on_unwind_deadline_abandon_in_chain`: the same chain with `on_unwind` deadlines that cut the handler (abandon) or let it run.
//! * `depth_over_256_falls_back`: 300 nested state machines; the 44 outermost calls (main -> f0 .. f43) keep `return RT_CALL;`, the inner ones are direct.
//! * `no_frame_only_on_c_stack`: see the comment on that test.
//!
//! Generated files go to `scratch/direct_calls285/` (git-ignored).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 300;
const SAN: [&str; 7] = ["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer", "-Wall", "-Werror"];

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/direct_calls285"), "run"))
}

fn output(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

/// `src` written to the scratch directory as `<name>.cm`.
fn write(name: &str, src: &str) -> PathBuf {
    let p = scratch().join(format!("{name}.cm"));
    fs::write(&p, src).unwrap();
    p
}

/// The C text of `cm`, emitted with `CAIMAN_DIRECT_CALLS=<direct>`; the file is `<cm>.<tag>.c`.
fn emit(cm: &Path, direct: bool) -> PathBuf {
    let tag = if direct { "direct" } else { "old" };
    let c = cm.with_extension(format!("{tag}.c"));
    let o = output(Command::new(BIN).env("CAIMAN_DIRECT_CALLS", if direct { "1" } else { "0" }).arg("--emit-c").arg(cm).arg("-o").arg(&c), "--emit-c");
    assert!(o.status.success(), "--emit-c failed for {}: {}", cm.display(), String::from_utf8_lossy(&o.stderr));
    c
}

/// `c` compiled by gcc with `flags`.
fn compile(c: &Path, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension("bin");
    let o = output(Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(c).arg("-lm"), "gcc");
    assert!(o.status.success(), "gcc failed for {}: {}", c.display(), String::from_utf8_lossy(&o.stderr));
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

fn run_bin(bin: &Path, stats: bool) -> Run {
    let mut cmd = Command::new(bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    if stats {
        cmd.env("CAIMAN_STATS", "1");
    }
    let o = output(&mut cmd, "run");
    Run { stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned(), code: o.status.code() }
}

fn interpret(cm: &Path) -> Run {
    let o = output(Command::new(BIN).arg(cm), "interpreter");
    Run { stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned(), code: o.status.code() }
}

/// The `key=value` pairs of the `stats:` line on stderr.
fn stats(r: &Run) -> HashMap<String, u64> {
    let line = r.stderr.lines().find(|l| l.starts_with("stats: ")).unwrap_or_else(|| panic!("no stats line in: {}", r.stderr));
    line.split_whitespace().skip(1).filter_map(|kv| kv.split_once('=')).filter_map(|(k, v)| v.parse().ok().map(|v| (k.to_string(), v))).collect()
}

fn no_sanitizer_report(label: &str, r: &Run) {
    assert!(!r.stderr.contains("Sanitizer") && !r.stderr.contains("runtime error"), "{label}: sanitizer report: {}", r.stderr);
}

/// Both lowerings, built under ASan and UBSan with leak detection, print what the interpreter prints, exit with its status and
/// write no sanitizer report. Returns the C text of the direct lowering.
fn check_against_interpreter(label: &str, cm: &Path) -> String {
    let want = interpret(cm);
    assert_eq!(want.code, Some(0), "{label}: the interpreter failed: {}", want.stderr);
    let mut direct_text = String::new();
    for direct in [true, false] {
        let c = emit(cm, direct);
        let run = run_bin(&compile(&c, &SAN), false);
        let what = format!("{label} (direct calls {})", if direct { "on" } else { "off" });
        no_sanitizer_report(&what, &run);
        assert_eq!(run.code, want.code, "{what}: exit status differs from the interpreter: {}", run.stderr);
        assert_eq!(run.stdout, want.stdout, "{what}: C differs from the interpreter");
        if direct {
            direct_text = fs::read_to_string(&c).unwrap();
        }
    }
    direct_text
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 1. a chain that never suspends

fn chain_program(n: u32) -> String {
    format!(
        r#"fn c(n: Int, s: Bool): Int with Suspend {{ if s {{ yield(); }} n + 1 }}
fn b(n: Int, s: Bool): Int with Suspend {{ c(n, s) * 2 }}
fn a(n: Int, s: Bool): Int with Suspend {{ b(n, s) + 3 }}
pub fn main() with Suspend {{
    var i = 0;
    var t = 0;
    while i < {n} {{ t = t + a(i, false); i = i + 1; }}
    print(t);
}}
"#
    )
}

#[test]
fn chain_of_three_has_no_rt_call() {
    let mut steps = HashMap::new();
    for n in [10u32, 1000] {
        let cm = write(&format!("chain3_{n}"), &chain_program(n));
        let text = fs::read_to_string(emit(&cm, true)).unwrap();
        assert!(!text.contains("return RT_CALL;"), "chain3_{n}: the direct lowering still emits `return RT_CALL;`");
        assert!(text.contains("_step(f->h.child)"), "chain3_{n}: no direct call is emitted");
        let want = interpret(&cm);
        for direct in [true, false] {
            let c = emit(&cm, direct);
            let run = run_bin(&compile(&c, &["-O1"]), true);
            assert_eq!(run.stdout, want.stdout, "chain3_{n} (direct {direct}): C differs from the interpreter");
            steps.insert((n, direct), stats(&run)["steps"]);
        }
        // The same program under the sanitizers, both lowerings.
        check_against_interpreter(&format!("chain3_{n}"), &cm);
    }
    eprintln!(
        "chain3 steps: direct calls n=10: {}, n=1000: {}; CAIMAN_DIRECT_CALLS=0 n=10: {}, n=1000: {} (3 calls per round, {} steps per call)",
        steps[&(10, true)],
        steps[&(1000, true)],
        steps[&(10, false)],
        steps[&(1000, false)],
        (steps[&(1000, false)] - steps[&(10, false)]) as f64 / (3.0 * 990.0)
    );
    assert_eq!(steps[&(10, true)], steps[&(1000, true)], "steps grow with the loop count");
    assert!(steps[&(1000, true)] <= 2, "a chain that never suspends takes {} scheduler steps", steps[&(1000, true)]);
    // The old lowering charges two scheduler steps per call (the callee's first step, the caller's resume).
    assert!(steps[&(1000, false)] >= 3 * 1000 * 2, "the old lowering took only {} steps", steps[&(1000, false)]);
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 2. cancellation

/// A worker that runs a -> b -> c three times. `c` yields twice and holds a Bytes; `b` holds a resource with an `on_unwind` and a
/// Bytes; `a` holds a Bytes. `main` spawns the worker and cancels it after k yields of its own, for every k from 0 to 12: the cancel
/// lands before the worker's first statement (k = 0), while c is suspended (the callee frame and its two callers' frames are live),
/// and between the chain calls (the frames are freed by the return path). `ENTRY` is the extra yield before a call into the chain.
fn cancel_program(entry_yield: bool) -> String {
    let (pre_a, pre_b) = if entry_yield { ("yield();", "yield();") } else { ("", "") };
    format!(
        r#"resource type Link closes AppError {{ fd: Int, on_unwind(self) deadline 50 {{ print("unwinding fd", self.fd); discard self.close(); }} }}
impl Error for AppError {{ code: "E_IO", retryable: false, personal: false }}
fn c(n: Int): Int with Suspend {{
    var buf = bytes_new(32);
    print("c enter", n);
    yield();
    print("c mid", n);
    yield();
    print("c leave", n);
    n + bytes_len(buf)
}}
fn b(n: Int): Int with Suspend {{
    let l = Link{{fd: n}};
    var buf = bytes_new(16);
    {pre_b}
    let r = c(n + 1) + bytes_len(buf);
    discard l.close();
    r
}}
fn a(n: Int): Int with Suspend {{
    var buf = bytes_new(8);
    {pre_a}
    let r = b(n + 1) + bytes_len(buf);
    r
}}
fn worker(): Int with Suspend {{
    var t = 0;
    var i = 0;
    while i < 3 {{
        t = t + a(i);
        i = i + 1;
    }}
    print("worker done", t);
    t
}}
pub fn main() with Spawn, Suspend {{
    var k = 0;
    while k <= 12 {{
        let h = spawn worker();
        var r = 0;
        while r < k {{
            yield();
            r = r + 1;
        }}
        cancel(h);
        yield();
        print("cancelled after", k);
        k = k + 1;
    }}
    print("done")
}}
"#
    )
}

#[test]
fn cancel_while_callee_suspended() {
    let cm = write("cancel_suspended", &cancel_program(false));
    let text = check_against_interpreter("cancel_suspended", &cm);
    assert!(text.contains("_step(f->h.child)"), "the program has no direct call");
    assert!(!text.contains("return RT_CALL;"), "the chain falls back to the scheduler");
    // The sweep reaches the cancel at every suspension of c: both of its `unwinding` lines and a completed round appear.
    let out = interpret(&cm).stdout;
    assert!(out.contains("c mid 2\nunwinding fd 1\n"), "no cancel landed while c was suspended after its second print");
    assert!(out.contains("c enter 2\nunwinding fd 1\n"), "no cancel landed while c was suspended at its first yield");
    assert!(out.contains("worker done"), "no worker completed (the sweep is too short)");
}

/// The cancel takes effect at the next checkpoint, a function entry: `a` and `b` yield before they call down, so some k lands the
/// cancel while the chain is being entered (a's frame exists, b's or c's has not run its first statement).
#[test]
fn cancel_during_direct_chain() {
    let cm = write("cancel_entry", &cancel_program(true));
    let text = check_against_interpreter("cancel_entry", &cm);
    assert!(text.contains("_step(f->h.child)"), "the program has no direct call");
    let out = interpret(&cm).stdout;
    assert!(out.contains("cancelled after 1\nunwinding fd 1\ncancelled after 2\n"), "no cancel landed in b after its resource was bound and before c was entered");
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 3. on_unwind deadline abandon

/// The `on_unwind` of `Link` runs a 40-round loop under a deadline of DL operations: a short deadline abandons it in the middle
/// (`rt_abandon_log`, `longjmp(rt_abandon_jb)`), a long one lets it print. The resource sits in `b`, in the middle of the chain.
fn abandon_program(deadline: u32) -> String {
    format!(
        r#"resource type Link closes AppError {{ fd: Int, on_unwind(self) deadline {deadline} {{
    var i = 0;
    var s = 0;
    while i < 40 {{ s = s + i; i = i + 1; }}
    print("handler ran", s);
    discard self.close();
}} }}
impl Error for AppError {{ code: "E_IO", retryable: false, personal: false }}
fn c(n: Int): Int with Suspend {{
    var buf = bytes_new(32);
    yield();
    yield();
    n + bytes_len(buf)
}}
fn b(n: Int): Int with Suspend {{
    let l = Link{{fd: n}};
    var buf = bytes_new(16);
    let r = c(n + 1) + bytes_len(buf);
    discard l.close();
    r
}}
fn a(n: Int): Int with Suspend {{
    var buf = bytes_new(8);
    b(n + 1) + bytes_len(buf)
}}
fn worker(): Int with Suspend {{
    var t = 0;
    var i = 0;
    while i < 3 {{ t = t + a(i); i = i + 1; }}
    t
}}
pub fn main() with Spawn, Suspend {{
    var k = 0;
    while k <= 7 {{
        let h = spawn worker();
        var r = 0;
        while r < k {{ yield(); r = r + 1; }}
        cancel(h);
        yield();
        print("cancelled after", k);
        k = k + 1;
    }}
    print("done")
}}
"#
    )
}

#[test]
fn on_unwind_deadline_abandon_in_chain() {
    let mut ran = Vec::new();
    for dl in [10u32, 60, 100_000] {
        let cm = write(&format!("abandon_{dl}"), &abandon_program(dl));
        let text = check_against_interpreter(&format!("abandon_{dl}"), &cm);
        assert!(text.contains("_step(f->h.child)") && !text.contains("return RT_CALL;"), "abandon_{dl}: the chain is not direct");
        ran.push(interpret(&cm).stdout.matches("handler ran").count());
    }
    // A deadline of 10 abandons every handler, a deadline of 100000 completes every handler of a worker that held the resource.
    assert_eq!(ran[0], 0, "the short deadline did not abandon the handler");
    assert!(ran[2] > 0, "the long deadline never ran the handler");
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 4. depth over 256

const DEEP: usize = 300;

/// f0 -> f1 -> ... -> f299, f299 yields: every one is a state machine. The height of f_i (a leaf has height 1) is 300 - i, so the
/// 256 calls into f_i for i >= 44 (height at most 256) are direct and the 44 calls into f_0 .. f_43 (main -> f0 included) are not.
fn deep_program() -> String {
    let mut s = String::new();
    s.push_str(&format!("fn f{}(n: Int): Int with Suspend {{ yield(); n + 1 }}\n", DEEP - 1));
    for i in (0..DEEP - 1).rev() {
        s.push_str(&format!("fn f{i}(n: Int): Int with Suspend {{ f{}(n) + 1 }}\n", i + 1));
    }
    s.push_str("pub fn main() with Suspend {\n    var i = 0;\n    while i < 3 { print(f0(i)); i = i + 1; }\n}\n");
    s
}

/// No sanitizers here (300 functions under ASan are slow to build): plain `-O1` builds of both lowerings are compared with the
/// interpreter, and the number of scheduler steps must drop.
#[test]
fn depth_over_256_falls_back() {
    let cm = write("deep300", &deep_program());
    let want = interpret(&cm);
    assert_eq!(want.code, Some(0), "{}", want.stderr);
    let direct = emit(&cm, true);
    let text = fs::read_to_string(&direct).unwrap();
    let falls_back = text.matches("return RT_CALL;").count();
    let directs = text.matches("_step(f->h.child)").count();
    eprintln!("deep300: {falls_back} calls fall back to RT_CALL, {directs} are direct");
    assert_eq!(falls_back, 44, "the number of calls that stay in the scheduler");
    assert_eq!(directs, DEEP - 44, "the number of direct calls");
    let mut steps = Vec::new();
    for d in [true, false] {
        let c = emit(&cm, d);
        let run = run_bin(&compile(&c, &["-O1"]), true);
        assert_eq!(run.code, want.code, "direct {d}: {}", run.stderr);
        assert_eq!(run.stdout, want.stdout, "direct {d}: C differs from the interpreter");
        steps.push(stats(&run)["steps"]);
    }
    eprintln!("deep300 steps: direct {} old {}", steps[0], steps[1]);
    assert!(steps[0] < steps[1], "the direct calls below the cut did not save scheduler steps");
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 5. no frame is reachable only from the C stack

/// A callee frame that a direct call has created is pushed on the task frame stack (`rt_push_child`) before `X_step` is called, and
/// popped (`nframes--`) only after `X_step` returned `RT_RET`. So while a direct callee is suspended, or while the cancellation of
/// the task unwinds it, the frame is on the task's frame stack. `rt_begin_unwind` walks that stack to drop and free every frame, and
/// the deadline abandon (`rt_abandon_log`, then `longjmp(rt_abandon_jb)` over the C frames of the chain) frees the frames of the
/// log and the stack. A frame that existed only as a C local or a pointer in a C stack frame would be neither dropped nor freed: its
/// Bytes and its resource slot would stay allocated, `live` would stay above the old lowering's count and LeakSanitizer would report
/// the block at exit (the C stack holds the only pointer, and it is gone). So (a) no leak under LeakSanitizer in cancel, abandon
/// and complete runs and (b) the allocator's `frees` and `live` equal the old lowering's for the same program show that every
/// frame the direct lowering allocated was freed by the same paths.
#[test]
fn no_frame_only_on_c_stack() {
    let programs = [("cancel_suspended", cancel_program(false)), ("cancel_entry", cancel_program(true)), ("abandon_10", abandon_program(10)), ("abandon_60", abandon_program(60))];
    for (label, src) in programs {
        let cm = write(&format!("live_{label}"), &src);
        let want = interpret(&cm);
        let mut by_mode = Vec::new();
        for direct in [true, false] {
            let c = emit(&cm, direct);
            // Under LeakSanitizer: no frame, Bytes or resource block outlives the program.
            let asan = run_bin(&compile(&c, &SAN), false);
            no_sanitizer_report(&format!("{label} direct {direct}"), &asan);
            assert_eq!(asan.stdout, want.stdout, "{label} direct {direct}: C differs from the interpreter");
            // The allocator's own count.
            let plain = run_bin(&compile(&c, &["-O1"]), true);
            assert_eq!(plain.stdout, want.stdout);
            let st = stats(&plain);
            by_mode.push((st["allocs"], st["frees"], st["live"]));
        }
        eprintln!("{label}: direct (allocs, frees, live) = {:?}, old = {:?}", by_mode[0], by_mode[1]);
        assert_eq!(by_mode[0].2, by_mode[1].2, "{label}: `live` at exit differs from the old lowering: a frame is not freed");
        assert_eq!(by_mode[0].0 - by_mode[0].1, by_mode[1].0 - by_mode[1].1, "{label}: allocs - frees differs from the old lowering");
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 6. a split build whose chunks call a state machine of another chunk (the Opus review of lane 285, finding D)

/// With one function per chunk every call of the chain crosses a chunk, where the callee's frame type is only declared: the
/// caller frees the callee with the generic free, and the chunks compile, link and print what the interpreter prints.
#[test]
fn split_build_calls_across_chunks() {
    let cm = write("split_chain", &chain_program(50));
    let want = interpret(&cm);
    for direct in [true, false] {
        let dir = scratch().join(format!("split_{}", if direct { "direct" } else { "old" }));
        let _ = fs::remove_dir_all(&dir);
        let o = output(
            Command::new(BIN).env("CAIMAN_DIRECT_CALLS", if direct { "1" } else { "0" }).arg("--emit-c-split").arg(&cm).arg("--out-dir").arg(&dir).args(["--chunk-fns", "1"]),
            "--emit-c-split",
        );
        assert!(o.status.success(), "--emit-c-split failed: {}", String::from_utf8_lossy(&o.stderr));
        let mut objs = Vec::new();
        let mut srcs: Vec<PathBuf> = fs::read_dir(&dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().map_or(false, |x| x == "c")).collect();
        srcs.sort();
        for src in &srcs {
            let obj = src.with_extension("o");
            let cc = output(Command::new("gcc").args(["-O1", "-Wall", "-Werror", "-c", "-o"]).arg(&obj).arg(src), "gcc");
            assert!(cc.status.success(), "gcc failed on {}: {}", src.display(), String::from_utf8_lossy(&cc.stderr));
            objs.push(obj);
        }
        let bin = dir.join("prog");
        let link = output(Command::new("gcc").arg("-o").arg(&bin).args(&objs).arg("-lm"), "link");
        assert!(link.status.success(), "link failed: {}", String::from_utf8_lossy(&link.stderr));
        let run = run_bin(&bin, false);
        assert_eq!(run.stdout, want.stdout, "split build (direct calls {}) differs from the interpreter", direct);
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// 7. a string literal that spells a negated resume state (the Opus re-review of lane 285, defect 1)

/// The resume states of direct calls are recorded where they are made, not found in the step text: a literal holding
/// `f->h.state = -1;` must not turn the `case 1` of a `yield` into `case -1` (C would restart `main` on every resume).
#[test]
fn a_literal_that_spells_a_negated_state_changes_nothing() {
    let cm = write("literal_state", "fn g(): Int with Suspend { yield(); 5 }\npub fn main() with Suspend { let s = \"f->h.state = -1;\"; yield(); print(s); print(g()); }\n");
    check_against_interpreter("literal_state", &cm);
}
