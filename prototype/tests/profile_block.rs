//! Block profile tests (lane 398, B-899, docs/spec/PROFILING.md section 13).
//!
//! `CAIMAN_PROF=block` records every wait of a riverflow (a channel, a join, a descriptor) as an event with its time and
//! writes the top-level key `block`; each riverflow row gets `blocked_n` and `blocked_ns_total`.
//!
//! (a) `tests/profile/block_chan.cm` run with `CAIMAN_TRACE=on`: for every channel number, the `n` of the recv and send
//!     entries equals the trace lines `blocks on recv from` and `blocks on send to` that channel; the joins match the
//!     `blocks on join of riverflow` lines; `run.block_events` is the sum of `n`.
//!     The measured channel has the number 1 and the slot 0, and the profile says 1 (wall mode labels the slot).
//! (b) The same program without the trace: the consumer's blocked time is about the producer's run time (a cooperative
//!     single scheduler: the consumer waits while the producer runs), and the totals of a riverflow equal the sum of its entries.
//! (c) `tests/profile/blocked_read.cm` with a socket client that holds the connection idle for 700 ms: the reader has
//!     `fd_read` entries that add up to about that time.
//! (d) A wait still open when the profile is written (SIGUSR1 while the program waits for standard input) is charged up to
//!     the write and counted in `run.block_open`; the file written at the end counts that wait once.
//!
//! Builds and profiles go to `scratch/prof_block/` at the repository root (git-ignored). The profile is read with python3
//! (standard library), as the other profile tests do.

use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/prof_block");
    fs::create_dir_all(&dir).expect("create scratch/prof_block");
    dir
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profile").join(format!("{}.cm", name))
}

/// The fixtures built so far: the tests of this file run in parallel, and two builds of one fixture would write the same files.
static BUILT: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

/// Emits C with `--profile` for a fixture and compiles it as the profile tests do (gcc -O2 -g -fno-omit-frame-pointer), once.
fn build(name: &str) -> PathBuf {
    build_from(name, &fixture(name))
}

/// The fixture `name` with its fixed 77xx ports replaced by free ones (`common::with_free_ports`), written to scratch
/// as `<name>_free.cm`. Returns that copy and the port the program listens on (7747 in the fixture), so a test
/// connects to the port its own program got.
fn fixture_with_free_port(name: &str) -> (PathBuf, u16) {
    let text = fs::read_to_string(fixture(name)).expect("read the fixture");
    let (text, pairs) = common::with_free_ports(&text);
    let port = pairs.iter().find(|(w, _)| *w == 7747).map(|(_, a)| *a).expect("the fixture listens on 7747");
    let src = scratch().join(format!("{}_free.cm", name));
    fs::write(&src, text).expect("write the fixture copy");
    (src, port)
}

/// As `build`, from the source file `src` (the cache is keyed by `name`).
fn build_from(name: &str, src: &Path) -> PathBuf {
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, bin)) = built.iter().find(|(n, _)| n == name) {
        return bin.clone();
    }
    let dir = scratch();
    let (c, bin) = (dir.join(format!("{}.c", name)), dir.join(name));
    let emit = Command::new(BIN)
        .args(["--emit-c", "--profile"])
        .arg(src)
        .arg("-o")
        .arg(&c)
        .env_remove("CAIMAN_PROFILE")
        .env_remove("CAIMAN_ALLOC")
        .output()
        .expect("run --emit-c --profile");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O2", "-g", "-fno-omit-frame-pointer", "-Wall", "-Werror", "-pthread", "-Wno-unused-function", "-Wno-unused-variable", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    built.push((name.to_string(), bin.clone()));
    bin
}

/// Runs a python3 check (standard library, isolated mode) with the given file arguments. Returns stdout; panics with stderr.
fn check(script: &str, files: &[&Path]) -> String {
    let r = Command::new("python3").args(["-I", "-c", script]).args(files).output().expect("run python3");
    assert!(
        r.status.success(),
        "profile check failed: {}\n{}",
        String::from_utf8_lossy(&r.stderr),
        String::from_utf8_lossy(&r.stdout)
    );
    String::from_utf8_lossy(&r.stdout).to_string()
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {}", what);
        sleep(Duration::from_millis(20));
    }
}

/// The number of SIGUSR1 on this platform (10 on Linux, 30 on macOS and the BSDs).
const SIGUSR1: u32 = if cfg!(target_os = "linux") { 10 } else { 30 };

/// True when the process has installed a handler for signal `sig` (the SigCgt mask of /proc/PID/status).
#[cfg(target_os = "linux")]
fn catches(pid: u32, sig: u32) -> bool {
    let text = fs::read_to_string(format!("/proc/{}/status", pid)).unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix("SigCgt:"))
        .and_then(|h| u64::from_str_radix(h.trim(), 16).ok())
        .map_or(false, |m| m & (1u64 << (sig - 1)) != 0)
}

/// macOS has no procfs. rt_init_process installs the handler before main, so after a short wait it is in place
/// (the fixed delay is the fallback: ps has no verified way to report the caught mask here).
#[cfg(not(target_os = "linux"))]
fn catches(_pid: u32, _sig: u32) -> bool {
    sleep(Duration::from_millis(500));
    true
}

// The trace lines of block_chan.cm give the waits the profile must have recorded: the channel is the creation number.
const COUNT_CHECK: &str = r#"
import collections, json, re, sys
d = json.load(open(sys.argv[1]))
trace = open(sys.argv[2]).read().splitlines()
run = d["run"]
assert d["version"] == 1 and run["modes"] == ["block"], run
assert run["timing"] is True, run
assert run["dropped"] == 0, run
want = collections.Counter()
for line in trace:
    m = re.search(r"blocks on (recv from|send to) channel (\d+)$", line)
    if m:
        want[("recv" if m.group(1) == "recv from" else "send", int(m.group(2)))] += 1
    elif re.search(r"blocks on join of riverflow \d+$", line):
        want[("join", -1)] += 1
got = collections.Counter()
for b in d["block"]:
    got[(b["kind"], b["chan"])] += b["n"]
assert got == want, (dict(got), dict(want))
n = int(sys.argv[3])
if n == 0:   # a seeded run: the interleaving differs, only the exact counts above are pinned
    print("ok counts=%d" % sum(want.values()))
    sys.exit(0)
# 1 recv per message, plus the burst of 3 that the consumer takes after the producer ends; the burst fills the one-slot channel.
assert want[("recv", 1)] >= n, want
assert want[("send", 1)] >= 1, want
assert want[("join", -1)] >= 1, want
# The only channel that waits is the second one made (number 1; its slot is 0, the first channel's slot, freed when its riverflow ended).
assert {c for (k, c) in want if k != "join"} == {1}, want
assert run["block_events"] == sum(b["n"] for b in d["block"]) == sum(want.values()), (run, want)
assert run["block_open"] == 0, run
names = {r["id"]: r["name"] for r in d["riverflows"]}
for b in d["block"]:
    assert b["n"] > 0 and 0 <= b["max_ns"] <= b["ns"], b
    assert b["t"] in names, b
    assert isinstance(b["s"], list) and all(isinstance(x, int) for x in b["s"]), b
cons = [b for b in d["block"] if b["kind"] == "recv"]
assert cons and all(names[b["t"]] == "consume" for b in cons), cons
assert all(d["functions"][x]["kind"] == "caiman" for b in cons for x in b["s"]), cons
print("ok recv=%d send=%d join=%d" % (want[("recv", 1)], want[("send", 1)], want[("join", -1)]))
"#;

// Time: the consumer waits while the producer runs, and every riverflow's totals are the sum of its entries.
const TIME_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
run = d["run"]
assert run["dropped"] == 0 and run["block_open"] == 0, run
rf = {r["name"]: r for r in d["riverflows"]}
cons, prod = rf["consume"], rf["produce"]
assert cons["blocked_ns_total"] >= 1000000, cons
ratio = cons["blocked_ns_total"] / prod["run_ns_total"]
assert 0.5 <= ratio <= 2.0, (ratio, cons, prod)
for r in d["riverflows"]:
    mine = [b for b in d["block"] if b["t"] == r["id"]]
    assert sum(b["n"] for b in mine) == r.get("blocked_n", 0), r
    assert sum(b["ns"] for b in mine) == r.get("blocked_ns_total", 0), r
print("ok ratio=%.3f consumer_blocked_ms=%.2f producer_run_ms=%.2f" % (ratio, cons["blocked_ns_total"] / 1e6, prod["run_ns_total"] / 1e6))
"#;

fn run_chan(args: &[&str], envs: &[(&str, &str)], out: &Path, trace_to: Option<&Path>) {
    let bin = build("block_chan");
    let _ = fs::remove_file(out);
    let r = Command::new("timeout")
        .arg("120")
        .arg(&bin)
        .args(args)
        .env("CAIMAN_PROF", "block")
        .env("CAIMAN_PROF_OUT", out)
        .envs(envs.iter().copied()) // may replace CAIMAN_PROF
        .output()
        .expect("run block_chan");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    if let Some(t) = trace_to {
        fs::write(t, &r.stdout).expect("write the trace");
    }
}

/// Every wait of block_chan.cm is one entry count: the trace and the profile agree, channel by channel.
#[test]
fn waits_of_channels_and_joins_are_counted_exactly() {
    let dir = scratch();
    let (out, trace) = (dir.join("chan_count.prof.json"), dir.join("chan_count.trace.txt"));
    run_chan(&["300", "200"], &[("CAIMAN_TRACE", "on")], &out, Some(&trace));
    let got = Command::new("python3")
        .args(["-I", "-c", COUNT_CHECK])
        .arg(&out)
        .arg(&trace)
        .arg("300")
        .output()
        .expect("run python3");
    assert!(
        got.status.success(),
        "profile check failed: {}\n{}",
        String::from_utf8_lossy(&got.stderr),
        String::from_utf8_lossy(&got.stdout)
    );
    assert!(String::from_utf8_lossy(&got.stdout).starts_with("ok"), "{}", String::from_utf8_lossy(&got.stdout));
}

const SLOT_CHECK: &str = r#"
import json, sys
b = json.load(open(sys.argv[1]))
w = json.load(open(sys.argv[2]))
chans = {x["chan"] for x in b["block"] if x["kind"] in ("recv", "send")}
assert chans == {1}, chans   # the number (the trace prints it)
labels = [f["name"] for f in w["functions"] if f["kind"] == "synthetic"]
assert "(blocked: recv chan 0)" in labels and "(blocked: recv chan 1)" not in labels, labels   # the wall label is the slot (docs/spec/PROFILING.md section 13, D5)
print("ok number=1 wall_label_slot=0")
"#;

/// The measured channel has the number 1 and the slot 0 (the channel made before it was freed). The block profile says 1, as
/// the trace does; wall mode labels the slot (a known difference, left alone by lane 398: if wall mode ever prints the number,
/// flip the second assertion).
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler sampling timers are Linux only (runtime/os/macos/sys.h has no sampling timer; BACKLOG B-2121)")]
fn the_block_profile_names_a_channel_by_its_number_not_its_slot() {
    let dir = scratch();
    let (blk, wall) = (dir.join("chan_slot_block.prof.json"), dir.join("chan_slot_wall.prof.json"));
    run_chan(&["1000", "20000"], &[("CAIMAN_TRACE", "off")], &blk, None);
    run_chan(&["1000", "20000"], &[("CAIMAN_TRACE", "off"), ("CAIMAN_PROF", "wall"), ("CAIMAN_PROF_HZ", "1000")], &wall, None);
    let got = check(SLOT_CHECK, &[&blk, &wall]);
    assert!(got.starts_with("ok"), "{}", got);
}

/// The seeded scheduler (CAIMAN_SEED) can pick the riverflow that just blocked again at once, before its wait could be opened:
/// the wait must still be counted, as the trace says (seeds 5, 21 and 99 did this before the fix found by the validator).
#[test]
fn a_seeded_run_counts_every_wait_the_trace_shows() {
    let dir = scratch();
    for seed in ["5", "21", "99", "1"] {
        let (out, trace) = (dir.join(format!("seeded_{}.prof.json", seed)), dir.join(format!("seeded_{}.trace.txt", seed)));
        run_chan(&["50", "200"], &[("CAIMAN_TRACE", "on"), ("CAIMAN_SEED", seed)], &out, Some(&trace));
        let got = Command::new("python3")
            .args(["-I", "-c", COUNT_CHECK])
            .arg(&out)
            .arg(&trace)
            .arg("0")
            .output()
            .expect("run python3");
        assert!(
            got.status.success(),
            "seed {}: profile check failed: {}\n{}",
            seed,
            String::from_utf8_lossy(&got.stderr),
            String::from_utf8_lossy(&got.stdout)
        );
    }
}

/// The consumer's blocked time is about the producer's run time, and a riverflow's totals are the sum of its entries.
#[test]
fn blocked_time_is_about_the_time_the_other_riverflow_runs() {
    let out = scratch().join("chan_time.prof.json");
    run_chan(&["500", "20000"], &[("CAIMAN_TRACE", "off")], &out, None);
    let got = check(TIME_CHECK, &[&out]);
    assert!(got.starts_with("ok"), "{}", got);
}

const FD_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
T = 0.7
rf = [r for r in d["riverflows"] if r["name"] == "reader"]
assert rf, d["riverflows"]
mine = [b for b in d["block"] if b["t"] == rf[0]["id"] and b["kind"] == "fd_read"]
assert mine, d["block"]
n = sum(b["n"] for b in mine)
ns = sum(b["ns"] for b in mine)
assert n >= 1, mine
assert 0.8 * T * 1e9 <= ns <= (T + 2) * 1e9, (ns, mine)
assert all(b["chan"] == -1 for b in mine), mine
main = [r for r in d["riverflows"] if r["name"] == "main"][0]
kinds = {b["kind"] for b in d["block"] if b["t"] == main["id"]}
assert kinds <= {"fd_read", "join"} and "join" in kinds, kinds
print("ok reader_fd_read_n=%d ns=%d" % (n, ns))
"#;

/// A riverflow blocked in a socket read has `fd_read` entries that add up to the time the peer held the connection.
#[test]
fn a_riverflow_blocked_in_a_socket_read_has_fd_wait_entries() {
    let (src, port) = fixture_with_free_port("blocked_read");
    let bin = build_from("blocked_read", &src);
    let out = scratch().join("blocked_read.prof.json");
    let _ = fs::remove_file(&out);
    let child = Command::new("timeout")
        .arg("60")
        .arg(&bin)
        .env("CAIMAN_PROF", "block")
        .env("CAIMAN_PROF_OUT", &out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run blocked_read");
    let mut stream = None;
    for _ in 0..200 {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => sleep(Duration::from_millis(25)),
        }
    }
    let stream = stream.expect("the program did not listen on its port");
    sleep(Duration::from_millis(700));
    drop(stream); // the peer closes: the reader's read returns 0 and the program ends
    let r = child.wait_with_output().expect("wait for blocked_read");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let got = check(FD_CHECK, &[&out]);
    assert!(got.starts_with("ok"), "{}", got);
}

const OPEN_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
phase = sys.argv[2]
run = d["run"]
fd = [b for b in d["block"] if b["kind"] == "fd_read"]
assert len(fd) == 1 and run["dropped"] == 0, (fd, run)
b = fd[0]
if phase == "open":
    assert run["block_open"] == 1 and run["block_events"] == 1, run
    assert b["n"] == 1 and b["ns"] >= 300 * 1000000 and b["max_ns"] == b["ns"], b
else:
    assert run["block_open"] == 0 and run["block_events"] == 1, run
    assert b["n"] == 1 and b["ns"] >= 400 * 1000000, b
r = [x for x in d["riverflows"] if x["id"] == b["t"]][0]
assert r["blocked_n"] == 1 and r["blocked_ns_total"] == b["ns"], (r, b)
print("ok %s ns=%d" % (phase, b["ns"]))
"#;

/// SIGUSR1 while the program waits for standard input: the open wait is charged up to the write and counted in
/// `run.block_open`; the file written when the program ends has the same wait once, closed.
#[test]
fn a_wait_still_open_when_the_profile_is_written_is_charged_up_to_the_write() {
    let bin = build("stdin_wait");
    let out = scratch().join("stdin_wait.prof.json");
    let _ = fs::remove_file(&out);
    let mut child = Command::new(&bin)
        .env("CAIMAN_PROF", "block")
        .env("CAIMAN_PROF_OUT", &out)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run stdin_wait");
    let pid = child.id();
    wait_until("the handler of SIGUSR1", || catches(pid, SIGUSR1));
    sleep(Duration::from_millis(400)); // the program is waiting in stdin_read for at least 300 ms of this
    let kill = Command::new("kill").args(["-USR1", &pid.to_string()]).status().expect("run kill");
    assert!(kill.success());
    wait_until("the profile file", || out.exists());
    sleep(Duration::from_millis(300)); // the handler writes with write(2) in pieces: let it finish
    assert!(child.try_wait().unwrap().is_none(), "the program must still be running after SIGUSR1");
    let got = check(OPEN_CHECK, &[&out, Path::new("open")]);
    assert!(got.starts_with("ok"), "{}", got);
    drop(child.stdin.take()); // end of input: the read returns, the program ends and writes the profile again
    let r = child.wait_with_output().expect("wait for stdin_wait");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let got = check(OPEN_CHECK, &[&out, Path::new("closed")]);
    assert!(got.starts_with("ok"), "{}", got);
}
