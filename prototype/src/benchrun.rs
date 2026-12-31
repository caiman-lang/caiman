//! `caiman-proto bench`: the measurement core (lane 049, docs/design/BENCH_DESIGN.md sections 2 and 8, DECISIONS 103.50).
//!
//! A file with `bench f { rows }` items is lowered by testlower.rs: every row becomes a function holding a compiler-emitted
//! loop of N calls between `__bench(0)` and `__bench(1, N)` (cgen turns those into `rt_bench_start`/`rt_bench_stop`, which read
//! `rt_os_counters`). The C program is built once with the release flags; the runner then starts one process per row and run:
//! a pilot picks N (about `--pilot-ms` of wall time), N and 2N give the per-call cost as their slope and flag a non-linear
//! row, a rebuild row (a `unique`/`var` parameter) also runs in setup-only mode and the setup is subtracted. The number that
//! gates is `instr` (instructions:u): from the PMU when it is reachable, else from callgrind (same binary, same loop), else
//! wall time only, which never reaches a baseline.
//!
//! Result lines (`--json`, `--out FILE`): one JSON object per row, schema `caiman-bench/1`, the unit fields of lane 039's
//! `caiman-test/1` record (unit, file, line, name, kind, engine, verdict, seed, reason, reached) plus `n`, `per_call`, `flags`,
//! `metric_source`, the resource totals per call and the provenance of DECISIONS 73.1.
//!
//! `--seeds A..B` (default 1..8, `off`): a row whose function has the Spawn or Suspend effect is also a race test: its value unit
//! runs under the interpreter once per seed (SimConfig) and once in C; a divergence (an error, a failed want, or a value that
//! differs from C's) fails the row with the seed and the reproduce command; seed runs give a verdict, never a number (lane 050,
//! DECISIONS 117.50).
//!
//! Open loop (lane 050): `--rate R` (calls per second) or `--rate P%` (percent of the row's closed-loop pilot throughput) runs each
//! selected row on a schedule: call i has the intended start t0 + i/R, its latency is the completion minus that intended start (no
//! coordinated omission: no call is skipped and none is backfilled), and `late` counts the calls that started more than one period
//! after their intended start. `--rate-ms D` (default 1000) is the length of the schedule. The C side counts the latencies in a
//! log-bucket histogram whose bucket midpoints are within 1/128 of any value in the bucket; the runner turns the bucket counts into
//! p50, p99 and p999. A rate record has `"mode":"rate"` and never reaches a baseline (lane 050, DECISIONS 117.50).
//!
//! Replication (lane 050, B4): `--workers LIST` runs each selected row in `procs` mode. For each count N (ascending), N processes run
//! the row's measured unit at once, each doing 4N calls (N from the closed-loop pilot), each in its own directory. Per count the record
//! gives the aggregate calls per second, the instructions per call per worker, and the efficiency = throughput(N) / (N x
//! throughput(1)). A count is valid when the 1-minute load average before its run is below 2 x N and every worker reached 0.80 of a
//! core (its CPU time over its spawn-to-exit wall time, from /proc/<pid>/schedstat). Efficiency is a report, never a speed-up claim
//! and never a threshold; a workers record never reaches a baseline (lane 050, DECISIONS 117.50).
//!
//! Against a commit (lane 050, B5, DECISIONS 117.50): `--against REV` runs the selected closed-loop rows at the commit REV as well and
//! prints, per row, the change of instructions per call from that commit to the working tree; a change counts when it is more than the
//! ratchet max(3 percent, 50 instr) (DECISIONS 103.50). The commit's files come from `git archive` into a directory under scratch/ that
//! is removed at the end; its compiler is the current one when prototype/ and runtime/ are identical in both, else it is built from that
//! export. Rows are paired by file, function and row index, never by line. A run with --against writes no baseline.
//!
//! Units for perf and callgrind (lane 050, B5): `--emit-unit DIR` writes each selected file's measured binary and its C to DIR and prints
//! one `argv:` line per row (the unit id, N from the closed-loop pilot, mode 0). It is the documented way to get the unit; it replaces
//! `CAIMAN_BENCH_KEEP` for that.
//!
//! Profiles (lane 399, B-786): `--profile DIR` runs each selected closed-loop row once on the profile build (`cgen::emit_for_bench_profile`,
//! the default C flags plus `-g -fno-omit-frame-pointer`, the sampler on at 1000 Hz, N from a pilot of `--profile-ms`) and writes one
//! resolved profile per row, `DIR/<file stem>-<k>.prof.json` (`tools/prof.py resolve`). With `--against REV` the row is profiled at REV as
//! well and the first lines of `prof.py diff` are printed under the table; that diff is information, never a verdict. A profile run is not
//! a measurement: it prints no number from the run and writes no `caiman-bench/1` record or baseline.
//!
//! `--mode riverflows` (lane 399, B-787): each selected row that spawns riverflows (Spawn or Suspend) runs once, one call, on the profile
//! build with the riverflow clock on; the record gets `per_call.runq_p50_ns` and `runq_p99_ns` (the queue-wait histogram `run.qw_hist` of
//! the profile) and a `riverflows` object with a Jain fairness index of the riverflows' run times. Mode `riverflows`; never a baseline.

use crate::interp::{SimConfig, UnitRecord};
use crate::parser::{self, Want};
use crate::testlower::{self, Source, UnitSpec};
use crate::testrun::{failure_line, json_str, read_units, repo_root_of, run_process, shown, temp_root, Raw};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;
use std::time::Instant;

const USAGE: &str = "usage: caiman-proto bench [path[:line]] [name-glob] [--rounds N] [--source auto|counters|callgrind|wall] [--set basic|full]\n\
    \x20      [--pilot-ms N] [--json] [--out FILE] [--check-only] [--no-resources] [-j N] [--seeds A..B|off]\n\
    \x20      [--rate R|P%] [--rate-ms N] [--workers LIST] [--mode procs|riverflows] [--against REV] [--emit-unit DIR]\n\
    \x20      [--profile DIR] [--profile-ms N]\n\
    \x20      --workers LIST: counts 1..=64, comma-separated (1 is added when missing). The row runs in N processes at once, each doing\n\
    \x20      4N calls; a count is valid when the 1-minute load average is below 2 x N and every worker reached 0.80 of a core. The\n\
    \x20      efficiency is a report, never a speed-up claim or a threshold; a workers record never reaches a baseline (lane 050, DECISIONS 117.50)\n\
    \x20      --against REV: the selected rows at the commit REV are measured as well and compared with the working tree (closed loop only);\n\
    \x20      exit 1 when a row regressed by more than max(3 percent, 50 instr) (lane 050, B5, DECISIONS 117.50)\n\
    \x20      --emit-unit DIR: each file's measured binary and C go to DIR, one argv line per row (for perf or callgrind; closed loop only)\n\
    \x20      --profile DIR: each closed-loop row runs once on the profile build (sampler at 1000 Hz, about --profile-ms of wall time, default\n\
    \x20      1000) and DIR/<file stem>-<k>.prof.json is written; with --against REV the profile diff of the two sides is printed under the table.\n\
    \x20      A profile run measures nothing and writes no record or baseline; it is refused with --rate, --workers, --emit-unit, --check-only, --mode\n\
    \x20      --mode riverflows: each row with Spawn or Suspend runs once on the profile build with the riverflow clock on; the record gets the\n\
    \x20      run-queue wait percentiles and a Jain fairness index (a report: fairness and queue wait of the profile build, not a speed measurement)";

/// The value unit of the concurrent row k has the id SEED_BASE + k (lane 050); the ids 2k and 2k+1 are the check and the measurement.
const SEED_BASE: usize = 1_000_000;

/// A seed run (the C one and each interpreter one) gives up after this long (lane 050).
const SEED_DEADLINE_MS: u64 = 60_000;

/// The rate unit of row k has the id RATE_BASE + k (lane 050); the rate units are built only with `--rate`.
const RATE_BASE: usize = 2_000_000;

/// `--rate` (lane 050): calls per second, or a percent of the row's closed-loop pilot throughput.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rate {
    PerSec(f64),
    PctOfPilot(f64),
}

struct Opts {
    paths: Vec<(PathBuf, Option<usize>)>,
    names: Vec<String>,
    rounds: usize,
    source: String,
    set: String,
    pilot_ms: u64,
    json: bool,
    out: Option<String>,
    check_only: bool,
    resources: bool,
    jobs: usize,
    seeds: Option<(u64, u64)>,
    rate: Option<Rate>,
    rate_ms: u64,
    /// `--workers` (lane 050, B4): the counts, ascending, with 1; `workers_added` when 1 was not listed
    workers: Option<Vec<usize>>,
    workers_added: bool,
    /// `--mode`, when given (only `procs` is built)
    mode: Option<String>,
    /// `--against REV` (lane 050, B5): the commit to compare the selected rows with, as typed
    against: Option<String>,
    /// `--emit-unit DIR` (lane 050, B5): where the units go
    emit_unit: Option<PathBuf>,
    /// `--profile DIR` (lane 399, B-786): where the profiles go
    profile: Option<PathBuf>,
    /// `--profile-ms` (lane 399): the wall time one profile run aims at
    profile_ms: u64,
    /// the options the other side of `--against` takes too: the ones given, as typed (`--rounds 3`, `--no-resources`, ...)
    pass: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts { paths: vec![], names: vec![], rounds: 1, source: "auto".into(), set: "basic".into(), pilot_ms: 50, json: false, out: None, check_only: false, resources: true, jobs: 1, seeds: Some((1, 8)), rate: None, rate_ms: 1000, workers: None, workers_added: false, mode: None, against: None, emit_unit: None, profile: None, profile_ms: 1000, pass: Vec::new() };
    let mut i = 0;
    let val = |i: &mut usize, flag: &str| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("{} needs a value", flag))
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--rounds" => o.rounds = kept(&mut o.pass, a, val(&mut i, a)?).parse().map_err(|_| "--rounds needs a number".to_string())?,
            "--source" => {
                o.source = kept(&mut o.pass, a, val(&mut i, a)?);
                if !["auto", "counters", "callgrind", "wall"].contains(&o.source.as_str()) {
                    return Err("--source is auto, counters, callgrind or wall".into());
                }
            }
            "--set" => o.set = kept(&mut o.pass, a, val(&mut i, a)?),
            "--pilot-ms" => o.pilot_ms = kept(&mut o.pass, a, val(&mut i, a)?).parse().map_err(|_| "--pilot-ms needs a number".to_string())?,
            "--out" => o.out = Some(val(&mut i, a)?),
            "-j" => o.jobs = kept(&mut o.pass, a, val(&mut i, a)?).parse().map_err(|_| "-j needs a number".to_string())?,
            "--against" => o.against = Some(val(&mut i, a)?),
            "--emit-unit" => o.emit_unit = Some(PathBuf::from(val(&mut i, a)?)),
            "--seeds" => o.seeds = parse_seeds(&val(&mut i, a)?)?,
            "--rate" => o.rate = Some(parse_rate_arg(&val(&mut i, a)?)?),
            "--rate-ms" => o.rate_ms = val(&mut i, a)?.parse().map_err(|_| "--rate-ms needs a number".to_string())?,
            "--workers" => {
                let (counts, added) = parse_workers(&val(&mut i, a)?)?;
                o.workers = Some(counts);
                o.workers_added = added;
            }
            "--profile" => o.profile = Some(profile_dir(&val(&mut i, a)?)?),
            _ if a.starts_with("--profile=") => o.profile = Some(profile_dir(&a["--profile=".len()..])?),
            "--profile-ms" => o.profile_ms = val(&mut i, a)?.parse::<u64>().ok().filter(|v| *v > 0).ok_or_else(|| "--profile-ms needs a number above 0".to_string())?,
            "--mode" => match val(&mut i, a)?.as_str() {
                "procs" => o.mode = Some("procs".to_string()),
                "riverflows" => o.mode = Some("riverflows".to_string()),
                "shards" => return Err("--mode shards waits for RUNTIME_DESIGN stage S-D (one process, CAIMAN_SHARDS=N)".into()),
                _ => return Err("--mode is procs, riverflows or shards (shards is not built)".into()),
            },
            "--json" => o.json = true,
            "--check-only" => o.check_only = true,
            "--no-resources" => {
                o.resources = false;
                o.pass.push(a.to_string());
            }
            _ if a.starts_with('-') => return Err(format!("unknown flag {}", a)),
            _ => {
                let (p, line) = match a.rsplit_once(':') {
                    Some((p, l)) if l.chars().all(|c| c.is_ascii_digit()) && !l.is_empty() && Path::new(p).exists() => (p.to_string(), l.parse().ok()),
                    _ => (a.to_string(), None),
                };
                if Path::new(&p).exists() {
                    o.paths.push((PathBuf::from(p), line));
                } else {
                    o.names.push(a.to_string());
                }
            }
        }
        i += 1;
    }
    if o.paths.is_empty() {
        return Err("no path given".into());
    }
    if o.rate.is_some() && o.check_only {
        return Err("--rate runs the rows; drop --check-only".into());
    }
    if o.workers.is_some() && (o.rate.is_some() || o.check_only) {
        return Err("--workers runs closed-loop rows; drop --rate/--check-only".into());
    }
    if o.mode.as_deref() == Some("procs") && o.workers.is_none() {
        return Err("--mode needs --workers".into());
    }
    // the profile modes are measurement tools of their own (lane 399): each clashes with every run it would change, and the message names both
    let given = |on: bool, name: &'static str| if on { Some(name) } else { None };
    let others = [
        given(o.rate.is_some(), "--rate"),
        given(o.workers.is_some(), "--workers"),
        given(o.emit_unit.is_some(), "--emit-unit"),
        given(o.check_only, "--check-only"),
        given(o.mode.is_some(), "--mode"),
        given(o.against.is_some(), "--against"),
        given(o.profile.is_some(), "--profile"),
    ];
    if o.profile.is_some() {
        if let Some(x) = others.iter().flatten().find(|x| !matches!(**x, "--profile" | "--against")) {
            return Err(format!("--profile and {} cannot be combined: a profile run is not a measurement (only --against may go with --profile)", x));
        }
    }
    if o.mode.as_deref() == Some("riverflows") {
        if let Some(x) = others.iter().flatten().find(|x| !matches!(**x, "--mode")) {
            return Err(format!("--mode riverflows and {} cannot be combined: it is a closed-loop report of one call per row", x));
        }
    }
    if o.against.is_some() && (o.rate.is_some() || o.workers.is_some() || o.emit_unit.is_some() || o.check_only) {
        return Err("--against compares closed-loop runs; drop --rate, --workers, --emit-unit or --check-only".into());
    }
    if o.emit_unit.is_some() && (o.rate.is_some() || o.workers.is_some() || o.check_only) {
        return Err("--emit-unit writes the closed-loop units; drop --rate, --workers, --against or --check-only".into());
    }
    o.rounds = o.rounds.max(1);
    o.jobs = o.jobs.max(1);
    o.rate_ms = o.rate_ms.max(1);
    Ok(o)
}

/// The directory of `--profile` (lane 399): not empty and not another flag.
fn profile_dir(v: &str) -> Result<PathBuf, String> {
    if v.is_empty() || v.starts_with('-') {
        return Err("--profile needs a directory".into());
    }
    Ok(PathBuf::from(v))
}

/// A pass-through option of the other side of `--against` (lane 050, B5): kept as typed, with its value, and the value returned.
fn kept(pass: &mut Vec<String>, flag: &str, value: String) -> String {
    pass.push(flag.to_string());
    pass.push(value.clone());
    value
}

/// `--rate`: `R` calls per second (a positive decimal: 50000, 2.5e4) or `P%` percent of the closed-loop pilot throughput (lane 050).
fn parse_rate_arg(v: &str) -> Result<Rate, String> {
    let (num, pct) = match v.strip_suffix('%') {
        Some(p) => (p, true),
        None => (v, false),
    };
    match num.parse::<f64>() {
        Ok(x) if x > 0.0 && x.is_finite() => Ok(if pct { Rate::PctOfPilot(x) } else { Rate::PerSec(x) }),
        _ => Err("--rate is R (calls per second) or P% (of the closed-loop pilot)".into()),
    }
}

/// `--workers LIST`: comma-separated counts, each 1..=64. They come out ascending without duplicates, and 1 is added when it is
/// missing (efficiency needs the throughput at one worker); the flag tells the caller so (lane 050, B4).
fn parse_workers(v: &str) -> Result<(Vec<usize>, bool), String> {
    let mut counts = Vec::new();
    for item in v.split(',') {
        match item.trim().parse::<usize>() {
            Ok(c) if (1..=64).contains(&c) => counts.push(c),
            _ => return Err("--workers is a comma-separated list of counts, each 1..=64".into()),
        }
    }
    counts.sort_unstable();
    counts.dedup();
    let added = counts.first() != Some(&1);
    if added {
        counts.insert(0, 1);
    }
    Ok((counts, added))
}

/// `--seeds`: `A..B` (both ends included, at most 10000 seeds), `N` for the one seed N, `off` for none (lane 050).
fn parse_seeds(v: &str) -> Result<Option<(u64, u64)>, String> {
    if v == "off" {
        return Ok(None);
    }
    let (a, b) = match v.split_once("..") {
        Some((a, b)) => (a.parse::<u64>(), b.parse::<u64>()),
        None => (v.parse::<u64>(), v.parse::<u64>()),
    };
    match (a, b) {
        (Ok(a), Ok(b)) if a <= b && b - a < 10_000 => Ok(Some((a, b))),
        _ => Err("--seeds is A..B (A <= B) or off".into()),
    }
}

/// `*` matches any run of characters (like the test runner's name globs).
fn glob_match(pat: &str, s: &str) -> bool {
    match pat.split_once('*') {
        None => pat == s,
        Some((head, tail)) => s.strip_prefix(head).is_some_and(|rest| (0..=rest.len()).any(|k| rest.is_char_boundary(k) && glob_match(tail, &rest[k..]))),
    }
}

fn collect(path: &Path, explicit: bool, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut ents: Vec<PathBuf> = std::fs::read_dir(path).map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).collect()).unwrap_or_default();
        ents.sort();
        for e in ents {
            let n = e.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if e.is_dir() && matches!(n.as_str(), "target" | "scratch" | ".git" | "node_modules" | ".caiman") {
                continue;
            }
            collect(&e, false, out);
        }
    } else if path.extension().map_or(false, |x| x == "cm") {
        if explicit || std::fs::read_to_string(path).map_or(false, |t| t.lines().any(|l| l.trim_start().starts_with("bench ") && l.contains('{'))) {
            out.push(path.to_path_buf());
        }
    }
}

/// One `@@BENCH` line of a run.
#[derive(Clone, Debug, Default)]
struct Line {
    n: u64,
    src: String,
    wall_ns: u64,
    instr: u64,
    cycles: u64,
    branch_misses: u64,
    cache_misses: u64,
    cache_refs: u64,
}

fn parse_line(stderr: &str) -> Option<Line> {
    let l = stderr.lines().find(|l| l.starts_with("@@BENCH "))?;
    let mut r = Line::default();
    for kv in l["@@BENCH ".len()..].split_whitespace() {
        let (k, v) = kv.split_once('=')?;
        match k {
            "src" => r.src = v.to_string(),
            "n" => r.n = v.parse().ok()?,
            "wall_ns" => r.wall_ns = v.parse().ok()?,
            "instr" => r.instr = v.parse().ok()?,
            "cycles" => r.cycles = v.parse().ok()?,
            "branch_misses" => r.branch_misses = v.parse().ok()?,
            "cache_misses" => r.cache_misses = v.parse().ok()?,
            "cache_refs" => r.cache_refs = v.parse().ok()?,
            _ => {}
        }
    }
    Some(r)
}

/// The `@@RATE` line of a rate run (runtime/rt_bench_rate.h, lane 050): the calls, the wall time, the late calls, the largest
/// latency and the bucket counts (`i:c` pairs separated by `,`).
#[derive(Clone, Debug, Default)]
struct RateLine {
    n: u64,
    wall_ns: u64,
    late: u64,
    max_ns: u64,
    buckets: Vec<(usize, u64)>,
}

fn parse_rate(stderr: &str) -> Option<RateLine> {
    let l = stderr.lines().find(|l| l.starts_with("@@RATE "))?;
    let mut r = RateLine::default();
    for kv in l["@@RATE ".len()..].split_whitespace() {
        let (k, v) = kv.split_once('=')?;
        match k {
            "n" => r.n = v.parse().ok()?,
            "wall_ns" => r.wall_ns = v.parse().ok()?,
            "late" => r.late = v.parse().ok()?,
            "max_ns" => r.max_ns = v.parse().ok()?,
            "buckets" => {
                for item in v.split(',').filter(|x| !x.is_empty()) {
                    let (i, c) = item.split_once(':')?;
                    r.buckets.push((i.parse().ok()?, c.parse().ok()?));
                }
            }
            _ => {}
        }
    }
    Some(r)
}

/// The `Ir` total of the largest dump of one callgrind output (the dump at `__bench(1, n)`; later dumps hold nothing).
fn callgrind_total(dir: &Path) -> Option<u64> {
    let mut best = None;
    for e in std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok()) {
        if !e.file_name().to_string_lossy().starts_with("cg.out") {
            continue;
        }
        let text = std::fs::read_to_string(e.path()).ok()?;
        for l in text.lines() {
            if let Some(v) = l.strip_prefix("summary:").or_else(|| l.strip_prefix("totals:")) {
                if let Ok(n) = v.trim().split_whitespace().next().unwrap_or("").parse::<u64>() {
                    best = Some(best.map_or(n, |b: u64| b.max(n)));
                }
            }
        }
    }
    best
}

struct Ctx {
    bin: PathBuf,
    work: PathBuf,
    source: String,
    set: String,
    valgrind: bool,
}

/// How a run was made: `native` reads the PMU in the process, `callgrind` runs the same binary under valgrind.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Native,
    Callgrind,
}

struct Run {
    line: Line,
    raw: Raw,
}

fn run_row(cx: &Ctx, id: usize, n: u64, mode: u32, how: How, stats: bool) -> Result<Run, String> {
    let dir = cx.work.join(format!("r{}-{}-{}-{}", id, n, mode, std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut cmd;
    if how == How::Callgrind {
        cmd = Command::new("valgrind");
        cmd.args(["--tool=callgrind", "--quiet", "--collect-atstart=no", "--dump-instr=no"]).arg(format!("--callgrind-out-file={}", dir.join("cg.out").display())).arg(&cx.bin);
    } else {
        cmd = Command::new(&cx.bin);
    }
    cmd.arg(id.to_string()).arg(n.to_string()).arg(mode.to_string());
    cmd.env("CAIMAN_BENCH_SET", &cx.set).env_remove("CAIMAN_SEED");
    if cx.source == "wall" {
        cmd.env("CAIMAN_BENCH_NO_COUNTERS", "1");
    }
    if stats {
        cmd.env("CAIMAN_STATS", "1");
    }
    let raw = run_process(cmd, &dir, None)?;
    let mut line = parse_line(&raw.stderr).ok_or_else(|| format!("row {} printed no @@BENCH line (exit {}): {}", id, raw.code, raw.stderr.lines().last().unwrap_or("")))?;
    if how == How::Callgrind {
        line.instr = callgrind_total(&dir).ok_or("no callgrind total")?;
        line.src = "callgrind".into();
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(Run { line, raw })
}

fn stat_of(raw: &Raw, key: &str) -> Option<u64> {
    let l = raw.stderr.lines().find(|l| l.starts_with("stats: "))?;
    l["stats: ".len()..].split_whitespace().find_map(|kv| kv.strip_prefix(&format!("{}=", key))?.parse().ok())
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if v.is_empty() {
        return 0.0;
    }
    let m = v.len() / 2;
    if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    }
}

/// A percentile bootstrap interval of the median (10,000 resamples, seed 72 as tools/stats_v2.py; the generator is an xorshift,
/// so the numbers are reproducible here, not identical to the Python ones).
fn bootstrap_ci(v: &[f64]) -> Option<(f64, f64)> {
    if v.len() < 5 {
        return None;
    }
    let mut s: u64 = 72u64.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut meds = Vec::with_capacity(10_000);
    for _ in 0..10_000 {
        let mut r: Vec<f64> = (0..v.len())
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                v[(s % v.len() as u64) as usize]
            })
            .collect();
        meds.push(median(&mut r));
    }
    meds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some((meds[250], meds[9749]))
}

/// The bucket of a latency in ns (runtime/rt_bench_rate.h rt_bench_bucket, the same arithmetic). Only the tests bucket values: the
/// C side counts the calls into their buckets.
#[cfg(test)]
fn bucket_of(v: u64) -> usize {
    if v < 128 {
        return v as usize;
    }
    let e = 63 - v.leading_zeros() as usize;
    128 + (e - 7) * 64 + ((v >> (e - 6)) - 64) as usize
}

/// The midpoint of bucket i (the value itself under 128): within 1/128 of any value in the bucket.
fn bucket_mid(i: usize) -> u64 {
    if i < 128 {
        return i as u64;
    }
    let e = (i - 128) / 64 + 7;
    let m = 64 + ((i - 128) % 64) as u64;
    let shift = e - 6;
    (m << shift) + ((1u64 << shift) >> 1)
}

/// The nearest-rank percentile (0 < p <= 1) of a histogram given as (bucket, count) pairs: the midpoint of the bucket that holds
/// the sample of rank ceil(p n).
fn hist_pct(b: &[(usize, u64)], p: f64) -> Option<u64> {
    let mut v: Vec<(usize, u64)> = b.iter().copied().filter(|x| x.1 > 0).collect();
    v.sort_by_key(|x| x.0);
    let n: u64 = v.iter().map(|x| x.1).sum();
    if n == 0 {
        return None;
    }
    let rank = ((p * n as f64).ceil() as u64).clamp(1, n);
    let mut cum = 0u64;
    for (i, c) in v {
        cum += c;
        if cum >= rank {
            return Some(bucket_mid(i));
        }
    }
    None
}

/// The open-loop numbers of one rate row (lane 050): the schedule, the latency percentiles (ns), and the closed-loop pilot's cost
/// per call.
#[derive(Clone, Debug)]
struct RateStats {
    target_per_s: f64,
    pct_of_pilot: Option<f64>,
    schedule_ms: u64,
    calls: u64,
    wall_ns: u64,
    late: u64,
    max_ns: u64,
    closed_wall_ns_per_call: f64,
    closed_spread_pct: f64,
    p50: Option<u64>,
    p99: Option<u64>,
    p999: Option<u64>,
    ops_per_s: f64,
}

const PILOT_SPREAD_WARN_PCT: f64 = 15.0;

fn pilot_median_and_spread(samples: &[f64]) -> (f64, f64, f64, f64) {
    let mut sorted = samples.to_vec();
    let med = median(&mut sorted);
    let lo = sorted.first().copied().unwrap_or(0.0);
    let hi = sorted.last().copied().unwrap_or(0.0);
    let spread_pct = if med > 0.0 { (hi - lo) / med * 100.0 } else { 0.0 };
    (med, spread_pct, lo, hi)
}

/// What one measured row came to, per call.
#[derive(Default, Clone)]
struct Measure {
    n: u64,
    src: String,
    instr: Option<f64>,
    instr_runs: Vec<f64>,
    cycles: Option<f64>,
    branch_misses: Option<f64>,
    cache_misses: Option<f64>,
    cache_refs: Option<f64>,
    wall_ns: f64,
    wall_ci: Option<(f64, f64)>,
    setup_instr: Option<f64>,
    nonlinear: Option<f64>,
    rebuild: bool,
    allocs: Option<f64>,
    sys: Option<f64>,
    rss_kb: Option<u64>,
    /// set for a row measured with `--rate` (lane 050)
    rate: Option<RateStats>,
    /// set for a row measured with `--workers` (lane 050, B4): one entry per count
    workers: Option<Vec<WorkerCount>>,
    /// set for a row measured with `--mode riverflows` (lane 399, B-787)
    riverflows: Option<RfStats>,
    /// folded error lines from the measured child's stderr (B-1676)
    stderr_errors: Vec<String>,
}

fn error_fold_key(line: &str) -> String {
    if let Some(rest) = line.strip_prefix("error: runtime error in riverflow ") {
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 {
            return format!("error: runtime error in riverflow *{}", &rest[digits..]);
        }
    }
    line.to_string()
}

fn fold_bench_errors(stderr: &str) -> Vec<String> {
    let mut keys: Vec<(String, String, usize)> = Vec::new();
    for line in stderr.lines().map(str::trim_end).filter(|l| l.starts_with("error:")) {
        let key = error_fold_key(line);
        if let Some(entry) = keys.iter_mut().find(|(k, _, _)| *k == key) {
            entry.2 += 1;
        } else {
            keys.push((key, line.to_string(), 1));
        }
    }
    keys.into_iter()
        .map(|(_, first, count)| if count == 1 { first } else { format!("{} ({} times)", first, count) })
        .collect()
}

fn per(a: u64, b: u64, n: u64) -> f64 {
    (b as f64 - a as f64) / n as f64
}

/// The slopes of one mode: runs at N and 2N, the per-call cost from their difference and the relative difference of the two
/// per-call averages (the linearity check).
fn slope(cx: &Ctx, id: usize, n: u64, mode: u32, how: How) -> Result<(Line, Line, Raw), String> {
    let a = run_row(cx, id, n, mode, how, false)?;
    let b = run_row(cx, id, 2 * n, mode, how, false)?;
    Ok((a.line, b.line, a.raw))
}

/// The closed-loop pilot of a row (lane 050, factored out of `measure`): N, the calls whose run takes about `--pilot-ms` of wall
/// time, and the last pilot run. Its `n` is the call count it made: N, unless the pilot ran out of steps.
fn pilot(cx: &Ctx, id: usize, o: &Opts) -> Result<(u64, Line), String> {
    pilot_for(cx, id, o.pilot_ms)
}

/// `pilot` for a given target (`--profile-ms` picks the N of a profile run, lane 399).
fn pilot_for(cx: &Ctx, id: usize, target_ms: u64) -> Result<(u64, Line), String> {
    // native: wall time picks N, whatever the metric source
    let mut n: u64 = 16;
    let target = target_ms * 1_000_000;
    let mut last = Line::default();
    for _ in 0..12 {
        let r = run_row(cx, id, n, 0, How::Native, false)?;
        if r.line.src == "wall" && cx.source == "counters" {
            return Err("the counters are not available here (--source counters)".into());
        }
        let done = r.line.wall_ns >= target || n >= (1 << 30);
        let wall = r.line.wall_ns.max(1);
        last = r.line;
        if done {
            break;
        }
        let ratio = (target as f64 / wall as f64).clamp(2.0, 1024.0);
        n = ((n as f64 * ratio) as u64).next_power_of_two();
    }
    Ok((n, last))
}

/// One row in rate mode (lane 050). The closed-loop pilot gives the cost per call d and so the throughput 1e9 / d; the rate is
/// R (`--rate R`) or P percent of that throughput (`--rate P%`). The rate run makes calls = max(1, round(R * rate_ms / 1000))
/// calls on its schedule (the unit RATE_BASE + k, with CAIMAN_BENCH_RATE = R), and its `@@RATE` line gives the percentiles.
fn measure_rate(cx: &Ctx, k: usize, rebuild: bool, rate: Rate, o: &Opts) -> Result<Measure, String> {
    let mut samples = Vec::with_capacity(3);
    for _ in 0..3 {
        let (_, pilot_line) = pilot(cx, 2 * k + 1, o)?;
        samples.push(pilot_line.wall_ns.max(1) as f64 / pilot_line.n.max(1) as f64);
    }
    let (closed, closed_spread_pct, lo, hi) = pilot_median_and_spread(&samples);
    if closed_spread_pct > PILOT_SPREAD_WARN_PCT {
        eprintln!(
            "warning: closed-loop pilot spread {:.1}% exceeds {:.0}% ({:.1}..{:.1} ns/call; median {:.1} ns/call)",
            closed_spread_pct, PILOT_SPREAD_WARN_PCT, lo, hi, closed
        );
    }
    let (target, pct) = match rate {
        Rate::PerSec(r) => (r, None),
        Rate::PctOfPilot(p) => (p / 100.0 * 1e9 / closed, Some(p)),
    };
    let calls = ((target * o.rate_ms as f64 / 1000.0).round() as u64).max(1);
    let id = RATE_BASE + k;
    let dir = cx.work.join(format!("rate{}-{}", id, std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&cx.bin);
    cmd.arg(id.to_string()).arg(calls.to_string()).env("CAIMAN_BENCH_RATE", format!("{:.6}", target)).env_remove("CAIMAN_SEED");
    let run = run_process(cmd, &dir, Some(10 * o.rate_ms + 60_000));
    let _ = std::fs::remove_dir_all(&dir);
    let raw = run?;
    let line = parse_rate(&raw.stderr).ok_or_else(|| format!("row {} printed no @@RATE line (exit {}): {}", id, raw.code, raw.stderr.lines().last().unwrap_or("")))?;
    // every call of the schedule is counted once: no call skipped, none backfilled
    let counted: u64 = line.buckets.iter().map(|b| b.1).sum();
    if line.n != calls || counted != calls {
        return Err(format!("the rate run made {} calls and counted {} latencies, {} were asked", line.n, counted, calls));
    }
    let stats = RateStats {
        target_per_s: target,
        pct_of_pilot: pct,
        schedule_ms: o.rate_ms,
        calls,
        wall_ns: line.wall_ns,
        late: line.late,
        max_ns: line.max_ns,
        closed_wall_ns_per_call: closed,
        closed_spread_pct,
        p50: hist_pct(&line.buckets, 0.50),
        p99: hist_pct(&line.buckets, 0.99),
        p999: hist_pct(&line.buckets, 0.999),
        ops_per_s: calls as f64 * 1e9 / line.wall_ns.max(1) as f64,
    };
    Ok(Measure { n: calls, src: "wall".into(), wall_ns: closed, rebuild, rate: Some(stats), ..Default::default() })
}

/// One count of a `--workers` row (lane 050, B4): the aggregate throughput of its workers, the efficiency against one worker, and
/// the validity rule of `measure_workers`. The lists hold one entry per worker, in spawn order.
#[derive(Clone, Debug)]
struct WorkerCount {
    count: usize,
    load_avg: f64,
    ops_per_s: f64,
    efficiency: f64,
    valid: bool,
    test_override: bool,
    reason: Option<String>,
    instr_per_call: Vec<f64>,
    core: Vec<Option<f64>>,
    wall_ns: Vec<u64>,
}

/// What one worker process came to (lane 050, B4): its `@@BENCH` line, and the share of its spawn-to-exit wall time it spent on a
/// CPU (None when /proc/<pid>/schedstat cannot be read).
struct WorkerRun {
    line: Line,
    core: Option<f64>,
}

// lane 050, B4: the worker's exit is awaited with waitid(WNOWAIT), so the process is not reaped yet and its /proc entry can be read;
// then wait4 reaps it (its Rusage argument is not needed here, so null is passed)
const P_PID: i32 = 1;
const WEXITED: i32 = 4;
#[cfg(target_os = "linux")]
const WNOWAIT: i32 = 0x0100_0000;
// macOS sys/wait.h
#[cfg(target_os = "macos")]
const WNOWAIT: i32 = 0x20;
extern "C" {
    #[cfg(target_os = "macos")]
    fn getloadavg(avg: *mut f64, n: i32) -> i32;
    fn waitid(idtype: i32, id: u32, infop: *mut u8, options: i32) -> i32;
    // the same symbol as testrun.rs declares with a `*mut Rusage` argument: the ABI is the same (a pointer), and null is passed here
    #[allow(clashing_extern_declarations)]
    fn wait4(pid: i32, status: *mut i32, options: i32, ru: *mut u8) -> i32;
}

/// One worker (lane 050, B4): spawned in its own directory with piped stdout and stderr, drained by reader threads as `run_process`
/// does; the exit instant comes from waitid, the CPU time from /proc/<pid>/schedstat, then the reap.
fn run_worker(cx: &Ctx, id: usize, w: u64, dir: &Path, i: usize) -> Result<WorkerRun, String> {
    std::fs::create_dir(dir).map_err(|e| format!("worker {}: cannot create {}: {}", i, dir.display(), e))?;
    let mut cmd = Command::new(&cx.bin);
    cmd.arg(id.to_string()).arg(w.to_string()).arg("0");
    cmd.env("CAIMAN_BENCH_SET", &cx.set).env_remove("CAIMAN_SEED");
    if cx.source == "wall" {
        cmd.env("CAIMAN_BENCH_NO_COUNTERS", "1");
    }
    cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let spawn = Instant::now();
    let mut child = cmd.spawn().map_err(|e| format!("worker {}: cannot run: {}", i, e))?;
    let pid = child.id() as i32;
    let mut so = child.stdout.take().ok_or("no stdout")?;
    let mut se = child.stderr.take().ok_or("no stderr")?;
    let h_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut so, &mut b);
        b
    });
    let h_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut se, &mut b);
        b
    });
    let mut info = [0u8; 128];
    let waited = unsafe { waitid(P_PID, pid as u32, info.as_mut_ptr(), WEXITED | WNOWAIT) };
    let exit = Instant::now();
    #[cfg(target_os = "linux")]
    let cpu_ns = std::fs::read_to_string(format!("/proc/{}/schedstat", pid)).ok().and_then(|t| t.split_whitespace().next()?.parse::<u64>().ok());
    let mut status: i32 = 0;
    // macOS has no /proc: the CPU time is ru_utime + ru_stime of the struct rusage wait4 fills (two timevals: i64 sec, i32 usec, padded to 16)
    #[cfg(target_os = "macos")]
    let mut ru = [0u64; 32];
    #[cfg(target_os = "macos")]
    let reaped = unsafe { wait4(pid, &mut status, 0, ru.as_mut_ptr() as *mut u8) };
    #[cfg(not(target_os = "macos"))]
    let reaped = unsafe { wait4(pid, &mut status, 0, std::ptr::null_mut()) };
    #[cfg(target_os = "macos")]
    let cpu_ns: Option<u64> = {
        let tv = |i: usize| ru[i] * 1_000_000_000 + (ru[i + 1] & 0xffff_ffff) * 1000;
        Some(tv(0) + tv(2))
    };
    let _ = h_out.join();
    let err = h_err.join().unwrap_or_default();
    if waited != 0 || reaped < 0 {
        return Err(format!("worker {}: waitid or wait4 failed", i));
    }
    let code = if status & 0x7f == 0 { (status >> 8) & 0xff } else { 128 + (status & 0x7f) };
    let text = String::from_utf8_lossy(&err);
    let line = parse_line(&text).ok_or_else(|| format!("worker {} printed no @@BENCH line (exit {}): {}", i, code, text.lines().last().unwrap_or("")))?;
    let wall = exit.duration_since(spawn).as_nanos().max(1) as f64;
    let _ = std::fs::remove_dir_all(dir);
    Ok(WorkerRun { line, core: cpu_ns.map(|c| c as f64 / wall) })
}

/// The 1-minute load average (the first field of /proc/loadavg), read before a count's run (lane 050, B4). The variable
/// CAIMAN_BENCH_TEST_LOADAVG replaces the reading: for the validity tests only.
fn load_avg() -> Result<(f64, bool), String> {
    if let Some(v) = std::env::var_os("CAIMAN_BENCH_TEST_LOADAVG") {
        let val = v.to_string_lossy().parse::<f64>().map_err(|_| "CAIMAN_BENCH_TEST_LOADAVG is not a number".to_string())?;
        return Ok((val, true));
    }
    #[cfg(target_os = "macos")]
    {
        let mut a = [0f64; 3];
        return if unsafe { getloadavg(a.as_mut_ptr(), 1) } >= 1 { Ok((a[0], false)) } else { Err("cannot read the load average from getloadavg".to_string()) };
    }
    #[cfg(not(target_os = "macos"))]
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|t| t.split_whitespace().next().and_then(|x| x.parse::<f64>().ok()))
        .map(|v| (v, false))
        .ok_or_else(|| "cannot read the load average from /proc/loadavg".to_string())
}

/// `CAIMAN_BENCH_TEST_CORE` replaces every worker's core share (lane 050, B4): for the validity tests only.
fn test_core() -> Result<Option<f64>, String> {
    match std::env::var("CAIMAN_BENCH_TEST_CORE") {
        Ok(v) => v.parse::<f64>().map(Some).map_err(|_| "CAIMAN_BENCH_TEST_CORE is not a number".to_string()),
        Err(_) => Ok(None),
    }
}

/// One row in `procs` mode (lane 050, B4, DECISIONS 117.50). The closed-loop pilot gives N; every worker of every count does W = 4N
/// calls of the measured unit (2k+1, mode 0). For each count c, in ascending order (1 first, parse_workers): the 1-minute load
/// average is read, then c workers start at once, each from its own thread and in its own directory. A count is valid when the load
/// is below 2c and every worker reached 0.80 of a core. Efficiency = throughput(c) / (c x throughput(1)) is a report only.
fn measure_workers(cx: &Ctx, k: usize, rebuild: bool, counts: &[usize], o: &Opts) -> Result<Measure, String> {
    let id = 2 * k + 1;
    let (n, _) = pilot(cx, id, o)?;
    let w = 4 * n;
    let forced_core = test_core()?;
    let mut m = Measure { n: w, rebuild, ..Default::default() };
    let mut out = Vec::new();
    let mut base = 0.0; // the throughput at one worker
    for &c in counts {
        let (load, forced_load) = load_avg()?;
        let test_override = forced_load || forced_core.is_some();
        let runs: Vec<Result<WorkerRun, String>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..c)
                .map(|i| {
                    let dir = cx.work.join(format!("w{}-{}-{}", id, c, i));
                    s.spawn(move || run_worker(cx, id, w, &dir, i))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("a worker thread panicked".to_string()))).collect()
        });
        let runs = runs.into_iter().collect::<Result<Vec<WorkerRun>, String>>()?;
        let mut ops = 0.0;
        let (mut instr_per_call, mut core, mut wall_ns) = (Vec::new(), Vec::new(), Vec::new());
        for r in &runs {
            ops += w as f64 * 1e9 / r.line.wall_ns.max(1) as f64;
            instr_per_call.push(r.line.instr as f64 / w as f64);
            core.push(forced_core.or(r.core));
            wall_ns.push(r.line.wall_ns);
            if m.src.is_empty() {
                m.src = r.line.src.clone();
            }
        }
        if c == 1 {
            base = ops;
        }
        let mut reasons = Vec::new();
        if !(load < 2.0 * c as f64) {
            reasons.push(format!("load average {:.2} >= 2 x {}", load, c));
        }
        for (i, x) in core.iter().enumerate() {
            match x {
                None => reasons.push(format!("worker {}: no schedstat", i)),
                Some(v) if *v < 0.80 => reasons.push(format!("worker {} reached {:.2} of a core (< 0.80)", i, v)),
                _ => {}
            }
        }
        let valid = reasons.is_empty();
        out.push(WorkerCount {
            count: c,
            load_avg: load,
            ops_per_s: ops,
            efficiency: ops / (c as f64 * base),
            valid,
            test_override,
            reason: if valid { None } else { Some(reasons.join("; ")) },
            instr_per_call,
            core,
            wall_ns,
        });
    }
    m.workers = Some(out);
    Ok(m)
}

/// The table line of one count of a workers row (lane 050, B4).
fn workers_line(label: &str, c: &WorkerCount) -> String {
    let lo = c.instr_per_call.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = c.instr_per_call.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let reason = c.reason.as_ref().map_or(String::new(), |r| format!("  ({})", r));
    let mark = if c.test_override { "  [test-override]" } else { "" };
    format!("procs {} x{}  {:.0} calls/s  instr/call/worker {:.1}..{:.1}  efficiency {:.3}  valid {}{}{}", label, c.count, c.ops_per_s, lo, hi, c.efficiency, c.valid, mark, reason)
}

/// One count of a workers record (lane 050, B4): its numbers, with at most four decimals.
fn workers_obj(c: &WorkerCount) -> String {
    let list = |v: Vec<String>| format!("[{}]", v.join(","));
    format!(
        "{{\"count\":{},\"load_avg\":{:.4},\"ops_per_s\":{:.4},\"efficiency\":{:.4},\"valid\":{},\"test_override\":{},\"reason\":{},\"instr_per_call\":{},\"core\":{},\"wall_ns\":{}}}",
        c.count,
        c.load_avg,
        c.ops_per_s,
        c.efficiency,
        c.valid,
        c.test_override,
        c.reason.as_deref().map_or("null".to_string(), json_str),
        list(c.instr_per_call.iter().map(|x| format!("{:.4}", x)).collect()),
        list(c.core.iter().map(|x| num(*x)).collect()),
        list(c.wall_ns.iter().map(|x| x.to_string()).collect())
    )
}

fn measure(cx: &Ctx, id: usize, rebuild: bool, o: &Opts) -> Result<Measure, String> {
    let mut m = Measure { rebuild, ..Default::default() };
    // 1. the pilot (native: wall time picks N, whatever the metric source)
    let (n, _) = pilot(cx, id, o)?;
    m.n = n;
    // 2. the source: the PMU if this process can read it, else callgrind, else wall time only
    let probe = run_row(cx, id, 16, 0, How::Native, false)?;
    let how = match (probe.line.src.as_str(), cx.source.as_str()) {
        ("counters", "callgrind") => How::Callgrind,
        ("counters", _) => How::Native,
        (_, "wall") => How::Native,
        (_, "counters") => return Err("the counters are not available here (--source counters)".into()),
        (_, _) if cx.valgrind => How::Callgrind,
        _ => How::Native,
    };
    m.src = match (how, probe.line.src.as_str(), cx.source.as_str()) {
        (How::Callgrind, _, _) => "callgrind".into(),
        (_, _, "wall") => "wall".into(),
        (_, s, _) => s.to_string(),
    };
    // 3. N and 2N, `rounds` times
    let (mut walls, mut instrs, mut cycs, mut bm, mut cm, mut cr) = (vec![], vec![], vec![], vec![], vec![], vec![]);
    let mut nonlin: f64 = 0.0;
    let mut setups = vec![];
    for r in 0..o.rounds {
        let (a, b, a_raw) = slope(cx, id, n, 0, how)?;
        if r == 0 {
            m.stderr_errors = fold_bench_errors(&a_raw.stderr);
        }
        walls.push(per(a.wall_ns, b.wall_ns, n));
        if m.src != "wall" {
            instrs.push(per(a.instr, b.instr, n));
            let (p1, p2) = (a.instr as f64 / n as f64, b.instr as f64 / (2 * n) as f64);
            nonlin = nonlin.max(((p2 - p1) / p1.max(1e-9)).abs());
            if how == How::Native && m.src == "counters" {
                cycs.push(per(a.cycles, b.cycles, n));
                bm.push(per(a.branch_misses, b.branch_misses, n));
                cm.push(per(a.cache_misses, b.cache_misses, n));
                cr.push(per(a.cache_refs, b.cache_refs, n));
            }
        } else {
            let (p1, p2) = (a.wall_ns as f64 / n as f64, b.wall_ns as f64 / (2 * n) as f64);
            nonlin = nonlin.max(((p2 - p1) / p1.max(1e-9)).abs());
        }
        if rebuild && m.src != "wall" {
            let (a0, b0, _) = slope(cx, id, n, 1, how)?;
            setups.push(per(a0.instr, b0.instr, n));
        }
    }
    m.wall_ns = median(&mut walls.clone());
    m.wall_ci = bootstrap_ci(&walls);
    if !instrs.is_empty() {
        m.instr_runs = instrs.clone();
        let med = median(&mut instrs);
        let setup = if setups.is_empty() { 0.0 } else { median(&mut setups) };
        m.instr = Some(med - setup);
        if rebuild {
            m.setup_instr = Some(setup);
        }
    }
    let opt = |v: &mut Vec<f64>| if v.is_empty() { None } else { Some(median(v)) };
    m.cycles = opt(&mut cycs).map(|c| c.max(0.0));
    m.branch_misses = opt(&mut bm);
    m.cache_misses = opt(&mut cm);
    m.cache_refs = opt(&mut cr);
    m.nonlinear = Some(nonlin);
    // 4. resources per call: the stats line of N and 2N (a separate pair, so the counted runs carry no stats branches)
    if o.resources {
        let a = run_row(cx, id, n, 0, How::Native, true)?;
        let b = run_row(cx, id, 2 * n, 0, How::Native, true)?;
        if let (Some(x), Some(y)) = (stat_of(&a.raw, "allocs"), stat_of(&b.raw, "allocs")) {
            let total = per(x, y, n);
            let setup = if rebuild {
                let a0 = run_row(cx, id, n, 1, How::Native, true)?;
                let b0 = run_row(cx, id, 2 * n, 1, How::Native, true)?;
                match (stat_of(&a0.raw, "allocs"), stat_of(&b0.raw, "allocs")) {
                    (Some(x0), Some(y0)) => per(x0, y0, n),
                    _ => 0.0,
                }
            } else {
                0.0
            };
            m.allocs = Some((total - setup).max(0.0));
        }
        let sys = |r: &Raw| ["sys_read", "sys_write", "sys_pread", "sys_fsync", "sys_poll", "sys_accept", "sys_open", "sys_close", "sys_other"].iter().filter_map(|k| stat_of(r, k)).sum::<u64>();
        m.sys = Some(per(sys(&a.raw), sys(&b.raw), n));
        m.rss_kb = b.raw.rss_kb;
    }
    Ok(m)
}

fn cmd_out(prog: &str, args: &[&str]) -> String {
    Command::new(prog).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

fn provenance(root: &Path, file: &Path, set: &str, cflags: &str, source: &str) -> String {
    let commit = option_env!("CAIMAN_COMPILER_COMMIT").unwrap_or("unknown");
    let run_commit = cmd_out("git", &["-C", &root.to_string_lossy(), "rev-parse", "--short=8", "HEAD"]);
    let blob = cmd_out("git", &["hash-object", &file.to_string_lossy()]);
    let gcc = cmd_out("cc", &["--version"]).lines().next().unwrap_or("").to_string();
    let host = format!("{} {}", cmd_out("hostname", &[]), std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|t| t.lines().find(|l| l.starts_with("model name")).map(|l| l.split(':').nth(1).unwrap_or("").trim().to_string())).unwrap_or_default());
    let load = std::fs::read_to_string("/proc/loadavg").ok().and_then(|t| t.split_whitespace().next().map(|s| s.to_string())).unwrap_or_default();
    let date = cmd_out("date", &["+%F"]);
    format!(
        "{{\"compiler_commit\":{},\"run_commit\":{},\"source_blob\":{},\"flags\":{},\"gcc\":{},\"host\":{},\"load_avg\":{},\"date\":{},\"build_profile\":\"release\",\"counter_set\":{},\"requested_source\":{}}}",
        json_str(commit),
        json_str(&run_commit),
        json_str(&blob),
        json_str(cflags),
        json_str(&gcc),
        json_str(host.trim()),
        json_str(&load),
        json_str(&date),
        json_str(set),
        json_str(source)
    )
}

fn num(v: Option<f64>) -> String {
    v.map_or("null".to_string(), |x| format!("{:.4}", x))
}

struct RowInfo {
    file: String,
    line: usize,
    func: String,
    text: String,
    row: usize,
    ds: usize,
    has_want: bool,
}

/// A number or `null` (the latency keys of a closed-loop record, lane 050).
fn opt_num(v: Option<u64>) -> String {
    v.map_or("null".to_string(), |x| x.to_string())
}

/// Splits emitted C at the first `#line ` directive into `(runtime_c_hash, program_c_hash)` (B-1532).
fn split_emitted_c_hashes(text: &str) -> (String, String) {
    let split = if text.starts_with("#line ") {
        0
    } else if let Some(pos) = text.find("\n#line ") {
        pos + 1
    } else {
        0
    };
    let (runtime_part, program_part) = text.split_at(split);
    (crate::sha256::sha256_hex(runtime_part.as_bytes()), crate::sha256::sha256_hex(program_part.as_bytes()))
}

fn record(u: &RowInfo, verdict: &str, reason: Option<&str>, m: Option<&Measure>, flags: &[String], prov: &str, seed: Option<u64>, seed_units: usize, c_hashes: Option<&(String, String)>) -> String {
    let key = format!("{}:{}", u.file, u.line);
    let rate = m.and_then(|m| m.rate.as_ref());
    let workers = m.and_then(|m| m.workers.as_ref());
    let rf = m.and_then(|m| m.riverflows.as_ref());
    let per = match m {
        // a workers record has no per_call (lane 050, B4): its numbers are in "workers"
        Some(m) if m.workers.is_some() => "null".to_string(),
        Some(m) => {
            let ipc = match (m.instr, m.cycles) {
                (Some(i), Some(c)) if c > 0.0 => Some(i / c),
                _ => None,
            };
            let ci = m.wall_ci.map_or("null".to_string(), |(a, b)| format!("[{:.2},{:.2}]", a, b));
            // the latency keys close per_call (lane 050): filled by a rate record, null otherwise; runq_* are null (lane 024's counters)
            let lat = match rate {
                Some(r) => format!(
                    "\"lat_p50_ns\":{},\"lat_p99_ns\":{},\"lat_p999_ns\":{},\"lat_late\":{},\"ops_per_s\":{:.2},\"runq_p50_ns\":null,\"runq_p99_ns\":null",
                    opt_num(r.p50),
                    opt_num(r.p99),
                    opt_num(r.p999),
                    r.late,
                    r.ops_per_s
                ),
                None => format!(
                    "\"lat_p50_ns\":null,\"lat_p99_ns\":null,\"lat_p999_ns\":null,\"lat_late\":null,\"ops_per_s\":null,\"runq_p50_ns\":{},\"runq_p99_ns\":{}",
                    opt_num(rf.and_then(|r| r.p50)),
                    opt_num(rf.and_then(|r| r.p99))
                ),
            };
            format!(
                "{{\"instr\":{},\"cycles\":{},\"ipc\":{},\"branch_misses\":{},\"cache_misses\":{},\"cache_refs\":{},\"wall_ns\":{:.2},\"wall_ci\":{},\"setup_instr\":{},\"allocs\":{},\"syscalls\":{},{}}}",
                num(m.instr),
                num(m.cycles),
                num(ipc),
                num(m.branch_misses),
                num(m.cache_misses),
                num(m.cache_refs),
                m.wall_ns,
                ci,
                num(m.setup_instr),
                num(m.allocs),
                num(m.sys),
                lat
            )
        }
        None => "null".to_string(),
    };
    let runs = m.map_or("[]".to_string(), |m| format!("[{}]", m.instr_runs.iter().map(|x| format!("{:.4}", x)).collect::<Vec<_>>().join(",")));
    let fl = flags.iter().map(|f| json_str(f)).collect::<Vec<_>>().join(",");
    // `mode`, `rate`, `workers` and `riverflows` come just before `provenance`, the last field (the --out writer slices it) (lane 050, B4; lane 399)
    let mode = if workers.is_some() {
        "procs"
    } else if rate.is_some() {
        "rate"
    } else if rf.is_some() {
        "riverflows"
    } else {
        "closed"
    };
    let workers_json = match workers {
        Some(ws) => format!("[{}]", ws.iter().map(workers_obj).collect::<Vec<_>>().join(",")),
        None => "null".to_string(),
    };
    let rf_obj = match rf {
        Some(r) => format!(
            "{{\"calls\":1,\"n\":{},\"dispatches\":{},\"jain\":{},\"qw_n\":{},\"valid\":{},\"reason\":{}}}",
            r.n,
            r.dispatches,
            r.jain.map_or("null".to_string(), |j| format!("{:.4}", j)),
            r.qw_n,
            r.valid,
            r.reason.as_deref().map_or("null".to_string(), json_str)
        ),
        None => "null".to_string(),
    };
    let rate_obj = match rate {
        Some(r) => format!(
            "{{\"target_per_s\":{:.3},\"pct_of_pilot\":{},\"schedule_ms\":{},\"calls\":{},\"wall_ns\":{},\"late\":{},\"max_ns\":{},\"closed_wall_ns_per_call\":{:.2},\"closed_spread_pct\":{:.2}}}",
            r.target_per_s,
            r.pct_of_pilot.map_or("null".to_string(), |p| p.to_string()),
            r.schedule_ms,
            r.calls,
            r.wall_ns,
            r.late,
            r.max_ns,
            r.closed_wall_ns_per_call,
            r.closed_spread_pct
        ),
        None => "null".to_string(),
    };
    let (program_c_hash_json, runtime_c_hash_json) = match c_hashes {
        Some((rt, prog)) => (json_str(prog), json_str(rt)),
        None => ("null".to_string(), "null".to_string()),
    };
    format!(
        "{{\"schema\":\"caiman-bench/1\",\"unit\":{},\"file\":{},\"line\":{},\"name\":{},\"kind\":\"bench\",\"engine\":\"c\",\"verdict\":\"{}\",\"seed\":{},\"seed_units\":{},\"reason\":{},\"reached\":[{}],\"row\":{},\"n\":{},\"metric_source\":{},\"per_call\":{},\"instr_runs\":{},\"nonlinearity\":{},\"rebuild\":{},\"peak_rss_kb\":{},\"flags\":[{}],\"mode\":\"{}\",\"rate\":{},\"workers\":{},\"riverflows\":{},\"program_c_hash\":{},\"runtime_c_hash\":{},\"provenance\":{}}}",
        json_str(&key),
        json_str(&u.file),
        u.line,
        json_str(&u.text),
        verdict,
        seed.map_or("null".to_string(), |s| s.to_string()),
        seed_units,
        reason.map_or("null".to_string(), json_str),
        json_str(&u.func),
        u.row,
        m.map_or("null".to_string(), |m| m.n.to_string()),
        m.map_or("null".to_string(), |m| json_str(&m.src)),
        per,
        runs,
        num(m.and_then(|m| m.nonlinear)),
        m.map_or("null".to_string(), |m| m.rebuild.to_string()),
        m.and_then(|m| m.rss_kb).map_or("null".to_string(), |v| v.to_string()),
        fl,
        mode,
        rate_obj,
        workers_json,
        rf_obj,
        program_c_hash_json,
        runtime_c_hash_json,
        prov
    )
}

/// The table line of a rate row (lane 050): the target, what was achieved, the percentiles, and the late calls.
fn rate_line(label: &str, r: &RateStats) -> String {
    let pct = r.pct_of_pilot.map_or(String::new(), |p| format!(" ({}% of pilot)", p));
    let tab = |v: Option<u64>| v.map_or("-".to_string(), |x| x.to_string());
    let warn = if r.closed_spread_pct > PILOT_SPREAD_WARN_PCT { "  WARN: pilot spread" } else { "" };
    format!(
        "rate {}  target {:.0}/s{}  achieved {:.0}/s  p50 {} p99 {} p999 {} ns  late {}/{}  closed {:.1} ns/call (spread {:.1}%){}",
        label,
        r.target_per_s,
        pct,
        r.ops_per_s,
        tab(r.p50),
        tab(r.p99),
        tab(r.p999),
        r.late,
        r.calls,
        r.closed_wall_ns_per_call,
        r.closed_spread_pct,
        warn
    )
}

fn human(x: f64) -> String {
    if x >= 1e9 {
        format!("{:.2}G", x / 1e9)
    } else if x >= 1e6 {
        format!("{:.2}M", x / 1e6)
    } else if x >= 1e4 {
        format!("{:.1}k", x / 1e3)
    } else {
        format!("{:.1}", x)
    }
}

/// Compiles one C text to `dir/<stem>`, its C kept as `dir/<stem>.c` (`link`: `pkg::link_args`, lane 302 B-856): `bench` is the measured binary, `seed` the value units (lane 050).
fn compile(text: &str, dir: &Path, stem: &str, link: &[String]) -> Result<PathBuf, String> {
    compile_with(text, dir, stem, link, &[])
}

/// The profile build's extra C flags (lane 399; bench/prof_run.py's recipe): frame pointers so the sampler can walk the native stack.
const PROFILE_CFLAGS: [&str; 2] = ["-g", "-fno-omit-frame-pointer"];

/// `compile` with extra flags after the default ones (lane 399).
fn compile_with(text: &str, dir: &Path, stem: &str, link: &[String], extra: &[&str]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let c = dir.join(format!("{}.c", stem));
    let bin = dir.join(stem);
    std::fs::write(&c, text).map_err(|e| e.to_string())?;
    let cflags = cflags()?;
    let out = Command::new("cc").args(&cflags).args(extra).arg("-w").arg("-o").arg(&bin).arg(&c).args(link).output().map_err(|e| format!("cannot run cc: {}", e))?;
    if out.status.success() {
        Ok(bin)
    } else {
        Err(format!("cc failed: {}", String::from_utf8_lossy(&out.stderr).lines().take(5).collect::<Vec<_>>().join(" / ")))
    }
}

fn cflags_from(raw: Option<&str>) -> Result<Vec<String>, String> {
    let base = raw
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| include_str!("../../tools/default_cflags.txt").trim());
    let mut args = crate::split_cflags(base)?;
    crate::with_fp_pin_args(&mut args, include_str!("../../tools/fp_cflags.txt").trim());
    Ok(args)
}

fn cflags() -> Result<Vec<String>, String> {
    cflags_from(std::env::var("CAIMAN_CFLAGS").ok().as_deref())
}

fn peel_ty(mut t: &parser::Type) -> &parser::Type {
    while matches!(t.name.as_str(), "unique" | "own" | "var" | "borrow") && t.args.len() == 1 {
        t = &t.args[0];
    }
    t
}

fn ty_has_bytes(t: &parser::Type) -> bool {
    let t = peel_ty(t);
    match (t.name.as_str(), t.args.as_slice()) {
        ("Bytes", []) => true,
        ("Option" | "Vec", [inner]) => ty_has_bytes(inner),
        _ => false,
    }
}

fn ty_has_nested_bytes(t: &parser::Type) -> bool {
    let t = peel_ty(t);
    match (t.name.as_str(), t.args.as_slice()) {
        ("Option" | "Vec", [inner]) => ty_has_bytes(inner),
        _ => false,
    }
}

fn ty_has_vec(t: &parser::Type) -> bool {
    let t = peel_ty(t);
    match (t.name.as_str(), t.args.as_slice()) {
        ("Vec", [_]) => true,
        ("Option", [inner]) => ty_has_vec(inner),
        _ => false,
    }
}

fn ex(line: usize, kind: parser::ExprKind) -> parser::Expr {
    parser::Expr { line, kind }
}

fn e_var(line: usize, n: &str) -> parser::Expr {
    ex(line, parser::ExprKind::Var(n.to_string()))
}

fn e_int(line: usize, n: i64) -> parser::Expr {
    ex(line, parser::ExprKind::Int(n, parser::int_site()))
}

fn e_str(line: usize, s: &str) -> parser::Expr {
    ex(line, parser::ExprKind::Str(s.to_string()))
}

fn e_call(line: usize, name: &str, args: Vec<parser::Expr>) -> parser::Expr {
    ex(line, parser::ExprKind::Call { name: name.to_string(), args, inst: parser::inst_site() })
}

fn e_blk(stmts: Vec<parser::Stmt>, tail: Option<parser::Expr>) -> parser::Block {
    parser::Block { stmts, tail: tail.map(Box::new) }
}

/// Recursive AST statements hashing `val` (of type `ty`, which is `Bytes`, `Option[..]` or `Vec[..]`) into `buf_name`.
fn emit_digest_stmts(l: usize, val: parser::Expr, ty: &parser::Type, buf_name: &str, seq: &mut usize) -> Vec<parser::Stmt> {
    let t = peel_ty(ty);
    match (t.name.as_str(), t.args.as_slice()) {
        ("Bytes", []) => {
            let b = format!("__db{}", *seq);
            *seq += 1;
            let blen = e_call(l, "bytes_len", vec![e_var(l, &b)]);
            let bcrc = e_call(l, "widen", vec![e_call(l, "crc32c", vec![e_var(l, &b), e_int(l, 0), blen.clone()])]);
            vec![
                parser::Stmt::Let { name: b.clone(), ty: None, value: val, line: l },
                parser::Stmt::Expr(e_call(l, "bytes_push_be", vec![e_var(l, buf_name), e_int(l, 8), blen])),
                parser::Stmt::Expr(e_call(l, "bytes_push_be", vec![e_var(l, buf_name), e_int(l, 4), bcrc])),
            ]
        }
        ("Option", [inner]) => {
            let s = format!("__ds{}", *seq);
            *seq += 1;
            let mut some_stmts = vec![parser::Stmt::Expr(e_call(l, "bytes_push_be", vec![e_var(l, buf_name), e_int(l, 1), e_int(l, 1)]))];
            some_stmts.extend(emit_digest_stmts(l, e_var(l, &s), inner, buf_name, seq));
            let none_stmts = vec![parser::Stmt::Expr(e_call(l, "bytes_push_be", vec![e_var(l, buf_name), e_int(l, 1), e_int(l, 0)]))];
            let arms = vec![
                parser::Arm { pat: parser::Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![s] }, body: ex(l, parser::ExprKind::Block(e_blk(some_stmts, None))), line: l },
                parser::Arm { pat: parser::Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] }, body: ex(l, parser::ExprKind::Block(e_blk(none_stmts, None))), line: l },
            ];
            vec![parser::Stmt::Expr(ex(l, parser::ExprKind::Match { scrut: Box::new(val), arms }))]
        }
        ("Vec", [inner]) => {
            let v = format!("__dv{}", *seq);
            let el = format!("__de{}", *seq);
            *seq += 1;
            let cond = ex(l, parser::ExprKind::Binary { op: parser::BinOp::Gt, lhs: Box::new(e_call(l, "vec_len", vec![e_var(l, &v)])), rhs: Box::new(e_int(l, 0)), ty: parser::int_site() });
            let some_stmts = emit_digest_stmts(l, e_var(l, &el), inner, buf_name, seq);
            let pop_match = ex(
                l,
                parser::ExprKind::Match {
                    scrut: Box::new(e_call(l, "vec_pop", vec![e_var(l, &v)])),
                    arms: vec![
                        parser::Arm { pat: parser::Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![el] }, body: ex(l, parser::ExprKind::Block(e_blk(some_stmts, None))), line: l },
                        parser::Arm { pat: parser::Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] }, body: ex(l, parser::ExprKind::Block(e_blk(vec![], None))), line: l },
                    ],
                },
            );
            vec![
                parser::Stmt::Var { name: v.clone(), ty: None, value: val, line: l },
                parser::Stmt::Expr(e_call(l, "bytes_push_be", vec![e_var(l, buf_name), e_int(l, 8), e_call(l, "vec_len", vec![e_var(l, &v)])])),
                parser::Stmt::While { cond, body: e_blk(vec![parser::Stmt::Expr(pop_match)], None), line: l },
            ]
        }
        _ => Vec::new(),
    }
}

/// Replace `__bench(2, __r)` with `__bench(2, vec_len(__r))` inside bench/rate units when the target function returns
/// `Vec[...]`, because `types.rs` forbids passing a raw `Vec` to `__bench` (`E1401`).
fn patch_bench_vec_sinks(built: &mut parser::Program, orig: &parser::Program, specs: &[UnitSpec]) {
    fn walk_stmts(stmts: &mut [parser::Stmt], l: usize) {
        for s in stmts.iter_mut() {
            match s {
                parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::Call { name, args, .. }, .. }) if name == "__bench" => {
                    if args.len() == 2 && matches!(&args[0].kind, parser::ExprKind::Int(2, _)) && matches!(&args[1].kind, parser::ExprKind::Var(v) if v == "__r") {
                        args[1] = e_call(l, "vec_len", vec![e_var(l, "__r")]);
                    }
                }
                parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::If { then, els, .. }, .. }) => {
                    walk_stmts(&mut then.stmts, l);
                    if let Some(b) = els {
                        walk_stmts(&mut b.stmts, l);
                    }
                }
                parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::Match { arms, .. }, .. }) => {
                    for a in arms {
                        if let parser::ExprKind::Block(b) = &mut a.body.kind {
                            walk_stmts(&mut b.stmts, l);
                        }
                    }
                }
                parser::Stmt::While { body, .. } => walk_stmts(&mut body.stmts, l),
                _ => {}
            }
        }
    }
    for sp in specs {
        let func_name = match &sp.src {
            Source::Bench(d, _) | Source::Rate(d, _) => &d.func,
            _ => continue,
        };
        let returns_vec = orig.fns.iter().find(|f| &f.name == func_name).and_then(|f| f.ret.as_ref()).is_some_and(|rt| peel_ty(rt).name == "Vec");
        if !returns_vec {
            continue;
        }
        let uname = testlower::unit_fn(sp.id);
        if let Some(f) = built.fns.iter_mut().find(|f| f.name == uname) {
            let l = f.line;
            walk_stmts(&mut f.body.stmts, l);
        }
    }
}

/// For concurrent seed units returning `Bytes` nested in `Option` or `Vec` (`Option[Bytes]`, `Vec[Bytes]`, etc.), replace
/// any raw `Vec` argument in `__unit("ret", ...)` with a printable length/tag summary and emit a `"digest"` unit record
/// hashing the structure and `Bytes` contents before `fail_exit`.
fn patch_seed_digests(built: &mut parser::Program, orig: &parser::Program, specs: &[UnitSpec]) {
    for sp in specs {
        let Source::Seed(d, row) = &sp.src else { continue };
        let Some(rt) = orig.fns.iter().find(|f| f.name == d.func).and_then(|f| f.ret.as_ref()) else { continue };
        if !ty_has_nested_bytes(rt) {
            continue;
        }
        let uname = testlower::unit_fn(sp.id);
        let Some(f) = built.fns.iter_mut().find(|f| f.name == uname) else { continue };
        let l = f.line;
        if ty_has_vec(rt) {
            let summary = if peel_ty(rt).name == "Vec" {
                ex(
                    l,
                    parser::ExprKind::Binary {
                        op: parser::BinOp::Add,
                        lhs: Box::new(e_str(l, "Vec(")),
                        rhs: Box::new(ex(
                            l,
                            parser::ExprKind::Binary {
                                op: parser::BinOp::Add,
                                lhs: Box::new(e_call(l, "int_str", vec![e_call(l, "vec_len", vec![e_var(l, "__r")])])),
                                rhs: Box::new(e_str(l, ")")),
                                ty: parser::int_site(),
                            },
                        )),
                        ty: parser::int_site(),
                    },
                )
            } else {
                ex(
                    l,
                    parser::ExprKind::If {
                        cond: Box::new(ex(
                            l,
                            parser::ExprKind::Is {
                                scrut: Box::new(e_var(l, "__r")),
                                pat: parser::Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                negated: false,
                            },
                        )),
                        then: e_blk(vec![], Some(e_str(l, "None"))),
                        els: Some(e_blk(vec![], Some(e_str(l, "Some(Vec)")))),
                    },
                )
            };
            for st in &mut f.body.stmts {
                if let parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::Call { name, args, .. }, .. }) = st {
                    if name == "__unit" && args.len() >= 6 && matches!(&args[0].kind, parser::ExprKind::Str(k) if k == "ret") {
                        args[5] = summary.clone();
                    }
                }
            }
        }
        let mut seq = 0usize;
        let mut extra = vec![parser::Stmt::Var { name: "__dig_buf".to_string(), ty: None, value: e_call(l, "bytes_with_cap", vec![e_int(l, 16)]), line: l }];
        extra.extend(emit_digest_stmts(l, e_var(l, "__r"), rt, "__dig_buf", &mut seq));
        let dig = e_call(l, "crc32c", vec![e_var(l, "__dig_buf"), e_int(l, 0), e_call(l, "bytes_len", vec![e_var(l, "__dig_buf")])]);
        extra.push(parser::Stmt::Expr(e_call(l, "__unit", vec![e_str(l, "digest"), e_str(l, &testlower::row_text(row)), e_str(l, "ret"), e_int(l, l as i64), e_str(l, "digest"), dig])));
        let insert_at = f.body.stmts.len().saturating_sub(1);
        f.body.stmts.splice(insert_at..insert_at, extra);
    }
}

/// One file's units through the normal front end (lane 050: the measured program, and the seed program).
/// The package rules that need the types run on it too (lane 499): the generated units keep the lines of their sources.
fn build_checked(prog: &parser::Program, specs: &[UnitSpec], typed: &crate::pkg::TypedCtx) -> Result<parser::Program, String> {
    // the written `main` is not in the built program: its package rules are checked first, on the file's own program
    let own = crate::typed_rules_of_main(prog, typed);
    if !own.is_empty() {
        return Err(own.join("\n"));
    }
    let mut lowered = testlower::build(prog, specs)?;
    patch_bench_vec_sinks(&mut lowered, prog, specs);
    patch_seed_digests(&mut lowered, prog, specs);
    crate::front_end_loaded(lowered, typed).map(|(p, _)| p).map_err(|d| d.join("\n"))
}

/// What a value unit reported (lane 050): its `value` (and, for a Bytes or Option/Vec of Bytes, ` digest=<hex>`) when it ran clean, else why it failed (a
/// failed check is the reason).
fn value_of(units: &[UnitRecord]) -> Result<Option<String>, String> {
    if let Some(c) = units.iter().find(|u| u.kind == "check") {
        return Err(format!("`=> want` did not hold: {}", failure_line(c)));
    }
    Ok(units.iter().find(|u| u.kind == "ret").and_then(|u| {
        let value = u.values.iter().find(|(k, _)| k == "value").map(|(_, v)| v.clone())?;
        // a Bytes result carries a content digest (CRC-32C, `seed_unit`, lane 364), and Option/Vec of Bytes emits a `digest` record (`B-1332`)
        let digest = u.values.iter().find(|(k, _)| k == "digest").map(|(_, d)| d.as_str()).or_else(|| {
            units.iter().find(|x| x.kind == "digest").and_then(|x| x.values.iter().find(|(k, _)| k == "digest").map(|(_, d)| d.as_str()))
        });
        Some(match digest {
            Some(d) => format!("{} digest={}", value, d.trim().parse::<u32>().map_or_else(|_| d.to_string(), |n| format!("{:08x}", n))),
            None => value,
        })
    }))
}

/// The seed runs of concurrent row k (lane 050): the value unit once in C (the `seed` binary), then once under the interpreter
/// per seed (the seed program). Returns the number of interpreter runs and the first divergence: the seed (None for C) and its reason.
fn seed_check(seed: &parser::Program, seed_bin: &Path, work: &Path, k: usize, u: &RowInfo, (a, b): (u64, u64)) -> (usize, Option<(Option<u64>, String)>) {
    let id = SEED_BASE + k;
    let dirc = work.join(format!("s{}", k));
    let _ = std::fs::create_dir_all(&dirc);
    let units_path = dirc.join("units.rec");
    let mut cmd = Command::new(seed_bin);
    // the C reference run stays unseeded (lane 364, D3): it is "a natural schedule gives this value", the interpreter seeds are the other
    // schedules; a CAIMAN_SEED in the caller's shell must not turn it into one of them
    cmd.arg(id.to_string()).env("CAIMAN_TRACE", "on").env("CAIMAN_UNIT_OUT", &units_path).env_remove("CAIMAN_SEED");
    let c = run_process(cmd, &dirc, Some(SEED_DEADLINE_MS)).and_then(|mut raw| {
        raw.units = read_units(&units_path)?;
        Ok(raw)
    });
    let _ = std::fs::remove_dir_all(&dirc);
    let cv = match c {
        Err(e) => Err(e),
        // the watchdog's SIGKILL (128 + 9) after the whole deadline; run_process does not hand the timeout back
        Ok(raw) if raw.code == 137 && raw.wall_us >= SEED_DEADLINE_MS * 1000 => Err(format!("timed out after {} ms", SEED_DEADLINE_MS)),
        Ok(raw) if raw.code != 0 && !raw.units.iter().any(|x| x.kind == "check") => {
            Err(raw.stderr.lines().last().filter(|l| !l.is_empty()).map_or_else(|| format!("exit code {}", raw.code), |l| l.to_string()))
        }
        Ok(raw) => value_of(&raw.units),
    };
    let mut runs = Vec::new();
    for s in a..=b {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(SEED_DEADLINE_MS);
        let out = crate::interp::run_unit_until(seed, Some(SimConfig::new(s)), vec![id.to_string()], Some(deadline));
        let v = match (&out.error, out.timed_out) {
            (Some(e), _) => Err(e.clone()),
            (None, true) => Err(format!("timed out after {} ms", SEED_DEADLINE_MS)),
            (None, false) => value_of(&out.units),
        };
        runs.push((s, v));
    }
    let shown_value = |v: &Option<String>| v.clone().unwrap_or_else(|| "no value".to_string());
    for (s, sv) in &runs {
        let why = match (sv, &cv) {
            (Err(why), _) => why.clone(),
            (Ok(v), Ok(c)) if v != c => format!("returned {}, C returned {}", shown_value(v), shown_value(c)),
            _ => continue,
        };
        let reason = format!("seed {}: {}; reproduce: caiman-proto bench {}:{} --seeds {}..{}", s, why, u.file, u.line, s, s);
        return (runs.len(), Some((Some(*s), reason)));
    }
    let div = cv.err().map(|why| (None, format!("C: {}; reproduce: caiman-proto bench {}:{}", why, u.file, u.line)));
    (runs.len(), div)
}

/// `--emit-unit DIR` for one file (lane 050, B5): the measured binary and its C go to `DIR/<stem>` and `DIR/<stem>.c` (DIR is created),
/// and each row prints `argv: DIR/<stem> <2k+1> <N> 0`, two spaces and its label, N being the closed-loop pilot's count. Nothing is
/// measured, checked or seeded. Returns the number of rows.
fn emit_file(cx: &Ctx, dest: &Path, stem: &str, infos: &[RowInfo], o: &Opts) -> Result<usize, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("cannot create {}: {}", dest.display(), e))?;
    let dest = std::fs::canonicalize(dest).map_err(|e| format!("cannot read {}: {}", dest.display(), e))?;
    let bin = dest.join(stem);
    std::fs::copy(&cx.bin, &bin).map_err(|e| format!("cannot write {}: {}", bin.display(), e))?;
    std::fs::copy(cx.work.join("bench.c"), dest.join(format!("{}.c", stem))).map_err(|e| format!("cannot write {}.c: {}", bin.display(), e))?;
    for (k, u) in infos.iter().enumerate() {
        let (n, _) = pilot(cx, 2 * k + 1, o)?;
        println!("argv: {} {} {} 0  {}:{} {}", bin.display(), 2 * k + 1, n, u.file, u.line, u.func);
    }
    Ok(infos.len())
}

/// The label of a row in a `profile:` line and in a profile diff (lane 399): `file:line func#row`, the file as the `--against` key.
fn row_label(me: &str, line: usize, func: &str, row: usize) -> String {
    format!("{}:{} {}#{}", me, line, func, row)
}

/// The profile build of one file's runner program (lane 399, B-786 and B-787): `cgen::emit_for_bench_profile` compiled with the default
/// C flags plus `-g -fno-omit-frame-pointer`.
fn profile_binary(checked: &parser::Program, dir: &Path, stem: &str, link: &[String]) -> Result<PathBuf, String> {
    let text = crate::cgen::emit_for_bench_profile(checked, stem)?;
    compile_with(&text, dir, "profile", link, &PROFILE_CFLAGS)
}

/// The first number after `"key":` in a JSON text (the profile's `cpu_samples` of its `run` object).
fn json_number_after(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!("\"{}\":", key))? + key.len() + 3;
    let digits: String = text[at..].trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Locates `tools/prof.py` starting from `root`, falling back to `cwd`, `current_exe`, and `CARGO_MANIFEST_DIR`
/// ancestors when `.cm` fixtures live outside the repo tree (e.g. under external `$CARGO_TARGET_DIR`).
fn find_prof_tool(root: &Path) -> PathBuf {
    let direct = root.join("tools/prof.py");
    if direct.is_file() {
        return direct;
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cand = repo_root_of(&cwd).join("tools/prof.py");
        if cand.is_file() {
            return cand;
        }
        for anc in cwd.ancestors() {
            let cand = anc.join("tools/prof.py");
            if cand.is_file() {
                return cand;
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            let cand = anc.join("tools/prof.py");
            if cand.is_file() {
                return cand;
            }
        }
    }
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir);
        let cand = repo_root_of(p).join("tools/prof.py");
        if cand.is_file() {
            return cand;
        }
        for anc in p.ancestors() {
            let cand = anc.join("tools/prof.py");
            if cand.is_file() {
                return cand;
            }
        }
    }
    direct
}

/// `--profile DIR` for one file (lane 399, B-786): each row runs once on the profile build `cx` (the sampler on at 1000 Hz, N from a pilot
/// of `--profile-ms`; `cpu` and `wall` for a concurrent row) and `DIR/<stem>-<k>.prof.json` is the resolved profile (`tools/prof.py
/// resolve`; the raw file stays when python3 or the tool is missing). One `profile:` line per row on stdout and nothing else: no number
/// of the run, no record. Returns the files by row key, for the diff under `--against`.
fn profile_file(cx: &Ctx, root: &Path, dest: &Path, stem: &str, me: &str, infos: &[RowInfo], conc: &[bool], o: &Opts) -> Result<Vec<(Key, PathBuf)>, String> {
    let mut made = Vec::new();
    for (k, u) in infos.iter().enumerate() {
        let id = 2 * k + 1;
        // the file as typed (the commit's run gets it relative to its root, which is the `--against` key); the key below uses `me`
        let label = row_label(&u.file, u.line, &u.func, u.row);
        let (n, _) = pilot_for(cx, id, o.profile_ms)?;
        let raw = cx.work.join(format!("{}-{}.raw.json", stem, k));
        let mut cmd = Command::new(&cx.bin);
        cmd.arg(id.to_string()).arg(n.to_string()).arg("0");
        cmd.env("CAIMAN_BENCH_SET", &cx.set).env("CAIMAN_PROF", if conc[k] { "cpu,wall" } else { "cpu" }).env("CAIMAN_PROF_HZ", "1000").env("CAIMAN_PROF_OUT", &raw).env_remove("CAIMAN_SEED");
        let r = run_process(cmd, &cx.work, Some(10 * o.profile_ms + 60_000))?;
        if r.code != 0 || !raw.is_file() {
            return Err(format!("the profile run of {} failed (exit {}): {}", label, r.code, r.stderr.lines().last().unwrap_or("")));
        }
        let out = dest.join(format!("{}-{}.prof.json", stem, k));
        let tool = find_prof_tool(root);
        let resolved = if tool.is_file() { Command::new("python3").arg("-I").arg(&tool).arg("resolve").arg(&raw).arg("--binary").arg(&cx.bin).arg("-o").arg(&out).output().ok() } else { None };
        let shown_path = match resolved {
            Some(x) if x.status.success() => out.clone(),
            Some(x) => return Err(format!("prof.py resolve failed for {}: {}", label, String::from_utf8_lossy(&x.stderr).lines().last().unwrap_or(""))),
            None => {
                let kept = dest.join(format!("{}-{}.raw.json", stem, k));
                std::fs::copy(&raw, &kept).map_err(|e| format!("cannot write {}: {}", kept.display(), e))?;
                eprintln!("note: python3 or tools/prof.py is missing, so {} is the raw profile (native pc fields; `prof.py resolve` needs the binary)", kept.display());
                kept
            }
        };
        let _ = std::fs::remove_file(&raw);
        let samples = std::fs::read_to_string(&shown_path).ok().and_then(|t| json_number_after(&t, "cpu_samples"));
        if let Some(s) = samples.filter(|s| *s < 300) {
            eprintln!("note: {}: {} cpu samples at 1000 Hz (a row shorter than a tick shows few samples; raise --profile-ms)", label, s);
        }
        println!("profile: {}  {}", shown_path.display(), label);
        made.push(((me.to_string(), u.func.clone(), u.row), shown_path));
    }
    Ok(made)
}

/// `--against REV --profile DIR`, the commit's side (lane 399, B-786): the commit's compiler runs `bench FILES --profile DIR/at-<short>`.
/// An Err is "this commit cannot profile" (a commit before lane 024 or before this flag exits non-zero): the caller prints `unsupported`.
/// Returns the commit's files by row key, read from the `profile:` lines of its stdout.
fn profile_rev_side(exe: &Path, tree: &Path, rels: &[String], names: &[String], pass: &[String], dest: &Path, o: &Opts) -> Result<BTreeMap<Key, PathBuf>, String> {
    let mut cmd = Command::new(exe);
    cmd.arg("bench").args(rels).args(names).arg("--profile").arg(dest).arg("--profile-ms").arg(o.profile_ms.to_string()).args(pass);
    let raw = run_process(cmd, tree, None)?;
    if raw.code != 0 {
        return Err(format!("exit {}: {}", raw.code, raw.stderr.lines().next().unwrap_or("")));
    }
    let mut files = BTreeMap::new();
    for l in raw.stdout.lines().filter_map(|l| l.strip_prefix("profile: ")) {
        let (path, label) = l.split_once("  ").ok_or("cannot read a profile line")?;
        let (loc, fr) = label.rsplit_once(' ').ok_or("cannot read a profile line")?;
        let (func, row) = fr.rsplit_once('#').ok_or("cannot read a profile line")?;
        let (file, _) = loc.rsplit_once(':').ok_or("cannot read a profile line")?;
        files.insert((file.to_string(), func.to_string(), row.parse::<usize>().map_err(|_| "cannot read a profile line")?), PathBuf::from(path));
    }
    Ok(files)
}

/// The lines of the profile diff of one matched row (lane 399, B-786, D2): at most 7 lines. The first names the two files; the rest are the
/// first six function lines of `prof.py diff A B`. Information only: nothing here changes the table or the exit code.
fn profile_diff_lines(tool: &Path, short: &str, label: &str, rev: Option<&PathBuf>, tree: Option<&PathBuf>) -> Vec<String> {
    let (a, b) = match (rev, tree) {
        (Some(a), Some(b)) => (a, b),
        _ => return vec![format!("profile diff {}: no profile on one side", label)],
    };
    let out = Command::new("python3").arg("-I").arg(tool).arg("diff").arg(a).arg(b).args(["-n", "6"]).output();
    let head = format!("profile diff {}: A={} (at {}) B={} (working tree); shares of total, delta = B - A in points", label, a.display(), short, b.display());
    match out {
        Ok(x) if x.status.success() => {
            let text = String::from_utf8_lossy(&x.stdout).to_string();
            let mut v = vec![head];
            v.extend(text.lines().skip(2).take(6).map(|l| l.to_string()));
            v
        }
        Ok(x) => vec![format!("profile diff {}: prof.py diff failed: {}", label, String::from_utf8_lossy(&x.stderr).lines().last().unwrap_or(""))],
        Err(e) => vec![format!("profile diff {}: cannot run python3: {}", label, e)],
    }
}

/// The profile diff lines of one matched row, or None when the commit's side was not asked for (lane 399, B-786, D2): a commit whose
/// compiler cannot profile (`rev` is an Err) gives one line, `unsupported at <short>`, and the run goes on.
fn profile_diff_block(tool: &Path, short: &str, label: &str, key: &Key, rev: Option<&Result<BTreeMap<Key, PathBuf>, String>>, tree: &BTreeMap<Key, PathBuf>) -> Option<Vec<String>> {
    match rev? {
        Ok(files) => Some(profile_diff_lines(tool, short, label, files.get(key), tree.get(key))),
        Err(_) => Some(vec![format!("profile diff {}: unsupported at {}", label, short)]),
    }
}

/// What the profile of one `--mode riverflows` run came to (lane 399, B-787): the riverflows other than main with a dispatch, their
/// dispatches, the Jain index of their run times, the waits counted and the nearest-rank percentiles of the queue-wait histogram.
#[derive(Clone, Debug, Default, PartialEq)]
struct RfStats {
    n: u64,
    dispatches: u64,
    jain: Option<f64>,
    qw_n: u64,
    valid: bool,
    reason: Option<String>,
    p50: Option<u64>,
    p99: Option<u64>,
}

/// The items of the JSON array `raw` as text (objects, numbers, strings); None when it is not an array.
fn json_items(raw: &str) -> Option<Vec<&str>> {
    let b = raw.as_bytes();
    let mut i = raw.find('[')? + 1;
    let mut out = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        match *b.get(i)? {
            b']' => return Some(out),
            _ => {
                let end = json_value_end(b, i)?;
                out.push(raw[i..end].trim());
                i = end;
            }
        }
    }
}

/// The riverflow stats of a profile file's text (lane 399, B-787). Riverflow 0 is main (the row's own riverflow); id -1 is the shared
/// record of the riverflows past the table, which makes the run invalid (their run times are mixed). The Jain index of the run times x_i
/// is (sum x)^2 / (n sum x^2), 1.0 when all get the same: n is under 2 or the dispatches under 100 makes it invalid, the numbers stay.
fn rf_stats(profile: &str) -> Result<RfStats, String> {
    let top = json_members(profile).ok_or("the profile is not a JSON object")?;
    fn get<'a>(m: &[(String, &'a str)], k: &str) -> Option<&'a str> {
        m.iter().find(|(key, _)| key == k).map(|(_, v)| *v)
    }
    let run = json_members(get(&top, "run").ok_or("the profile has no run object")?).ok_or("cannot read the run object")?;
    if get(&run, "timing") != Some("true") {
        return Err("the riverflow clock was off in the profile run (no run times or queue waits)".into());
    }
    let hist_raw = get(&run, "qw_hist").ok_or("the profile has no run.qw_hist (the runtime is older than lane 399)")?;
    let nums: Vec<u64> = hist_raw.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(|x| x.parse().map_err(|_| "cannot read run.qw_hist")).collect::<Result<_, _>>()?;
    if nums.len() % 2 != 0 {
        return Err("cannot read run.qw_hist".into());
    }
    let hist: Vec<(usize, u64)> = nums.chunks(2).map(|c| (c[0] as usize, c[1])).collect();
    let (mut n, mut dispatches, mut qw_n, mut folded) = (0u64, 0u64, 0u64, false);
    let (mut sum, mut sumsq) = (0f64, 0f64);
    for item in json_items(get(&top, "riverflows").ok_or("the profile has no riverflows")?).ok_or("cannot read the riverflows list")? {
        let m = json_members(item).ok_or("cannot read a riverflow record")?;
        let num = |k: &str| get(&m, k).and_then(|v| v.parse::<i64>().ok()).ok_or_else(|| format!("a riverflow record has no {}", k));
        let (id, d, x) = (num("id")?, num("dispatches")?.max(0) as u64, num("run_ns_total")?.max(0) as f64);
        qw_n += num("queue_wait_n")?.max(0) as u64;
        if id == -1 && d > 0 {
            folded = true;
        }
        if id > 0 && d > 0 {
            n += 1;
            dispatches += d;
            sum += x;
            sumsq += x * x;
        }
    }
    let counted: u64 = hist.iter().map(|h| h.1).sum();
    if counted != qw_n {
        return Err(format!("run.qw_hist counts {} waits and the riverflow records {}", counted, qw_n));
    }
    let jain = if n > 0 && sumsq > 0.0 { Some(sum * sum / (n as f64 * sumsq)) } else { None };
    let mut why = Vec::new();
    if n < 2 {
        why.push(format!("{} riverflow(s) besides main ran, the index needs 2", n));
    }
    if dispatches < 100 {
        why.push(format!("{} dispatches, the index needs 100", dispatches));
    }
    if folded {
        why.push("more riverflows than the profile has records for (their run times are mixed)".to_string());
    }
    Ok(RfStats { n, dispatches, jain, qw_n, valid: why.is_empty(), reason: if why.is_empty() { None } else { Some(why.join("; ")) }, p50: hist_pct(&hist, 0.50), p99: hist_pct(&hist, 0.99) })
}

/// One row in `--mode riverflows` (lane 399, B-787): one call of the row on the profile build with the riverflow clock on
/// (`CAIMAN_PROF_TIMING=1`, the sampler at 1 Hz), and the stats of its profile. One call, because a riverflow keeps its own record: N calls
/// would make 6 x N records for a row that spawns 6 and fold the rest into one past 8192.
fn measure_riverflows(cx: &Ctx, k: usize, rebuild: bool) -> Result<Measure, String> {
    let id = 2 * k + 1;
    let dir = cx.work.join(format!("rf{}-{}", id, std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let raw = dir.join("rf.prof.json");
    let mut cmd = Command::new(&cx.bin);
    cmd.arg(id.to_string()).arg("1").arg("0");
    cmd.env("CAIMAN_BENCH_SET", &cx.set).env("CAIMAN_PROF", "cpu").env("CAIMAN_PROF_HZ", "1").env("CAIMAN_PROF_TIMING", "1").env("CAIMAN_PROF_OUT", &raw).env_remove("CAIMAN_SEED");
    let run = run_process(cmd, &dir, Some(120_000));
    let text = std::fs::read_to_string(&raw);
    let _ = std::fs::remove_dir_all(&dir);
    let r = run?;
    let text = match (r.code, text) {
        (0, Ok(t)) => t,
        (c, _) => return Err(format!("the riverflows run of row {} failed (exit {}): {}", id, c, r.stderr.lines().last().unwrap_or(""))),
    };
    Ok(Measure { n: 1, src: "profile".into(), rebuild, riverflows: Some(rf_stats(&text)?), ..Default::default() })
}

/// The table line of a riverflows row (lane 399, D5): the numbers, and the provenance sentence last.
fn riverflows_line(label: &str, r: &RfStats) -> String {
    let tab = |v: Option<u64>| v.map_or("-".to_string(), |x| x.to_string());
    format!(
        "rivers {}  n {}  dispatches {}  jain {}  runq p50 {} p99 {} ns ({} waits){}  fairness and queue wait of the profile build (clock on); not a speed measurement",
        label,
        r.n,
        r.dispatches,
        r.jain.map_or("-".to_string(), |j| format!("{:.3}", j)),
        tab(r.p50),
        tab(r.p99),
        r.qw_n,
        r.reason.as_ref().map_or(String::new(), |w| format!("  INVALID: {}", w))
    )
}

/// One record of a bench run, read back as a side of `--against` (lane 050, B5). The scanner reads the top level of the object and
/// skips strings whole, so a row text with commas, quotes or braces is no problem. `file` overrides the record's own `file`: the current
/// side keys its rows by the path relative to the root, which the record does not hold.
#[derive(Clone, Debug)]
struct SideRow {
    file: String,
    line: usize,
    func: String,
    row: usize,
    name: String,
    verdict: String,
    metric_source: Option<String>,
    /// `per_call.instr`: None when the record has no number (a failed row, a workers or a rate record)
    instr: Option<f64>,
}

/// The end (after the closing quote) of the JSON string that starts at `b[i]`, or None when it is not closed.
fn json_string_end(b: &[u8], mut i: usize) -> Option<usize> {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// The end of the JSON value that starts at `b[i]`: a string, a whole object or array (its strings skipped), or a scalar up to the
/// next `,`, `}` or `]`.
fn json_value_end(b: &[u8], i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => json_string_end(b, i),
        b'{' | b'[' => {
            let (mut depth, mut j) = (0usize, i);
            while j < b.len() {
                match b[j] {
                    b'"' => {
                        j = json_string_end(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            None
        }
        _ => Some(b[i..].iter().position(|c| matches!(c, b',' | b'}' | b']')).map_or(b.len(), |p| i + p)),
    }
}

/// A JSON string with its quotes, unescaped (the escapes `json_str` of testrun.rs writes, and the other common ones).
fn json_unquote(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'u' => {
                let hex: String = (0..4).map(|_| it.next()).collect::<Option<String>>()?;
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// The top-level members of the JSON object `text`, as (key, value text), in order (lane 050, B5). None when `text` is not an object.
fn json_members(text: &str) -> Option<Vec<(String, &str)>> {
    let b = text.as_bytes();
    let skip = |mut i: usize| {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    };
    let mut i = skip(0);
    if *b.get(i)? != b'{' {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        i = skip(i);
        match *b.get(i)? {
            b'}' => return Some(out),
            b',' => i += 1,
            b'"' => {
                let end = json_string_end(b, i)?;
                let key = json_unquote(&text[i..end])?;
                i = skip(end);
                if *b.get(i)? != b':' {
                    return None;
                }
                i = skip(i + 1);
                let vend = json_value_end(b, i)?;
                out.push((key, text[i..vend].trim()));
                i = vend;
            }
            _ => return None,
        }
    }
}

/// The first string of the JSON array `raw` (the `reached` list of a record: `["heavier"]`).
fn json_first_string(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('[')?.trim_start();
    if !inner.starts_with('"') {
        return None;
    }
    json_unquote(&inner[..json_string_end(inner.as_bytes(), 0)?])
}

/// One record of a bench run as a row of a side of `--against` (lane 050, B5). `file` is the current side's key (see `SideRow`).
fn side_row(json: &str, file: Option<&str>) -> Option<SideRow> {
    let m = json_members(json)?;
    let get = |k: &str| m.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
    let text = |k: &str| get(k).and_then(json_unquote);
    let count = |k: &str| get(k)?.parse::<usize>().ok();
    let per = get("per_call")?;
    let instr = if per == "null" { None } else { json_members(per)?.iter().find(|(k, _)| k == "instr").and_then(|(_, v)| v.parse::<f64>().ok()) };
    Some(SideRow {
        file: match file {
            Some(f) => f.to_string(),
            None => text("file")?,
        },
        line: count("line")?,
        func: json_first_string(get("reached")?)?,
        row: count("row")?,
        name: text("name")?,
        verdict: text("verdict")?,
        metric_source: get("metric_source").filter(|v| *v != "null").and_then(json_unquote),
        instr,
    })
}

/// The current side's row of one record of this file (lane 050, B5): keyed by `me`, the path relative to the root.
fn current_row(rec: &str, me: &str) -> Result<SideRow, String> {
    side_row(rec, Some(me)).ok_or_else(|| format!("internal: cannot read back the record of {}", me))
}

/// A row's key for `--against` (lane 050, B5): the file relative to the root, the function (`reached[0]`), the row index.
type Key = (String, String, usize);

/// The rows of one side keyed by `Key`. Two rows with one key cannot be paired, so that is an error.
/// Under a `FILE:LINE` selector (lane 050, B5): keeps the commit's rows that pair with a selected row of the working tree (same file,
/// function and row index), so an unselected row of the same block is not reported as gone.
fn keep_partners(other: &mut Vec<SideRow>, current: &[SideRow]) {
    other.retain(|r| current.iter().any(|s| s.file == r.file && s.func == r.func && s.row == r.row));
}

fn index(rows: &[SideRow], side: &str) -> Result<BTreeMap<Key, SideRow>, String> {
    let mut m = BTreeMap::new();
    for r in rows {
        let key: Key = (r.file.clone(), r.func.clone(), r.row);
        if m.contains_key(&key) {
            return Err(format!("--against cannot pair the rows: {} has two rows {}#{} in the {}", r.file, r.func, r.row, side));
        }
        m.insert(key, r.clone());
    }
    Ok(m)
}

/// The status of a row of the `--against` table (lane 050, B5).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Regressed,
    Improved,
    Unchanged,
    New,
    Gone,
    NoNumber,
    Rebase,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Regressed => "regressed",
            Status::Improved => "improved",
            Status::Unchanged => "unchanged",
            Status::New => "new",
            Status::Gone => "gone",
            Status::NoNumber => "no-number",
            Status::Rebase => "rebase",
        }
    }
}

/// The status of one key (lane 050, B5): missing on one side is new or gone; a missing number (or a verdict other than pass) on either
/// side is no-number; different metric sources are a rebase; else the ratchet of DECISIONS 103.50 decides: a change beyond
/// max(3 percent of the commit's value, 50 instructions) is a regression or an improvement.
fn compare(f: Option<&SideRow>, t: Option<&SideRow>) -> Status {
    match (f, t) {
        (None, None) => Status::NoNumber,
        (None, Some(_)) => Status::New,
        (Some(_), None) => Status::Gone,
        (Some(a), Some(b)) => match (a.instr, b.instr) {
            (Some(x), Some(y)) if a.verdict == "pass" && b.verdict == "pass" => {
                if a.metric_source != b.metric_source {
                    Status::Rebase
                } else {
                    let slack = (0.03 * x).max(50.0);
                    if y > x + slack {
                        Status::Regressed
                    } else if y < x - slack {
                        Status::Improved
                    } else {
                        Status::Unchanged
                    }
                }
            }
            _ => Status::NoNumber,
        },
    }
}

/// One row of the `--against` table (lane 050, B5): the commit's and the working tree's instructions per call, the change, and the row
/// the table names (the working tree's, or the commit's for a gone row).
struct DiffLine {
    key: Key,
    status: Status,
    from: Option<f64>,
    to: Option<f64>,
    delta: Option<f64>,
    pct: Option<f64>,
    row: SideRow,
}

/// A number as graph.py's fnum shows it: two decimals under 100, one above; `-` when there is none.
fn diff_num(x: Option<f64>) -> String {
    match x {
        None => "-".to_string(),
        Some(v) if v.abs() < 100.0 => format!("{:.2}", v),
        Some(v) => format!("{:.1}", v),
    }
}

/// A relative change as `+x.x%` (graph.py's pct), `-` when there is none.
fn diff_pct(p: Option<f64>) -> String {
    p.map_or("-".to_string(), |v| format!("{:+.1}%", 100.0 * v))
}

/// The layout of `graph.py q diff` (its fmt_table): each column as wide as its longest cell, numbers right-justified and the others
/// left-justified, two spaces between columns, no trailing blanks.
fn fmt_table(head: &[&str], rows: &[Vec<String>]) -> String {
    let numeric: Vec<bool> = (0..head.len()).map(|i| rows.iter().map(|r| r[i].as_str()).filter(|c| *c != "-" && !c.is_empty()).all(|c| c.trim_end_matches('%').parse::<f64>().is_ok())).collect();
    let mut all: Vec<Vec<String>> = vec![head.iter().map(|h| h.to_string()).collect()];
    all.extend(rows.iter().cloned());
    let width: Vec<usize> = (0..head.len()).map(|i| all.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
    all.iter()
        .map(|r| {
            let cells: Vec<String> = r.iter().enumerate().map(|(i, c)| if numeric[i] { format!("{:>w$}", c, w = width[i]) } else { format!("{:<w$}", c, w = width[i]) }).collect();
            cells.join("  ").trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The commit of `--against` (lane 050, B5): its repository root, its full hash and the 8-character short one of the output.
struct Commit {
    root: PathBuf,
    full: String,
    short: String,
}

/// `--against REV`: the commit's full hash (`git rev-parse --verify REV^{commit}`). Resolved before anything runs.
fn resolve_commit(root: &Path, rev: &str) -> Result<Commit, String> {
    if rev.is_empty() || rev.starts_with('-') {
        return Err("--against needs a revision: a commit, a branch or a hash".into());
    }
    let out = Command::new("git").arg("-C").arg(root).args(["rev-parse", "--verify", "--quiet"]).arg(format!("{}^{{commit}}", rev)).output().map_err(|e| format!("cannot run git: {}", e))?;
    let full = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || full.is_empty() {
        return Err(format!("--against {}: no such commit", rev));
    }
    let short: String = full.chars().take(8).collect();
    Ok(Commit { root: root.to_path_buf(), full, short })
}

/// Whether the compiler's inputs (the files `cargo build` of prototype/ and its build script read, the runtime text and the default C
/// flags) are the same in the commit and in the working tree, with no untracked file among them: then the current binary is the
/// commit's compiler too (lane 050, B5).
fn inputs_identical(root: &Path, full: &str) -> Result<bool, String> {
    const INPUTS: [&str; 6] = ["prototype/src", "prototype/build.rs", "prototype/Cargo.toml", "prototype/Cargo.lock", "runtime", "tools/default_cflags.txt"];
    let diff = Command::new("git").arg("-C").arg(root).args(["diff", "--quiet", full, "--"]).args(INPUTS).status().map_err(|e| format!("cannot run git: {}", e))?;
    match diff.code() {
        Some(0) => {}
        Some(1) => return Ok(false),
        _ => return Err("git diff of the compiler inputs failed".into()),
    }
    let untracked = Command::new("git").arg("-C").arg(root).args(["ls-files", "--others", "--exclude-standard", "--"]).args(INPUTS).output().map_err(|e| format!("cannot run git: {}", e))?;
    Ok(untracked.stdout.is_empty())
}

/// The directory of one `--against` run (lane 050, B5): `<root>/scratch/bench-against-<pid>-<nanos>/`, holding `tree/` (the commit's
/// files) and, when the compiler inputs differ, `target/` (its build). `remove` takes the whole directory away; Drop does the same when a
/// run ends early, so no run leaves a copy behind. It is never a git worktree or a checkout.
struct Export {
    dir: PathBuf,
    removed: bool,
}

impl Export {
    fn make(root: &Path) -> Result<Export, String> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).map_err(|e| format!("cannot create {}: {}", scratch.display(), e))?;
        let dir = scratch.join(format!("bench-against-{}-{}", std::process::id(), nanos));
        std::fs::create_dir(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
        Ok(Export { dir, removed: false })
    }

    /// Removes the directory; a failure is an error (the caller exits 2).
    fn remove(&mut self) -> Result<(), String> {
        self.removed = true;
        match std::fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {}: {}", self.dir.display(), e)),
            _ => Ok(()),
        }
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        if !self.removed {
            if let Err(e) = std::fs::remove_dir_all(&self.dir) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("error: cannot remove {}: {}", self.dir.display(), e);
                }
            }
        }
    }
}

/// `--against` (lane 050, B5): the commit's run of the selected rows, paired with the current side (`current`), and the table. The
/// export is removed on every path, and a failed removal is an error. True when a row regressed.
fn against(o: &Opts, c: &Commit, current: &[SideRow], tree_profiles: &BTreeMap<Key, PathBuf>) -> Result<bool, String> {
    let mut ex = Export::make(&c.root)?;
    let res = against_in(o, c, &ex.dir, current, tree_profiles);
    let cleaned = ex.remove();
    match (res, cleaned) {
        (Ok(r), Ok(())) => Ok(r),
        (Err(e), Ok(())) | (Ok(_), Err(e)) => Err(e),
        (Err(e), Err(c2)) => Err(format!("{}\n{}", e, c2)),
    }
}

/// The body of `against`: the export, the compiler, the commit's run, the pairing and the table (lane 050, B5).
fn against_in(o: &Opts, c: &Commit, dir: &Path, current: &[SideRow], tree_profiles: &BTreeMap<Key, PathBuf>) -> Result<bool, String> {
    // 3. the export: the commit's files, unpacked from git archive
    let tree = dir.join("tree");
    std::fs::create_dir(&tree).map_err(|e| format!("cannot create {}: {}", tree.display(), e))?;
    let tar = dir.join("tree.tar");
    let archived = Command::new("git").arg("-C").arg(&c.root).args(["archive", "--format=tar", "-o"]).arg(&tar).arg(&c.full).status().map_err(|e| format!("cannot run git: {}", e))?;
    if !archived.success() {
        return Err(format!("git archive {} failed", c.short));
    }
    let unpacked = Command::new("tar").arg("-xf").arg(&tar).arg("-C").arg(&tree).status().map_err(|e| format!("cannot run tar: {}", e))?;
    let _ = std::fs::remove_file(&tar);
    if !unpacked.success() {
        return Err(format!("cannot unpack the export of {}", c.short));
    }
    // the selected paths, relative to the root, that the commit has (a path it lacks has no rows there)
    let mut args: Vec<String> = vec!["bench".into()];
    let mut rels: Vec<(String, Option<usize>)> = Vec::new();
    let mut any = false;
    for (p, line_sel) in &o.paths {
        let canon = std::fs::canonicalize(p).map_err(|e| format!("cannot read {}: {}", p.display(), e))?;
        let rel = canon.strip_prefix(&c.root).map_err(|_| format!("--against: {} is outside the repository {}", p.display(), c.root.display()))?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        if !tree.join(&rel).exists() {
            continue;
        }
        any = true;
        rels.push((rel.clone(), *line_sel));
        args.push(rel);
    }
    let mut other: Vec<SideRow> = Vec::new();
    // `--profile` (lane 399, B-786): the commit's profiles, or why it has none
    let mut rev_profiles: Option<Result<BTreeMap<Key, PathBuf>, String>> = None;
    if any {
        // 4. the compiler: the current one when its inputs are identical in the commit, else one built from the export
        let same = inputs_identical(&c.root, &c.full)?;
        let exe = if same {
            println!("against {}: prototype/ and runtime/ identical, the current caiman-proto is reused", c.short);
            std::env::current_exe().map_err(|e| format!("cannot find the current caiman-proto: {}", e))?
        } else {
            let target = dir.join("target");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let built = Command::new(cargo)
                .args(["build", "--offline", "--quiet", "--manifest-path"])
                .arg(tree.join("prototype/Cargo.toml"))
                .env("CARGO_TARGET_DIR", &target)
                .output()
                .map_err(|e| format!("cannot run cargo: {}", e))?;
            if !built.status.success() {
                let err = String::from_utf8_lossy(&built.stderr).to_string();
                return Err(format!("cannot build the caiman-proto of {}: {}", c.short, err.lines().take(5).collect::<Vec<_>>().join(" / ")));
            }
            println!("against {}: built caiman-proto from the export", c.short);
            target.join("debug").join("caiman-proto")
        };
        // 5. the commit's run: the same rows and options, as JSON lines (`--seeds off` only with the current binary, which knows it)
        args.extend(o.names.iter().cloned());
        args.push("--json".into());
        args.extend(o.pass.iter().cloned());
        if same {
            args.extend(["--seeds".to_string(), "off".to_string()]);
        }
        let mut cmd = Command::new(&exe);
        cmd.args(&args);
        let raw = run_process(cmd, &tree, None)?;
        if raw.code != 0 && raw.code != 1 {
            return Err(format!("the bench of {} failed (exit {}): {}", c.short, raw.code, raw.stderr.lines().last().unwrap_or("")));
        }
        for l in raw.stdout.lines().filter(|l| l.starts_with('{')) {
            other.push(side_row(l, None).ok_or_else(|| format!("cannot read a record of the bench of {}", c.short))?);
        }
        // a `FILE:LINE` names rows of the working tree only, so the commit ran the whole file: keep the partners of the selected rows
        let has_line_sel = o.paths.iter().any(|(_, l)| l.is_some());
        if has_line_sel {
            keep_partners(&mut other, current);
        }
        if let Some(pdir) = &o.profile {
            let dest = pdir.join(format!("at-{}", c.short));
            let prof_paths = rev_profile_paths(has_line_sel, &rels, &other);
            rev_profiles = Some(if prof_paths.is_empty() {
                Ok(BTreeMap::new())
            } else {
                std::fs::create_dir_all(&dest).map_err(|e| e.to_string()).and_then(|_| profile_rev_side(&exe, &tree, &prof_paths, &o.names, &o.pass, &std::fs::canonicalize(&dest).map_err(|e| e.to_string())?, o))
            });
        }
    }
    // 6. the pairing, 7. the classification
    let from_rows = index(&other, "commit")?;
    let to_rows = index(current, "working tree")?;
    let keys: BTreeSet<&Key> = from_rows.keys().chain(to_rows.keys()).collect();
    let mut lines: Vec<DiffLine> = Vec::new();
    for key in keys {
        let (f, t) = (from_rows.get(key), to_rows.get(key));
        let row = match t.or(f) {
            Some(r) => r.clone(),
            None => continue,
        };
        let status = compare(f, t);
        let (from, to) = (f.and_then(|r| r.instr), t.and_then(|r| r.instr));
        // graph.py's diff rows: a new row's delta is its value, a gone row's is minus its value, a no-number row has none
        let delta = match status {
            Status::New => to,
            Status::Gone => from.map(|a| -a),
            Status::NoNumber => None,
            _ => from.zip(to).map(|(a, b)| b - a),
        };
        let pct = match (status, from, delta) {
            (Status::Regressed | Status::Improved | Status::Unchanged | Status::Rebase, Some(a), Some(d)) if a != 0.0 => Some(d / a),
            _ => None,
        };
        lines.push(DiffLine { key: key.clone(), status, from, to, delta, pct, row });
    }
    // 8. the table: the rows that are not unchanged, by |delta| descending (graph.py's order), then the summary
    lines.sort_by(|a, b| {
        let mag = |l: &DiffLine| l.delta.map_or(0.0, f64::abs);
        mag(b).partial_cmp(&mag(a)).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.key.cmp(&b.key))
    });
    let body: Vec<Vec<String>> = lines
        .iter()
        .filter(|l| l.status != Status::Unchanged)
        .map(|l| {
            vec![
                format!("{}:{} {}#{}", l.row.file, l.row.line, l.row.func, l.row.row),
                l.row.name.chars().take(30).collect::<String>(),
                diff_num(l.from),
                diff_num(l.to),
                diff_num(l.delta),
                diff_pct(l.pct),
                l.status.name().to_string(),
            ]
        })
        .collect();
    println!("diff bench {} -> working tree (instructions:u per call; ratchet max(3 percent, 50 instr))", c.short);
    println!("{}", fmt_table(&["row", "per", "from", "to", "delta", "pct", "status"], &body));
    let n_of = |s: Status| lines.iter().filter(|l| l.status == s).count();
    let (regressed, improved, unchanged, new, gone) = (n_of(Status::Regressed), n_of(Status::Improved), n_of(Status::Unchanged), n_of(Status::New), n_of(Status::Gone));
    let other_n = n_of(Status::NoNumber) + n_of(Status::Rebase);
    println!("against {}: {} regressed, {} improved, {} unchanged, {} new, {} gone, {} other", c.short, regressed, improved, unchanged, new, gone, other_n);
    // the profile diffs (lane 399, B-786, D2; B-1425 row order): information under the table, for each row on both sides; they change neither the table nor the exit code
    if o.profile.is_some() {
        let tool = find_prof_tool(&c.root);
        for r in profile_diff_rows(current, &from_rows, &to_rows) {
            let key = (r.file.clone(), r.func.clone(), r.row);
            let label = row_label(&key.0, r.line, &key.1, key.2);
            if let Some(block) = profile_diff_block(&tool, &c.short, &label, &key, rev_profiles.as_ref(), tree_profiles) {
                for x in block {
                    println!("{}", x);
                }
            }
        }
    }
    Ok(regressed > 0)
}

/// B-1425: commit-side path arguments for `--against REV --profile`. When a `FILE:LINE` selector is active, pass `rel:rev_line`
/// so only the selected partner row is profiled at `REV` and unit ids (`<stem>-<k>`) match both sides.
fn rev_profile_paths(has_line_sel: bool, rels: &[(String, Option<usize>)], other: &[SideRow]) -> Vec<String> {
    if !has_line_sel {
        return rels.iter().map(|(r, _)| r.clone()).collect();
    }
    let fallback_line = rels.iter().find_map(|(_, l)| *l);
    let mut out = Vec::new();
    for (rel, line_sel) in rels {
        let mut lines: Vec<usize> = Vec::new();
        for r in other.iter().filter(|r| &r.file == rel) {
            if !lines.contains(&r.line) {
                lines.push(r.line);
            }
        }
        match lines.as_slice() {
            [] => {}
            [single] => out.push(format!("{}:{}", rel, single)),
            _ => {
                if let Some(l) = line_sel.or(fallback_line) {
                    out.push(format!("{}:{}", rel, l));
                } else {
                    out.push(rel.clone());
                }
            }
        }
    }
    out
}

/// B-1425: rows present on both sides in working-tree row order (declaration order), rather than diff-table `|delta|` / key order.
fn profile_diff_rows<'a>(current: &'a [SideRow], from_rows: &BTreeMap<Key, SideRow>, to_rows: &BTreeMap<Key, SideRow>) -> Vec<&'a SideRow> {
    current
        .iter()
        .filter(|r| {
            let k = (r.file.clone(), r.func.clone(), r.row);
            from_rows.contains_key(&k) && to_rows.contains_key(&k)
        })
        .collect()
}

/// Runs the benches of the selected files; true when no row failed.
fn run(o: &Opts) -> Result<bool, String> {
    // `--against` resolves its commit before anything runs, so a bad revision costs nothing (lane 050, B5)
    let commit = match &o.against {
        Some(rev) => Some(resolve_commit(&repo_root_of(&o.paths[0].0), rev)?),
        None => None,
    };
    let mut files = Vec::new();
    for (p, _) in &o.paths {
        collect(p, p.is_file(), &mut files);
    }
    files.sort();
    files.dedup();
    // B-1425: reject duplicate `--profile` stems before creating `DIR` or writing any earlier file's profiles
    if o.profile.is_some() {
        let mut profile_stems: BTreeSet<String> = BTreeSet::new();
        for path in &files {
            let stem = path.file_stem().map_or_else(|| "bench".to_string(), |s| s.to_string_lossy().to_string());
            if !profile_stems.insert(stem.clone()) {
                return Err(format!("--profile: two selected files are named {}.cm, so their profiles would overwrite each other", stem));
            }
        }
    }
    // `--profile DIR` (lane 399): the directory exists, as an absolute path (the commit's side of `--against` runs elsewhere)
    let profile_dest: Option<PathBuf> = match &o.profile {
        Some(d) => {
            std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {}", d.display(), e))?;
            Some(std::fs::canonicalize(d).map_err(|e| format!("cannot read {}: {}", d.display(), e))?)
        }
        None => None,
    };
    let riverflows_mode = o.mode.as_deref() == Some("riverflows");
    let mut tree_profiles: BTreeMap<Key, PathBuf> = BTreeMap::new();
    let line_sel = o.paths.iter().find_map(|(_, l)| *l);
    let tmp = temp_root()?;
    let valgrind = std::env::var_os("CAIMAN_BENCH_NO_VALGRIND").is_none() && Command::new("valgrind").arg("--version").output().map_or(false, |x| x.status.success());
    let mut records: Vec<String> = Vec::new();
    let mut ok = true;
    let mut table: Vec<String> = Vec::new();
    if o.workers_added && !o.json {
        table.push("note: --workers added 1 (efficiency needs the throughput at one worker)".to_string());
    }
    let mut rows_done = 0usize;
    let mut seed_total = 0usize;
    // the rows of this run as `--against` sees them, and the `--emit-unit` count and file stems (lane 050, B5)
    let mut current: Vec<SideRow> = Vec::new();
    let mut emitted = 0usize;
    let mut emit_stems: BTreeSet<String> = BTreeSet::new();
    for (fi, path) in files.iter().enumerate() {
        let loaded = crate::loader::load_program(&path.to_string_lossy()).map_err(|e| crate::diag::human_lines(&e.message()))?;
        let link = crate::pkg::link_args(&crate::pkg::foreign_libs(&loaded.world));
        let (map, prog, typed) = (loaded.map, loaded.prog, loaded.typed);
        let root = repo_root_of(path);
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let me: Rc<str> = canon.strip_prefix(&root).unwrap_or(&canon).to_string_lossy().replace('\\', "/").into();
        let own = |l: usize| map.get(l.saturating_sub(1)).map_or(false, |(f, _)| *f == me);
        let orig = |l: usize| map.get(l.saturating_sub(1)).map_or(l, |(_, x)| *x);
        // the rows of this file, and the units: even id = check of `=> want`, odd id = the measurement loop
        let mut infos: Vec<RowInfo> = Vec::new();
        let mut specs: Vec<UnitSpec> = Vec::new();
        let mut all_specs: Vec<UnitSpec> = Vec::new();
        let mut unselected_specs: Vec<UnitSpec> = Vec::new();
        for (di, d) in prog.benches.iter().enumerate() {
            if !own(d.line) {
                continue;
            }
            for (ri, r) in d.rows.iter().enumerate() {
                let line = orig(r.line);
                let all_k = all_specs.len();
                let has_want = !matches!(r.want, Want::Nothing);
                if has_want {
                    all_specs.push(UnitSpec { id: 2 * all_k, src: Source::Row(d, r) });
                }
                all_specs.push(UnitSpec { id: 2 * all_k + 1, src: Source::Bench(d, r) });
                // `file:LINE` picks the row on that line, or every row of the block that starts on it
                if line_sel.map_or(false, |l| l != line && l != orig(d.line)) || (!o.names.is_empty() && !o.names.iter().any(|g| glob_match(g, &d.func))) {
                    let uk = unselected_specs.len();
                    if has_want {
                        unselected_specs.push(UnitSpec { id: 2 * uk, src: Source::Row(d, r) });
                    }
                    unselected_specs.push(UnitSpec { id: 2 * uk + 1, src: Source::Bench(d, r) });
                    continue;
                }
                let k = infos.len();
                if has_want {
                    specs.push(UnitSpec { id: 2 * k, src: Source::Row(d, r) });
                }
                specs.push(UnitSpec { id: 2 * k + 1, src: Source::Bench(d, r) });
                // the open-loop unit of the row (lane 050): only with `--rate`, and only in the measured program (see below)
                if o.rate.is_some() {
                    specs.push(UnitSpec { id: RATE_BASE + k, src: Source::Rate(d, r) });
                }
                infos.push(RowInfo { file: shown(path), line, func: d.func.clone(), text: testlower::row_text(r), row: ri, ds: di, has_want });
            }
        }
        let prov_file = path.clone();
        // a riverflows record is made on the profile build (lane 399, D5): its flags say so
        let cflags_list = cflags()?;
        let prov_flags = if riverflows_mode { format!("{} {}", cflags_list.join(" "), PROFILE_CFLAGS.join(" ")) } else { cflags_list.join(" ") };
        if infos.is_empty() {
            // B-1825: a file with zero selected bench rows (or no bench block at all) still checks the front end
            if let Err(msg) = build_checked(&prog, &all_specs, &typed) {
                let msg = crate::diag::human_lines(&msg);
                if o.emit_unit.is_some() || (o.profile.is_some() && commit.is_none()) {
                    return Err(msg);
                }
                let prov = provenance(&root, &prov_file, &o.set, &prov_flags, &o.source);
                let u = RowInfo { file: shown(path), line: 1, func: "(front-end)".to_string(), text: "(front-end)".to_string(), row: 0, ds: 0, has_want: false };
                let rec = record(&u, "error", Some(&msg), None, &[], &prov, None, 0, None);
                if commit.is_some() {
                    current.push(current_row(&rec, &me)?);
                }
                records.push(rec);
                table.push(format!("ERR  {}:{} {}  {}", u.file, u.line, u.func, msg));
                ok = false;
            }
            continue;
        }
        // the measured program holds the lane 049 units only, so its binary is the one lane 049 builds. A unit that calls a row's
        // function changes gcc's inlining of the measured loop (sendrecv +7 percent in lane 050): the value units of the concurrent
        // rows go into a binary of their own (`seed`, below), built only with `--seeds` on
        let unselected_err = if unselected_specs.is_empty() {
            None
        } else {
            let own = crate::typed_rules_of_main(&prog, &typed);
            if !own.is_empty() {
                Some(own.join("\n"))
            } else {
                testlower::build(&prog, &unselected_specs)
                    .and_then(|mut p| crate::front_end_checks(&mut p, Some(&typed)).map(|_| ()).map_err(|d| d.join("\n")))
                    .err()
            }
        };
        let built = if let Some(err) = unselected_err {
            Err(err)
        } else {
            build_checked(&prog, &specs, &typed)
        };
        let prov = provenance(&root, &prov_file, &o.set, &prov_flags, &o.source);
        let checked = match built {
            Ok(c) => c,
            Err(msg) => {
                let msg = crate::diag::human_lines(&msg);
                if o.emit_unit.is_some() || (o.profile.is_some() && commit.is_none()) {
                    return Err(msg);
                }
                for u in &infos {
                    let rec = record(u, "error", Some(&msg), None, &[], &prov, None, 0, None);
                    if commit.is_some() {
                        current.push(current_row(&rec, &me)?);
                    }
                    records.push(rec);
                    table.push(format!("ERR  {}:{} {}  {}", u.file, u.line, u.func, msg.lines().next().unwrap_or("")));
                }
                ok = false;
                continue;
            }
        };
        // the concurrent rows (lane 050): a row whose function has the Spawn or Suspend effect (declared, or inferred for a
        // private function without a `with` clause) and whose want is not `panics`
        let conc: Vec<bool> = {
            let inferred = crate::checker::check(&checked).inferred;
            infos
                .iter()
                .map(|u| {
                    let effects = checked.fns.iter().find(|f| f.name == u.func).map(|f| f.effects.clone().unwrap_or_else(|| inferred.get(&u.func).cloned().unwrap_or_default())).unwrap_or_default();
                    let panics = matches!(prog.benches[u.ds].rows[u.row].want, Want::Panics(_));
                    !panics && effects.iter().any(|e| e == "Spawn" || e == "Suspend")
                })
                .collect()
        };
        // `--profile DIR` (lane 399, B-786): the profile build, one profile per row; alone it replaces the measurement, with `--against` the
        // measurement follows (its table is the table of a run without `--profile`)
        if let Some(dest) = &profile_dest {
            let stem = path.file_stem().map_or_else(|| "bench".to_string(), |s| s.to_string_lossy().to_string());
            let pdir = tmp.join(format!("p{}", fi));
            let pcx = Ctx { bin: profile_binary(&checked, &pdir, &stem, &link)?, work: pdir, source: o.source.clone(), set: o.set.clone(), valgrind };
            tree_profiles.extend(profile_file(&pcx, &root, dest, &stem, &me, &infos, &conc, o)?);
            if commit.is_none() {
                continue;
            }
        }
        // the runner's build: its `__unit` records carry the `=> want` check result (lane 144 R3); `--mode riverflows` builds it as the profile build
        let dir = tmp.join(format!("f{}", fi));
        let (bin, c_hashes) = if riverflows_mode {
            (profile_binary(&checked, &dir, "bench", &link)?, None)
        } else if o.rate.is_some() {
            let text = crate::cgen::emit_for_bench_rate(&checked)?;
            (compile(&text, &dir, "bench", &link)?, None)
        } else {
            let text = crate::cgen::emit_for_runner(&checked)?;
            let hashes = split_emitted_c_hashes(&text);
            (compile(&text, &dir, "bench", &link)?, Some(hashes))
        };
        // the seed program below does not run the rate units, so they leave `specs` here (lane 050)
        specs.retain(|s| s.id < RATE_BASE);
        // `--emit-unit` (lane 050, B5): the measured binary and its C go to the destination, one argv line per row; nothing is measured
        if let Some(dest) = &o.emit_unit {
            let stem = path.file_stem().map_or_else(|| "bench".to_string(), |s| s.to_string_lossy().to_string());
            if !emit_stems.insert(stem.clone()) {
                return Err(format!("--emit-unit: two selected files are named {}.cm, so their units would overwrite each other", stem));
            }
            let cx = Ctx { bin: bin.clone(), work: dir.clone(), source: o.source.clone(), set: o.set.clone(), valgrind };
            emitted += emit_file(&cx, dest, &stem, &infos, o)?;
            continue;
        }
        // the seed program (lane 050): the lane 049 units plus one value unit per concurrent row, compiled to `seed` in the same
        // directory. A build failure does not stop the file: it fails the concurrent rows (see the seed pre-pass below)
        let seed_built: Result<Option<(parser::Program, PathBuf)>, String> = if o.seeds.is_some() && conc.iter().any(|c| *c) {
            for (k, u) in infos.iter().enumerate().filter(|(k, _)| conc[*k]) {
                let d = &prog.benches[u.ds];
                specs.push(UnitSpec { id: SEED_BASE + k, src: Source::Seed(d, &d.rows[u.row]) });
            }
            build_checked(&prog, &specs, &typed).and_then(|p| {
                let seed_text = crate::cgen::emit_for_runner(&p)?;
                let seed_bin = compile(&seed_text, &dir, "seed", &link)?;
                Ok(Some((p, seed_bin)))
            })
        } else {
            Ok(None)
        };
        // the unit binary and its C kept by hand (lane 049); `--emit-unit DIR` is the documented way to get them (lane 050, B5)
        if let Some(keep) = std::env::var_os("CAIMAN_BENCH_KEEP") {
            // the unit binary and its C, for perf, callgrind or a debugger (argv: row id, N, mode 0 call / 1 setup only)
            let _ = std::fs::create_dir_all(&keep);
            let _ = std::fs::copy(&bin, Path::new(&keep).join(format!("bench{}", fi)));
            let _ = std::fs::copy(dir.join("bench.c"), Path::new(&keep).join(format!("bench{}.c", fi)));
        }
        let cx = Ctx { bin, work: dir.clone(), source: o.source.clone(), set: o.set.clone(), valgrind };
        // which rows rebuild
        let rebuilds: Vec<bool> = infos
            .iter()
            .map(|u| {
                let d = &prog.benches[u.ds];
                prog.fns.iter().find(|f| f.name == d.func).map_or(false, |f| f.params.iter().any(|p| testlower::param_rebuilds(&p.ty)))
            })
            .collect();
        // the seed runs (lane 050): serial, because the Programs hold Rc and cannot cross into the worker threads
        let mut seed_units = vec![0usize; infos.len()];
        let mut seed_fail: Vec<Option<(Option<u64>, String)>> = vec![None; infos.len()];
        match (&seed_built, o.seeds) {
            (Err(e), Some(_)) => {
                let why = format!("seed units did not build: {}", e.lines().next().unwrap_or(""));
                for k in (0..infos.len()).filter(|k| conc[*k]) {
                    seed_fail[k] = Some((None, why.clone()));
                }
            }
            (Ok(Some((seed, seed_bin))), Some(seeds)) => {
                for k in (0..infos.len()).filter(|k| conc[*k]) {
                    let (n, fail) = seed_check(seed, seed_bin, &dir, k, &infos[k], seeds);
                    seed_units[k] = n;
                    seed_fail[k] = fail;
                }
            }
            _ => {}
        }
        seed_total += seed_units.iter().sum::<usize>();
        let results: std::sync::Mutex<Vec<Option<(String, String, bool)>>> = std::sync::Mutex::new(vec![None; infos.len()]);
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..o.jobs.min(infos.len()) {
                s.spawn(|| loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if k >= infos.len() {
                        break;
                    }
                    let u = &infos[k];
                    let label = format!("{}:{} {}", u.file, u.line, u.func);
                    let mut out = (String::new(), String::new(), true);
                    let seeds_n = seed_units[k];
                    // the check of `=> want`
                    if u.has_want {
                        let dirc = dir.join(format!("c{}", k));
                        let _ = std::fs::create_dir_all(&dirc);
                        let mut cmd = Command::new(&cx.bin);
                        let units_path = dirc.join("units.rec");
                        cmd.arg((2 * k).to_string()).env("CAIMAN_TRACE", "on").env("CAIMAN_UNIT_OUT", &units_path).env_remove("CAIMAN_SEED");
                        let r = run_process(cmd, &dirc, None).and_then(|mut raw| {
                            raw.units = read_units(&units_path)?;
                            Ok(raw)
                        });
                        let _ = std::fs::remove_dir_all(&dirc);
                        let bad = match &r {
                            Ok(r) if r.code == 0 && !r.units.iter().any(|u| u.kind == "check") => None,
                            Ok(r) => Some(
                                r.units
                                    .iter()
                                    .find(|u| u.kind == "check")
                                    .map(failure_line)
                                    .unwrap_or(r.stderr.lines().last().unwrap_or("failed").to_string()),
                            ),
                            Err(e) => Some(e.clone()),
                        };
                        if let Some(why) = bad {
                            out.0 = record(u, "fail", Some(&format!("the row's `=> want` did not hold: {}", why)), None, &[], &prov, None, seeds_n, c_hashes.as_ref());
                            out.1 = format!("FAIL {}  `=> want` did not hold", label);
                            out.2 = false;
                            results.lock().unwrap()[k] = Some(out);
                            continue;
                        }
                    }
                    // a divergence of the seed runs fails the row, without timing (the `=> want` check above keeps priority)
                    if let Some((seed, why)) = &seed_fail[k] {
                        out.0 = record(u, "fail", Some(why), None, &[], &prov, *seed, seeds_n, c_hashes.as_ref());
                        out.1 = format!("FAIL {}  {}", label, why);
                        out.2 = false;
                        results.lock().unwrap()[k] = Some(out);
                        continue;
                    }
                    if o.check_only {
                        out.0 = record(u, "pass", None, None, &[], &prov, None, seeds_n, c_hashes.as_ref());
                        let seeds = if seeds_n > 0 { format!("; seeds {}+C", seeds_n) } else { String::new() };
                        out.1 = format!("ok   {}  (checked, not timed{})", label, seeds);
                        results.lock().unwrap()[k] = Some(out);
                        continue;
                    }
                    // a row that spawns nothing has no riverflows to report on (lane 399)
                    if riverflows_mode && !conc[k] {
                        out.1 = format!("skip {}  no riverflows", label);
                        results.lock().unwrap()[k] = Some(out);
                        continue;
                    }
                    let measured = match (&o.workers, o.rate) {
                        _ if riverflows_mode => measure_riverflows(&cx, k, rebuilds[k]),
                        (Some(counts), _) => measure_workers(&cx, k, rebuilds[k], counts, o),
                        (None, Some(rate)) => measure_rate(&cx, k, rebuilds[k], rate, o),
                        (None, None) => measure(&cx, 2 * k + 1, rebuilds[k], o),
                    };
                    match measured {
                        Err(e) => {
                            out.0 = record(u, "error", Some(&e), None, &[], &prov, None, seeds_n, c_hashes.as_ref());
                            out.1 = format!("ERR  {}  {}", label, e);
                            out.2 = false;
                        }
                        Ok(m) if m.workers.is_some() => {
                            // a workers row (lane 050, B4): one table line per count, and no flags
                            out.1 = m.workers.as_ref().map_or_else(String::new, |ws| ws.iter().map(|c| workers_line(&label, c)).collect::<Vec<_>>().join("\n"));
                            out.0 = record(u, "pass", None, Some(&m), &[], &prov, None, seeds_n, c_hashes.as_ref());
                        }
                        Ok(m) if m.riverflows.is_some() => {
                            // a riverflows row (lane 399, B-787): its own table line, and no flags
                            out.1 = m.riverflows.as_ref().map_or_else(String::new, |r| riverflows_line(&label, r));
                            if seeds_n > 0 {
                                out.1.push_str(&format!("  seeds {}+C", seeds_n));
                            }
                            out.0 = record(u, "pass", None, Some(&m), &[], &prov, None, seeds_n, c_hashes.as_ref());
                        }
                        Ok(m) if m.rate.is_some() => {
                            // a rate row (lane 050): its own table line, and no flags
                            out.1 = m.rate.as_ref().map_or_else(String::new, |rs| rate_line(&label, rs));
                            if seeds_n > 0 {
                                out.1.push_str(&format!("  seeds {}+C", seeds_n));
                            }
                            out.0 = record(u, "pass", None, Some(&m), &[], &prov, None, seeds_n, c_hashes.as_ref());
                        }
                        Ok(m) => {
                            if !m.stderr_errors.is_empty() {
                                eprintln!("{}", m.stderr_errors.join("\n"));
                            }
                            let mut flags = Vec::new();
                            if m.nonlinear.map_or(false, |x| x > 0.01) {
                                flags.push("non-linear".to_string());
                            }
                            if let (Some(s), Some(i)) = (m.setup_instr, m.instr) {
                                if s > i {
                                    flags.push("setup-dominated".to_string());
                                }
                            }
                            if m.sys.map_or(false, |s| s > 0.0) {
                                flags.push("syscall-bound".to_string());
                            }
                            if m.src == "wall" {
                                flags.push("wall-only".to_string());
                            }
                            let main = match m.instr {
                                Some(i) => format!("{} instr", human(i)),
                                None => format!("{} ns", human(m.wall_ns)),
                            };
                            out.1 = format!(
                                "ok   {:<44} n={:<9} {:>12}  {:>10} ns  {:>6} allocs  [{}]{}",
                                label,
                                m.n,
                                main,
                                human(m.wall_ns),
                                m.allocs.map_or("-".to_string(), |a| format!("{:.1}", a)),
                                m.src,
                                if flags.is_empty() { String::new() } else { format!("  {}", flags.join(" ").to_uppercase()) }
                            );
                            if seeds_n > 0 {
                                out.1.push_str(&format!("  seeds {}+C", seeds_n));
                            }
                            out.0 = record(u, "pass", None, Some(&m), &flags, &prov, None, seeds_n, c_hashes.as_ref());
                        }
                    }
                    results.lock().unwrap()[k] = Some(out);
                });
            }
        });
        for r in results.into_inner().unwrap().into_iter().flatten() {
            if commit.is_some() {
                current.push(current_row(&r.0, &me)?);
            }
            // a skipped row has a table line and no record (lane 399)
            if !r.0.is_empty() {
                records.push(r.0);
            }
            table.push(r.1);
            ok &= r.2;
            rows_done += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    if o.emit_unit.is_some() {
        if emitted > 0 {
            println!("perf stat -e instructions:u <argv> | valgrind --tool=callgrind --collect-atstart=no <argv>  (mode 1 runs the setup only)");
        }
        return Ok(true);
    }
    // `--profile` alone is done: the `profile:` lines are its output (lane 399)
    if o.profile.is_some() && commit.is_none() {
        return Ok(true);
    }
    if o.json {
        for r in &records {
            println!("{}", r);
        }
    } else {
        for t in &table {
            println!("{}", t);
        }
        println!("{} bench row(s), {} seed unit(s)", rows_done, seed_total);
    }
    if let Some(out) = &o.out {
        // schema caiman-bench/1: {"schema", "provenance" (of the first row), "rows": [...]}, the file `core_map.py baselines` reads
        let prov = records.first().and_then(|r| r.find("\"provenance\":").map(|i| r[i + 13..r.len() - 1].to_string())).unwrap_or_else(|| "null".to_string());
        let text = format!("{{\"schema\":\"caiman-bench/1\",\"provenance\":{},\"rows\":[\n{}\n]}}\n", prov, records.join(",\n"));
        if let Some(dir) = Path::new(out).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(out, text).map_err(|e| format!("cannot write {}: {}", out, e))?;
    }
    let _ = BTreeMap::<u8, u8>::new();
    if let Some(c) = &commit {
        if against(o, c, &current, &tree_profiles)? {
            ok = false;
        }
    }
    Ok(ok)
}

pub fn main(args: &[String]) -> ExitCode {
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            // authored text: never starts with error[ (B-1072): option message of parse_args
            eprintln!("error: {}", e);
            eprintln!("{}", USAGE);
            return ExitCode::from(2);
        }
    };
    match run(&o) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            crate::diag::emit_fatal(&e, "");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift64* (Vigna): the deterministic generator of the histogram tests (its state is never zero).
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        /// uniform in (0, 1]
        fn unit(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64 + 1.0) / 9_007_199_254_740_992.0
        }

        /// a standard normal deviate (Box-Muller)
        fn normal(&mut self) -> f64 {
            let (u1, u2) = (self.unit(), self.unit());
            (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
        }
    }

    /// The histogram percentiles of `samples` against the exact nearest-rank ones (rank = ceil(p n), clamped to 1..n): each
    /// relative error is within 1.5 percent (a bucket midpoint is within 0.79 percent of any value in its bucket).
    fn check_hist(name: &str, mut samples: Vec<u64>) {
        samples.sort_unstable();
        let n = samples.len();
        let mut counts: BTreeMap<usize, u64> = BTreeMap::new();
        for &v in &samples {
            *counts.entry(bucket_of(v)).or_insert(0) += 1;
        }
        let buckets: Vec<(usize, u64)> = counts.into_iter().collect();
        for (p, label) in [(0.50, "p50"), (0.99, "p99"), (0.999, "p999")] {
            let rank = ((p * n as f64).ceil() as usize).clamp(1, n);
            let exact = samples[rank - 1];
            let hist = hist_pct(&buckets, p).expect("the histogram holds the samples");
            let rel = (hist as f64 - exact as f64).abs() / exact as f64;
            eprintln!("{} {}: exact {} ns, histogram {} ns, relative error {:.4} percent", name, label, exact, hist, rel * 100.0);
            assert!(rel <= 0.015, "{} {}: relative error {:.4} is over 1.5 percent", name, label, rel);
        }
    }

    #[test]
    fn bucket_table_matches_the_c_runtime() {
        // the (value, index) table of runtime/tests/test_bench_rate.c
        let table: [(u64, usize); 12] = [
            (0, 0),
            (1, 1),
            (127, 127),
            (128, 128),
            (129, 128),
            (130, 129),
            (255, 191),
            (256, 192),
            (1000, 317),
            (123_456_789, 1397),
            (1_099_511_627_776, 2240),
            (18_446_744_073_709_551_615, 3775),
        ];
        for (v, i) in table {
            assert_eq!(bucket_of(v), i, "the bucket of {}", v);
        }
    }

    #[test]
    fn hist_uniform_within_1_5_percent() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let samples: Vec<u64> = (0..200_000).map(|_| 1000 + rng.next_u64() % 999_000).collect();
        check_hist("uniform", samples);
    }

    #[test]
    fn hist_lognormal_within_1_5_percent() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mu = 50_000f64.ln();
        let samples: Vec<u64> = (0..200_000).map(|_| (mu + rng.normal()).exp().round().max(1.0) as u64).collect();
        check_hist("lognormal", samples);
    }

    #[test]
    fn hist_bimodal_within_1_5_percent() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let samples: Vec<u64> = (0..200_000)
            .map(|_| {
                let (mean, sd) = if rng.unit() <= 0.9 { (10_000.0, 1_000.0) } else { (2_000_000.0, 200_000.0) };
                (mean + sd * rng.normal()).round().max(1.0) as u64
            })
            .collect();
        check_hist("bimodal", samples);
    }

    /// A profile text as the runtime writes it, with the fields `rf_stats` reads: the clock flag, `run.qw_hist` and the riverflow records
    /// as (id, dispatches, run_ns_total, queue_wait_n).
    fn profile_text(timing: bool, hist: &str, rfs: &[(i64, u64, u64, u64)]) -> String {
        let recs: Vec<String> = rfs.iter().map(|(id, d, x, w)| format!("{{\"id\":{},\"name\":\"w\",\"dispatches\":{},\"run_ns_total\":{},\"queue_wait_n\":{}}}", id, d, x, w)).collect();
        format!("{{\"format\":\"caiman-prof\",\"run\":{{\"timing\":{},\"qw_hist\":{}}},\"riverflows\":[{}]}}", timing, hist, recs.join(","))
    }

    #[test]
    fn jain_index_follows_the_formula_and_leaves_main_out() {
        let mut equal = vec![(0, 5000, 9_999_999, 0)];
        equal.extend((1..=6).map(|i| (i, 50, 1000, 10)));
        let s = rf_stats(&profile_text(true, "[[100,60]]", &equal)).unwrap();
        assert_eq!((s.n, s.dispatches, s.qw_n, s.valid), (6, 300, 60, true));
        assert!((s.jain.unwrap() - 1.0).abs() < 1e-12, "{:?}", s.jain);
        // the sizes 20,1,1,1,1,1: (sum x)^2 / (n sum x^2) = 625 / 2430
        let skew: Vec<(i64, u64, u64, u64)> = (1..=6).map(|i| (i, 50, if i == 1 { 20_000 } else { 1000 }, 10)).collect();
        let s = rf_stats(&profile_text(true, "[[100,60]]", &skew)).unwrap();
        assert!((s.jain.unwrap() - 625.0 / 2430.0).abs() < 1e-12, "{:?}", s.jain);
    }

    #[test]
    fn riverflows_stats_are_invalid_with_one_riverflow_few_dispatches_or_folded_records() {
        let one = rf_stats(&profile_text(true, "[]", &[(0, 500, 5, 0), (1, 500, 5, 0)])).unwrap();
        assert!(!one.valid && one.reason.as_deref().unwrap().contains("needs 2"), "{:?}", one);
        let few = rf_stats(&profile_text(true, "[]", &[(1, 10, 5, 0), (2, 10, 5, 0)])).unwrap();
        assert!(!few.valid && few.reason.as_deref().unwrap().contains("20 dispatches"), "{:?}", few);
        assert!(few.jain.is_some(), "the numbers stay when the run is invalid");
        let folded = rf_stats(&profile_text(true, "[]", &[(1, 100, 5, 0), (2, 100, 5, 0), (-1, 9, 5, 0)])).unwrap();
        assert!(!folded.valid && folded.reason.as_deref().unwrap().contains("more riverflows"), "{:?}", folded);
    }

    #[test]
    fn riverflows_percentiles_come_from_the_queue_wait_histogram() {
        let s = rf_stats(&profile_text(true, "[[100,3],[200,3]]", &[(1, 100, 5, 3), (2, 100, 5, 3)])).unwrap();
        assert_eq!((s.p50, s.p99), (Some(100), Some(bucket_mid(200))));
        assert_eq!(rf_stats(&profile_text(true, "[]", &[(1, 100, 5, 0)])).unwrap().p50, None);
        // the histogram counts what the records count, else the profile is not trusted
        assert!(rf_stats(&profile_text(true, "[[100,3]]", &[(1, 100, 5, 4)])).unwrap_err().contains("run.qw_hist counts 3"));
        assert!(rf_stats(&profile_text(false, "[]", &[(1, 100, 5, 0)])).unwrap_err().contains("clock was off"));
        assert!(rf_stats("{\"run\":{\"timing\":true},\"riverflows\":[]}").unwrap_err().contains("qw_hist"));
    }

    #[test]
    fn a_stub_compiler_that_exits_1_on_profile_is_unsupported_at_rev_and_the_run_goes_on() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("l399-stub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("stub-compiler.sh");
        std::fs::write(&stub, "#!/bin/sh\ncase \" $* \" in *\" --profile \"*) exit 1;; esac\nexit 0\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let o = parse_args(&[".".to_string(), "--profile".to_string(), dir.join("p").display().to_string()]).unwrap();
        let rev = profile_rev_side(&stub, &dir, &["a.cm".to_string()], &[], &[], &dir.join("p"), &o);
        assert!(rev.is_err(), "{:?}", rev);
        let key: Key = ("a.cm".into(), "f".into(), 0);
        let rev = Some(rev);
        let block = profile_diff_block(Path::new("prof.py"), "abc12345", "a.cm:3 f#0", &key, rev.as_ref(), &BTreeMap::new()).unwrap();
        assert_eq!(block, vec!["profile diff a.cm:3 f#0: unsupported at abc12345".to_string()]);
        // a commit that was not asked to profile has no block, and a stub that profiles nothing leaves the row without a file
        assert!(profile_diff_block(Path::new("prof.py"), "abc12345", "l", &key, None, &BTreeMap::new()).is_none());
        let none = Some(Ok(BTreeMap::new()));
        assert_eq!(profile_diff_block(Path::new("prof.py"), "abc12345", "l", &key, none.as_ref(), &BTreeMap::new()).unwrap(), vec!["profile diff l: no profile on one side".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_profile_flags_clash_with_the_runs_they_would_change_and_name_both() {
        let args = |extra: &[&str]| -> Result<Opts, String> {
            let mut v: Vec<String> = vec![".".to_string()];
            v.extend(extra.iter().map(|s| s.to_string()));
            parse_args(&v)
        };
        assert!(args(&["--profile", "d"]).is_ok() && args(&["--profile=d", "--against", "HEAD"]).is_ok() && args(&["--mode", "riverflows"]).is_ok());
        for (extra, both) in [
            (vec!["--profile", "d", "--rate", "5"], ("--profile", "--rate")),
            (vec!["--profile", "d", "--workers", "2"], ("--profile", "--workers")),
            (vec!["--profile", "d", "--emit-unit", "u"], ("--profile", "--emit-unit")),
            (vec!["--profile", "d", "--check-only"], ("--profile", "--check-only")),
            (vec!["--profile", "d", "--mode", "riverflows"], ("--profile", "--mode")),
            (vec!["--mode", "riverflows", "--against", "HEAD"], ("--mode riverflows", "--against")),
            (vec!["--mode", "riverflows", "--rate", "5"], ("--mode riverflows", "--rate")),
        ] {
            let e = args(&extra).err().unwrap_or_else(|| panic!("{:?} was accepted", extra));
            assert!(e.contains(both.0) && e.contains(both.1), "{:?}: {}", extra, e);
        }
        assert!(args(&["--profile", "--json"]).err().unwrap().contains("needs a directory"));
        assert!(args(&["--mode", "shards"]).err().unwrap().contains("S-D"));
    }

    #[test]
    fn against_keeps_only_the_partners_of_the_selected_rows() {
        // a block of `f` on several lines: the selector picked row 1 only; the commit ran the whole file (lane 050, B5)
        let row = |func: &str, row: usize, line: usize| SideRow {
            file: "a.cm".into(),
            line,
            func: func.into(),
            row,
            name: String::new(),
            verdict: "pass".into(),
            metric_source: Some("counters".into()),
            instr: Some(1.0),
        };
        let current = vec![row("f", 1, 12)];
        let mut other = vec![row("f", 0, 9), row("f", 1, 10), row("g", 0, 14)];
        keep_partners(&mut other, &current);
        assert_eq!(other.iter().map(|r| (r.func.as_str(), r.row, r.line)).collect::<Vec<_>>(), vec![("f", 1, 10)]);
    }

    #[test]
    fn against_reads_a_record_whose_name_has_commas_quotes_and_braces() {
        // a record as run() writes it (lane 050, B5): the name holds a comma, an escaped quote and a brace, and the provenance a brace in a string
        let rec = r#"{"schema":"caiman-bench/1","unit":"x","file":"a/b.cm","line":3,"name":"f(1, \"}\") => 2;","kind":"bench","engine":"c","verdict":"pass","seed":null,"seed_units":0,"reason":null,"reached":["f"],"row":1,"n":10,"metric_source":"counters","per_call":{"instr":12.5000,"cycles":null},"instr_runs":[],"provenance":{"x":"}"}}"#;
        let r = side_row(rec, None).expect("a record");
        assert_eq!((r.file.as_str(), r.line, r.func.as_str(), r.row), ("a/b.cm", 3, "f", 1));
        assert_eq!(r.name, "f(1, \"}\") => 2;");
        assert_eq!((r.verdict.as_str(), r.instr, r.metric_source.as_deref()), ("pass", Some(12.5), Some("counters")));
        let key = side_row(rec, Some("prototype/z.cm")).expect("a record");
        assert_eq!(key.file, "prototype/z.cm");
        let no_number = side_row(&rec.replace("\"instr\":12.5000", "\"instr\":null"), None).expect("a record");
        assert_eq!(no_number.instr, None);
        let no_per = side_row(&rec.replace("\"per_call\":{\"instr\":12.5000,\"cycles\":null}", "\"per_call\":null"), None).expect("a record");
        assert_eq!(no_per.instr, None);
    }

    /// B-1825 / B-1912: `build_checked` on `Source::Seed` enforces the typed package context (`TypedCtx`).
    #[test]
    fn seed_program_uses_typed_package_context() {
        let dir = std::env::temp_dir().join(format!("caiman_b1825_seed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::write(
            dir.join("lib/lib.cm"),
            "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\npub fn mk(n: Int): Sq { Sq { n: n } }\n",
        )
        .unwrap();
        std::fs::write(dir.join("app/caiman.toml"), "package = \"app\"\nlayer = 2\ndepends = [\"lib\", \"std\"]\nexposes = [\"main\"]\n").unwrap();
        let entry = dir.join("app/main.cm");
        std::fs::write(
            &entry,
            "import std.sync;\nimport lib.lib;\nfn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
             fn use_sq(n: Int): Int with Suspend, Spawn { let ch = ch_int_new(2); spawn racer(ch, n); let x = mk(recv(ch)); x.show() }\n\
             pub fn main() { print(1); }\nbench use_sq { 5 => 5; }\n",
        )
        .unwrap();

        // Hidden `Show`: `build_checked` with `Source::Seed` must reject with E1501.
        std::fs::write(dir.join("lib/caiman.toml"), "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\"]\n").unwrap();
        let loaded = crate::loader::load_program(entry.to_str().unwrap()).unwrap();
        let d = &loaded.prog.benches[0];
        let specs = [UnitSpec { id: SEED_BASE, src: Source::Seed(d, &d.rows[0]) }];
        let err = build_checked(&loaded.prog, &specs, &loaded.typed).unwrap_err();
        assert!(err.contains("error[E1501]"), "expected E1501 for Source::Seed: {err}");

        // Exposed `Show`: `build_checked` with `Source::Seed` accepts it.
        std::fs::write(dir.join("lib/caiman.toml"), "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\", \"Show\"]\n").unwrap();
        let loaded = crate::loader::load_program(entry.to_str().unwrap()).unwrap();
        let d = &loaded.prog.benches[0];
        let specs = [UnitSpec { id: SEED_BASE, src: Source::Seed(d, &d.rows[0]) }];
        assert!(build_checked(&loaded.prog, &specs, &loaded.typed).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn value_of_and_patch_seed_digests_option_and_vec_bytes() {
        let units = vec![
            UnitRecord {
                kind: "ret".into(),
                name: "f(1)".into(),
                status: "ret".into(),
                line: 1,
                values: vec![("value".into(), "Some(Bytes(4))".into())],
            },
            UnitRecord {
                kind: "digest".into(),
                name: "f(1)".into(),
                status: "ret".into(),
                line: 1,
                values: vec![("digest".into(), "255".into())],
            },
        ];
        assert_eq!(value_of(&units).unwrap().as_deref(), Some("Some(Bytes(4)) digest=000000ff"));
        // Plain scalar `ret` without digest returns raw value; failed `check` overrides `ret`.
        let plain = vec![UnitRecord {
            kind: "ret".into(),
            name: "f(1)".into(),
            status: "ret".into(),
            line: 1,
            values: vec![("value".into(), "42".into())],
        }];
        assert_eq!(value_of(&plain).unwrap().as_deref(), Some("42"));

        // `patch_seed_digests` injects a `"digest"` unit record for `Option[Bytes]`, `Vec[Bytes]`, and `Option[Vec[Bytes]]`.
        for (src, fn_id, expects_vec_rewrite) in [
            ("fn f_opt(a: Int): Option[Bytes] { None }\nbench f_opt { 1; }\n", SEED_BASE, false),
            ("fn f_vec(a: Int): Vec[Bytes] { [] }\nbench f_vec { 1; }\n", SEED_BASE, true),
            ("fn f_opt_vec(a: Int): Option[Vec[Bytes]] { None }\nbench f_opt_vec { 1; }\n", SEED_BASE, true),
        ] {
            let prog = parser::parse(src).unwrap();
            let d = &prog.benches[0];
            let specs = [UnitSpec { id: fn_id, src: Source::Seed(d, &d.rows[0]) }];
            let mut lowered = testlower::build(&prog, &specs).unwrap();
            patch_seed_digests(&mut lowered, &prog, &specs);
            let uf = lowered.fns.iter().find(|f| f.name == testlower::unit_fn(fn_id)).unwrap();
            let has_digest = uf.body.stmts.iter().any(|s| matches!(
                s,
                parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::Call { name, args, .. }, .. })
                    if name == "__unit" && args.first().is_some_and(|a| matches!(&a.kind, parser::ExprKind::Str(k) if k == "digest"))
            ));
            assert!(has_digest, "expected injected __unit(\"digest\", ...) statement for {src}");
            if expects_vec_rewrite {
                let raw_r_in_ret = uf.body.stmts.iter().any(|s| matches!(
                    s,
                    parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::Call { name, args, .. }, .. })
                        if name == "__unit"
                            && args.first().is_some_and(|a| matches!(&a.kind, parser::ExprKind::Str(k) if k == "ret"))
                            && args.get(5).is_some_and(|a| matches!(&a.kind, parser::ExprKind::Var(v) if v == "__r"))
                ));
                assert!(!raw_r_in_ret, "expected raw __r in __unit(\"ret\", ...) to be replaced by summary for {src}");
            }
        }
    }

    #[test]
    fn b1425_rev_profile_paths_and_diff_row_order() {
        let mk_row = |file: &str, line: usize, func: &str, row: usize| SideRow {
            file: file.to_string(),
            line,
            func: func.to_string(),
            row,
            name: "100".to_string(),
            verdict: "pass".to_string(),
            instr: Some(100.0),
            metric_source: Some("counters".to_string()),
        };
        let r_z = mk_row("a.cm", 10, "z_first", 0);
        let r_a = mk_row("a.cm", 20, "a_second", 0);
        let r_rev_a = mk_row("a.cm", 17, "a_second", 0);

        // `rev_profile_paths` passes the REV partner line when FILE:LINE selected it.
        let rels = vec![("a.cm".to_string(), Some(20))];
        assert_eq!(rev_profile_paths(true, &rels, &[r_rev_a.clone()]), vec!["a.cm:17"]);
        assert_eq!(rev_profile_paths(true, &rels, &[]), Vec::<String>::new());
        assert_eq!(rev_profile_paths(false, &[("a.cm".to_string(), None)], &[r_z.clone(), r_rev_a]), vec!["a.cm"]);

        // `profile_diff_rows` preserves working-tree row order (`z_first` then `a_second`), NOT key/alphabetical order.
        let current = vec![r_z.clone(), r_a.clone()];
        let from_rows = index(&[r_a.clone(), r_z.clone()], "commit").unwrap();
        let to_rows = index(&current, "working tree").unwrap();
        let ordered: Vec<&str> = profile_diff_rows(&current, &from_rows, &to_rows).into_iter().map(|r| r.func.as_str()).collect();
        assert_eq!(ordered, vec!["z_first", "a_second"]);
    }

    #[test]
    fn b1828_cflags_applies_fp_pin_unless_caller_sets_fp_contract() {
        assert_eq!(cflags_from(None), Ok(vec!["-O2".into(), "-ffp-contract=off".into()]));
        assert_eq!(cflags_from(Some("")), Ok(vec!["-O2".into(), "-ffp-contract=off".into()]));
        assert_eq!(
            cflags_from(Some("-O2 -march=native")),
            Ok(vec!["-O2".into(), "-march=native".into(), "-ffp-contract=off".into()])
        );
        assert_eq!(
            cflags_from(Some("-O2 -ffp-contract=fast")),
            Ok(vec!["-O2".into(), "-ffp-contract=fast".into()])
        );
        assert_eq!(
            cflags_from(Some("-O2 -ffp-contract=on")),
            Ok(vec!["-O2".into(), "-ffp-contract=on".into()])
        );
        assert_eq!(
            cflags_from(Some("-O2 \"-march=native\"")),
            Ok(vec!["-O2".into(), "-march=native".into(), "-ffp-contract=off".into()])
        );
        assert_eq!(
            cflags_from(Some("-O2 \"-ffp-contract=fast\"")),
            Ok(vec!["-O2".into(), "-ffp-contract=fast".into()])
        );
        assert!(cflags_from(Some("-O2 \"unterminated")).is_err());
    }

    #[test]
    fn b782_pilot_median_and_spread_calculates_median_and_warns_above_threshold() {
        let (med, spread, lo, hi) = pilot_median_and_spread(&[300.0, 100.0, 105.0]);
        assert!((med - 105.0).abs() < 1e-6);
        assert!((lo - 100.0).abs() < 1e-6);
        assert!((hi - 300.0).abs() < 1e-6);
        assert!(spread > PILOT_SPREAD_WARN_PCT, "spread={spread}");
        let line = rate_line(
            "x:1 f",
            &RateStats {
                target_per_s: 1000.0,
                pct_of_pilot: Some(50.0),
                schedule_ms: 50,
                calls: 50,
                wall_ns: 50_000_000,
                late: 0,
                max_ns: 100,
                closed_wall_ns_per_call: med,
                closed_spread_pct: spread,
                p50: Some(10),
                p99: Some(20),
                p999: Some(30),
                ops_per_s: 1000.0,
            },
        );
        assert!(line.contains("spread ") && line.contains("WARN: pilot spread"), "{line}");
    }

    #[test]
    fn b1676_fold_bench_errors_folds_8192_lines_and_keeps_single_as_is() {
        let mut many = String::new();
        for i in 1..=8192 {
            many.push_str(&format!("error: runtime error in riverflow {} (`rb_div`): division by zero or overflow\n", i));
        }
        many.push_str("@@BENCH n=2048 src=wall wall_ns=1000 instr=0 cycles=0 branch_misses=0 cache_misses=0 cache_refs=0\n");
        let folded = fold_bench_errors(&many);
        assert_eq!(folded.len(), 1, "{folded:?}");
        assert!(folded[0].contains("error: runtime error in riverflow 1 (`rb_div`): division by zero or overflow"), "{}", folded[0]);
        assert!(folded[0].contains("8192"), "{}", folded[0]);

        let single = "error: runtime error in riverflow 1 (`rb_div`): division by zero or overflow\n@@BENCH n=1 src=wall wall_ns=10 instr=0 cycles=0 branch_misses=0 cache_misses=0 cache_refs=0\n";
        assert_eq!(
            fold_bench_errors(single),
            vec!["error: runtime error in riverflow 1 (`rb_div`): division by zero or overflow".to_string()]
        );
    }

    #[test]
    fn b1532_split_emitted_c_hashes_splits_at_first_line_directive() {
        let base_prog = "#line 1 \"caiman_generated.c\"\nint main(void) { return 0; }\n";
        let c1 = format!("/* runtime v1 */\n{}", base_prog);
        let c2 = format!("/* runtime v1 */\n/* extra runtime helper */\n{}", base_prog);
        let (rt1, prog1) = split_emitted_c_hashes(&c1);
        let (rt2, prog2) = split_emitted_c_hashes(&c2);
        assert_eq!(prog1, prog2, "program_c_hash must stay identical when only runtime prefix grows");
        assert_ne!(rt1, rt2, "runtime_c_hash must differ when runtime prefix grows");

        let c3 = format!("/* runtime v1 */\n#line 1 \"caiman_generated.c\"\nint main(void) {{ return 1; }}\n");
        let (rt3, prog3) = split_emitted_c_hashes(&c3);
        assert_eq!(rt1, rt3, "runtime_c_hash must stay identical when only program C changes");
        assert_ne!(prog1, prog3, "program_c_hash must differ when program C changes");

        // Edge cases: `#line ` at byte 0, and no `#line ` directive at all.
        let empty_rt = crate::sha256::sha256_hex(b"");
        let (rt_zero, prog_zero) = split_emitted_c_hashes(base_prog);
        assert_eq!(rt_zero, empty_rt);
        assert_eq!(prog_zero, crate::sha256::sha256_hex(base_prog.as_bytes()));

        let no_line = "int main(void) { return 0; }\n";
        let (rt_none, prog_none) = split_emitted_c_hashes(no_line);
        assert_eq!(rt_none, empty_rt);
        assert_eq!(prog_none, crate::sha256::sha256_hex(no_line.as_bytes()));
    }

    #[test]
    fn b1532_record_emits_c_hashes_and_keeps_provenance_last() {
        let u = RowInfo {
            file: "bench/k_bench.cm".into(),
            line: 3,
            func: "f".into(),
            text: "1000".into(),
            row: 0,
            ds: 0,
            has_want: false,
        };
        let prov = "{\"compiler_commit\":\"abc\",\"host\":\"h\"}";
        let hashes = ("rt_hash_123".to_string(), "prog_hash_456".to_string());
        let rec = record(&u, "pass", None, None, &[], prov, None, 0, Some(&hashes));
        let members = json_members(&rec).expect("valid json object");
        assert_eq!(members.last().map(|(k, _)| k.as_str()), Some("provenance"));
        assert_eq!(
            members.iter().find(|(k, _)| k == "program_c_hash").and_then(|(_, v)| json_unquote(v)),
            Some("prog_hash_456".to_string())
        );
        assert_eq!(
            members.iter().find(|(k, _)| k == "runtime_c_hash").and_then(|(_, v)| json_unquote(v)),
            Some("rt_hash_123".to_string())
        );
        // Check the `--out` provenance slicer logic directly.
        let sliced_prov = rec.find("\"provenance\":").map(|i| &rec[i + 13..rec.len() - 1]);
        assert_eq!(sliced_prov, Some(prov));

        let rec_null = record(&u, "pass", None, None, &[], prov, None, 0, None);
        let members_null = json_members(&rec_null).expect("valid json object");
        assert_eq!(members_null.last().map(|(k, _)| k.as_str()), Some("provenance"));
        assert_eq!(members_null.iter().find(|(k, _)| k == "program_c_hash").map(|(_, v)| *v), Some("null"));
        assert_eq!(members_null.iter().find(|(k, _)| k == "runtime_c_hash").map(|(_, v)| *v), Some("null"));
    }
}
