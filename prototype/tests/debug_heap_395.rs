//! The debug-heap build profile at run time (lane 395, B-487, DECISIONS 103.8, docs/spec/DEBUG_HEAP.md).
//!
//! Programs of tests/alloc_programs/ are emitted with `--debug-heap`, built with `gcc -O0` and the sanitizers, and run. Checked:
//! the warning line at start and nothing else on stdout; the dump of a program with known allocations (live records per site
//! equal the allocation report of the same run); the riverflow number in a record; the dump on SIGUSR1 and on SIGTERM; the
//! refusal of `--debug-heap --profile`; the refusal of a debug-heap binary and C file by tools/unchecked_guard.py; a release
//! emit with no trace of the feature.
//!
//! Generated files go to `scratch/debug_heap_395/` (git-ignored). The wait for the dump file after a signal is a blocking read
//! of an inotify descriptor (no sleep, no polling).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const WARNING: &str = "warning: debug-heap build (per-block records; not for benchmarks)";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn root() -> PathBuf {
    proto().join("..")
}

fn scratch() -> PathBuf {
    let d = root().join("scratch/debug_heap_395");
    fs::create_dir_all(&d).expect("create scratch/debug_heap_395");
    d
}

fn program(name: &str) -> PathBuf {
    proto().join("tests/alloc_programs").join(format!("{name}.cm"))
}

/// Emits `src` with `flags`, writes `<tag>.c`, builds it with gcc (`-O0`; the sanitizers when `san`) and returns both paths.
fn build(src: &Path, tag: &str, flags: &[&str], san: bool) -> (PathBuf, PathBuf) {
    let dir = scratch();
    let c = dir.join(format!("{tag}.c"));
    let emit = Command::new(BIN).arg("--emit-c").args(flags).arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c {:?} failed for {}: {}", flags, src.display(), String::from_utf8_lossy(&emit.stderr));
    let exe = dir.join(tag);
    let mut cc = Command::new("gcc");
    cc.args(["-O0", "-g", "-Wall", "-Werror"]);
    if san {
        cc.args(["-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    }
    let out = cc.arg("-o").arg(&exe).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(out.status.success(), "gcc failed for {}: {}", c.display(), String::from_utf8_lossy(&out.stderr));
    (c, exe)
}

/// One flat JSON line: the value of `key` as text (a string without its quotes, or a number).
fn field(line: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":");
    let at = line.find(&pat)? + pat.len();
    let rest = &line[at..];
    if let Some(s) = rest.strip_prefix('"') {
        return Some(s[..s.find('"')?].to_string());
    }
    let end = rest.find(|c| c == ',' || c == '}').unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

fn num(line: &str, key: &str) -> u64 {
    field(line, key).unwrap_or_else(|| panic!("no {key} in {line}")).parse().unwrap_or_else(|_| panic!("{key} is not a number in {line}"))
}

struct Dump {
    head: String,
    live: Vec<String>,
    freed: Vec<String>,
}

fn parse_dump(text: &str) -> Result<Dump, String> {
    let mut lines = text.lines();
    let head = lines.next().ok_or_else(|| "missing dump header line".to_string())?.to_string();
    if !head.starts_with("{\"schema\":\"caiman-heap-dump/1\"") || !head.ends_with('}') {
        return Err(format!("torn or invalid dump header: {head}"));
    }
    let (mut live, mut freed) = (Vec::new(), Vec::new());
    for l in lines {
        if !l.starts_with('{') || !l.ends_with('}') {
            return Err(format!("torn dump row: {l}"));
        }
        match field(l, "state").as_deref() {
            Some("live") => {
                if !freed.is_empty() {
                    return Err("live rows come before freed rows".to_string());
                }
                live.push(l.to_string());
            }
            Some("freed") => freed.push(l.to_string()),
            other => return Err(format!("torn or unknown state {other:?} in {l}")),
        }
    }
    Ok(Dump { head, live, freed })
}

fn try_read_dump(path: &Path) -> Result<Dump, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse_dump(&text)
}

fn read_dump(path: &Path) -> Dump {
    try_read_dump(path).unwrap_or_else(|e| panic!("{e}"))
}

/// The report's `leaks`: site id -> (live, live_bytes).
fn report_leaks(path: &Path) -> BTreeMap<String, (u64, u64)> {
    let text = fs::read_to_string(path).expect("the allocation report");
    let at = text.find("\"leaks\":[").expect("a leaks list") + "\"leaks\":[".len();
    let end = at + text[at..].find(']').expect("the end of the list");
    let mut m = BTreeMap::new();
    for ent in text[at..end].split('{').skip(1) {
        let e = format!("{{{}", ent);
        m.insert(field(&e, "site").unwrap(), (num(&e, "live"), num(&e, "live_bytes")));
    }
    m
}

fn live_by_site(d: &Dump) -> BTreeMap<String, (u64, u64)> {
    let mut m: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for l in &d.live {
        let e = m.entry(field(l, "site").unwrap()).or_insert((0, 0));
        e.0 += 1;
        e.1 += num(l, "size");
    }
    m
}

// ----- the flag -----

#[test]
fn the_flag_adds_the_define_lines_and_the_mark_to_the_c_text() {
    let out = Command::new(BIN).args(["--emit-c", "--debug-heap"]).arg(program("known")).output().expect("run");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let c = String::from_utf8_lossy(&out.stdout);
    assert!(c.contains("#define RT_ALLOC_PROFILE 1\n"), "the site numbering of the allocation profile");
    assert!(c.contains("#define RT_DEBUG_HEAP 1\n"));
    assert!(c.contains("#define CAIMAN_DEBUG_HEAP_BUILD 1\n"));
    assert!(c.contains("rt_debug_heap_mark"));
    assert!(c.find("#define RT_ALLOC_PROFILE 1").unwrap() < c.find("#define RT_DEBUG_HEAP 1").unwrap(), "RT_DEBUG_HEAP after RT_ALLOC_PROFILE");
}

#[test]
fn the_flag_is_refused_together_with_the_sampler_profile() {
    let out = Command::new(BIN).args(["--emit-c", "--debug-heap", "--profile"]).arg(program("known")).output().expect("run");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("error: --debug-heap and --profile cannot be combined"));
    let out = Command::new(BIN).args(["--emit-c", "--profile", "--debug-heap"]).arg(program("known")).output().expect("run");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_release_emit_and_a_dev_emit_have_no_trace_of_the_feature() {
    let rel = Command::new(BIN).arg("--emit-c").arg(program("known")).output().expect("run");
    let dev = Command::new(BIN).args(["--emit-c", "--alloc-profile"]).arg(program("known")).output().expect("run");
    let rel = String::from_utf8_lossy(&rel.stdout).to_string();
    let dev = String::from_utf8_lossy(&dev.stdout).to_string();
    for needle in ["RT_DEBUG_HEAP", "rt_dh_", "CAIMAN_DEBUG_HEAP_BUILD"] {
        assert!(!rel.contains(needle), "the release text holds {needle}");
    }
    assert!(!dev.contains("CAIMAN_DEBUG_HEAP_BUILD"), "the dev text must not carry the mark the guard refuses");
    assert!(!dev.contains("#define RT_DEBUG_HEAP"), "the dev build does not define the feature");
}

// ----- a run -----

#[test]
fn a_run_prints_one_warning_and_adds_nothing_to_stdout() {
    let src = program("known");
    let (_, exe) = build(&src, "known_dh", &["--debug-heap"], true);
    let (_, rel) = build(&src, "known_rel", &[], false);
    let dump = scratch().join("known.dump.jsonl");
    let _ = fs::remove_file(&dump);
    let out = Command::new(&exe).env("CAIMAN_HEAP_DUMP", &dump).env("CAIMAN_ALLOC_REPORT", scratch().join("known.report.json")).output().expect("run");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let reference = Command::new(&rel).output().expect("run the release build");
    assert!(String::from_utf8_lossy(&out.stdout).lines().any(|l| !l.is_empty()), "the program prints (CAIMAN_TRACE is left at its default, so the comparison is not of two empty outputs)");
    assert_eq!(out.stdout, reference.stdout, "stdout is the release build's");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(err.lines().filter(|l| l.contains("debug-heap")).count(), 1, "one warning line: {err}");
    assert_eq!(err.lines().next(), Some(WARNING));
    assert!(dump.exists(), "the dump is written at exit");
}

#[test]
fn the_dump_of_a_known_program_matches_the_allocation_report_site_by_site() {
    // train T41: known.cm no longer leaks (lane 320 and lane 350 free the int_str text), so the program with blocks live at exit is
    // leak_chan.cm: 200 channels made in a loop and dropped unread, whose blocks a root task releases only at exit (B-473).
    let src = program("leak_chan");
    let (_, exe) = build(&src, "known_dump", &["--debug-heap"], true);
    let dump = scratch().join("known_dump.jsonl");
    let rep = scratch().join("known_dump.report.json");
    let out = Command::new(&exe).env("CAIMAN_HEAP_DUMP", &dump).env("CAIMAN_ALLOC_REPORT", &rep).output().expect("run");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let d = read_dump(&dump);
    assert!(d.head.contains("\"profile\":\"debug-heap\""), "{}", d.head);
    assert!(d.head.contains("\"reason\":\"exit\""), "{}", d.head);
    // leak_chan.cm keeps the channel blocks until exit: 200 live records at one site (n = 200 iterations).
    let leaks = report_leaks(&rep);
    assert_eq!(live_by_site(&d), leaks, "live count and bytes per site equal the report's leaks");
    let kept: Vec<_> = d.live.iter().filter(|l| field(l, "kind").as_deref() == Some("block")).collect();
    assert!(kept.iter().filter(|l| l.contains("\"size\":")).count() >= 100, "the 200 channel blocks are live at exit");
    for l in &d.live {
        assert!(field(l, "addr").unwrap().starts_with("0x"));
        assert_eq!(field(l, "site").unwrap().len(), 16);
        assert!(num(l, "seq") >= 1);
        assert_eq!(field(l, "state").unwrap(), "live");
        assert!(!l.contains("\"fseq\""));
    }
    for l in &d.freed {
        assert!(num(l, "fseq") >= 1);
    }
    assert!(d.freed.len() <= 1024);
    // every site with a live record is a site of the report
    for site in live_by_site(&d).keys() {
        assert!(leaks.contains_key(site));
    }
}

#[test]
fn a_spawned_riverflows_blocks_carry_its_number() {
    let src = program("heap_rivers");
    let (_, exe) = build(&src, "rivers_dh", &["--debug-heap"], true);
    let dump = scratch().join("rivers.jsonl");
    let rep = scratch().join("rivers.report.json");
    let out = Command::new(&exe).env("CAIMAN_HEAP_DUMP", &dump).env("CAIMAN_ALLOC_REPORT", &rep).output().expect("run");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).lines().any(|l| l == "5"), "the program prints 5: {}", String::from_utf8_lossy(&out.stdout));
    let d = read_dump(&dump);
    // the Bytes of 4 bytes that each worker sends into a channel nobody receives from (the channel block stays until exit, B-473), made by riverflows 1 and 2
    let texts: Vec<&String> = d.live.iter().filter(|l| num(l, "size") == 4 && field(l, "kind").as_deref() == Some("block")).collect();
    let mut tasks: Vec<u64> = texts.iter().map(|l| num(l, "task")).collect();
    tasks.sort();
    tasks.dedup();
    assert!(tasks.contains(&1) && tasks.contains(&2), "records of riverflows 1 and 2: {tasks:?}");
    assert!(texts.iter().filter(|l| num(l, "task") == 1).count() == 1 && texts.iter().filter(|l| num(l, "task") == 2).count() == 1);
    assert_eq!(live_by_site(&d), report_leaks(&rep));
}

// ----- signals -----

// Linux only: the dump watch reads an inotify descriptor (a macOS path would use kqueue; docs/SETUP.md section 5).
#[cfg(target_os = "linux")]
mod signals {
use super::*;
use std::io::{BufRead, BufReader};
use std::process::Stdio;


extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const std::os::raw::c_char, mask: u32) -> i32;
    fn read(fd: i32, buf: *mut u8, n: usize) -> isize;
    fn close(fd: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Blocks until a file is moved into `dir` (the dump is written to `.tmp` and renamed), by reading an inotify descriptor.
struct Watch(i32);
impl Watch {
    fn new(dir: &Path) -> Watch {
        let c = std::ffi::CString::new(dir.to_str().unwrap()).unwrap();
        unsafe {
            let fd = inotify_init1(0);
            assert!(fd >= 0, "inotify_init1");
            assert!(inotify_add_watch(fd, c.as_ptr(), 0x80 /* IN_MOVED_TO */) >= 0, "inotify_add_watch");
            Watch(fd)
        }
    }
    /// Blocks until the file `name` is moved into the directory (the allocation report is moved there too; its events are skipped).
    fn wait(&self, name: &str) {
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe { read(self.0, buf.as_mut_ptr(), buf.len()) };
            assert!(n > 0, "inotify read");
            let (mut at, n) = (0usize, n as usize);
            while at + 16 <= n {
                // struct inotify_event { int wd; uint32_t mask, cookie, len; char name[len]; }
                let len = u32::from_ne_bytes(buf[at + 12..at + 16].try_into().unwrap()) as usize;
                let raw = &buf[at + 16..at + 16 + len];
                let got = raw.split(|b| *b == 0).next().unwrap_or(&[]);
                if got == name.as_bytes() {
                    return;
                }
                at += 16 + len;
            }
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe { close(self.0) };
    }
}

/// Sends the signal with `kill(2)` (no fork and no exec between `ready` and the signal: lane 496, B-1793, H1). Returns the status.
fn signal(pid: u32, name: &str) -> i32 {
    let sig = match name {
        "USR1" => 10,
        "TERM" => 15,
        other => panic!("signal {other}"),
    };
    unsafe { kill(pid as i32, sig) }
}

/// The program (tests/alloc_programs/heap_wait.cm) loops for 1500 ms of its own clock, which starts after it was spawned, and
/// frees its three texts only after that. So a dump read that finished before `LIVE_MS` after the spawn was written while the
/// texts were live. A check that fails before that is a real failure; one that fails later cannot be told from a signal that
/// landed late on a loaded host (lane 496, B-1793, H1), and the attempt is void.
const LIVE_MS: u128 = 1400;
const ATTEMPTS: usize = 4;
/// Most SIGUSR1 dumps one attempt asks for (H2: a signal that lands in the middle of an update of the table can miss a record).
const DUMPS: usize = 8;

/// A failed check of one attempt: the milliseconds since the spawn when it failed, and the message.
struct Miss {
    at_ms: u128,
    msg: String,
}

/// Leaves the attempt with a `Miss` when the condition is false. The time is taken after the dump was read.
macro_rules! ensure {
    ($t0:expr, $cond:expr, $($msg:tt)+) => {
        if !$cond {
            return Err(Miss { at_ms: $t0.elapsed().as_millis(), msg: format!($($msg)+) });
        }
    };
}

/// Ends the child on every path out of an attempt, a panic included.
struct Reap(std::process::Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One run of the scenario: spawn, warning, `ready`, SIGUSR1 and its dump, SIGTERM and its dump, exit.
fn signal_attempt(exe: &Path, n: usize) -> Result<(), Miss> {
    let dir = scratch().join("signals").join(format!("a{n}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dump = dir.join("wait.jsonl");
    let watch = Watch::new(&dir);
    let t0 = std::time::Instant::now();
    let mut child = Reap(
        Command::new(exe)
            .arg("wait") // the program waits only when given an argument (117.56)
            .env("CAIMAN_HEAP_DUMP", &dump)
            .env("CAIMAN_ALLOC_REPORT", dir.join("wait.report.json"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn"),
    );
    let pid = child.0.id();
    let mut err = BufReader::new(child.0.stderr.take().unwrap());
    let mut first = String::new();
    err.read_line(&mut first).expect("the warning line");
    ensure!(t0, first.trim_end() == WARNING, "{:?}: the warning is the first line, printed after the handlers are in place", first.trim_end());
    // the program prints `ready` once its three texts exist (the trace lines of the scheduler may come first): then the signals are sent
    let mut out = BufReader::new(child.0.stdout.take().unwrap());
    loop {
        let mut line = String::new();
        let got = out.read_line(&mut line).expect("a stdout line");
        ensure!(t0, got > 0, "the program ended before `ready`");
        if line.trim_end() == "ready" {
            break;
        }
    }
    // H2: the runtime reads its table without a lock from a signal handler (runtime/rt_dheap.h), so a signal that lands in the
    // middle of an update can miss a record; a dump read while the texts are live that lacks them asks again, up to DUMPS dumps
    let mut counts = Vec::new();
    for k in 1..=DUMPS {
        let rc = signal(pid, "USR1");
        ensure!(t0, rc == 0, "kill -USR1 returned {rc}");
        watch.wait("wait.jsonl");
        // a program that ended meanwhile has moved its `exit` dump over the file: the file may be gone only if the test removed it
        ensure!(t0, dump.exists(), "dump {k}: the file is gone after its event");
        let d = match try_read_dump(&dump) {
            Ok(d) => d,
            Err(msg) => {
                counts.push(0);
                let _ = fs::remove_file(&dump);
                ensure!(t0, t0.elapsed().as_millis() < LIVE_MS, "dump {k}: torn dump ({msg}) and the program's time is up");
                continue;
            }
        };
        ensure!(t0, d.head.contains("\"reason\":\"sigusr1\""), "dump {k}: {}", d.head);
        let found = d.live.iter().filter(|l| (17..=19).contains(&num(l, "size"))).count() >= 3;
        counts.push(d.live.iter().filter(|l| (17..=19).contains(&num(l, "size"))).count());
        if found {
            break;
        }
        fs::remove_file(&dump).unwrap();
        ensure!(t0, t0.elapsed().as_millis() < LIVE_MS, "dump {k}: fewer than 3 texts and the program's time is up");
    }
    ensure!(t0, counts.last().is_some_and(|c| *c >= 3), "the three int_str texts are live (1 to 3 bytes of text and the 16-byte header of a counted Str, lane 350): texts of the {} SIGUSR1 dumps {counts:?}", counts.len());
    fs::remove_file(&dump).unwrap();
    let rc = signal(pid, "TERM");
    ensure!(t0, rc == 0, "kill -TERM returned {rc}");
    watch.wait("wait.jsonl");
    ensure!(t0, dump.exists(), "the SIGTERM dump is gone after its event (the program ended and its exit dump was removed by this test)");
    // train T41: an AddressSanitizer build (this one) leaves the process to its safe point after a SIGTERM (lanes 393, 461), and this
    // program has none while it loops, so it runs on to its end and writes the dump again with reason `exit`: read the SIGTERM dump first
    let d = match try_read_dump(&dump) {
        Ok(d) => d,
        Err(msg) => return Err(Miss { at_ms: t0.elapsed().as_millis(), msg: format!("sigterm torn dump: {msg}") }),
    };
    ensure!(t0, d.head.contains("\"reason\":\"sigterm\""), "{}", d.head);
    // from here the checks do not depend on timing: a dump of reason `sigterm` was written by the handler of a live process
    let status = child.0.wait().expect("wait");
    assert_eq!(status.code(), Some(0), "SIGTERM ends the program with status 0");
    let mut rest = String::new();
    let _ = std::io::Read::read_to_string(&mut err, &mut rest);
    assert!(!rest.contains("AddressSanitizer"), "{rest}");
    Ok(())
}

#[test]
fn the_dump_is_written_again_on_sigusr1_and_on_sigterm() {
    let src = program("heap_wait");
    let (_, exe) = build(&src, "wait_dh", &["--debug-heap"], true);
    let _ = fs::remove_dir_all(scratch().join("signals"));
    let mut void = Vec::new();
    for n in 1..=ATTEMPTS {
        match signal_attempt(&exe, n) {
            Ok(()) => return,
            Err(m) if m.at_ms < LIVE_MS => panic!("attempt {n} failed {} ms after the spawn, while the texts were live: {}", m.at_ms, m.msg),
            Err(m) => void.push(format!("attempt {n}: {} ms: {}", m.at_ms, m.msg)),
        }
    }
    panic!("{ATTEMPTS} attempts void, each failed {LIVE_MS} ms or more after the spawn (a loaded host?):\n{}", void.join("\n"));
}

// ----- the refusal -----

} // mod signals

fn guard(path: &Path) -> i32 {
    Command::new("python3").arg(root().join("tools/unchecked_guard.py")).arg(path).output().expect("run the guard").status.code().unwrap_or(-1)
}

#[test]
fn the_guard_refuses_a_debug_heap_binary_and_c_file_and_accepts_the_release_ones() {
    let src = program("known");
    let (c_dh, exe_dh) = build(&src, "guard_dh", &["--debug-heap"], false);
    let (c_rel, exe_rel) = build(&src, "guard_rel", &[], false);
    let (c_dev, exe_dev) = build(&src, "guard_dev", &["--alloc-profile"], false);
    assert_eq!(guard(&c_dh), 1, "debug-heap C refused");
    assert_eq!(guard(&exe_dh), 1, "debug-heap binary refused");
    assert_eq!(guard(&c_rel), 0);
    assert_eq!(guard(&exe_rel), 0);
    assert_eq!(guard(&c_dev), 0, "a dev (allocation profile) build is not refused as a debug-heap one");
    assert_eq!(guard(&exe_dev), 0);
    let msg = Command::new("python3")
        .arg("-c")
        .arg(format!("import sys; sys.path.insert(0, {:?}); import unchecked_guard as g; g.refuse({:?})", root().join("tools"), exe_dh))
        .output()
        .expect("python");
    assert!(!msg.status.success());
    assert!(String::from_utf8_lossy(&msg.stderr).to_lowercase().contains("debug-heap"), "the message names the profile: {}", String::from_utf8_lossy(&msg.stderr));
    let sh = Command::new("bash").arg(root().join("tools/test_unchecked_guard.sh")).current_dir(root()).env("CAIMAN_PROTO", BIN).output().expect("run test_unchecked_guard.sh");
    let text = String::from_utf8_lossy(&sh.stdout).to_string();
    assert!(sh.status.success(), "{text}{}", String::from_utf8_lossy(&sh.stderr));
    assert!(text.contains("ok   debug-heap C refused") && text.contains("ok   debug-heap binary refused"), "{text}");
}

#[test]
fn torn_signal_dump_row_does_not_panic_and_is_retryable() {
    let hdr = "{\"schema\":\"caiman-heap-dump/1\",\"reason\":\"sigusr1\"}";
    let ok_row = "{\"state\":\"live\",\"size\":18,\"site\":\"s1\"}";
    assert!(parse_dump("").is_err(), "empty dump is Err, not panic");
    assert!(parse_dump("{\"schema\":\"caiman-heap-dump/1\"").is_err(), "truncated header is Err, not panic");
    assert!(parse_dump(&format!("{hdr}\n{ok_row}\n{{\"state\":\"live\",\"size\":17")).is_err(), "torn row mid-JSON is Err, not panic");
    assert!(parse_dump(&format!("{hdr}\n{{\"state\":\"li")).is_err(), "torn state field is Err, not panic");
    assert!(parse_dump(&format!("{hdr}\n{{\"state\":\"unknown\"}}")).is_err(), "corrupt state value is Err, not panic");
    let valid = parse_dump(&format!("{hdr}\n{ok_row}\n")).expect("valid dump parses");
    assert_eq!(valid.live.len(), 1);
    let p = scratch().join("torn_unit.jsonl");
    fs::write(&p, format!("{hdr}\n{ok_row}\n{{\"state\":\"live\"")).unwrap();
    assert!(try_read_dump(&p).is_err(), "try_read_dump returns Err on torn file without panicking");
    let _ = fs::remove_file(&p);
}
