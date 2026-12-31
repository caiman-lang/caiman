//! Lane 403 (B-901, B-1153): a profile can be read from a running program, and a sample with no running riverflow has its own key.
//!
//! C1 (`c1_*`): SIGUSR1 (runtime/rt_main.h `rt_on_usr1`) writes a snapshot of a `--profile` build: the whole file under a temporary
//!    name, renamed over the profile path, with the timers still running. A reader never sees a partial file.
//! C2 (`c2_*`): the `t` field of a cpu, wall or heap sample is -2 when no riverflow was running (the scheduler between runs, the idle
//!    sample, an allocation before the first run) and -1 only for a riverflow numbered 8192 or more.
//! C3 (`c3_*`): `python3 tools/prof.py live PID` sends SIGUSR1, waits for the new file and prints a table from it.
//!
//! Builds and runs go to `scratch/prof_live/` at the repository root (git-ignored). A test sends SIGUSR1 or SIGTERM only to a pid it
//! started, after it has read SigCgt and seen the handler installed (the default action of SIGUSR1 ends a process). The profile is read
//! with python3 (standard library), as the other profile tests do.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}
/// Steps of slot_reuse.cm per riverflow: about 4 s each on the laptop (alpha, then beta), so the run is still going when the checks end.
const LONG: &str = "1000000000";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch(test: &str) -> PathBuf {
    let dir = root().join("scratch/prof_live").join(test);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the scratch directory");
    dir
}

fn prof_py() -> PathBuf {
    root().join("tools/prof.py")
}

static BUILDS: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

/// The `--profile` build of tests/profile/<name>.cm, built once per test binary.
fn build(name: &str) -> PathBuf {
    build_with(name, &[])
}

/// The same build with extra gcc flags (a `-D` of a test-only macro), built once per test binary for each flag list.
fn build_with(name: &str, flags: &[&str]) -> PathBuf {
    let key = format!("{}|{}", name, flags.join(" "));
    let mut g = BUILDS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, p)) = g.iter().find(|(n, _)| *n == key) {
        return p.clone();
    }
    let dir = root().join("scratch/prof_live/_build");
    fs::create_dir_all(&dir).expect("create the build directory");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profile").join(format!("{}.cm", name));
    let tag = if flags.is_empty() {
        name.to_string()
    } else {
        let slug: String = flags.join("_").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        format!("{}_{}", name, slug)
    };
    let (c, bin) = (dir.join(format!("{}.c", tag)), dir.join(&tag));
    let emit = Command::new(BIN)
        .args(["--emit-c", "--profile"])
        .arg(&src)
        .arg("-o")
        .arg(&c)
        .env_remove("CAIMAN_PROFILE")
        .env_remove("CAIMAN_ALLOC")
        .output()
        .expect("run --emit-c --profile");
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O2", "-g", "-fno-omit-frame-pointer", "-Wall", "-Werror", "-pthread", "-Wno-unused-function", "-Wno-unused-variable"])
        .args(flags)
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    g.push((key, bin.clone()));
    bin
}

/// A child process that is killed when the guard drops (a test that fails must not leave a spinning program behind).
struct Run {
    child: Child,
}

impl Run {
    fn start(bin: &Path, args: &[&str], envs: &[(&str, &str)], out: &Path) -> Run {
        let mut cmd = Command::new(bin);
        cmd.args(args).env("CAIMAN_PROF_OUT", out).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let child = cmd.spawn().expect("run the profile build");
        Run { child }
    }
    fn pid(&self) -> u32 {
        self.child.id()
    }
    /// Waits until the program has installed its SIGUSR1 handler (rt_init_process, before main).
    fn ready(&self) {
        let pid = self.pid();
        wait_until("the handler of SIGUSR1", || catches(pid, 10));
    }
    /// Sends the signal to the child this test started (kill(2) directly: a `kill` process per signal is slow and jittery on a loaded host,
    /// and two signals sent before the handler runs merge into one).
    fn signal(&self, name: &str) {
        let sig = match name {
            "USR1" => 10,
            "TERM" => 15,
            _ => panic!("signal {}", name),
        };
        assert!(self.child.id() > 1, "refusing to signal pid {}", self.child.id());
        assert_eq!(unsafe { kill(self.child.id() as i32, sig) }, 0);
    }
    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
    /// SIGTERM, then the exit status within 10 s.
    fn term(&mut self) -> std::process::ExitStatus {
        self.signal("TERM");
        let start = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "the program did not end after SIGTERM");
            sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// True when the process has installed a handler for signal `sig` (the SigCgt mask of /proc/PID/status).
fn catches(pid: u32, sig: u32) -> bool {
    let text = fs::read_to_string(format!("/proc/{}/status", pid)).unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix("SigCgt:"))
        .and_then(|h| u64::from_str_radix(h.trim(), 16).ok())
        .map_or(false, |m| m & (1u64 << (sig - 1)) != 0)
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {}", what);
        sleep(Duration::from_millis(10));
    }
}

/// Identity of the file as a reader sees it: changes with every rename over it and with every in-place write.
fn stamp(p: &Path) -> Option<(std::time::SystemTime, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).ok().map(|m| (m.modified().unwrap(), m.len(), m.ino()))
}

/// SIGUSR1, then waits until the profile file is a different file (or was written again).
fn snapshot(run: &Run, out: &Path) {
    let before = stamp(out);
    run.signal("USR1");
    wait_until("a new profile file", || stamp(out).is_some() && stamp(out) != before);
}

const SUMMARY: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
r = d['run']
def b(v): return 'none' if v is None else str(v).lower()
print('snapshots=' + b(r.get('snapshots')))
print('final=' + b(r.get('final')))
print('atomic=' + b(r.get('atomic')))
print('lost=' + b(r.get('snapshot_lost_ticks')))
print('cpu_samples=' + str(r['cpu_samples']))
print('modes=' + ','.join(r['modes']))
for rf in d['riverflows']:
    if rf['name'] == 'alpha':
        print('alpha_run=' + str(rf['run_ns_total']))
"#;

/// The run keys of one profile file, as name -> text.
fn summary(profile: &Path) -> HashMap<String, String> {
    let r = Command::new("python3").args(["-I", "-c", SUMMARY]).arg(profile).output().expect("run python3");
    assert!(r.status.success(), "the profile does not parse: {}\n{}", String::from_utf8_lossy(&r.stderr), profile.display());
    String::from_utf8_lossy(&r.stdout)
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

fn num(s: &HashMap<String, String>, k: &str) -> u64 {
    s.get(k).unwrap_or_else(|| panic!("no {} in {:?}", k, s)).parse().unwrap_or_else(|_| panic!("{} is not a number in {:?}", k, s))
}

/// Runs a python3 check (standard library, isolated mode) on a profile and returns its stdout.
fn check(script: &str, profile: &Path) -> String {
    let r = Command::new("python3").args(["-I", "-c", script]).arg(profile).output().expect("run python3");
    assert!(r.status.success(), "profile check failed: {}\n{}", String::from_utf8_lossy(&r.stderr), String::from_utf8_lossy(&r.stdout));
    String::from_utf8_lossy(&r.stdout).to_string()
}

fn leftovers(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".tmp")).collect();
    v.sort();
    v
}

// ---------------------------------------------------------------------------------------------------------------- C1

/// Two snapshots of a program that spins for seconds: the sampler is still running after the first, the second has more samples and a
/// longer open run, and SIGTERM ends the program (status 0) with a final file and no temporary file left.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c1_snapshots_keep_the_sampler_running_and_the_open_run_grows() {
    let dir = scratch("c1_two");
    let out = dir.join("p.json");
    let mut run = Run::start(&build("slot_reuse"), &[LONG], &[("CAIMAN_PROF", "cpu"), ("CAIMAN_PROF_HZ", "1000"), ("CAIMAN_PROF_TIMING", "1")], &out);
    run.ready();
    sleep(Duration::from_millis(1000));
    snapshot(&run, &out);
    let s1 = summary(&out);
    assert_eq!(s1["snapshots"], "1", "{:?}", s1);
    assert_eq!(s1["final"], "false", "{:?}", s1);
    assert_eq!(s1["atomic"], "true", "{:?}", s1);
    assert!(num(&s1, "cpu_samples") > 20, "{:?}", s1);
    assert!(run.running(), "the program must still be running after the first snapshot");
    sleep(Duration::from_millis(2000));
    snapshot(&run, &out);
    let s2 = summary(&out);
    assert_eq!(s2["snapshots"], "2", "{:?}", s2);
    assert!(num(&s2, "cpu_samples") >= num(&s1, "cpu_samples") + 20, "the sampler stopped after the first snapshot: {:?} then {:?}", s1, s2);
    assert!(num(&s2, "alpha_run") > num(&s1, "alpha_run"), "the open run is not charged into the snapshot: {:?} then {:?}", s1, s2);
    assert!(run.running(), "the program must still be running after the second snapshot");
    let st = run.term();
    assert!(st.success(), "SIGTERM must end the program with status 0: {:?}", st);
    let f = summary(&out);
    assert_eq!(f["final"], "true", "{:?}", f);
    assert!(num(&f, "snapshots") >= 2, "{:?}", f);
    assert!(num(&f, "cpu_samples") >= num(&s2, "cpu_samples"), "{:?}", f);
    assert!(leftovers(&dir).is_empty(), "a temporary file is left: {:?}", leftovers(&dir));
}

/// Lane 474 (B-1663): SIGTERM that lands while a snapshot is being written still gives a final file. The build holds every snapshot write
/// open for 400 ms between the open of `<path>.tmp` and the rename (`-DRT_SM_TEST_WRITE_DELAY_MS`, a test-only macro), so the test does not
/// depend on host load: it sends SIGUSR1, waits until the temporary file exists, and sends SIGTERM inside the write.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c1_sigterm_during_a_snapshot_write_still_writes_the_final_profile() {
    let dir = scratch("c1_term_in_write");
    let out = dir.join("p.json");
    let bin = build_with("slot_reuse", &["-DRT_SM_TEST_WRITE_DELAY_MS=400"]);
    let tmp = dir.join("p.json.tmp");
    let mut run = Run::start(&bin, &[LONG], &[("CAIMAN_PROF", "cpu"), ("CAIMAN_PROF_HZ", "1000"), ("CAIMAN_PROF_TIMING", "1")], &out);
    run.ready();
    sleep(Duration::from_millis(500));
    snapshot(&run, &out); // one whole snapshot first: the file the dropped final write leaves behind
    assert_eq!(summary(&out)["final"], "false");
    run.signal("USR1");
    wait_until("the temporary file of the second snapshot", || tmp.exists());
    let st = run.term();
    assert!(st.success(), "SIGTERM must end the program with status 0: {:?}", st);
    let f = summary(&out);
    assert_eq!(f["final"], "true", "the final profile was dropped: {:?}", f);
    assert!(num(&f, "cpu_samples") > 0, "{:?}", f);
    assert!(leftovers(&dir).is_empty(), "a temporary file is left: {:?}", leftovers(&dir));
}

/// B-1703: SIGTERM that lands during the FINAL `rt_exit` profile write (`-DRT_ALLOC_TEST_FINAL_WRITE_DELAY_MS=800`) leaves
/// the profile file complete (or absent if signalled before open), never torn or partially written.
#[test]
fn c1_sigterm_during_final_rt_exit_write_is_never_torn() {
    let dir = scratch("c1_term_in_final");
    let out = dir.join("p.json");
    let bin = build_with("many_riverflows", &["-DRT_ALLOC_TEST_FINAL_WRITE_DELAY_MS=800"]);
    let mut run = Run::start(&bin, &["50"], &[("CAIMAN_PROF", "heap"), ("CAIMAN_PROF_HEAP_RATE", "1")], &out);
    let start = Instant::now();
    while !out.exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for final profile open");
        sleep(Duration::from_millis(2));
    }
    assert!(run.running(), "process exited before SIGTERM could land during the final rt_exit profile write");
    assert_eq!(
        fs::read(&out).unwrap_or_default().len(),
        0,
        "final write already completed before SIGTERM landed (hook inactive)"
    );
    let st = run.term();
    assert!(st.success(), "SIGTERM during final write failed: {:?}", st);
    if out.exists() {
        let f = summary(&out);
        assert_eq!(f["final"], "true", "final profile missing final=true: {:?}", f);
        assert!(f["modes"].contains("heap"), "{:?}", f);
    }
    assert!(leftovers(&dir).is_empty(), "a temporary file is left: {:?}", leftovers(&dir));
}

/// 50 snapshots at least 20 ms apart while a reader opens the file every 5 ms: every file it reads parses, `top` reads each distinct snapshot,
/// and the snapshot count never goes down.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c1_a_reader_never_sees_a_partial_file() {
    let dir = scratch("c1_reader");
    let out = dir.join("p.json");
    let mut run = Run::start(&build("slot_reuse"), &[LONG], &[("CAIMAN_PROF", "cpu,wall"), ("CAIMAN_PROF_HZ", "1000"), ("CAIMAN_PROF_TIMING", "1")], &out);
    run.ready();
    sleep(Duration::from_millis(300));
    let stop = Arc::new(AtomicBool::new(false));
    let reads: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let (stop, reads, out) = (stop.clone(), reads.clone(), out.clone());
        std::thread::spawn(move || {
            let mut last: Vec<u8> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                if let Ok(b) = fs::read(&out) {
                    if b != last {
                        reads.lock().unwrap().push(b.clone());
                        last = b;
                    }
                }
                sleep(Duration::from_millis(5));
            }
        })
    };
    for _ in 0..50 {
        // Two SIGUSR1 sent before the program runs its handler merge into one (the program shares a loaded host with the other tests),
        // so each is sent once the file of the previous one is there: 50 requests, 50 snapshots, 20 ms apart at least.
        snapshot(&run, &out);
        sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::Relaxed);
    reader.join().unwrap();
    let reads = reads.lock().unwrap();
    assert!(!reads.is_empty(), "the reader saw no file");
    let mut files = Vec::new();
    for (i, b) in reads.iter().enumerate() {
        let f = dir.join(format!("read{:04}.json", i));
        fs::write(&f, b).unwrap();
        files.push(f);
    }
    // Every read parses and the count never decreases; `top` reads the first file of each snapshot number.
    let script = "import json, sys\nlast = -1\nseen = []\nfor f in sys.argv[1:]:\n    d = json.load(open(f))\n    n = d['run']['snapshots']\n    assert n >= last, (f, n, last)\n    if n != last: seen.append(f)\n    last = n\nprint(last)\nprint('\\n'.join(seen))\n";
    let r = Command::new("python3").args(["-I", "-c", script]).args(&files).output().expect("run python3");
    assert!(r.status.success(), "a file the reader saw does not parse, or the count went down: {}", String::from_utf8_lossy(&r.stderr));
    let text = String::from_utf8_lossy(&r.stdout).to_string();
    let mut lines = text.lines();
    let last: u64 = lines.next().unwrap().parse().unwrap();
    assert!(last >= 40, "the last file the reader saw is snapshot {} of 50", last);
    for f in lines {
        let t = Command::new("python3").args(["-I"]).arg(prof_py()).args(["top", "-n", "3"]).arg(f).output().expect("run prof.py top");
        assert!(t.status.success(), "prof.py top failed on {}: {}", f, String::from_utf8_lossy(&t.stderr));
    }
    let st = run.term();
    assert!(st.success(), "{:?}", st);
    let f = summary(&out);
    assert_eq!(f["final"], "true", "{:?}", f);
    assert!(num(&f, "snapshots") >= last, "{:?}", f);
    assert!(leftovers(&dir).is_empty(), "a temporary file is left: {:?}", leftovers(&dir));
}

// ---------------------------------------------------------------------------------------------------------------- C2

/// Runs a profile build to its end and returns the profile.
fn run_to_end(prog: &str, args: &[&str], envs: &[(&str, &str)], out: &Path) {
    let mut run = Run::start(&build(prog), args, envs, out);
    let start = Instant::now();
    loop {
        if let Some(st) = run.child.try_wait().unwrap() {
            assert!(st.success(), "{} ended with {:?}", prog, st);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{} did not end", prog);
        sleep(Duration::from_millis(10));
    }
}

const KEYS: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
fn = {f['id']: f['name'] for f in d['functions']}
def leaf(s): return fn[s['s'][-1]] if s['s'] else ''
def out(*a): print('\t'.join(str(x) for x in a))
for kind in ('cpu', 'wall'):
    for s in d[kind]:
        out(kind, s['t'], s['n'], leaf(s), len(s['s']), ' '.join(fn[i] for i in s['s']))
for s in d['heap']['samples']:
    out('heap', s['t'], 1, leaf(s), len(s['s']), ' '.join(fn[i] for i in s['s']))
for r in d['riverflows']:
    out('row', r['id'], 1, r['name'], 0, '')
"#;

/// (kind, t, count, leaf, logical stack length, the stack's names) for every sample of a profile.
fn keys(profile: &Path) -> Vec<(String, i64, u64, String, usize, String)> {
    check(KEYS, profile)
        .lines()
        .map(|l| {
            let w: Vec<&str> = l.split('\t').collect();
            assert!(w.len() == 6, "{:?}", l);
            (w[0].to_string(), w[1].parse().unwrap(), w[2].parse().unwrap(), w[3].to_string(), w[4].parse().unwrap(), w[5].to_string())
        })
        .collect()
}

/// An allocation before the first riverflow runs (rt_main allocates the main task and its frame first) has key -2, an empty logical
/// stack, and no sample has -1.
#[test]
fn c2_heap_sample_before_the_first_run_has_key_minus_2() {
    let dir = scratch("c2_heap");
    let out = dir.join("p.json");
    run_to_end("slot_reuse", &[], &[("CAIMAN_PROF", "heap"), ("CAIMAN_PROF_HEAP_RATE", "1")], &out);
    let k = keys(&out);
    let heap: Vec<_> = k.iter().filter(|x| x.0 == "heap").collect();
    assert!(heap.iter().any(|x| x.1 == -2 && x.4 == 0), "no heap sample with key -2 and an empty logical stack: {:?}", heap);
    assert!(heap.iter().all(|x| x.1 != -1), "a heap sample has key -1 in a run with fewer than 8192 riverflows: {:?}", heap);
}

/// stdin_wait.cm under the wall profiler: main waits in stdin_read (key 0, `(blocked: fd read)`) while the scheduler is idle (key -2).
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c2_wall_idle_sample_has_key_minus_2_and_main_keeps_0() {
    let dir = scratch("c2_wall");
    let out = dir.join("p.json");
    let bin = build("stdin_wait");
    let mut child = Command::new(&bin)
        .env("CAIMAN_PROF", "wall")
        .env("CAIMAN_PROF_HZ", "200")
        .env("CAIMAN_PROF_OUT", &out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("run stdin_wait");
    sleep(Duration::from_millis(700));
    drop(child.stdin.take()); // end of input ends the program, which writes the profile
    assert!(child.wait().unwrap().success());
    let k = keys(&out);
    let wall: Vec<_> = k.iter().filter(|x| x.0 == "wall").collect();
    assert!(wall.iter().any(|x| x.1 == -2 && x.3.starts_with("(idle")), "no idle wall sample with key -2: {:?}", wall);
    assert!(wall.iter().any(|x| x.1 == 0 && x.3 == "(blocked: fd read)"), "no blocked sample of main with key 0: {:?}", wall);
    assert!(wall.iter().all(|x| x.1 != -1), "a wall sample has key -1: {:?}", wall);
}

/// A run of 8000 spawn and join steps (fewer than 8192 riverflows) with both timers at 1 kHz: no tick has key -1, and a tick with key -2
/// (no running riverflow: rare for the cpu timer, whose ticks mostly fall inside a run) has an empty logical stack. The wall and heap
/// tests above force the cases; this one pins the cpu path of `rt_sm_tick`, which shares them.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c2_ticks_of_a_small_run_never_have_key_minus_1() {
    let dir = scratch("c2_cpu");
    let out = dir.join("p.json");
    run_to_end("many_riverflows", &["8000"], &[("CAIMAN_PROF", "cpu,wall"), ("CAIMAN_PROF_HZ", "1000")], &out);
    let k = keys(&out);
    assert!(k.iter().any(|x| x.0 == "wall"), "the run has no wall samples: {:?}", k);
    assert!(k.iter().all(|x| x.0 == "row" || x.1 != -1), "a tick has key -1 in a run of 8000 riverflows: {:?}", k);
    assert!(k.iter().filter(|x| x.0 != "row" && x.1 == -2).all(|x| x.4 == 0 || x.3.starts_with("(idle")), "{:?}", k);
}

/// 8300 riverflows: the last 50 (numbers 8251 to 8300) allocate 64 KiB, so a heap sample has key -1 inside `step` or `big`, the shared
/// row -1 is still in the riverflow table, and the small default run has no -1 at all.
#[test]
fn c2_riverflows_past_the_table_keep_key_minus_1() {
    let dir = scratch("c2_many");
    let out = dir.join("p.json");
    // Rate 16384: the 64 KiB blocks are always sampled, the small frames of 8300 riverflows rarely (at rate 1 each riverflow
    // would take a table entry of its own and the table would be full before the late ones).
    run_to_end("many_riverflows", &["8300"], &[("CAIMAN_PROF", "heap,cpu"), ("CAIMAN_PROF_HEAP_RATE", "16384"), ("CAIMAN_PROF_HZ", "10000")], &out);
    let k = keys(&out);
    let late: Vec<_> = k.iter().filter(|x| x.0 == "heap" && x.1 == -1).collect();
    assert!(!late.is_empty(), "no heap sample with key -1 in a run of 8300 riverflows");
    assert!(late.iter().all(|x| x.5.contains("many_riverflows.step") || x.5.contains("many_riverflows.big")), "{:?}", late);
    assert!(k.iter().any(|x| x.0 == "row" && x.1 == -1), "the shared riverflow row -1 is gone");
    let small = scratch("c2_small").join("p.json");
    run_to_end("many_riverflows", &[], &[("CAIMAN_PROF", "heap,cpu,wall"), ("CAIMAN_PROF_HEAP_RATE", "1"), ("CAIMAN_PROF_HZ", "10000")], &small);
    let k = keys(&small);
    assert!(k.iter().all(|x| x.0 == "row" || x.1 != -1), "a sample has key -1 in the default run of 20 riverflows: {:?}", k);
}

// ---------------------------------------------------------------------------------------------------------------- C3

/// `prof.py live PID ...`: (exit code, stdout, stderr).
fn live(args: &[&str]) -> (i32, String, String) {
    let r = Command::new("python3").args(["-I"]).arg(prof_py()).arg("live").args(args).output().expect("run prof.py live");
    (r.status.code().unwrap_or(-1), String::from_utf8_lossy(&r.stdout).to_string(), String::from_utf8_lossy(&r.stderr).to_string())
}

/// `live` asks a running program for a snapshot and prints the table of it: one snapshot more each time, the wall table with --wall.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c3_live_asks_for_a_snapshot_and_prints_a_table() {
    let dir = scratch("c3_live");
    let out = dir.join("p.json");
    let mut run = Run::start(&build("slot_reuse"), &[LONG], &[("CAIMAN_PROF", "cpu,wall"), ("CAIMAN_PROF_HZ", "1000"), ("CAIMAN_PROF_TIMING", "1")], &out);
    run.ready();
    sleep(Duration::from_millis(500));
    let pid = run.pid().to_string();
    let o = out.to_str().unwrap();
    let t = Instant::now();
    let (code, so, se) = live(&[&pid, "--file", o, "--timeout", "10"]);
    assert_eq!(code, 0, "{}{}", so, se);
    assert!(t.elapsed() < Duration::from_secs(10), "live took {:?}", t.elapsed());
    let head = so.lines().next().unwrap_or("");
    assert!(head.contains("slot_reuse") && head.contains("cpu"), "the header names the program and the sample type: {}", so);
    assert_eq!(summary(&out)["snapshots"], "1");
    let (code, so, se) = live(&[&pid, "--file", o, "--timeout", "10"]);
    assert_eq!(code, 0, "{}{}", so, se);
    assert_eq!(summary(&out)["snapshots"], "2", "run twice it goes up by 2");
    let (code, so, se) = live(&[&pid, "--file", o, "--timeout", "10", "--wall", "-n", "5"]);
    assert_eq!(code, 0, "{}{}", so, se);
    let head = so.lines().next().unwrap_or("");
    assert!(head.contains("wall"), "--wall prints the wall table: {}", so);
    assert_eq!(summary(&out)["snapshots"], "3");
    assert!(run.running(), "the program must still be running");
}

/// Without --file the path comes from CAIMAN_PROF_OUT in /proc/PID/environ.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c3_live_finds_the_path_in_the_environment_of_the_program() {
    let dir = scratch("c3_env");
    let out = dir.join("env.prof.json");
    let mut run = Run::start(&build("slot_reuse"), &[LONG], &[("CAIMAN_PROF", "cpu"), ("CAIMAN_PROF_HZ", "1000")], &out);
    run.ready();
    sleep(Duration::from_millis(300));
    let (code, so, se) = live(&[&run.pid().to_string(), "--timeout", "10"]);
    assert_eq!(code, 0, "{}{}", so, se);
    assert_eq!(summary(&out)["snapshots"], "1");
    assert!(run.running());
}

/// A process that does not catch SIGUSR1 is never sent the signal (its default action ends it); PID 1, 0 and a PID that does not exist
/// are refused, and nothing is sent.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler timers and /proc/SIGUSR1 live snapshots are Linux only (runtime/os/macos/sys.h has no sampling timers)")]
fn c3_live_refuses_what_is_not_a_profile_build() {
    let mut sleeper = Command::new("sleep").arg("30").stdin(Stdio::null()).spawn().expect("run sleep");
    let pid = sleeper.id();
    assert!(!catches(pid, 10));
    let (code, so, se) = live(&[&pid.to_string(), "--timeout", "2"]);
    assert_eq!(code, 1, "{}{}", so, se);
    assert!(se.contains("does not catch SIGUSR1"), "{}", se);
    assert!(sleeper.try_wait().unwrap().is_none(), "sleep must still be alive: it was sent SIGUSR1");
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    for bad in ["1", "0", "-5"] {
        let (code, so, se) = live(&[bad, "--timeout", "2"]);
        assert_eq!(code, 1, "pid {}: {}{}", bad, so, se);
    }
    // A pid that existed a moment ago and does not now.
    let mut gone = Command::new("true").spawn().expect("run true");
    let gpid = gone.id();
    gone.wait().unwrap();
    assert!(!Path::new(&format!("/proc/{}", gpid)).exists());
    let (code, so, se) = live(&[&gpid.to_string(), "--timeout", "2"]);
    assert_eq!(code, 1, "{}{}", so, se);
}
