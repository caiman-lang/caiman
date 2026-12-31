//! Lane 134 (R1 to R5): riverflow slots and sealed channel slots are reused, so the tables the runtime keeps stay flat and a
//! loop of spawns, cancels and joins costs the same per pass at any length. Nothing a program prints changes.
//!
//! * C1 `ids_tables_stay_small`: a spawn-heavy program whose workers each make a sealed channel: the task table, the channel
//!   table and the tombstone table (stats keys `task_cap`, `chan_cap`, `dead_cap`) stay small and equal at 1,000 and 100,000
//!   riverflows, and every channel is freed.
//! * C2 `spawn_cancel_join_loop_stays_flat`: live blocks at exit and the peak do not grow with the pass count, also under ASan.
//! * C3 `spawn_cancel_join_loop_has_no_scan_and_flat_instructions`: no scheduler scan, and the user-space instructions per pass
//!   at 1,000 and at 100,000 passes agree within 5 percent (perf; a loud SKIP when it cannot count).
//! * a join frees the joined record; the one block a pass still leaves (shape j) is its channel. (Train T35: lane 319 refuses
//!   every source that copies one join handle into two owners, B-847, so B-1312 pins the C runtime generation check
//!   `(uint32_t)t->num == (uint32_t)h` in `rt_th` via a hand-written C fixture and mutant check in `test_queue.c` and
//!   `stale_handle_generation_check_reads_done_not_cancelled` below.)
//!
//! Generated files go to `scratch/leak_ids/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/leak_ids"), "run")
}

fn corpus(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

/// Emits the C of the program at `cm` into `<name>.c` and returns its path and text.
fn emit(name: &str, cm: &PathBuf) -> (PathBuf, String) {
    let c = scratch().join(format!("{name}.c"));
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(o.status.success(), "{name}: --emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
    let text = fs::read_to_string(&c).expect("read the emitted C");
    (c, text)
}

fn gcc(name: &str, c: &PathBuf, flags: &[&str]) -> PathBuf {
    let bin = scratch().join(name);
    let o = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("run gcc");
    assert!(o.status.success(), "{name}: gcc failed: {}", String::from_utf8_lossy(&o.stderr));
    bin
}

/// Writes `text` as `<name>.cm`, emits it and builds it. Returns the source path, the C text and the binary.
fn build(name: &str, text: &str, flags: &[&str]) -> (PathBuf, String, PathBuf) {
    let cm = scratch().join(format!("{name}.cm"));
    fs::write(&cm, text).expect("write the program");
    let (c, ctext) = emit(name, &cm);
    let bin = gcc(name, &c, flags);
    (cm, ctext, bin)
}

const O2: &[&str] = &["-O2", "-Wall", "-Werror"];

/// The value of `key` on the `stats:` line a run wrote to stderr.
fn stat(stderr: &str, key: &str) -> u64 {
    let line = stderr.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("no stats line in: {stderr}"));
    let pat = format!(" {key}=");
    line.split(&pat).nth(1).and_then(|r| r.split(' ').next()).unwrap_or_else(|| panic!("no key {key} in: {line}")).parse().unwrap_or_else(|_| panic!("{key} is not a number: {line}"))
}

/// Runs a built program with the statistics on and the trace off (the default quiet mode: only `print` lines).
fn run_stats(bin: &PathBuf) -> (String, String) {
    let o: Output = Command::new(bin).env("CAIMAN_STATS", "1").env_remove("CAIMAN_TRACE").output().expect("run the program");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(o.status.success(), "the program failed: {err}");
    (String::from_utf8_lossy(&o.stdout).to_string(), err)
}

/// What the interpreter prints for the program (the trace off, so only the `print` lines).
fn interp_out(cm: &PathBuf) -> String {
    let o = Command::new(BIN).env_remove("CAIMAN_TRACE").arg(cm).output().expect("run the interpreter");
    assert!(o.status.success(), "the interpreter failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

const C1: &str = "fn worker(done: Channel[Int], k: Int) with Suspend {
    let c = channel(2, Block);
    discard send(c, k > 3);
    let v = recv(c);
    if v {
        discard send(done, k);
    } else {
        discard send(done, k + 1);
    }
}
pub fn main() with Spawn, Suspend {
    let n = @N@;
    let done = channel(16, Block);
    var i = 0;
    var sum = 0;
    while i < n {
        spawn worker(done, i % 7);
        if i >= 15 {
            sum = sum + recv(done);
        }
        i = i + 1;
    }
    var k = 0;
    while k < 15 {
        sum = sum + recv(done);
        k = k + 1;
    }
    print(\"sum\", sum, n)
}
";

const LOOP: &str = "fn work(k: Int): Int with Suspend {
    var b = bytes_new(8);
    yield();
    bytes_len(b) + k
}
pub fn main() with Spawn, Suspend {
    let n = @N@;
    var i = 0;
    var sum = 0;
    while i < n {
        let a = spawn work(i % 5);
        let b = spawn work(i % 3);
        yield();
        cancel(a);
        sum = sum + b.join();
        i = i + 1;
    }
    print(\"sum\", sum, n)
}
";

const JOINED: &str = "fn work(k: Int): Int with Suspend {
    var b = bytes_new(8);
    yield();
    bytes_len(b) + k
}
pub fn main() with Spawn, Suspend {
    var i = 0;
    var sum = 0;
    while i < @N@ {
        let h = spawn work(i % 5);
        sum = sum + h.join();
        i = i + 1;
    }
    print(sum)
}
";

#[test]
fn ids_tables_stay_small() {
    let mut caps = Vec::new();
    let mut want = String::new();
    for n in [1000u32, 100000] {
        let (cm, ctext, bin) = build(&format!("c1_{n}"), &C1.replace("@N@", &n.to_string()), O2);
        // the worker's channel is the first `channel(..)` of the program: sealed (2). Main's `done` is received by main only but
        // is a spawn argument: local (1), not sealed (and main is never freed, so it is not freed with its creator).
        // Lane 492: both are the whole initializer of a `let`, so both sites carry bit 2 (counted, `chan_counted`): the worker's keeps its
        // creator-finish path (a counted channel is one that is not on a creator list), main's is freed by its counts at the end of `main`.
        assert!(ctext.contains("#define RT_CHLOC_0_ 6\n"), "the worker's channel is not sealed:\n{}", ctext.lines().filter(|l| l.starts_with("#define RT_CHLOC_")).collect::<Vec<_>>().join("\n"));
        assert!(ctext.contains("#define RT_CHLOC_1_ 5\n"), "main's channel should be local, not sealed and counted");
        let (out, err) = run_stats(&bin);
        if n == 1000 {
            want = interp_out(&cm);
            assert_eq!(out, want, "the printed sum differs from the interpreter's at N={n}");
        }
        let freed = stat(&err, "chans_freed");
        let (tc, cc, dc) = (stat(&err, "task_cap"), stat(&err, "chan_cap"), stat(&err, "dead_cap"));
        eprintln!("ids N={n}: task_cap={tc} chan_cap={cc} dead_cap={dc} chans_freed={freed} out={}", out.trim());
        // Lane 492: and main's `done`, freed by its counts when `main`'s binding and the last worker's hold are gone (one more).
        assert_eq!(freed, n as u64 + 1, "every worker's channel is freed with its creator, and main's channel by its counts");
        assert!(tc <= 64 && cc <= 64 && dc <= 64, "a table grew with N={n}: task_cap={tc} chan_cap={cc} dead_cap={dc}");
        caps.push((tc, cc, dc));
    }
    assert_eq!(caps[0], caps[1], "the tables differ between 1,000 and 100,000 riverflows: {caps:?}");
    assert!(!want.is_empty());
}

/// Live blocks and peak live bytes of one run.
fn live_peak(bin: &PathBuf) -> (u64, u64) {
    let (_, err) = run_stats(bin);
    (stat(&err, "live"), stat(&err, "peak_live_bytes"))
}

#[test]
fn spawn_cancel_join_loop_stays_flat() {
    let small = build("c2_1000", &LOOP.replace("@N@", "1000"), O2).2;
    let large = build("c2_100000", &LOOP.replace("@N@", "100000"), O2).2;
    // Up to three attempts; the lowest live count of each size counts (a real leak adds blocks on every run in proportion
    // to the pass count, so its lowest count still differs by far more than 4).
    let (mut ls, mut ll, mut ps, mut pl) = (u64::MAX, u64::MAX, u64::MAX, u64::MAX);
    let mut ok = false;
    for attempt in 1..=3 {
        let (a, b) = live_peak(&small);
        let (c, d) = live_peak(&large);
        ls = ls.min(a);
        ps = ps.min(b);
        ll = ll.min(c);
        pl = pl.min(d);
        eprintln!("flat loop attempt {attempt}: live {a} / {c}, peak {b} / {d}");
        if ll.abs_diff(ls) <= 4 && pl <= ps * 11 / 10 {
            ok = true;
            break;
        }
    }
    assert!(ok, "live blocks or the peak grew with the pass count: live {ls} (1,000) vs {ll} (100,000), peak {ps} vs {pl}");
    // The same program under AddressSanitizer and UBSan with leak detection: no report at all.
    let (_, _, asan) = build("c2_asan_1000", &LOOP.replace("@N@", "1000"), &["-O0", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    let o = Command::new(&asan).env("ASAN_OPTIONS", "detect_leaks=1").env_remove("CAIMAN_TRACE").output().expect("run the ASan build");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(o.status.success() && !err.contains("Sanitizer") && !err.contains("runtime error:"), "sanitizer report: {err}");
}

/// The user-space instruction count of one run (`perf stat`), or the reason it cannot be counted.
fn instructions(bin: &PathBuf) -> Result<u64, String> {
    let o = Command::new("perf").args(["stat", "-x,", "-e", "instructions:u", "--"]).arg(bin).env_remove("CAIMAN_TRACE").env_remove("CAIMAN_STATS").output().map_err(|e| format!("cannot run perf: {e}"))?;
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    for l in err.lines() {
        let f: Vec<&str> = l.split(',').collect();
        if f.len() > 2 && f[2].starts_with("instructions") {
            return f[0].trim().parse::<u64>().map_err(|_| format!("perf cannot count instructions: {}", l.trim()));
        }
    }
    Err(format!("no instruction count in perf's output: {}", err.trim()))
}

#[test]
fn spawn_cancel_join_loop_has_no_scan_and_flat_instructions() {
    let mut bins = Vec::new();
    for n in [0u32, 1000, 100000] {
        bins.push((n, build(&format!("c3_{n}"), &LOOP.replace("@N@", &n.to_string()), O2).2));
    }
    // no scan: the waiter field wakes every joiner
    for (n, bin) in &bins {
        if *n == 0 {
            continue;
        }
        let (_, err) = run_stats(bin);
        let sf = stat(&err, "scan_fallbacks");
        eprintln!("scan_fallbacks at N={n}: {sf}");
        assert_eq!(sf, 0, "the finish of a riverflow scanned the table at N={n}");
    }
    // instructions per pass, minimum of three runs each
    let mut inst = Vec::new();
    for (n, bin) in &bins {
        let mut best = u64::MAX;
        for _ in 0..3 {
            match instructions(bin) {
                Ok(v) => best = best.min(v),
                Err(why) => {
                    eprintln!("SKIPPED spawn_cancel_join_loop_has_no_scan_and_flat_instructions: {why}");
                    return;
                }
            }
        }
        inst.push((*n, best));
    }
    let base = inst[0].1;
    let per = |i: usize| (inst[i].1 as f64 - base as f64) / inst[i].0 as f64;
    let (p1k, p100k) = (per(1), per(2));
    let ratio = p100k / p1k;
    eprintln!("instructions:u N=0 {} N=1000 {} N=100000 {}; per pass {:.1} at 1,000 and {:.1} at 100,000 (ratio {:.4})", inst[0].1, inst[1].1, inst[2].1, p1k, p100k, ratio);
    assert!((ratio - 1.0).abs() <= 0.05, "instructions per pass differ between 1,000 and 100,000 passes: {p1k:.1} vs {p100k:.1} (ratio {ratio:.4})");
}

#[test]
fn a_join_frees_the_joined_record() {
    let mut r = Vec::new();
    for n in [1000u32, 100000] {
        let (_, _, bin) = build(&format!("join_{n}"), &JOINED.replace("@N@", &n.to_string()), O2);
        let (_, err) = run_stats(&bin);
        r.push((stat(&err, "live"), stat(&err, "task_cap")));
    }
    eprintln!("joined loop: live {} / {}, task_cap {} / {}", r[0].0, r[1].0, r[0].1, r[1].1);
    assert_eq!(r[0].0, r[1].0, "live blocks grow with the number of joined riverflows: {r:?}");
    assert_eq!(r[0].1, r[1].1, "the task table grows with the number of joined riverflows: {r:?}");
}

#[test]
fn shape_j_live_grows_only_by_its_channel() {
    // `mp125_10`: main makes one channel per pass (not local: main is not freed), and the cancelled worker is freed with its
    // scope. Before lane 492 the one block each pass left was that channel; since lane 492 the channel is a `let` binding of `main`
    // and the worker's spawn argument, both counted, so it is freed when the last of them goes and a pass leaves nothing.
    let text = fs::read_to_string(corpus("mp125_10_ok_cancel_bound_payload_in_arm")).unwrap();
    assert!(text.contains("let n = 200;"), "the program has no count line");
    let mut live = Vec::new();
    for n in [200u32, 2000] {
        let (_, _, bin) = build(&format!("shapej_{n}"), &text.replace("let n = 200;", &format!("let n = {n};")), O2);
        let (_, err) = run_stats(&bin);
        live.push(stat(&err, "live"));
    }
    eprintln!("shape (j): live at 200 passes {}, at 2000 passes {}", live[0], live[1]);
    assert_eq!(live[1], live[0], "a pass should leave no block (its channel is freed by its counts): {live:?}");
}

#[test]
fn stale_handle_generation_check_reads_done_not_cancelled() {
    let dir = scratch();
    let cm = dir.join("rt_th_base.cm");
    fs::write(&cm, "pub fn main() {}\n").expect("write stub .cm");
    let (_, ctext) = emit("rt_th_base", &cm);
    assert!(ctext.contains("t->num == (uint32_t)h"), "emitted runtime missing rt_th generation check");
    let no_main = ctext.replace("int main(int argc, char** argv)", "int rt_orig_main(int argc, char** argv)");
    let fixture = r#"
static int64_t fix_seq = 0;
static int mk_task(void) {
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
    t->num = ++fix_seq;
    t->status = ST_READY;
    return rt_add_task(t);
}
int main(void) {
    int s, s2;
    int64_t h;
    rt_ntasks = 0; rt_captasks = 0; rt_tasks = NULL; rt_tfree = NULL; rt_tfh = -1; rt_tft = -1;
    (void)mk_task();
    s = mk_task();
    h = rt_handle(s);
    rt_tasks[s]->status = ST_DONE;
    rt_reclaim_all(s);
    s2 = mk_task();
    if (s2 != s) return 2;
    rt_tasks[s2]->status = ST_READY;
    rt_tasks[s2]->cancelled = 1;
    if (rt_th(h) != &rt_dead_task) return 3;
    if (rt_task_done(h) != 1) return 4;
    if (rt_th(h)->cancelled != 0) return 5;
    return 0;
}
"#;
    let good_c = dir.join("rt_th_fixture.c");
    fs::write(&good_c, format!("{no_main}\n{fixture}")).expect("write good C fixture");
    let good_bin = gcc("rt_th_fixture", &good_c, &["-O2", "-Wall", "-Werror", "-pthread"]);
    let o = Command::new(&good_bin).output().expect("run good C fixture");
    assert!(o.status.success(), "rt_th fixture failed ({:?}): {}", o.status, String::from_utf8_lossy(&o.stderr));

    // Mutant kill: removing `(uint32_t)t->num == (uint32_t)h ? t : &rt_dead_task` must fail the fixture.
    let mut_text = no_main.replace(
        "return (uint32_t)t->num == (uint32_t)h ? t : &rt_dead_task;",
        "return t;",
    );
    assert_ne!(mut_text, no_main, "mutant substitution did not apply");
    let mut_c = dir.join("rt_th_mutant.c");
    fs::write(&mut_c, format!("{mut_text}\n{fixture}")).expect("write mutant C fixture");
    let mut_bin = gcc("rt_th_mutant", &mut_c, &["-O2", "-Wall", "-Werror", "-pthread"]);
    let mo = Command::new(&mut_bin).output().expect("run mutant C fixture");
    assert!(!mo.status.success(), "removing t->num == h check did NOT fail the C fixture!");
}
