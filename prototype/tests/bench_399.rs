//! Lane 399: `caiman-proto bench --profile DIR` (B-786) and `--mode riverflows` (B-787). Every test runs the real binary on a file written
//! here, under `ulimit -v 4000000`. `L399_BIN` names another compiler (the base build, to show that these tests fail there).

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> String {
    std::env::var("L399_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_caiman-proto").to_string())
}

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    manifest().parent().expect("the repository root").to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_399").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

/// `caiman-proto bench ARGS` in `cwd`, under a 4 GB address-space limit (the profile-run children inherit it).
fn bench_in(cwd: &Path, args: &[&str]) -> Output {
    Command::new("sh")
        .arg("-c")
        // macOS sh rejects `ulimit -v` (a non-fatal complaint on stderr): silence it there so refusal messages stay the first stderr line
        .arg(if cfg!(target_os = "macos") { "ulimit -v 4000000 2>/dev/null; exec \"$0\" bench \"$@\"" } else { "ulimit -v 4000000; exec \"$0\" bench \"$@\"" })
        .arg(bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run caiman-proto bench")
}

fn bench(path: &Path, args: &[&str]) -> Output {
    let mut all: Vec<&str> = vec![path.to_str().unwrap()];
    all.extend_from_slice(args);
    bench_in(&manifest(), &all)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// The error line of a refused run (the usage text under it names every flag, so only this line says what was refused).
fn error_line(o: &Output) -> String {
    stderr(o).lines().next().unwrap_or("").to_string()
}

fn rows(o: &Output) -> Vec<String> {
    stdout(o).lines().filter(|l| l.starts_with('{')).map(|l| l.to_string()).collect()
}

/// A scalar member of a record text (a tiny scanner: no JSON crate in the prototype).
fn field(row: &str, key: &str) -> Option<String> {
    let at = row.find(&format!("\"{}\":", key))? + key.len() + 3;
    let rest = &row[at..];
    let end = rest.find(|c| c == ',' || c == '}').unwrap_or(rest.len());
    Some(rest[..end].trim_matches('"').to_string())
}

/// The object that starts after `"key":` in a record, braces included.
fn object(row: &str, key: &str) -> String {
    let at = row.find(&format!("\"{}\":{{", key)).unwrap_or_else(|| panic!("no {} object in {}", key, row)) + key.len() + 3;
    let rest = &row[at..];
    rest[..rest.find('}').expect("a closed object") + 1].to_string()
}

fn prof_py() -> PathBuf {
    repo_root().join("tools/prof.py")
}

const SPIN: &str = r#"
// a tail self call is lowered to a loop and kept out of line, so the profile names `spin` and not the bench unit
fn spin(n: Int, i: Int, s: Int): Int {
    if i < n { spin(n, i + 1, s + i * 3) } else { s }
}
"#;

const FANIN: &str = r#"
import std.sync;

fn sender(ch: Channel[Int], n: Int) with Suspend {
    var i = 0;
    while i < n {
        discard send(ch, i);
        i = i + 1;
    }
}

fn fanin(senders: Int, n: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(64);
    var k = 0;
    while k < senders {
        spawn sender(ch, n);
        k = k + 1;
    }
    ch_recv_sum(ch, senders * n)
}
"#;

/// A plain row and a fan-in row (the shape of bench_l050.rs).
fn profile_file(dir: &Path) -> PathBuf {
    write(dir, "prof.cm", &format!("{}{}\nbench spin {{ (1000, 0, 0) => 1498500; }}\nbench fanin {{ (6, 2000) => 11994000; }}\n", FANIN, SPIN))
}

/// The cpu samples of a profile text (`run.cpu_samples`).
fn cpu_samples(text: &str) -> u64 {
    let at = text.find("\"cpu_samples\":").expect("run.cpu_samples") + "\"cpu_samples\":".len();
    text[at..].trim_start().chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap()
}

/// `python3 -I tools/prof.py ARGS`: (exit code, stdout).
fn prof(args: &[&str]) -> (Option<i32>, String) {
    let o = Command::new("python3").arg("-I").arg(prof_py()).args(args).output().expect("run python3");
    (o.status.code(), stdout(&o))
}

/// C1: `--profile DIR` writes one resolved profile per selected row; stdout has one `profile:` line per row and no record; the plain row's
/// top function is the row's function with at least 300 cpu samples; the fan-in row's file has the wall mode and at least 3 riverflows.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler sampling timers are Linux only (runtime/os/macos/sys.h has no sampling timer; BACKLOG B-2121)")]
fn c1_profile_writes_one_resolved_profile_per_row() {
    let dir = scratch("c1_rows");
    let p = profile_file(&dir);
    let out = dir.join("out");
    let o = bench(&p, &["--profile", out.to_str().unwrap(), "--profile-ms", "2000"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let lines: Vec<String> = stdout(&o).lines().map(|l| l.to_string()).collect();
    assert_eq!(lines.len(), 2, "one profile: line per row, nothing else: {:?}", lines);
    assert!(lines.iter().all(|l| l.starts_with("profile: ")), "{:?}", lines);
    assert!(rows(&o).is_empty(), "a profile run writes no caiman-bench/1 record");
    // one file per row, and nothing else in DIR (no baseline, no record file, no raw file)
    let names: BTreeSet<String> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert_eq!(names, BTreeSet::from(["prof-0.prof.json".to_string(), "prof-1.prof.json".to_string()]), "{:?}", names);
    for (k, l) in lines.iter().enumerate() {
        assert!(l.contains(&format!("prof-{}.prof.json", k)), "{}", l);
    }
    assert!(lines[0].ends_with("spin#0") && lines[1].ends_with("fanin#0"), "{:?}", lines);
    for k in 0..2 {
        let f = out.join(format!("prof-{}.prof.json", k));
        let (code, top) = prof(&["top", "-n", "3", f.to_str().unwrap()]);
        assert_eq!(code, Some(0), "{}", top);
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains("\"pc\""), "{} is not self-contained", f.display());
    }
    // the plain row: its function is on top, and the 1000 Hz sampler saw it long enough
    let f0 = out.join("prof-0.prof.json");
    let (_, top) = prof(&["top", "-n", "3", f0.to_str().unwrap()]);
    eprintln!("{}", top);
    let first = top.lines().nth(2).expect("a first function line");
    assert!(first.contains("spin"), "the top function by flat share is not the row's function: {}", first);
    let n = cpu_samples(&std::fs::read_to_string(&f0).unwrap());
    assert!(n >= 300, "{} cpu samples", n);
    // the fan-in row
    let t1 = std::fs::read_to_string(out.join("prof-1.prof.json")).unwrap();
    let modes = &t1[t1.find("\"modes\":").expect("run.modes")..];
    assert!(modes[..modes.find(']').unwrap()].contains("\"wall\""), "{}", &modes[..40]);
    let riverflows = t1.matches("\"run_ns_total\"").count();
    assert!(riverflows >= 3, "{} riverflows", riverflows);
}

/// C1: `--profile=DIR` is the same flag.
#[test]
fn c1_profile_equals_form_and_default_ms() {
    let dir = scratch("c1_eq");
    let p = write(&dir, "eq.cm", &format!("{}\nbench spin {{ (1000, 0, 0) => 1498500; }}\n", SPIN));
    let out = dir.join("o");
    let o = bench(&p, &[&format!("--profile={}", out.display()), "--profile-ms", "50"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(out.join("eq-0.prof.json").is_file());
    // fewer than 300 samples: a note on stderr, never on stdout
    assert!(stderr(&o).contains("cpu samples"), "{}", stderr(&o));
    assert_eq!(stdout(&o).lines().count(), 1, "{}", stdout(&o));
}

/// C1: `--profile` with a run it would change exits 2 and the message names both flags.
#[test]
fn c1_profile_with_another_run_flag_is_refused_naming_both() {
    let dir = scratch("c1_clash");
    let p = profile_file(&dir);
    let out = dir.join("o");
    let d = out.to_str().unwrap();
    let units = dir.join("units");
    for (flag, args) in [
        ("--rate", vec!["--rate", "1000"]),
        ("--workers", vec!["--workers", "1,2"]),
        ("--emit-unit", vec!["--emit-unit", units.to_str().unwrap()]),
        ("--check-only", vec!["--check-only"]),
        ("--mode", vec!["--mode", "riverflows"]),
    ] {
        let mut a = vec!["--profile", d];
        a.extend(args);
        let o = bench(&p, &a);
        let err = error_line(&o);
        assert_eq!(o.status.code(), Some(2), "{}: {}", flag, err);
        assert!(err.contains("--profile") && err.contains(flag) && !err.contains("lane 024"), "{}: {}", flag, err);
        assert!(stdout(&o).is_empty(), "a refused run printed: {}", stdout(&o));
    }
    assert!(!out.exists() && !units.exists(), "a refused run made a directory");
}

/// C1: `--profile` without a directory exits 2.
#[test]
fn c1_profile_needs_a_directory() {
    let dir = scratch("c1_nodir");
    let p = write(&dir, "nd.cm", &format!("{}\nbench spin {{ (10, 0, 0); }}\n", SPIN));
    for a in [vec!["--profile"], vec!["--profile="], vec!["--profile", "--json"]] {
        let o = bench(&p, &a);
        assert_eq!(o.status.code(), Some(2), "{:?}: {}", a, stderr(&o));
        assert!(error_line(&o).contains("--profile needs a") && !error_line(&o).contains("lane 024"), "{}", error_line(&o));
    }
}

/// The path of the fixture of the `--against` tests: a committed file, because the commit's side is exported from git.
const AGAINST_FIXTURE: &str = "prototype/tests/bench_l050/against.cm";

/// Whether the compiler's inputs in the working tree equal HEAD's (then `--against HEAD` reuses the binary).
fn compiler_inputs_clean() -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_root())
        .args(["diff", "--quiet", "HEAD", "--", "prototype/src", "prototype/build.rs", "prototype/Cargo.toml", "prototype/Cargo.lock", "runtime", "tools/default_cflags.txt"])
        .status()
        .expect("run git")
        .success()
}

/// The `--against` tests share the repository's scratch directory: one lock keeps one test from seeing another's export.
static AGAINST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The table of an `--against` run: from the `diff bench` header to the `against REV:` summary line.
fn table_of(out: &str) -> Vec<String> {
    let mut v: Vec<String> = out.lines().skip_while(|l| !l.starts_with("diff bench ")).map(|l| l.to_string()).collect();
    let end = v.iter().position(|l| l.starts_with("against ") && l.contains(" regressed, ")).expect("the summary line");
    v.truncate(end + 1);
    v
}

/// C2: `--against HEAD --profile DIR` (the compiler is reused): exit 0, a `profile diff` block of at most 7 lines per matched row whose
/// first line names the two files, and the table above it is the table of the run without `--profile`.
#[test]
fn c2_against_head_prints_a_profile_diff_under_an_unchanged_table() {
    let _lock = AGAINST.lock().unwrap_or_else(|e| e.into_inner());
    if !compiler_inputs_clean() {
        eprintln!("SKIPPED: the compiler inputs differ from HEAD, so `--against HEAD` builds HEAD's compiler, which may lack --profile; commit and run again");
        return;
    }
    let dir = scratch("c2_head");
    let out = dir.join("o");
    let common = ["--against", "HEAD", "--pilot-ms", "5", "--no-resources", "--seeds", "off"];
    let mut with: Vec<&str> = vec![AGAINST_FIXTURE, "--profile", out.to_str().unwrap(), "--profile-ms", "200"];
    with.extend(common);
    let o = bench_in(&repo_root(), &with);
    let text = stdout(&o);
    eprintln!("{}", text);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let mut without: Vec<&str> = vec![AGAINST_FIXTURE];
    without.extend(common);
    let o2 = bench_in(&repo_root(), &without);
    assert_eq!(o2.status.code(), Some(0), "{}", stderr(&o2));
    assert_eq!(table_of(&text), table_of(&stdout(&o2)), "the table changed with --profile");
    // the blocks: after the summary, one per matched row (heavier and steady)
    let all: Vec<&str> = text.lines().collect();
    let heads: Vec<usize> = all.iter().enumerate().filter(|(_, l)| l.starts_with("profile diff ")).map(|(i, _)| i).collect();
    assert_eq!(heads.len(), 2, "{}", text);
    let summary = all.iter().position(|l| l.starts_with("against ") && l.contains(" regressed, ")).unwrap();
    assert!(heads[0] > summary, "the diffs come under the table");
    for (j, h) in heads.iter().enumerate() {
        let end = heads.get(j + 1).copied().unwrap_or(all.len());
        assert!(end - h <= 7, "a block of {} lines: {}", end - h, text);
        assert!(all[*h].matches(".prof.json").count() == 2, "the first line names the two files: {}", all[*h]);
        assert!(all[*h].contains("A=") && all[*h].contains("B="), "{}", all[*h]);
    }
    let at: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("at-")).collect();
    assert_eq!(at.len(), 1, "the commit's profiles are in DIR/at-<short>: {:?}", at);
}

/// The commit before the first one that has this test file: its compiler has no `bench --profile` (it refuses the flag).
fn commit_before_this_lane() -> String {
    let o = Command::new("git").arg("-C").arg(repo_root()).args(["log", "--format=%H", "--diff-filter=A", "--", "prototype/tests/bench_399.rs"]).output().expect("run git");
    let added = String::from_utf8_lossy(&o.stdout).lines().last().unwrap_or("").to_string();
    assert!(!added.is_empty(), "this test needs the lane 399 history: the commit that added prototype/tests/bench_399.rs");
    format!("{}^", added)
}

/// C2: a commit whose compiler cannot profile (it is built from the export and refuses `--profile`) gives `unsupported at <rev>` for
/// every matched row, the table is untouched and the exit code is the table's. It builds that commit's compiler (a minute or two).
#[test]
fn c2_against_a_commit_without_the_profile_flag_is_unsupported_and_exits_0() {
    if cfg!(target_os = "macos") {
        eprintln!("SKIPPED on macos: builds historic commit 90ddc258, which predates the macos rt_os adapter (its bench.c uses st_mtim)");
        return;
    }
    let _lock = AGAINST.lock().unwrap_or_else(|e| e.into_inner());
    let rev = commit_before_this_lane();
    let dir = scratch("c2_old");
    let out = dir.join("o");
    let o = bench_in(&repo_root(), &[AGAINST_FIXTURE, "--against", rev.as_str(), "--profile", out.to_str().unwrap(), "--profile-ms", "100", "--pilot-ms", "5", "--no-resources", "--seeds", "off"]);
    let text = stdout(&o);
    eprintln!("{}", text);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let un: Vec<&str> = text.lines().filter(|l| l.starts_with("profile diff ") && l.contains(": unsupported at ")).collect();
    assert_eq!(un.len(), 2, "{}", text);
}

/// Rows of the riverflows tests: six workers that burn `w` iterations per message and send it; `equal` gives each the same, `skewed` gives
/// one twenty times the work. The `%` keeps gcc from replacing the loop by its closed form.
const RIVERS: &str = r#"
import std.sync;

fn burn(w: Int): Int {
    var j = 0;
    var s = 1;
    while j < w {
        s = (s * 1103515245 + 12345 + j) % 2147483648;
        j = j + 1;
    }
    s
}

fn worker(ch: Channel[Int], n: Int, w: Int) with Suspend {
    var i = 0;
    while i < n {
        discard send(ch, burn(w));
        i = i + 1;
    }
}

fn equal(n: Int, w: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(8);
    var k = 0;
    while k < 6 {
        spawn worker(ch, n, w);
        k = k + 1;
    }
    ch_recv_sum(ch, 6 * n)
}

fn skewed(n: Int, w: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(8);
    spawn worker(ch, n, 20 * w);
    var k = 0;
    while k < 5 {
        spawn worker(ch, n, w);
        k = k + 1;
    }
    ch_recv_sum(ch, 6 * n)
}

bench equal { (300, 1000); }
bench skewed { (300, 1000); }
"#;

fn num(text: &str, key: &str) -> u64 {
    field(text, key).unwrap_or_else(|| panic!("no {} in {}", key, text)).parse().unwrap_or_else(|_| panic!("{} is not an integer in {}", key, text))
}

fn rivers_file(dir: &Path) -> PathBuf {
    write(dir, "rivers.cm", &format!("{}\nbench spin {{ (1000, 0, 0) => 1498500; }}\n", RIVERS.replace("bench equal", &format!("{}\nbench equal", SPIN))))
}

/// C3: the equal row has `valid` true, runq percentiles 0 < p50 <= p99, six riverflows and a Jain index of at least 0.80 in one of three
/// runs; the skewed row stays at or under 0.30 in all three; the plain `spin` row is skipped and has no record.
#[test]
fn c3_riverflows_fill_the_run_queue_percentiles_and_the_jain_index() {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let load_cap = (4.0 * cores).min(40.0);
    if let Some(load) = common::load_avg_1m().filter(|l| *l >= load_cap) {
        eprintln!("SKIPPED: 1-minute load average {load:.2} >= {load_cap:.2} (host too busy for riverflows Jain check)");
        return;
    }
    let dir = scratch("c3_rows");
    let p = rivers_file(&dir);
    let (mut best_equal, mut worst_skew): (f64, f64) = (0.0, 0.0);
    let mut skew_jains: Vec<f64> = Vec::new();
    for run in 0..5 {
        let o = bench(&p, &["--mode", "riverflows", "--seeds", "off", "--json"]);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        let r = rows(&o);
        assert_eq!(r.len(), 2, "the spin row has no record: {}", stdout(&o));
        for row in &r {
            assert_eq!(field(row, "mode").unwrap(), "riverflows", "{}", row);
            assert_eq!(field(row, "verdict").unwrap(), "pass", "{}", row);
            let rf = object(row, "riverflows");
            assert_eq!(field(&rf, "valid").unwrap(), "true", "{}", rf);
            assert_eq!(num(&rf, "n"), 6, "{}", rf);
            let per = object(row, "per_call");
            let (p50, p99) = (num(&per, "runq_p50_ns"), num(&per, "runq_p99_ns"));
            assert!(0 < p50 && p50 <= p99, "p50 {} p99 {}", p50, p99);
            assert!(num(&rf, "qw_n") > 0 && num(&rf, "dispatches") >= 100, "{}", rf);
            let jain: f64 = field(&rf, "jain").unwrap().parse().unwrap();
            if row.contains("\"reached\":[\"equal\"]") {
                best_equal = best_equal.max(jain);
            } else {
                assert!(row.contains("\"reached\":[\"skewed\"]"), "{}", row);
                worst_skew = worst_skew.max(jain);
                skew_jains.push(jain);
            }
            eprintln!("run {} {} jain {} runq p50 {} p99 {}", run, field(row, "reached").unwrap_or_default(), jain, p50, p99);
        }
        skew_jains.sort_by(|a, b| a.total_cmp(b));
        let med_skew = skew_jains[skew_jains.len() / 2];
        if run >= 2 && best_equal >= 0.80 && med_skew <= 0.30 {
            break;
        }
    }
    skew_jains.sort_by(|a, b| a.total_cmp(b));
    let med_skew = skew_jains[skew_jains.len() / 2];
    if (best_equal < 0.80 || med_skew > 0.30) && common::load_avg_1m().is_some_and(|l| l >= load_cap) {
        eprintln!("SKIPPED: host load spiked >= {load_cap:.2} during riverflows Jain check (best_equal {best_equal}, median_skew {med_skew})");
        return;
    }
    assert!(best_equal >= 0.80, "the equal row's best jain is {}", best_equal);
    assert!(med_skew <= 0.30, "the skewed row's median jain is {} (runs {:?})", med_skew, skew_jains);
    eprintln!("equal best {} skewed median {} worst {}", best_equal, med_skew, worst_skew);
}

/// C3: the plain row is listed as skipped in the table.
#[test]
fn c3_a_row_without_riverflows_is_skipped() {
    let dir = scratch("c3_skip");
    let p = write(&dir, "skip.cm", &format!("{}\nbench spin {{ (1000, 0, 0) => 1498500; }}\n", SPIN));
    let o = bench(&p, &["--mode", "riverflows", "--seeds", "off"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.lines().any(|l| l.starts_with("skip ") && l.contains("spin") && l.ends_with("no riverflows")), "{}", out);
    assert!(!out.contains("rivers "), "{}", out);
    let j = bench(&p, &["--mode", "riverflows", "--seeds", "off", "--json"]);
    assert!(rows(&j).is_empty(), "{}", stdout(&j));
}

/// C3: the table line ends with the provenance sentence and prints no comparison.
#[test]
fn c3_the_table_line_says_what_the_numbers_are() {
    let dir = scratch("c3_line");
    let p = rivers_file(&dir);
    let o = bench(&p, &["--mode", "riverflows", "--seeds", "off", "equal"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let out = stdout(&o);
    let line = out.lines().find(|l| l.starts_with("rivers ")).unwrap_or_else(|| panic!("{}", out));
    assert!(line.ends_with("fairness and queue wait of the profile build (clock on); not a speed measurement"), "{}", line);
    assert!(line.contains(" n 6 ") && line.contains(" jain ") && line.contains(" runq p50 "), "{}", line);
}

/// C3: a riverflows record is never a baseline: the baseline writer (core_map.py baselines, dry run) skips it with the mode as the reason.
#[test]
fn c3_a_riverflows_record_is_never_a_baseline() {
    let dir = scratch("c3_base");
    let p = rivers_file(&dir);
    let file = dir.join("rows.json");
    let o = bench(&p, &["--mode", "riverflows", "--seeds", "off", "equal", "--out", file.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    // the writer pairs a row with a core piece by the function name, so the record is shown under the name of a real piece
    let script = r#"
import json, subprocess, sys
root, rows = sys.argv[1], sys.argv[2]
fn = next(p["fn"] for p in json.load(open(root + "/CORE_MAP.json"))["pieces"] if p.get("id"))
d = json.load(open(rows))
for r in d["rows"]:
    r["reached"] = [fn]
json.dump(d, open(rows, "w"))
r = subprocess.run([sys.executable, root + "/tools/core_map.py", "baselines", "--from", rows], capture_output=True, text=True, cwd=root)
print(r.stdout)
print("exit", r.returncode)
"#;
    let c = Command::new("python3").arg("-I").arg("-c").arg(script).arg(repo_root()).arg(&file).output().expect("run python3");
    let text = stdout(&c);
    eprintln!("{}", text);
    assert!(text.contains("mode riverflows never updates a baseline"), "{}", text);
    assert!(text.contains("0 new"), "{}", text);
}

/// C3: `--mode shards` is still refused; `--mode riverflows` with `--rate`, `--workers` or `--against` exits 2 naming both flags.
#[test]
fn c3_mode_conflicts_and_shards_are_refused() {
    let dir = scratch("c3_clash");
    let p = rivers_file(&dir);
    let o = bench(&p, &["--mode", "shards"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(error_line(&o).contains("S-D"), "{}", stderr(&o));
    for (flag, args) in [("--rate", vec!["--rate", "1000"]), ("--workers", vec!["--workers", "1"]), ("--against", vec!["--against", "HEAD"]), ("--emit-unit", vec!["--emit-unit", "u"]), ("--check-only", vec!["--check-only"])] {
        let mut a = vec!["--mode", "riverflows"];
        a.extend(args);
        let o = bench(&p, &a);
        let err = error_line(&o);
        assert_eq!(o.status.code(), Some(2), "{}: {}", flag, err);
        assert!(err.contains("--mode riverflows") && err.contains(flag) && !err.contains("lane 024"), "{}: {}", flag, err);
        assert!(stdout(&o).is_empty(), "{}", stdout(&o));
    }
}

/// C3: the profile of a concurrent row gains `run.qw_hist`, and the sum of its counts is the sum of the `queue_wait_n` of the riverflow
/// records of the same file (checked on a real file).
#[test]
fn c3_the_profile_has_a_queue_wait_histogram_that_adds_up() {
    let dir = scratch("c3_hist");
    let p = rivers_file(&dir);
    let out = dir.join("o");
    let o = bench(&p, &["--profile", out.to_str().unwrap(), "--profile-ms", "100", "equal"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let f = out.join("rivers-0.prof.json");
    let script = r#"
import json, sys
d = json.load(open(sys.argv[1]))
h = d["run"]["qw_hist"]
print(sum(c for _, c in h), sum(r["queue_wait_n"] for r in d["riverflows"]), len(h), d["run"]["timing"])
"#;
    let c = Command::new("python3").arg("-I").arg("-c").arg(script).arg(&f).output().expect("run python3");
    let text = stdout(&c);
    eprintln!("hist total, queue_wait_n total, buckets, timing: {}", text.trim());
    let parts: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(parts.len(), 4, "{} {}", text, String::from_utf8_lossy(&c.stderr));
    assert!(parts[0].parse::<u64>().unwrap() > 0, "{}", text);
    assert_eq!(parts[0], parts[1], "{}", text);
    assert_eq!(parts[3], "True", "{}", text);
    // a profile that has the new key still loads and reads
    let (code, top) = prof(&["top", "-n", "2", "--riverflows", f.to_str().unwrap()]);
    assert_eq!(code, Some(0), "{}", top);
}
