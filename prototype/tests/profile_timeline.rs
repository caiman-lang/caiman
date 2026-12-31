//! Timeline profile tests (lane 402, B-900, docs/spec/PROFILING.md section 14).
//!
//! `CAIMAN_PROF=timeline` records the dispatch, ready, wake, block and end events of every riverflow, each with its time
//! since the sampler started, in a ring of 65536 events, and writes the top-level key `timeline`.
//!
//! (a) `tests/profile/block_chan.cm` with `CAIMAN_PROF=timeline,block`: the events obey the automaton of a riverflow (ready,
//!     dispatch, rounds of block-wake-dispatch or ready-dispatch, end), the dispatch counts equal the `dispatches` of the
//!     riverflow table, and the block and wake counts equal the block table of lane 398.
//! (b) The same run seeded (`CAIMAN_SEED`): the scheduler can pick the riverflow that just blocked at once; the automaton holds.
//! (c) A long run: the ring keeps the newest 65536 events, counts the rest as dropped, stays in time order, and the program
//!     prints what it prints with the profiler off.
//! (d) The mode is an explicit opt-in: `1`, `all` and `block` write no `timeline`; `timeline` alone writes no `block`.
//!
//! Builds and profiles go to `scratch/prof_timeline/` at the repository root (git-ignored). The profile is read with python3
//! (standard library), as the other profile tests do.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/prof_timeline");
    fs::create_dir_all(&dir).expect("create scratch/prof_timeline");
    dir
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profile").join(format!("{}.cm", name))
}

/// The fixtures built so far: the tests of this file run in parallel, and two builds of one fixture would write the same files.
static BUILT: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

/// Emits C with `--profile` for a fixture and compiles it as the profile tests do (gcc -O2 -g -fno-omit-frame-pointer), once.
fn build(name: &str) -> PathBuf {
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, bin)) = built.iter().find(|(n, _)| n == name) {
        return bin.clone();
    }
    let dir = scratch();
    let (c, bin) = (dir.join(format!("{}.c", name)), dir.join(name));
    let emit = Command::new(BIN)
        .args(["--emit-c", "--profile"])
        .arg(fixture(name))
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

/// Runs a python3 check (standard library, isolated mode) with the given arguments. Returns stdout; panics with stderr.
fn check(script: &str, args: &[&str]) -> String {
    let r = Command::new("python3").args(["-I", "-c", script]).args(args).output().expect("run python3");
    assert!(
        r.status.success(),
        "profile check failed: {}\n{}",
        String::from_utf8_lossy(&r.stderr),
        String::from_utf8_lossy(&r.stdout)
    );
    String::from_utf8_lossy(&r.stdout).to_string()
}

/// Runs block_chan with `CAIMAN_PROF=prof` (None: the profiler off), the profile to `out`. Returns the program's stdout.
fn run_chan(args: &[&str], prof: Option<&str>, envs: &[(&str, &str)], out: &Path) -> Vec<u8> {
    let bin = build("block_chan");
    let _ = fs::remove_file(out);
    let mut cmd = Command::new("timeout");
    cmd.arg("120").arg(&bin).args(args).env_remove("CAIMAN_PROF").env("CAIMAN_PROF_OUT", out).envs(envs.iter().copied());
    if let Some(p) = prof {
        cmd.env("CAIMAN_PROF", p);
    }
    let r = cmd.output().expect("run block_chan");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    r.stdout
}

// The automaton of every riverflow, and the counts against the riverflow table and the block table (lane 398).
// argv: profile, "full" (a block table is present) or "plain", the minimum kept events.
const EVENTS_CHECK: &str = r#"
import collections, json, sys
d = json.load(open(sys.argv[1]))
full = sys.argv[2] == "full"
need = int(sys.argv[3])
run, tl = d["run"], d["timeline"]
assert d["version"] == 1, d["version"]
assert "timeline" in run["modes"] and (("block" in run["modes"]) == full), run["modes"]
assert run["timing"] is True, run
ev = tl["events"]
assert tl["capacity"] == 65536 and tl["total"] == tl["kept"] == len(ev) and tl["dropped"] == 0, {k: v for k, v in tl.items() if k != "events"}
assert tl["kept"] >= need, tl["kept"]
for e in ev:
    assert len(e) == 4 and all(type(x) is int for x in e), e
    assert 0 <= e[2] <= 8, e
    assert (e[3] >= 0) == (e[2] in (4, 5)), e   # a channel number for a recv or send block, -1 otherwise
for a, b in zip(ev, ev[1:]):
    assert a[0] <= b[0], (a, b)
DISPATCH, READY, WAKE, END = 0, 1, 2, 3
BLOCKS = {4: "recv", 5: "send", 6: "join", 7: "fd_read", 8: "fd_write"}
by = collections.defaultdict(list)
for e in ev:
    by[e[1]].append(e[2])
for task, codes in by.items():
    # states: Q queued, R running, B blocked, D done
    if task == 0:   # main's first run is the direct call rt_sample_switch_in(0): no enqueue before it
        assert codes[0] in (DISPATCH, 4, 5, 6, 7, 8), (task, codes[:5])
        s = "R" if codes[0] == DISPATCH else "B"
        codes = codes[1:]
    else:
        assert codes[0] == READY, (task, codes[:5])
        s = "Q"
        codes = codes[1:]
    for i, c in enumerate(codes):
        if s == "Q" and c == DISPATCH: s = "R"
        elif s == "R" and c in BLOCKS: s = "B"
        elif s == "R" and c == READY: s = "Q"
        elif s == "R" and c == END: s = "D"
        elif s == "B" and c == WAKE: s = "Q"
        else: raise AssertionError("riverflow %d: code %d in state %s at event %d: %s" % (task, c, s, i, codes[max(0, i - 4):i + 1]))
    if task != 0:
        assert s in ("D", "B", "Q", "R"), s
        if END in codes: assert codes[-1] == END, (task, codes[-3:])
rf = {r["id"]: r for r in d["riverflows"]}
for task, codes in by.items():
    if task != 0 and task < 8192:
        assert codes.count(DISPATCH) == rf[task]["dispatches"], (task, codes.count(DISPATCH), rf[task]["dispatches"])
        assert codes[-1] == END, (task, codes[-3:])   # every riverflow of block_chan.cm finishes
nblock = sum(1 for e in ev if e[2] in BLOCKS)
nwake = sum(1 for e in ev if e[2] == WAKE)
if full:
    got = collections.Counter((BLOCKS[e[2]], e[3]) for e in ev if e[2] in BLOCKS)
    want = collections.Counter()
    for b in d["block"]:
        want[(b["kind"], b["chan"])] += b["n"]
    assert got == want, (dict(got), dict(want))
    assert nwake == run["block_events"] - run["block_open"], (nwake, run)
else:
    assert "block" not in d and "block_events" not in run
    assert nwake == nblock, (nwake, nblock)   # nothing is still waiting at the end of block_chan.cm
assert nblock >= 20 and any(e[2] == 4 for e in ev) and any(e[2] == 5 for e in ev) and any(e[2] == 6 for e in ev)
print("ok kept=%d block=%d wake=%d tasks=%d" % (len(ev), nblock, nwake, len(by)))
"#;

/// The events of block_chan.cm obey the automaton and match the riverflow table and the block table.
#[test]
fn the_events_of_a_run_obey_the_automaton_and_match_the_block_table() {
    let out = scratch().join("events.prof.json");
    run_chan(&["200", "200"], Some("timeline,block"), &[], &out);
    let got = check(EVENTS_CHECK, &[out.to_str().unwrap(), "full", "20"]);
    assert!(got.starts_with("ok"), "{}", got);
}

/// Without the block mode the wake events still appear: the wake is told from the status of the riverflow, not from the block table.
#[test]
fn the_timeline_works_without_the_block_mode() {
    let out = scratch().join("events_plain.prof.json");
    run_chan(&["200", "200"], Some("timeline"), &[], &out);
    let got = check(EVENTS_CHECK, &[out.to_str().unwrap(), "plain", "20"]);
    assert!(got.starts_with("ok"), "{}", got);
}

/// The seeded scheduler can pick the riverflow that just blocked before its block could be written: block then wake, in order.
#[test]
fn a_seeded_run_keeps_the_automaton() {
    for seed in ["5", "21", "99", "1"] {
        let out = scratch().join(format!("seeded_{}.prof.json", seed));
        run_chan(&["50", "200"], Some("timeline,block"), &[("CAIMAN_SEED", seed)], &out);
        let got = check(EVENTS_CHECK, &[out.to_str().unwrap(), "full", "20"]);
        assert!(got.starts_with("ok"), "seed {}: {}", seed, got);
    }
}

const RING_CHECK: &str = r#"
import json, os, sys
path = sys.argv[1]
d = json.load(open(path))
tl = d["timeline"]
ev = tl["events"]
assert tl["capacity"] == 65536 and tl["kept"] == 65536 == len(ev), {k: v for k, v in tl.items() if k != "events"}
assert tl["total"] >= 100000, tl["total"]
assert tl["dropped"] == tl["total"] - tl["kept"] > 0, tl["dropped"]
for a, b in zip(ev, ev[1:]):
    assert a[0] <= b[0], (a, b)
assert all(0 <= e[2] <= 8 for e in ev)
size = os.path.getsize(path)
assert size <= 3 * 1024 * 1024, size
print("ok total=%d dropped=%d bytes=%d" % (tl["total"], tl["dropped"], size))
"#;

/// A long run: the ring keeps the newest 65536 events in time order and counts the rest; the program's output does not change.
#[test]
fn the_ring_keeps_the_newest_events_and_the_program_is_unchanged() {
    let dir = scratch();
    let (long, off) = (dir.join("long.prof.json"), dir.join("long_off.prof.json"));
    let args = ["30000", "10"];
    let with = run_chan(&args, Some("timeline"), &[], &long);
    let without = run_chan(&args, None, &[], &off);
    assert_eq!(with, without, "the profiler changed the program's output");
    assert!(!off.exists(), "the profiler off wrote a profile");
    let got = check(RING_CHECK, &[long.to_str().unwrap()]);
    assert!(got.starts_with("ok"), "{}", got);
}

const OPTIN_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
assert "timeline" not in d and "timeline" not in d["run"]["modes"], d["run"]["modes"]
print("ok")
"#;

/// The mode is an explicit opt-in: `1`, `all` and `block` do not turn it on, and the file has no `timeline` key.
#[test]
fn the_timeline_is_not_part_of_the_other_modes() {
    for (i, prof) in ["1", "all", "block", "cpu,wall,heap,block"].iter().enumerate() {
        let out = scratch().join(format!("optin_{}.prof.json", i));
        run_chan(&["50", "200"], Some(prof), &[], &out);
        let got = check(OPTIN_CHECK, &[out.to_str().unwrap()]);
        assert!(got.starts_with("ok"), "CAIMAN_PROF={}: {}", prof, got);
    }
}
