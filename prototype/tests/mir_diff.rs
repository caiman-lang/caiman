//! Lane 017 differential: every program of the corpus that the front end accepts is lowered to MIR, verified, and run
//! three ways: by the AST interpreter, by the MIR executor, and by the MIR executor after the MIR-O0 passes
//! (`CAIMAN_MIR_OPT=1`). The three must print the same stdout, write the same stderr (which carries the notes and, with
//! `CAIMAN_OPS=1`, the count of operations executed) and exit with the same status.
//!
//! The corpus is every `.cm` file under the repository root (except `scratch/`, `target/`, `.git/` and `bench/`): the
//! rule programs, the std libraries' tests, the host programs and the lane tests. `bench/` holds the benchmark kernels,
//! which run for tens of seconds each on the interpreter; `prototype/tools/mir_diff.sh` runs them (and everything else)
//! with a release build and no memory limit. Programs the front end rejects (the negative tests) are not lowered and
//! are counted separately.
//!
//! Lane 291 (B-803, DECISIONS 117.291): every child this file starts gets a 3 GiB address-space limit and a core-file
//! limit of 1 byte (lane 329, B-886: 1 makes the kernel abort a dump, 0 is ignored by a piped `core_pattern`), set in
//! the child (the test process is not limited). A run the limit ends (SIGABRT with Rust's
//! `memory allocation of N bytes failed`) is Capped: runs that are all Capped are not compared and the file is
//! recorded, the set of such files is pinned (`CAPPED`), Capped next to another class fails, and a run killed by any
//! other signal fails the test.
//!
//! Ruling 118.45 (T65, B-1701): two lane 576 programs, `tmp576_b1888_exit_between` and `tmp576_ctl_b1888`, fail MIR
//! verification because of the existing later-operand binding defect B-1701 (lane 576 did not cause it; main's binary
//! reads the same). They are pinned (`KNOWN_MIR_VERIFY`) and handled as `CAPPED` is: a pinned file whose MIR run fails
//! verification is reported and not compared, a pinned file that verifies leaves the set and fails the test by name, and
//! any other file that fails verification fails as before. The pin is deleted in the lane that fixes B-1701.
//! Stream A2 block 1 (lanes 884 and 886) adds twelve pins on the same terms: six c884 programs (B-1848, the use of a moved
//! local in a copied `r?` field) and six c886 programs (B-1929's MIR half, B-1701 and B-1693); the base binary of the
//! block (main fa11dff08) reads the same `verify_errors` on every one, so the lanes expose the defect and do not cause it.

#[cfg(target_os = "macos")]
mod common;

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// Programs lowered when this test was written (300 of the 327 files outside `bench/`; the rest are rejected by the
/// front end).
const LOWERED_MIN: usize = 290;
/// Lane 291 (B-803, DECISIONS 117.291): the address-space limit of every child this file starts, 3 GiB, soft and hard.
/// The engines run on a thread with a 1 GiB stack reservation (prototype/src/main.rs COMPILER_STACK_BYTES), so about
/// 2 GiB remain for the heap; 2 GiB would end p02's MIR runs before its depth error.
const RUN_AS_BYTES: u64 = 3 << 30;
/// Lane 329 (B-886, DECISIONS 117.329): the core-file limit of every child, 1 byte, soft and hard. The kernel treats 1
/// as "abort the dump" (under one page, and a piped handler is not started); 0 is ignored by a host with a piped
/// `core_pattern`, which then writes gigabytes per capped run.
const RUN_CORE_BYTES: u64 = 1;

/// The Linux `struct rlimit`, declared here because this crate has no dependencies. The kernel reads both fields.
#[repr(C)]
struct RLimit {
    cur: u64,
    max: u64,
}

extern "C" {
    fn setrlimit(resource: i32, rlim: *const RLimit) -> i32;
    fn getrlimit(resource: i32, rlim: *mut RLimit) -> i32;
}

// Linux values (glibc bits/resource.h; SIGABRT from signal.h).
const RLIMIT_CORE: i32 = 4;
#[cfg(target_os = "linux")]
const RLIMIT_AS: i32 = 9;
#[cfg(target_os = "macos")]
const RLIMIT_AS: i32 = 5;
const SIGABRT: i32 = 6;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().expect("repo root")
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.is_dir() {
            if matches!(name.as_str(), "scratch" | "target" | ".git" | "node_modules" | "bench") {
                continue;
            }
            walk(&p, out);
        } else if p.extension().map_or(false, |x| x == "cm") {
            out.push(p);
        }
    }
}

/// Puts the address-space and core-file (1 byte) limits on a child between fork and exec (lane 291). The test process itself is
/// never limited.
fn limit(c: &mut Command) -> &mut Command {
    // SAFETY: the closure runs in the forked child before exec. It only calls `setrlimit`, a plain system call wrapper,
    // and reads `errno` through `last_os_error`; it allocates nothing and takes no lock.
    unsafe {
        c.pre_exec(|| {
            for (resource, value) in [(RLIMIT_AS, RUN_AS_BYTES), (RLIMIT_CORE, RUN_CORE_BYTES)] {
                // macOS refuses to lower RLIMIT_AS (EINVAL) and does not enforce it: the cap is Linux-only.
                if cfg!(target_os = "macos") && resource == RLIMIT_AS {
                    continue;
                }
                let rl = RLimit { cur: value, max: value };
                if setrlimit(resource, &rl) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        })
    }
}

/// One child run: its stdout and stderr, the exit code (`None` after a signal) and the signal (`None` after an exit).
struct Run {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: Option<i32>,
    signal: Option<i32>,
    /// macOS only: the memory watchdog (`watched_output`) ended the run because it passed RUN_AS_BYTES.
    over_cap: bool,
}

/// Runs the caiman binary under `limit`. The MIR-O0 and stack-size switches are removed from the inherited environment,
/// so only `envs` sets them.
fn run(args: &[&std::ffi::OsStr], envs: &[(&str, &str)]) -> Run {
    let mut c = Command::new(BIN);
    c.env("CAIMAN_TRACE", "on");
    c.args(args).stdin(Stdio::null()).env("CAIMAN_OPS", "1");
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_STACK_MB");
    for (k, v) in envs {
        c.env(k, v);
    }
    limit(&mut c);
    #[cfg(target_os = "macos")]
    let (o, over_cap) = watched_output(&mut c);
    #[cfg(not(target_os = "macos"))]
    let (o, over_cap) = (c.output().expect("run caiman-proto"), false);
    Run { stdout: o.stdout, stderr: o.stderr, status: o.status.code(), signal: o.status.signal(), over_cap }
}

/// macOS has no enforced RLIMIT_AS (BACKLOG B-2129), so without this a run the Linux limit ends (p19_str_doubling) grows
/// until the machine runs out of memory. The child's physical footprint (proc_pid_rusage) is read every 50 ms; past
/// RUN_AS_BYTES the child is killed and the run is `over_cap`, which `class` reads as `Capped`, as the limit on Linux.
#[cfg(target_os = "macos")]
fn watched_output(c: &mut Command) -> (std::process::Output, bool) {
    use std::io::Read;
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("run caiman-proto");
    let mut out_pipe = child.stdout.take().expect("stdout");
    let mut err_pipe = child.stderr.take().expect("stderr");
    let out_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out_pipe.read_to_end(&mut b);
        b
    });
    let err_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err_pipe.read_to_end(&mut b);
        b
    });
    let mut over_cap = false;
    let status = loop {
        if let Some(st) = child.try_wait().expect("wait caiman-proto") {
            break st;
        }
        if !over_cap && common::rusage_v2(child.id()).map_or(false, |r| r.ri_phys_footprint > RUN_AS_BYTES) {
            over_cap = true;
            let _ = child.kill();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let stdout = out_t.join().expect("stdout reader");
    let stderr = err_t.join().expect("stderr reader");
    (std::process::Output { status, stdout, stderr }, over_cap)
}

fn same(a: &Run, b: &Run) -> bool {
    a.stdout == b.stdout && a.stderr == b.stderr && a.status == b.status
}

fn show(r: &Run) -> String {
    format!(
        "status {:?} signal {:?}\nstdout (last lines): {}\nstderr: {}",
        r.status,
        r.signal,
        String::from_utf8_lossy(&r.stdout).lines().rev().take(4).collect::<Vec<_>>().join(" | "),
        String::from_utf8_lossy(&r.stderr)
    )
}

/// How one run ended (lane 291). `Capped` is a run the address-space limit ended. `Killed` is any other signal, or
/// neither a status nor a signal; it always fails. `Exit` is a run that exited with a status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Capped,
    Killed,
    Exit,
}

/// The class of one run. An exit status is `Exit`. SIGABRT with Rust's allocation-failure text on stderr is `Capped`
/// (the address-space limit ended the run). Any other signal, and no status and no signal, is `Killed`.
fn class(r: &Run) -> Class {
    if r.over_cap {
        return Class::Capped;
    }
    if r.status.is_some() {
        return Class::Exit;
    }
    let err = String::from_utf8_lossy(&r.stderr);
    if r.signal == Some(SIGABRT) && err.contains("memory allocation of ") && err.contains(" bytes failed") {
        return Class::Capped;
    }
    Class::Killed
}

/// What a judged file amounts to: `Equal` (all runs compared and the same) or `Capped` (every run ended by the limit,
/// not compared byte for byte).
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Equal,
    Capped,
}

/// The label, class and show of every run, for a verdict message.
fn listing(runs: &[(&str, &Run)], classes: &[Class]) -> String {
    runs.iter()
        .zip(classes)
        .map(|(&(label, r), c)| format!("--- {} ({:?})\n{}", label, c, show(r)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Judges the runs of one file (lane 291, rules a to d). `runs[0]` is the reference; the labels name the runs in the
/// messages. A killed run fails whatever the others did. Runs that are all Capped are recorded, not compared. Capped
/// next to another class fails. Otherwise every later run must equal the reference.
fn judge(runs: &[(&str, &Run)]) -> Result<Verdict, String> {
    let classes: Vec<Class> = runs.iter().map(|&(_, r)| class(r)).collect();
    // (a) A killed run fails whatever the others did: the B-803 masking can never pass again.
    if let Some(i) = classes.iter().position(|&c| c == Class::Killed) {
        let (label, r) = runs[i];
        return Err(format!("{} was killed by signal {:?}\n{}", label, r.signal, listing(runs, &classes)));
    }
    // (b) Every run was ended by the limit: recorded, not compared.
    let capped = classes.iter().filter(|&&c| c == Class::Capped).count();
    if capped == runs.len() {
        return Ok(Verdict::Capped);
    }
    // (c) Capped next to another class (here an exit, since rule (a) passed) fails.
    if capped > 0 {
        return Err(format!("capped in {} of {} runs\n{}", capped, runs.len(), listing(runs, &classes)));
    }
    // (d) All exits: every later run must equal the reference; the first that differs is named.
    let (l0, r0) = runs[0];
    for &(l, r) in &runs[1..] {
        if !same(r0, r) {
            return Err(format!("{} differs from {}\n--- {}\n{}\n--- {}\n{}", l, l0, l0, show(r0), l, show(r)));
        }
    }
    Ok(Verdict::Equal)
}

/// Rule (e), lane 291: the `--mir-stats` run decides whether the front end accepted the file. An exit decides (status 0
/// accepts); a run the limit or a signal ended is an error, not a rejection.
fn front_end(r: &Run) -> Result<bool, String> {
    match class(r) {
        Class::Exit => Ok(r.status == Some(0)),
        c => Err(format!("front end {:?}\n{}", c, show(r))),
    }
}

/// The files whose runs the limit ends in every engine (lane 291 sweep). `rtype_list_chain` left the set in lane 427
/// (B-699, B-883: a shared list payload needs a fraction of the limit). p19 stays: its string doubling is still ended by
/// Rust's allocation abort (B-882 stays open, DECISIONS 117.427). A file that joins or leaves this list fails the test by
/// name; the limit value is not raised to make a file leave.
const CAPPED: [&str; 1] = ["tools/security/probes/p19_str_doubling.cm"];

/// The capped set must be exactly `CAPPED` (lane 291). The message names the files that joined or left; it does not
/// print the pinned list, because the test checks names in it.
fn capped_set_problem(found: &[String]) -> Option<String> {
    let joined: Vec<&String> = found.iter().filter(|f| !CAPPED.contains(&f.as_str())).collect();
    let left: Vec<&str> = CAPPED.iter().copied().filter(|c| !found.iter().any(|f| f.as_str() == *c)).collect();
    if joined.is_empty() && left.is_empty() {
        None
    } else {
        Some(format!("joined the capped set: {:?}; left it: {:?}", joined, left))
    }
}

/// Ruling 118.45: programs whose MIR lowering fails verification (`verify_errors=1` in `--mir-stats`), pinned and handled
/// as `CAPPED` is: a pinned file whose MIR run fails verification is reported and not compared, one that verifies leaves the
/// set and fails the test by name, and any other file that fails verification fails as before.
/// B-1701 fixed the two lane 576 programs (`tmp576_b1888_*`) and the six `c886_*` programs; B-2165 fixed the six `c884_*`
/// programs (B-1848), so the known set is empty.
const KNOWN_MIR_VERIFY: [&str; 0] = [];

/// The known set without one file (the self-test's "leaves the set" cases).
#[cfg(test)]
fn known_without<'a>(pins: &[&'a str], drop: &str) -> Vec<String> {
    pins.iter().filter(|f| **f != drop).map(|f| f.to_string()).collect()
}

/// What the verifier made of one file (ruling 118.45). `Verified` is a file whose `--mir-stats` line reads
/// `verify_errors=0`; it is compared. `Known` is a pinned file whose line reads `verify_errors=N` with N above 0; it is
/// reported, not compared.
#[derive(Debug, PartialEq, Eq)]
enum Verify {
    Verified,
    Known,
}

/// Judges the verification of one file from its `--mir-stats` line (the verifier's verdict; `--run-mir` stops earlier on these
/// two files, at the Vec forms B-692 does not lower). A pinned file must read `verify_errors=N` with N above 0, or the pin is
/// stale; any other line (no count, or a count that does not parse) fails. An unpinned file with errors fails.
fn verify_verdict_in(name: &str, stats: &Run, pins: &[&str]) -> Result<Verify, String> {
    let line = String::from_utf8_lossy(&stats.stdout).to_string();
    let errors: Option<u64> =
        line.split_whitespace().find_map(|w| w.strip_prefix("verify_errors=")).and_then(|n| n.parse().ok());
    if errors == Some(0) {
        return Ok(Verify::Verified);
    }
    if pins.contains(&name) && errors.is_some_and(|n| n > 0) {
        return Ok(Verify::Known);
    }
    Err(format!("verifier: {}", line.trim()))
}

fn verify_verdict(name: &str, stats: &Run) -> Result<Verify, String> {
    verify_verdict_in(name, stats, &KNOWN_MIR_VERIFY)
}

/// The files that fail MIR verification must be exactly `KNOWN_MIR_VERIFY`. A pinned file that verifies is not in the found
/// list, so it names itself as having left the set; a file outside the pin that fails verification already failed the
/// test by name in `verify_verdict`.
fn known_set_problem_in(found: &[String], pins: &[&str]) -> Option<String> {
    let joined: Vec<&String> = found.iter().filter(|f| !pins.contains(&f.as_str())).collect();
    let left: Vec<&str> =
        pins.iter().copied().filter(|c| !found.iter().any(|f| f.as_str() == *c)).collect();
    if joined.is_empty() && left.is_empty() {
        None
    } else {
        Some(format!("joined the known MIR-verify set: {:?}; left it: {:?}", joined, left))
    }
}

fn known_set_problem(found: &[String]) -> Option<String> {
    known_set_problem_in(found, &KNOWN_MIR_VERIFY)
}

/// The first two fields after the row name (soft and hard) of one row of `/proc/self/limits`; empty when the row is
/// missing.
fn limit_row(text: &str, name: &str) -> Vec<String> {
    text.lines()
        .find(|l| l.starts_with(name))
        .map(|l| l[name.len()..].split_whitespace().take(2).map(str::to_string).collect::<Vec<String>>())
        .unwrap_or_default()
}

/// Owned copies of string slices, for the pinned-set tests.
fn owned(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| s.to_string()).collect()
}

/// The synthetic run of a child that exited with `code` (no child process; for the verdict tests).
fn exit(code: i32, out: &str, err: &str) -> Run {
    Run { stdout: out.as_bytes().to_vec(), stderr: err.as_bytes().to_vec(), status: Some(code), signal: None, over_cap: false }
}

/// The synthetic run of a child that was ended by signal `s` (no child process; for the verdict tests).
fn sig(s: i32, err: &str) -> Run {
    Run { stdout: Vec::new(), stderr: err.as_bytes().to_vec(), status: None, signal: Some(s), over_cap: false }
}

#[test]
fn whole_corpus_lowers_verifies_and_runs_identically_on_the_mir_executor() {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    assert!(files.len() > 300, "corpus found: {}", files.len());

    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(12);
    let chunk = files.len().div_ceil(workers);
    let root = &root;
    let results: Vec<(usize, usize, Vec<String>, Vec<String>, Vec<String>)> = std::thread::scope(|s| {
        let hs: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                s.spawn(move || {
                    let (mut lowered, mut rejected, mut bad, mut capped, mut known) =
                        (0usize, 0usize, Vec::new(), Vec::new(), Vec::new());
                    for f in part {
                        let name = f.strip_prefix(root).unwrap_or(f).display().to_string();
                        // C1: lowering and the verifier. `--mir-stats` exits 0 only when the front end accepted the file.
                        let st = run(&["--mir-stats".as_ref(), f.as_os_str()], &[]);
                        match front_end(&st) {
                            Err(why) => {
                                bad.push(format!("{}: {}", name, why));
                                continue;
                            }
                            Ok(false) => {
                                rejected += 1;
                                continue;
                            }
                            Ok(true) => {}
                        }
                        lowered += 1;
                        match verify_verdict(&name, &st) {
                            Err(why) => {
                                bad.push(format!("{}: {}", name, why));
                                continue;
                            }
                            Ok(Verify::Known) => {
                                known.push(name);
                                continue;
                            }
                            Ok(Verify::Verified) => {}
                        }
                        // C2: the three executions agree.
                        let ast = run(&[f.as_os_str()], &[]);
                        let mir = run(&["--run-mir".as_ref(), f.as_os_str()], &[]);
                        let opt = run(&["--run-mir".as_ref(), f.as_os_str()], &[("CAIMAN_MIR_OPT", "1")]);
                        match judge(&[("AST", &ast), ("MIR", &mir), ("MIR-O0", &opt)]) {
                            Ok(Verdict::Capped) => capped.push(name),
                            Ok(_) => {}
                            Err(why) => bad.push(format!("{}: {}", name, why)),
                        }
                    }
                    (lowered, rejected, bad, capped, known)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().expect("worker")).collect()
    });
    let lowered: usize = results.iter().map(|r| r.0).sum();
    let rejected: usize = results.iter().map(|r| r.1).sum();
    let bad: Vec<&String> = results.iter().flat_map(|r| r.2.iter()).collect();
    let mut capped: Vec<String> = results.iter().flat_map(|r| r.3.iter().cloned()).collect();
    capped.sort();
    let mut known: Vec<String> = results.iter().flat_map(|r| r.4.iter().cloned()).collect();
    known.sort();
    eprintln!(
        "mir_diff: {} files, {} lowered and compared, {} rejected by the front end, {} capped by the {} GiB limit: {}; {} known to fail MIR verification (not compared): {}",
        files.len(),
        lowered,
        rejected,
        capped.len(),
        RUN_AS_BYTES >> 30,
        capped.join(", "),
        known.len(),
        known.join(", ")
    );
    assert!(bad.is_empty(), "{} programs differ:\n{}", bad.len(), bad.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n\n"));
    if let Some(m) = capped_set_problem(&capped) {
        panic!("{}", m);
    }
    if let Some(m) = known_set_problem(&known) {
        panic!("{}", m);
    }
    assert!(lowered >= LOWERED_MIN, "only {} programs lowered (expected at least {})", lowered, LOWERED_MIN);
}

#[test]
fn emit_mir_prints_functions_blocks_and_suspend_edges() {
    let f = repo_root().join("prototype/examples/producer_consumer.cm");
    let r = run(&["--emit-mir".as_ref(), f.as_os_str()], &[]);
    assert_eq!(r.status, Some(0), "{}", show(&r));
    let text = String::from_utf8_lossy(&r.stdout).to_string();
    for want in ["fn producer(", "fn consumer(", "fn main(", "bb0:", "suspend[Send]", "suspend[Recv]", "spawn producer("] {
        assert!(text.contains(want), "missing `{}` in:\n{}", want, text);
    }
}

#[test]
fn seeded_runs_agree_between_the_executors() {
    let f = repo_root().join("prototype/examples/producer_consumer.cm");
    for seed in ["1", "7", "42", "1000"] {
        let a = run(&["--seed".as_ref(), seed.as_ref(), "--loss".as_ref(), "100".as_ref(), f.as_os_str()], &[]);
        let b = run(&["--run-mir".as_ref(), "--seed".as_ref(), seed.as_ref(), "--loss".as_ref(), "100".as_ref(), f.as_os_str()], &[]);
        let v = judge(&[("AST", &a), ("MIR", &b)]);
        let text = match &v {
            Ok(verdict) => format!("{:?}", verdict),
            Err(why) => why.clone(),
        };
        assert!(v == Ok(Verdict::Equal), "seed {}: {}", seed, text);
    }
}

#[test]
fn b2233_five_vec_programs_lower_verify_and_agree() {
    let root = repo_root();
    let files = [
        "prototype/tests/programs/c443_11_vec_field_tail_under_a_shadowed_name.cm",
        "prototype/tests/programs/c464_04_record_vec_variant_tail.cm",
        "prototype/tests/programs/c465_07_node_vec_field_tails.cm",
        "prototype/tests/programs/c545_h01.cm",
        "prototype/tests/programs/leak443_10_vec_nested_block_tail.cm",
    ];
    for rel in files {
        let f = root.join(rel);
        let st = run(&["--mir-stats".as_ref(), f.as_os_str()], &[]);
        assert_eq!(front_end(&st), Ok(true), "{rel}: front_end failed: {}", show(&st));
        assert_eq!(verify_verdict(rel, &st), Ok(Verify::Verified), "{rel}: verifier failed: {}", show(&st));
        let ast = run(&[f.as_os_str()], &[]);
        let mir = run(&["--run-mir".as_ref(), f.as_os_str()], &[]);
        let opt = run(&["--run-mir".as_ref(), f.as_os_str()], &[("CAIMAN_MIR_OPT", "1")]);
        assert_eq!(judge(&[("AST", &ast), ("MIR", &mir), ("MIR-O1", &opt)]), Ok(Verdict::Equal), "{rel}: engine disagreement");
    }
}

#[test]
fn b2238_lane927_vec_probes_agree_across_engines() {
    let root = repo_root();
    let check_file = |label: &str, path: &Path| {
        let st = run(&["--mir-stats".as_ref(), path.as_os_str()], &[]);
        assert_eq!(front_end(&st), Ok(true), "{label}: front_end failed: {}", show(&st));
        assert_eq!(verify_verdict(label, &st), Ok(Verify::Verified), "{label}: verifier failed: {}", show(&st));
        let ast = run(&[path.as_os_str()], &[]);
        let mir = run(&["--run-mir".as_ref(), path.as_os_str()], &[]);
        let opt = run(&["--run-mir".as_ref(), path.as_os_str()], &[("CAIMAN_MIR_OPT", "1")]);
        assert_eq!(judge(&[("AST", &ast), ("MIR", &mir), ("MIR-O1", &opt)]), Ok(Verdict::Equal), "{label}: AST/MIR/MIR-O1 disagreement");

        let plain_ast = Command::new(BIN).arg(path).stdin(Stdio::null()).output().expect("plain ast");
        let plain_cmir = Command::new(BIN).args(["--run-c".as_ref(), "--from-mir".as_ref(), path.as_os_str()]).stdin(Stdio::null()).output().expect("plain c-mir");
        assert!(plain_ast.status.success(), "{label}: plain AST failed: {}", String::from_utf8_lossy(&plain_ast.stderr));
        assert!(plain_cmir.status.success(), "{label}: C-MIR failed: {}", String::from_utf8_lossy(&plain_cmir.stderr));
        assert_eq!(plain_cmir.stdout, plain_ast.stdout, "{label}: C-MIR stdout differs from AST");
    };
    let tracked = [
        "prototype/tests/programs/c915_04_tail_keep_and_use.cm",
        "prototype/tests/programs/c911_36_vec_field.cm",
        "prototype/tests/programs/c911_39_borrow_ret_call.cm",
        "prototype/tests/programs/c911_40_field_of_lent_rec.cm",
        "prototype/tests/programs/c911_44_two_owners_one_tail.cm",
    ];
    for rel in tracked {
        check_file(rel, &root.join(rel));
    }
    let probes = [
        (
            "y02_tail_return_vec",
            "fn tail_keep(n: Int, a: Str, v: var Vec[Str]): Str {\n    vec_push(v, own(a));\n    if n <= 0 { return a; }\n    tail_keep(n - 1, int_str(n) + \"x\", v)\n}\npub fn main() {\n    var v: Vec[Str] = vec_new();\n    let res = tail_keep(5, \"start\", v);\n    print(len(res), vec_len(v), v[0]);\n}\n",
        ),
        (
            "y04_tail_fields_vec",
            "struct BoxS { s: Str, k: Int }\nfn mks(n: Int): Str { int_str(n) + \"s\" }\nfn step(n: Int, a: borrow BoxS, b: borrow BoxS, v: var Vec[Str]): Int {\n    vec_push(v, mks(n));\n    if n <= 0 { len(a.s) + len(b.s) + a.k + b.k } else { step(n - 1, b, a, v) }\n}\npub fn main() {\n    let a = BoxS { s: \"left\", k: 2 };\n    let b = BoxS { s: \"right\", k: 3 };\n    var v: Vec[Str] = vec_new();\n    print(step(5, a, b, v), vec_len(v), v[0]);\n}\n",
        ),
        (
            "y06_discard_fields_vec",
            "unique type NodeV { buf: Bytes, v: Vec[Str] }\nfn mkn(n: Int): NodeV {\n    var v: Vec[Str] = vec_new();\n    vec_push(v, int_str(n) + \"k\");\n    NodeV { buf: bytes_new(4), v: v }\n}\npub fn main() {\n    var i = 0;\n    var tot = 0;\n    while i < 5 {\n        let nd = mkn(i);\n        discard nd.buf;\n        discard nd.v;\n        tot = tot + vec_len(nd.v) + bytes_len(nd.buf);\n        i = i + 1;\n    }\n    print(tot);\n}\n",
        ),
    ];
    let pid = std::process::id();
    for (name, src) in probes {
        let p = std::env::temp_dir().join(format!("b2238_{pid}_{name}.cm"));
        std::fs::write(&p, src).expect("write probe");
        check_file(name, &p);
        let _ = std::fs::remove_file(&p);
    }
}

/// Reads `(rlim_cur, rlim_max)` for `RLIMIT_CORE` inside a child process started under `limit`.
#[cfg(not(target_os = "linux"))]
fn child_core_limit_via_getrlimit() -> (u64, u64) {
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", "children_get_core_limit_one", "--nocapture"])
        .env("CAIMAN_CORE_LIMIT_PROBE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    limit(&mut cmd);
    let child = cmd.spawn().expect("spawn core limit probe");
    let out = child.wait_with_output().expect("wait for core limit probe");
    assert!(
        out.status.success(),
        "core limit probe failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .find_map(|l| l.split_once("RLIMIT_CORE=").map(|(_, rhs)| rhs))
        .unwrap_or_else(|| panic!("missing RLIMIT_CORE= line in probe stdout: {text}"));
    let mut nums = line.split_whitespace().map(|w| w.parse::<u64>().expect("rlimit number"));
    let cur = nums.next().expect("rlim_cur");
    let max = nums.next().expect("rlim_max");
    (cur, max)
}

/// Lane 291 (B-803) & B-2129: p19 doubles a string until the memory cap ends it (RLIMIT_AS on Linux; `ri_phys_footprint`
/// watchdog via `common::rusage_v2` on macOS). Each engine must end it that way (Capped, no stdout) and the three runs
/// must judge as Capped. The limit is on the child: `cat` (Linux) or `getrlimit` (macOS) checks the child limits under `limit`.
#[test]
fn str_doubling_probe_is_capped_in_every_engine() {
    #[cfg(target_os = "macos")]
    assert!(
        common::rusage_v2(std::process::id()).is_some_and(|r| r.ri_phys_footprint > 0),
        "common::rusage_v2 must report non-zero ri_phys_footprint on macOS"
    );
    let f = repo_root().join("tools/security/probes/p19_str_doubling.cm");
    let ast = run(&[f.as_os_str()], &[]);
    let mir = run(&["--run-mir".as_ref(), f.as_os_str()], &[]);
    let opt = run(&["--run-mir".as_ref(), f.as_os_str()], &[("CAIMAN_MIR_OPT", "1")]);
    let runs = [("AST", &ast), ("MIR", &mir), ("MIR-O0", &opt)];
    for (label, r) in runs {
        assert_eq!(class(r), Class::Capped, "{}: {}", label, show(r));
        assert!(r.stdout.is_empty(), "{}: {}", label, show(r));
    }
    assert_eq!(judge(&runs), Ok(Verdict::Capped));

    if cfg!(target_os = "linux") {
        let out = limit(Command::new("cat").arg("/proc/self/limits")).output().expect("run cat");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(limit_row(&text, "Max address space"), vec!["3221225472".to_string(); 2], "{}", text);
        assert_eq!(limit_row(&text, "Max core file size"), vec!["1".to_string(); 2], "{}", text);
    } else {
        #[cfg(not(target_os = "linux"))]
        assert_eq!(child_core_limit_via_getrlimit(), (RUN_CORE_BYTES, RUN_CORE_BYTES));
    }
}

/// Lane 329 (B-886, DECISIONS 117.329) & B-2129: every child runs with a core-file limit of 1 byte, soft and hard. The kernel
/// treats 1 as "abort the dump", so a piped `core_pattern` handler is not started; 0 is ignored by such a host. On Linux
/// `cat` reads `/proc/self/limits`; on macOS (where `/proc/self/limits` is absent) a child probe reads `getrlimit(RLIMIT_CORE)`
/// and the parent waits for it.
#[test]
fn children_get_core_limit_one() {
    if std::env::var_os("CAIMAN_CORE_LIMIT_PROBE").is_some() {
        let mut rl = RLimit { cur: 0, max: 0 };
        // SAFETY: `rl` is a valid `RLimit` buffer for `getrlimit(RLIMIT_CORE, ...)`.
        let rc = unsafe { getrlimit(RLIMIT_CORE, &mut rl) };
        assert_eq!(rc, 0, "getrlimit(RLIMIT_CORE) failed: {}", std::io::Error::last_os_error());
        println!("\nRLIMIT_CORE={} {}", rl.cur, rl.max);
        return;
    }
    if cfg!(target_os = "linux") {
        let out = limit(Command::new("cat").arg("/proc/self/limits")).output().expect("run cat");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(limit_row(&text, "Max core file size"), vec!["1".to_string(); 2], "{}", text);
    } else {
        #[cfg(not(target_os = "linux"))]
        assert_eq!(child_core_limit_via_getrlimit(), (RUN_CORE_BYTES, RUN_CORE_BYTES));
    }
}

/// Lane 291 (C3): the verdict rules on synthetic runs only (no child process), one case per rule. Every case is
/// evaluated and the names of the broken ones are reported together, so a mutant is named by the case it breaks.
#[test]
fn verdict_classes_follow_the_rules() {
    const ALLOC: &str = "memory allocation of 536870912 bytes failed\n\
                         note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n";
    const SIGKILL: i32 = 9;
    let capped = || sig(SIGABRT, ALLOC);
    let killed = || sig(SIGKILL, "");
    let abort_plain = || sig(SIGABRT, "");
    let clean = |err: &str| exit(0, "out\n", err);
    let three = |a: &Run, b: &Run, c: &Run| judge(&[("AST", a), ("MIR", b), ("MIR-O0", c)]);
    let two = |a: &Run, b: &Run| judge(&[("AST", a), ("MIR", b)]);
    const PIN_A: &str = "prototype/tests/programs/c884_03_n_match_copy.cm";
    const PIN_B: &str = "prototype/tests/programs/c884_05_n_arena_copy.cm";
    let stats = |errors: u32| exit(0, &format!("lower_ns=1 fns=9 verify_errors={} typed=88\n", errors), "");
    let cases: Vec<(&str, bool)> = vec![
        ("class: SIGABRT with the allocation text is Capped", class(&capped()) == Class::Capped),
        ("class: SIGKILL is Killed", class(&killed()) == Class::Killed),
        ("class: SIGABRT without the allocation text is Killed", class(&abort_plain()) == Class::Killed),
        (
            "class: no status and no signal is Killed",
            class(&Run { stdout: Vec::new(), stderr: Vec::new(), status: None, signal: None, over_cap: false }) == Class::Killed,
        ),
        ("class: an exit status is Exit", class(&exit(1, "", "error\n")) == Class::Exit),
        ("three Capped are recorded as capped", three(&capped(), &capped(), &capped()) == Ok(Verdict::Capped)),
        ("two Capped and one Exit 1 fail", three(&capped(), &capped(), &exit(1, "", "")).is_err()),
        (
            "three Killed by SIGKILL with equal empty stdout and stderr fail (the B-803 case)",
            three(&killed(), &killed(), &killed()).is_err(),
        ),
        (
            "three SIGABRT without the allocation text fail",
            three(&abort_plain(), &abort_plain(), &abort_plain()).is_err(),
        ),
        ("a Killed run next to Capped runs fails", three(&capped(), &killed(), &capped()).is_err()),
        (
            "three Exit 0 with equal bytes pass",
            three(&clean("notes\n"), &clean("notes\n"), &clean("notes\n")) == Ok(Verdict::Equal),
        ),
        (
            "three Exit 0 where one stderr differs fail",
            three(&clean("notes\n"), &clean("notes\n"), &clean("other\n")).is_err(),
        ),
        (
            "three runs where one exit status differs fail",
            three(&clean(""), &clean(""), &exit(3, "out\n", "")).is_err(),
        ),
        (
            "three runs where one stdout differs fail",
            three(&exit(0, "out\n", ""), &exit(0, "other\n", ""), &exit(0, "out\n", "")).is_err(),
        ),
        (
            "two runs (the seeded test's shape): two Capped are capped",
            two(&capped(), &capped()) == Ok(Verdict::Capped),
        ),
        ("two runs: Killed and Exit fail", two(&killed(), &clean("")).is_err()),
        (
            "a killed run's error names its label and signal",
            matches!(
                three(&clean(""), &killed(), &clean("")),
                Err(m) if m.starts_with("MIR was killed by signal Some(9)")
            ),
        ),
        ("a Capped front-end run fails", front_end(&capped()).is_err()),
        ("a Killed front-end run fails", front_end(&killed()).is_err()),
        ("a front-end exit 0 accepts", front_end(&exit(0, "verify_errors=0\n", "")) == Ok(true)),
        ("a front-end exit 1 rejects", front_end(&exit(1, "", "")) == Ok(false)),
        ("the pinned capped set passes", capped_set_problem(&owned(&CAPPED)).is_none()),
        (
            "a file that joins the capped set fails by name",
            matches!(
                capped_set_problem(&owned(&[CAPPED[0], "tools/security/probes/p23_spawn_storm.cm"])),
                Some(m) if m.contains("joined the capped set: [\"tools/security/probes/p23_spawn_storm.cm\"]")
            ),
        ),
        (
            "a file that leaves the capped set fails by name",
            matches!(
                capped_set_problem(&owned(&[])),
                Some(m) if m.contains("left it: [\"tools/security/probes/p19_str_doubling.cm\"]")
            ),
        ),
        (
            "a pinned file whose MIR run fails verification (verify_errors=1) is reported, not compared",
            verify_verdict_in(PIN_A, &stats(1), &[PIN_A, PIN_B]) == Ok(Verify::Known),
        ),
        (
            "a pinned file that verifies is compared (and, once equal, it has left the set)",
            verify_verdict_in(PIN_A, &stats(0), &[PIN_A, PIN_B])
                == Ok(Verify::Verified)
                && matches!(known_set_problem_in(&known_without(&[PIN_A, PIN_B], PIN_A), &[PIN_A, PIN_B]), Some(m) if m.contains("left it: [\"prototype/tests/programs/c884_03_n_match_copy.cm\"]")),
        ),
        (
            "a pinned file whose stats line carries no verification count fails",
            verify_verdict_in(PIN_A, &exit(0, "lower_ns=1 fns=9\n", ""), &[PIN_A, PIN_B]).is_err()
                && verify_verdict_in(PIN_A, &exit(0, "verify_errors=x\n", ""), &[PIN_A, PIN_B]).is_err(),
        ),
        (
            "an unpinned file that fails verification still fails",
            matches!(
                verify_verdict("prototype/tests/programs/other.cm", &stats(1)),
                Err(m) if m.contains("verifier: ") && m.contains("verify_errors=1")
            ),
        ),
        (
            "an unpinned file that verifies is compared",
            verify_verdict("prototype/tests/programs/other.cm", &stats(0)) == Ok(Verify::Verified),
        ),
        ("the pinned known set passes", known_set_problem(&owned(&KNOWN_MIR_VERIFY)).is_none()),
        (
            "a file that joins the known set fails by name",
            matches!(
                known_set_problem(&[owned(&KNOWN_MIR_VERIFY), owned(&["prototype/tests/programs/other.cm"])].concat()),
                Some(m) if m.contains("joined the known MIR-verify set: [\"prototype/tests/programs/other.cm\"]")
            ),
        ),
        (
            "a file that leaves the known set fails by name",
            matches!(known_set_problem_in(&known_without(&[PIN_A, PIN_B], PIN_B), &[PIN_A, PIN_B]), Some(m) if m.contains("left it: [\"prototype/tests/programs/c884_05_n_arena_copy.cm\"]")),
        ),
        (
            "the B-1848 c884 pins are removed (B-2165)",
            KNOWN_MIR_VERIFY.is_empty(),
        ),
    ];
    let failures: Vec<String> = cases.iter().filter(|(_, pass)| !pass).map(|(name, _)| name.to_string()).collect();
    assert!(failures.is_empty(), "verdict rules broken in {} cases:\n{}", failures.len(), failures.join("\n"));
}
