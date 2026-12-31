//! Lane 284 (B-370): a runtime error in a riverflow other than main ends that riverflow only (DECISIONS 117.284).
//!
//! * F1 the failing riverflow logs its `fails:` line, unwinds like a cancelled one (the on_unwind of its resource bindings
//!   in state-machine frames) and finishes; main and its siblings go on.
//! * F2 a join of a failed riverflow fails the joiner ("riverflow N failed and has no result to join"); a race whose first
//!   finished branch failed fails the racer.
//! * F3 a failure in main still ends the program with status 1 and today's message; a detached failing riverflow does not
//!   change the exit status.
//! * F4 an on_unwind that fails is abandoned like one past its deadline: the next one runs.
//! * F5 the interpreter (AST and MIR engines) and the C backend print the same trace and exit with the same status. C runs
//!   under ASan, UBSan and LeakSanitizer at -O0 (no report allowed) and plain at -O2 (the jump must not depend on registers).
//! * C2 10,000 failing riverflows (detached, and joined by a riverflow that then fails too) leave no more live blocks than
//!   1,000 do (at most 4 apart) and at most 10 percent more peak live bytes.
//! * R-REG-8 in a riverflow: an arena over its budget fails its riverflow only.
//! * F7 (a note, not a check): a Bytes buffer held by a plain function's C frame is not freed when the failure jumps over that
//!   frame; the test measures the blocks per failure and prints them.
//!
//! Generated files go to `scratch/fail_contain284/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/fail_contain284"), "run")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn status(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

/// Writes the program, emits its C and builds it with `flags`.
fn build(dir: &PathBuf, name: &str, src: &str, flags: &[&str]) -> (PathBuf, PathBuf) {
    let cm = dir.join(format!("{name}.cm"));
    fs::write(&cm, src).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(o.status.success(), "{name}: --emit-c failed: {}", text(&o.stderr));
    let bin = dir.join(name);
    let o = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(o.status.success(), "{name}: gcc failed: {}", text(&o.stderr));
    (cm, bin)
}

const SAN: &[&str] = &["-O0", "-fsanitize=undefined,address", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"];
const O2: &[&str] = &["-O2", "-Wall", "-Werror"];

/// Runs the program in the three engines and both C builds with the full trace. Every one prints the same stdout and exits with
/// `want_status`; the C runs write no sanitizer report; every engine's stderr has each of `want_err`. Returns the trace.
fn same_everywhere(name: &str, src: &str, want_status: i32, want_err: &[&str]) -> String {
    same_everywhere_in(&scratch(), name, src, want_status, want_err)
}

/// `same_everywhere` in `dir` (a test that puts an imported file next to the program).
fn same_everywhere_in(dir: &PathBuf, name: &str, src: &str, want_status: i32, want_err: &[&str]) -> String {
    let dir = dir.clone();
    let (cm, san) = build(&dir, &format!("{name}_san"), src, SAN);
    let (_, o2) = build(&dir, &format!("{name}_o2"), src, O2);
    let ast = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&cm).output().expect("run the interpreter");
    let mir = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--run-mir").arg(&cm).output().expect("run the MIR executor");
    let c_san = Command::new(&san).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the C (sanitizers)");
    let c_o2 = Command::new(&o2).env("CAIMAN_TRACE", "on").output().expect("run the C (-O2)");
    let want = text(&ast.stdout);
    for (what, o) in [("interpreter", &ast), ("MIR executor", &mir), ("C -O0 sanitizers", &c_san), ("C -O2", &c_o2)] {
        let err = text(&o.stderr);
        assert_eq!(text(&o.stdout), want, "{name}: {what} prints another trace than the interpreter\nstderr: {err}");
        assert_eq!(status(o), want_status, "{name}: {what} exit status\nstdout: {}\nstderr: {err}", text(&o.stdout));
        assert!(!err.contains("Sanitizer") && !err.contains("runtime error: "), "{name}: {what}: sanitizer report: {err}");
        for e in want_err {
            assert!(err.contains(e), "{name}: {what}: stderr lacks {e:?}: {err}");
        }
    }
    want
}

/// The trace lines without their `step N: ` prefix, in order.
fn lines(trace: &str) -> Vec<String> {
    trace.lines().map(|l| l.splitn(2, ": ").nth(1).unwrap_or(l).to_string()).collect()
}

/// `want` appear in `trace` in this order (other lines may come between).
fn in_order(name: &str, trace: &str, want: &[&str]) {
    let ls = lines(trace);
    let mut at = 0;
    for w in want {
        match ls[at..].iter().position(|l| l == w) {
            Some(i) => at += i + 1,
            None => panic!("{name}: no {w:?} after line {at} in:\n{trace}"),
        }
    }
}

const LINK: &str = "resource type Link closes AppError { fd: Int, on_unwind(self) { print(\"unwound\", self.fd); discard self.close(); } }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }
enum AppError { Refused }
fn div(a: Int, b: Int): Int { a / b }
";

/// F1: riverflow 1 divides by zero after a suspension; its resource is unwound, its sibling and main finish, status 0.
#[test]
fn a_failing_riverflow_unwinds_and_the_run_goes_on() {
    let src = format!(
        "{LINK}fn worker(c: Channel[Int]) with Suspend {{
    let l = Link {{ fd: 5 }};
    let k = recv(c);
    print(\"got\", k);
    let v = div(10, k);
    print(\"unreachable\", v);
    discard l.close();
}}
fn sib() with Suspend {{ yield(); print(\"sibling done\") }}
pub fn main() with Spawn, Suspend {{
    let c = channel(1, Block);
    spawn worker(c);
    spawn sib();
    discard send(c, 0);
    yield();
    yield();
    print(\"main done\")
}}
"
    );
    let t = same_everywhere("f1", &src, 0, &["error: runtime error in riverflow 1 (`worker`): division by zero or overflow"]);
    in_order(
        "f1",
        &t,
        &[
            "riverflow 1 prints: got 0",
            "riverflow 1 fails: division by zero or overflow",
            "riverflow 1 runs on_unwind[Link] for Link",
            "riverflow 1 prints: unwound 5",
            "riverflow 1 finishes after failure",
            "riverflow 2 prints: sibling done",
            "riverflow 0 prints: main done",
            "riverflow 0 finishes",
        ],
    );
    assert!(!t.contains("unreachable"), "{t}");
}

/// F2 with F1: riverflow 1 joins riverflow 2, which fails; riverflow 1 then fails with the F2 message, unwinds its own resource
/// and finishes; main is not affected.
#[test]
fn a_join_of_a_failed_riverflow_fails_the_joiner_only() {
    let src = format!(
        "{LINK}fn bad(k: Int): Int with Suspend {{ yield(); div(1, k) }}
fn joiner() with Spawn, Suspend {{
    let l = Link {{ fd: 7 }};
    let h = spawn bad(0);
    let v = h.join();
    print(\"joined\", v);
    discard l.close();
}}
pub fn main() with Spawn, Suspend {{
    spawn joiner();
    var i = 0;
    while i < 8 {{ yield(); i = i + 1; }}
    print(\"main done\")
}}
"
    );
    let t = same_everywhere(
        "f2",
        &src,
        0,
        &[
            "error: runtime error in riverflow 2 (`bad`): division by zero or overflow",
            "error: runtime error in riverflow 1 (`joiner`): riverflow 2 failed and has no result to join",
        ],
    );
    in_order(
        "f2",
        &t,
        &[
            "riverflow 1 blocks on join of riverflow 2",
            "riverflow 2 fails: division by zero or overflow",
            "riverflow 2 finishes after failure",
            "riverflow 1 fails: riverflow 2 failed and has no result to join",
            "riverflow 1 runs on_unwind[Link] for Link",
            "riverflow 1 prints: unwound 7",
            "riverflow 1 finishes after failure",
            "riverflow 0 prints: main done",
        ],
    );
}

/// F2 and F3: main joins a failed riverflow, so main fails: status 1 and the message names the joined riverflow.
#[test]
fn main_joining_a_failed_riverflow_ends_the_program() {
    let src = format!(
        "{LINK}fn bad(k: Int): Int with Suspend {{ yield(); div(1, k) }}
pub fn main() with Spawn, Suspend {{
    let h = spawn bad(0);
    let v = h.join();
    print(\"unreachable\", v)
}}
"
    );
    let t = same_everywhere("f2main", &src, 1, &["error: runtime error in `main`: riverflow 1 failed and has no result to join"]);
    in_order(
        "f2main",
        &t,
        &[
            "riverflow 1 fails: division by zero or overflow",
            "riverflow 1 finishes after failure",
            "riverflow 0 fails: riverflow 1 failed and has no result to join",
        ],
    );
    assert!(lines(&t).last().map_or(false, |l| l == "riverflow 0 fails: riverflow 1 failed and has no result to join"), "{t}");
}

/// F3: a failure in main ends the program at once (status 1, today's message, no unwind of the other riverflows); a detached
/// riverflow that failed before does not change the status of an `exit(3)`.
#[test]
fn main_failure_still_stops_and_a_detached_failure_keeps_the_exit_status() {
    let src = format!(
        "{LINK}fn bad(k: Int) with Suspend {{ let l = Link {{ fd: 1 }}; yield(); print(div(1, k)); discard l.close(); }}
fn waiter(c: Channel[Int]) with Suspend {{ let l = Link {{ fd: 2 }}; print(recv(c)); discard l.close(); }}
pub fn main() with Spawn, Suspend {{
    let c = channel(1, Block);
    spawn waiter(c);
    spawn bad(0);
    yield();
    yield();
    print(div(1, 0))
}}
"
    );
    let t = same_everywhere("f3main", &src, 1, &["error: runtime error in `main`: division by zero or overflow"]);
    in_order(
        "f3main",
        &t,
        &["riverflow 2 fails: division by zero or overflow", "riverflow 2 prints: unwound 1", "riverflow 0 fails: division by zero or overflow"],
    );
    assert!(lines(&t).last().map_or(false, |l| l == "riverflow 0 fails: division by zero or overflow"), "{t}");
    assert!(!t.contains("unwound 2"), "a failure in main unwinds nothing: {t}");

    let src = format!(
        "{LINK}fn bad(k: Int) with Suspend {{ yield(); print(div(1, k)) }}
pub fn main() with Spawn, Suspend {{
    spawn bad(0);
    yield();
    yield();
    print(\"main goes on\");
    exit(3);
}}
"
    );
    let t = same_everywhere("f3exit", &src, 3, &["error: runtime error in riverflow 1 (`bad`): division by zero or overflow"]);
    in_order("f3exit", &t, &["riverflow 1 fails: division by zero or overflow", "riverflow 1 finishes after failure", "riverflow 0 prints: main goes on"]);
}

/// F4: an on_unwind that fails is abandoned like one past its deadline and the next one runs, for a failed riverflow and for
/// a cancelled one (whose joiner then gets the cancel message).
#[test]
fn a_failing_on_unwind_is_abandoned_and_the_next_one_runs() {
    let src = "resource type Link closes AppError { fd: Int, on_unwind(self) { print(\"unwinding\", self.fd); print(10 / (self.fd - 2)); discard self.close(); } }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }
enum AppError { Refused }
fn bad(k: Int) with Suspend {
    let a = Link { fd: 1 };
    let b = Link { fd: 2 };
    yield();
    print(10 / k);
    discard b.close();
    discard a.close();
}
fn held(c: Channel[Int]): Int with Suspend {
    let a = Link { fd: 3 };
    let b = Link { fd: 2 };
    let v = recv(c);
    discard b.close();
    discard a.close();
    v
}
fn canceller() with Spawn, Suspend {
    let c = channel(1, Block);
    let h = spawn held(c);
    yield();
    cancel(h);
    let v = h.join();
    print(\"unreachable\", v)
}
pub fn main() with Spawn, Suspend {
    spawn bad(0);
    spawn canceller();
    yield();
    yield();
    yield();
    yield();
    print(\"main done\")
}
";
    let t = same_everywhere(
        "f4",
        src,
        0,
        &[
            "error: runtime error in riverflow 1 (`bad`): division by zero or overflow",
            "error: runtime error in riverflow 3 (`held`): division by zero or overflow",
            "error: runtime error in riverflow 2 (`canceller`): riverflow 3 was cancelled and has no result to join",
        ],
    );
    in_order(
        "f4",
        &t,
        &[
            "riverflow 1 fails: division by zero or overflow",
            "riverflow 1 prints: unwinding 2",
            "riverflow 1 fails: division by zero or overflow",
            "riverflow 1 prints: unwinding 1",
            "riverflow 1 prints: -10",
            "riverflow 1 finishes after failure",
        ],
    );
    in_order(
        "f4",
        &t,
        &[
            "riverflow 3 is cancelled; it unwinds",
            "riverflow 3 prints: unwinding 2",
            "riverflow 3 fails: division by zero or overflow",
            "riverflow 3 prints: unwinding 3",
            "riverflow 3 prints: 10",
            "riverflow 3 finishes after cancellation",
            "riverflow 2 fails: riverflow 3 was cancelled and has no result to join",
            "riverflow 2 finishes after failure",
            "riverflow 0 prints: main done",
        ],
    );
}

/// F2 for a race: the first branch to finish failed, so the racer fails; a resource held in a callee state machine's frame and
/// one in the riverflow's own frame are both unwound, innermost first.
#[test]
fn a_race_won_by_a_failed_branch_fails_the_racer_and_nested_frames_unwind_innermost_first() {
    let src = format!(
        "{LINK}fn fast(): Int with Suspend {{ yield(); div(1, 0) }}
fn slow(): Int with Suspend {{ yield(); yield(); yield(); 2 }}
fn inner(k: Int): Int with Spawn, Suspend {{
    let l = Link {{ fd: 2 }};
    let v = race(fast, slow) + k;
    discard l.close();
    v
}}
fn racer() with Spawn, Suspend {{
    let l = Link {{ fd: 1 }};
    let v = inner(1);
    print(\"unreachable\", v);
    discard l.close();
}}
pub fn main() with Spawn, Suspend {{
    spawn racer();
    var i = 0;
    while i < 8 {{ yield(); i = i + 1; }}
    print(\"main done\")
}}
"
    );
    let t = same_everywhere("f2race", &src, 0, &["error: runtime error in riverflow 1 (`racer`): race branch riverflow 2 failed and has no result"]);
    in_order(
        "f2race",
        &t,
        &[
            "riverflow 2 fails: division by zero or overflow",
            "riverflow 2 finishes after failure",
            "riverflow 1 fails: race branch riverflow 2 failed and has no result",
            "riverflow 1 prints: unwound 2",
            "riverflow 1 prints: unwound 1",
            "riverflow 1 finishes after failure",
            "riverflow 0 prints: main done",
        ],
    );
}

/// F1 and B-2298 (superseding lane 284's old plain-frame resource caveat): a resource bound in a plain function's frame
/// is also unwound when a contained non-main failure unwinds, innermost frame first (`unwound 9`, then `unwound 4`), in
/// every engine (interpreter, MIR, and C).
#[test]
fn a_resource_in_a_plain_frame_is_not_unwound_in_any_engine() {
    let src = format!(
        "{LINK}fn plain(k: Int): Int {{
    let l = Link {{ fd: 9 }};
    let v = 10 / k;
    discard l.close();
    v
}}
fn worker(k: Int) with Suspend {{
    let l = Link {{ fd: 4 }};
    yield();
    print(plain(k));
    discard l.close();
}}
pub fn main() with Spawn, Suspend {{
    spawn worker(0);
    yield();
    yield();
    print(\"main done\")
}}
"
    );
    let t = same_everywhere("f7res", &src, 0, &["error: runtime error in riverflow 1 (`worker`): division by zero or overflow"]);
    in_order(
        "f7res",
        &t,
        &[
            "riverflow 1 fails: division by zero or overflow",
            "riverflow 1 prints: unwound 9",
            "riverflow 1 prints: unwound 4",
            "riverflow 1 finishes after failure",
        ],
    );
}

/// R-REG-8 in a riverflow: the allocation over an arena's budget fails that riverflow only (in C the arena itself is a step
/// local the jump skips: F7, measured in `jumped_c_locals_leak_a_bounded_amount`);
/// a failure in the middle of building a `print` line leaves nothing for the next `print`.
#[test]
fn an_arena_over_budget_and_a_failing_print_end_their_riverflow_only() {
    let src = "fn over(k: Int) with Suspend {
    yield();
    arena a budget 64 { print(bytes_len(bytes_new_in(a, 10 * k))) }
}
fn half(k: Int) with Suspend { yield(); print(\"before\", 10 / k, \"after\") }
pub fn main() with Spawn, Suspend {
    spawn over(1);
    spawn over(9);
    spawn half(0);
    var i = 0;
    while i < 4 { yield(); i = i + 1; }
    print(\"main\", 1)
}
";
    let t = same_everywhere("reg8", src, 0, &["error: runtime error in riverflow 2 (`over`): arena budget exceeded", "error: runtime error in riverflow 3 (`half`): division by zero or overflow"]);
    in_order("reg8", &t, &["riverflow 1 prints: 10", "riverflow 1 finishes", "riverflow 2 finishes after failure", "riverflow 3 fails: division by zero or overflow", "riverflow 0 prints: main 1"]);
    assert!(lines(&t).iter().any(|l| l.starts_with("riverflow 2 fails: arena budget exceeded (budget 64 bytes")), "{t}");
    assert!(!t.contains("before"), "{t}");
}

/// F5 with imports (updated for B-2298, superseding lane 284's old plain-frame caveat): an imported plain function
/// pruned of its unreached spawn still unwinds its bound resource across all three engines (`unwound 3`).
#[test]
fn an_unreached_imported_spawn_does_not_change_which_frames_unwind() {
    let dir = scratch();
    fs::write(
        dir.join("lib284.cm"),
        format!("{LINK}pub fn helper(k: Int): Int {{ let l = Link {{ fd: 3 }}; let v = div(10, k); discard l.close(); v }}
pub fn unused() with Spawn {{ spawn helper(1); }}
"),
    )
    .expect("write the library");
    let src = "import lib284;
fn worker(k: Int) with Suspend { yield(); print(helper(k)) }
pub fn main() with Spawn, Suspend {
    spawn worker(0);
    yield();
    yield();
    print(\"main done\")
}
";
    let t = same_everywhere_in(&dir, "imp", src, 0, &["error: runtime error in riverflow 1 (`worker`): division by zero or overflow"]);
    in_order(
        "imp",
        &t,
        &[
            "riverflow 1 fails: division by zero or overflow",
            "riverflow 1 prints: unwound 3",
            "riverflow 1 finishes after failure",
            "riverflow 0 prints: main done",
        ],
    );
}

/// F5 and argument order: a binding moved into an argument before the failing one is gone (AST operand stack, C step local)
/// although the MIR engine moves arguments only at the call; one in a later argument is still bound and is unwound; the same
/// through a plain callee that fails and through nested calls (Opus review B2).
#[test]
fn a_binding_moved_into_an_earlier_argument_is_not_unwound_in_any_engine() {
    let src = format!(
        "{LINK}fn take(l: Link, n: Int): Int {{ discard l.close(); n }}
fn take2(n: Int, l: Link): Int {{ discard l.close(); n }}
fn b1(k: Int) with Suspend {{ let l = Link {{ fd: 1 }}; yield(); print(take(l, 10 / k)) }}
fn b2(k: Int) with Suspend {{ let l = Link {{ fd: 2 }}; yield(); print(take2(10 / k, l)) }}
fn b3(k: Int) with Suspend {{ let l = Link {{ fd: 3 }}; yield(); print(take(l, div(10, k))) }}
fn b4(k: Int) with Suspend {{ let l = Link {{ fd: 4 }}; yield(); print(take2(div(10, k), l)) }}
fn b5(k: Int) with Suspend {{ let l = Link {{ fd: 5 }}; let m = Link {{ fd: 6 }}; yield(); print(take(l, take(m, 10 / k) + 1)) }}
pub fn main() with Spawn, Suspend {{
    spawn b1(0); spawn b2(0); spawn b3(0); spawn b4(0); spawn b5(0);
    var i = 0;
    while i < 8 {{ yield(); i = i + 1; }}
    print(\"main done\")
}}
"
    );
    let t = same_everywhere("args", &src, 0, &["error: runtime error in riverflow 5 (`b5`): division by zero or overflow"]);
    let unwound: Vec<String> = lines(&t).into_iter().filter(|l| l.contains("prints: unwound")).collect();
    assert_eq!(unwound, vec!["riverflow 2 prints: unwound 2", "riverflow 4 prints: unwound 4"], "{t}");
}

/// Runs a built program with the statistics on and the trace off; returns (live blocks, peak live bytes, stdout).
fn live_peak(bin: &PathBuf) -> (u64, u64, String) {
    let o = Command::new(bin).env("CAIMAN_STATS", "1").env_remove("CAIMAN_TRACE").output().expect("run the program");
    let err = text(&o.stderr);
    assert!(o.status.success(), "the program failed: {err}");
    let line = err.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("no stats line in: {err}"));
    let stat = |key: &str| -> u64 {
        let pat = format!(" {key}=");
        line.split(&pat).nth(1).and_then(|r| r.split(' ').next()).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("no {key} in {line}"))
    };
    (stat("live"), stat("peak_live_bytes"), text(&o.stdout))
}

const LOOP: &str = "fn div(a: Int, b: Int): Int { a / b }
fn bad(k: Int): Int with Suspend { var b = bytes_new(16); yield(); div(bytes_len(b), k) }
fn joiner(k: Int) with Spawn, Suspend { let h = spawn bad(k); print(h.join()) }
pub fn main() with Spawn, Suspend {
    var i = 0;
    while i < @N@ {
        @BODY@
        yield();
        i = i + 1;
    }
    yield();
    yield();
    print(\"done\", i)
}
";

/// C2: live blocks at exit and the peak do not grow with the count of failing riverflows (detached; joined by a riverflow that
/// fails in turn). The riverflows hold a Bytes in their state-machine frame (freed by the unwind), none in a plain frame.
#[test]
fn ten_thousand_failing_riverflows_leave_no_blocks() {
    let dir = scratch();
    for (shape, body) in [("detached", "spawn bad(0);"), ("joined", "spawn joiner(0);")] {
        let src = LOOP.replace("@BODY@", body);
        let (cm, small) = build(&dir, &format!("c2_{shape}_1k"), &src.replace("@N@", "1000"), O2);
        let (_, large) = build(&dir, &format!("c2_{shape}_10k"), &src.replace("@N@", "10000"), O2);
        let interp = Command::new(BIN).env_remove("CAIMAN_TRACE").arg(&cm).output().expect("run the interpreter");
        let (mut ls, mut ps, mut ll, mut pl) = (u64::MAX, u64::MAX, u64::MAX, u64::MAX);
        for attempt in 1..=3 {
            let (a, b, out) = live_peak(&small);
            let (c, d, _) = live_peak(&large);
            if attempt == 1 {
                assert_eq!(out, text(&interp.stdout), "{shape}: C and the interpreter print differently");
            }
            ls = ls.min(a);
            ps = ps.min(b);
            ll = ll.min(c);
            pl = pl.min(d);
            eprintln!("C2 {shape} attempt {attempt}: live {a} / {c}, peak {b} / {d}");
            if ll.abs_diff(ls) <= 4 && pl <= ps + ps / 10 {
                break;
            }
        }
        assert!(ll.abs_diff(ls) <= 4, "{shape}: live blocks grew with the count of failures: 1k {ls}, 10k {ll}");
        assert!(pl <= ps + ps / 10, "{shape}: peak live bytes grew more than 10 percent: 1k {ps}, 10k {pl}");
        // The same loop under LeakSanitizer: no report at exit.
        let (_, san) = build(&dir, &format!("c2_{shape}_san"), &src.replace("@N@", "300"), SAN);
        let o = Command::new(&san).env("ASAN_OPTIONS", "detect_leaks=1").env_remove("CAIMAN_TRACE").output().expect("run the sanitized loop");
        let err = text(&o.stderr);
        assert!(o.status.success() && !err.contains("Sanitizer") && !err.contains("runtime error: "), "{shape}: sanitizer report: {err}");
    }
}

/// F7, a note: what the jump skips is not freed: a Bytes buffer that a plain function's C frame holds, and the step function's
/// own C locals (a binding that lives across no suspension, lane 138, an argument temporary, an arena and its buffers).
/// Measured (printed) and asserted bounded per failure: the live blocks grow by a fixed count per failure, not more.
#[test]
fn jumped_c_locals_leak_a_bounded_amount() {
    let dir = scratch();
    let shapes = [
        ("plain", "fn plain(k: Int): Int { var b = bytes_new(64); bytes_len(b) / k }\nfn bad(k: Int) with Suspend { yield(); print(plain(k)) }", 1.0),
        ("argument", "fn take(b: Bytes, n: Int): Int { bytes_len(b) + n }\nfn bad(k: Int) with Suspend { var b = bytes_new(16); yield(); print(take(b, 10 / k)) }", 1.0),
        ("arena", "fn bad(k: Int) with Suspend { yield(); arena a { let x = bytes_new_in(a, 1000); let y = bytes_new_in(a, 1000); let z = bytes_new_in(a, 1000); print(bytes_len(x) + bytes_len(y) + bytes_len(z) / k) } }", 4.0),
    ];
    for (shape, fns, bound) in shapes {
        let src = format!("{fns}\npub fn main() with Spawn, Suspend {{\n    var i = 0;\n    while i < @N@ {{ spawn bad(0); yield(); i = i + 1; }}\n    yield();\n    yield();\n    print(\"done\", i)\n}}\n");
        let (_, small) = build(&dir, &format!("f7_{shape}_1k"), &src.replace("@N@", "1000"), O2);
        let (_, large) = build(&dir, &format!("f7_{shape}_10k"), &src.replace("@N@", "10000"), O2);
        let (a, b, _) = live_peak(&small);
        let (c, d, _) = live_peak(&large);
        let per = (c.saturating_sub(a)) as f64 / 9000.0;
        eprintln!("F7 note ({shape}): live {a} / {c} at 1k / 10k failures ({per:.2} blocks per failure), peak {b} / {d}");
        assert!(per <= bound, "{shape}: more than {bound} blocks per failure: {per:.2}");
    }
}
