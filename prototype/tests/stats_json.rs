//! Lane 209 check C1 (docs/spec/STATS_JSON.md): on three fixtures, the `caiman-stats/1` record that
//! `--run-c --stats-json PATH` makes the program write holds every value of the stats line printed in the same run with
//! `CAIMAN_STATS=1`, under the same names, and the line keeps its 30 keys in their order. Also checked: the counters
//! move without `CAIMAN_STATS` (S1: the record of a run without it equals the record of a run with it, and no line is
//! printed), and SIGTERM writes the record (the broker fixture).
//!
//! Fixtures: `tests/stats_json/file_rw.cm` (file read and write), `tests/stats_json/channels.cm` (channels between
//! spawned riverflows) and `broker/broker.cm` driven by `bench/loadgen2` with Produce requests of 100 records (built if
//! missing; the broker test prints a SKIP line and passes when it cannot be built). Each fixture is copied under a
//! `l209_` name; each `--run-c` build writes to `scratch/run_c/<pid>/` under the cwd, its own folder; builds run one at a time (one lock). Files go to
//! `scratch/stats_json/` (git-ignored). The broker runs in its own process group, killed when the test ends, pass or fail.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// The keys of the stats line, in order (docs/spec/STATS_JSON.md section 2).
const KEYS: [&str; 34] = [
    "allocs", "frees", "live", "bytes_new", "peak_live_bytes", "bytes_copied", "bytes_zeroed", "bytes_copied_user", "dispatches",
    "scan_fallbacks", "frames_spawn", "frames_call", "alloc_block", "alloc_bytes", "alloc_bytescap", "alloc_grow", "alloc_frame",
    "sys_read", "sys_write", "sys_pread", "sys_fsync", "sys_poll", "sys_accept", "sys_open", "sys_close", "sys_other", "chans_freed",
    "task_cap", "chan_cap", "dead_cap", "steps", "frames_alloc", "frames_pooled", "frames_inline",
];

static BUILD: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    common::private_dir(&repo().join("scratch"), "stats_json")
}

/// The fixture copied to `scratch/stats_json/l209_<name>.cm`.
fn fixture(src: &Path, name: &str) -> PathBuf {
    let dst = scratch().join(format!("l209_{}.cm", name));
    fs::copy(src, &dst).expect("copy the fixture");
    dst
}

/// The `name=value` pairs of the stats line in `stderr`.
fn line_of(stderr: &str) -> Vec<(String, u64)> {
    let line = stderr.lines().rev().find(|l| l.starts_with("stats: ")).unwrap_or_else(|| panic!("no stats line in: {}", stderr));
    line["stats: ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad pair {:?} in {}", kv, line));
            (k.to_string(), v.parse().unwrap_or_else(|_| panic!("bad value {:?} in {}", kv, line)))
        })
        .collect()
}

/// The keys and raw values of a record (one flat JSON object on one line, then a newline).
fn record_of(path: &Path) -> Vec<(String, String)> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("no record at {}: {}", path.display(), e));
    assert!(text.ends_with("}\n") && text.starts_with('{') && text.matches('\n').count() == 1, "not one object on one line: {:?}", text);
    text[1..text.len() - 2]
        .split(',')
        .map(|kv| {
            let (k, v) = kv.split_once(':').unwrap_or_else(|| panic!("bad member {:?}", kv));
            assert!(k.starts_with('"') && k.ends_with('"'), "bad key {:?}", k);
            (k[1..k.len() - 1].to_string(), v.to_string())
        })
        .collect()
}

/// The record has the schema, shard 0, the 30 values of the line under the same names and in order, then user_ns and
/// sys_ns; the line has the 30 keys in order.
fn assert_record_equals_line(rec: &[(String, String)], line: &[(String, u64)]) {
    let line_keys: Vec<&str> = line.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(line_keys, KEYS.to_vec(), "the stats line's keys or their order changed");
    let mut want: Vec<&str> = vec!["schema", "shard"];
    want.extend(KEYS.iter());
    want.extend(["user_ns", "sys_ns"].iter());
    let rec_keys: Vec<&str> = rec.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(rec_keys, want, "the record's keys");
    assert_eq!(rec[0].1, "\"caiman-stats/1\"");
    assert_eq!(rec[1].1, "0");
    for (i, (k, v)) in line.iter().enumerate() {
        assert_eq!(rec[2 + i].1, v.to_string(), "record {} differs from the line", k);
    }
    for (k, v) in &rec[29..] {
        assert!(v.parse::<u64>().is_ok(), "{} is not a count: {}", k, v);
    }
}

fn value(rec: &[(String, String)], key: &str) -> u64 {
    rec.iter().find(|(k, _)| k == key).map(|(_, v)| v.parse().expect("a count")).unwrap_or_else(|| panic!("no {} in the record", key))
}

/// `caiman-proto --run-c --stats-json json fixture args` with trace off, `CAIMAN_STATS=1` when `stats`.
fn run_c(fixture: &Path, json: &Path, stats: bool, args: &[&str]) -> Output {
    let _g = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = fs::remove_file(json);
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c").arg("--stats-json").arg(json).arg(fixture).args(args).env("CAIMAN_TRACE", "off").env_remove("CAIMAN_STATS_JSON");
    if stats {
        cmd.env("CAIMAN_STATS", "1");
    } else {
        cmd.env_remove("CAIMAN_STATS");
    }
    let out = common::output_within(&mut cmd, common::scaled(120), "caiman-proto --run-c").expect("run caiman-proto --run-c");
    assert!(out.status.success(), "the fixture failed: {}", String::from_utf8_lossy(&out.stderr));
    out
}

#[test]
fn file_read_and_write_record_equals_the_line() {
    let f = fixture(&repo().join("prototype/tests/stats_json/file_rw.cm"), "file_rw");
    let json = scratch().join("file_rw.json");
    let data = scratch().join("file_rw.dat");
    let out = run_c(&f, &json, true, &[data.to_str().unwrap()]);
    let rec = record_of(&json);
    assert_record_equals_line(&rec, &line_of(&String::from_utf8_lossy(&out.stderr)));
    // the program's own calls: 200 appends, 64 reads, one sync, two opens and closes, one size (fstat).
    for (k, n) in [("sys_write", 200), ("sys_pread", 64), ("sys_fsync", 1), ("sys_open", 2), ("sys_close", 2), ("sys_other", 1), ("bytes_copied", 12800)] {
        assert_eq!(value(&rec, k), n, "{}", k);
    }
}

#[test]
fn channels_record_equals_the_line() {
    let f = fixture(&repo().join("prototype/tests/stats_json/channels.cm"), "channels");
    let json = scratch().join("channels.json");
    let out = run_c(&f, &json, true, &[]);
    let rec = record_of(&json);
    assert_record_equals_line(&rec, &line_of(&String::from_utf8_lossy(&out.stderr)));
    assert_eq!(value(&rec, "frames_spawn"), 2);
    assert!(value(&rec, "dispatches") >= 2000, "two dispatches per round trip at least");
    for k in ["sys_read", "sys_write", "sys_pread", "sys_open", "sys_close", "sys_other"] {
        assert_eq!(value(&rec, k), 0, "{}", k);
    }
}

#[test]
fn counters_count_without_caiman_stats() {
    let f = fixture(&repo().join("prototype/tests/stats_json/file_rw.cm"), "file_rw_off");
    let (on, off) = (scratch().join("off_on.json"), scratch().join("off_off.json"));
    let data = scratch().join("file_rw_off.dat");
    run_c(&f, &on, true, &[data.to_str().unwrap()]);
    let out = run_c(&f, &off, false, &[data.to_str().unwrap()]);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("stats: "), "a stats line without CAIMAN_STATS");
    let (a, b) = (record_of(&on), record_of(&off));
    assert_eq!(a[..29], b[..29], "the counters differ without CAIMAN_STATS (user_ns and sys_ns are not compared)");
    assert!(value(&b, "allocs") > 0 && value(&b, "sys_write") == 200);
}

/// The loadgen2 release binary, built if it is missing. None when it cannot be built (the test then skips).
fn loadgen2() -> Option<PathBuf> {
    let manifest = repo().join("bench/loadgen2/Cargo.toml");
    let bin = repo().join("bench/loadgen2/target/release/loadgen2");
    if !bin.exists() {
        let mut cmd = Command::new("cargo");
        cmd.args(["build", "--release", "--quiet", "--manifest-path"]).arg(&manifest);
        let built = common::spawn_locked(&mut cmd).and_then(|mut c| c.wait());
        match built {
            Ok(s) if s.success() && bin.exists() => {}
            _ => return None,
        }
    }
    Some(bin)
}

/// The process group of `caiman-proto --run-c` and the broker it runs; dropping it kills the group, so a failing test
/// leaves no process behind (after the clean SIGTERM stop the group is already gone).
struct Group(u32);

impl Drop for Group {
    fn drop(&mut self) {
        let mut cmd = Command::new("kill");
        cmd.args(["-KILL", "--", &format!("-{}", self.0)]).stderr(Stdio::null());
        if let Ok(mut child) = common::spawn_locked(&mut cmd) {
            let _ = child.wait();
        }
    }
}

#[test]
fn free_port_avoids_kernel_ephemeral_range() {
    let port = common::free_ports(1)[0];
    if let Some(base) = std::env::var("CAIMAN_PORT_BASE").ok().and_then(|s| s.parse::<u16>().ok()).filter(|b| *b >= 1024 && *b <= u16::MAX - 100) {
        assert!(port >= base && port < base + 100 || (15000..32768).contains(&port), "unexpected port {port}");
    } else {
        assert!((15000..32768).contains(&port), "expected port below ephemeral range 32768.., got {port}");
    }
}

#[test]
fn broker_produce_record_equals_the_line_after_sigterm() {
    let loadgen = match loadgen2() {
        Some(b) => b,
        None => {
            eprintln!("SKIP broker_produce_record_equals_the_line_after_sigterm: loadgen2 is missing and could not be built");
            return;
        }
    };
    let f = fixture(&repo().join("broker/broker.cm"), "broker");
    let dir = scratch().join("broker");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the broker dir");
    let json = dir.join("broker.json");
    let port = common::free_ports(1)[0];
    let _g = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    let mut proto_cmd = Command::new(BIN);
    proto_cmd
        .arg("--run-c")
        .arg("--stats-json")
        .arg(&json)
        .arg(&f)
        .arg(dir.join("00000000000000000000.log"))
        .arg(port.to_string())
        .arg("none")
        .arg("5")
        .arg("0") // the sendfile flag: main checks it at start since lane 313 (B-719); 0 is what the old missing argument meant
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_TRACE", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut proto = common::spawn_locked(&mut proto_cmd).expect("start caiman-proto --run-c");
    let _group = Group(proto.id());
    // The READY line is read by a blocking read on a thread; the test waits for it with a timeout (no polling).
    let stdout = proto.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut first = String::new();
        let _ = reader.read_line(&mut first);
        let _ = tx.send(first);
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut reader, &mut sink);
    });
    let ready = match rx.recv_timeout(Duration::from_secs(600)) {
        Ok(l) => l,
        Err(_) => {
            let _ = proto.kill();
            panic!("the broker printed no READY line within 600 s (build and start)");
        }
    };
    assert!(ready.starts_with("READY"), "unexpected first line: {}", ready);
    // the broker is the one child of caiman-proto (cc has exited); real_main runs on a thread, so every task is read
    let mut kids = String::new();
    for t in fs::read_dir(format!("/proc/{}/task", proto.id())).expect("tasks of caiman-proto").flatten() {
        kids.push_str(&fs::read_to_string(t.path().join("children")).unwrap_or_default());
        kids.push(' ');
    }
    let broker: u32 = kids.split_whitespace().next().expect("the broker process").parse().expect("a pid");
    let mut lg_cmd = Command::new(&loadgen);
    lg_cmd.args(["--port", &port.to_string(), "--conns", "8", "--pipeline", "1", "--requests", "200", "--warmup", "0", "--records", "100", "--size", "100"]);
    let lg = common::output_within(&mut lg_cmd, common::scaled(120), "loadgen2");
    let ok = matches!(&lg, Ok(o) if o.status.success());
    let mut kill_cmd = Command::new("kill");
    kill_cmd.args(["-TERM", &broker.to_string()]);
    let kill = common::spawn_locked(&mut kill_cmd).and_then(|mut c| c.wait()).expect("send SIGTERM");
    if !ok || !kill.success() {
        let _ = proto.kill();
        panic!("loadgen2 or SIGTERM failed: {:?}", lg.map(|o| String::from_utf8_lossy(&o.stderr).to_string()));
    }
    let out = proto.wait_with_output().expect("wait for caiman-proto");
    assert!(out.status.success(), "the broker did not exit cleanly after SIGTERM: {:?}", out.status);
    let rec = record_of(&json);
    assert_record_equals_line(&rec, &line_of(&String::from_utf8_lossy(&out.stderr)));
    assert!(value(&rec, "sys_accept") >= 8, "eight connections were accepted");
    assert!(value(&rec, "sys_read") >= 200 && value(&rec, "sys_write") >= 200, "one read and one send per request at least");
    assert!(value(&rec, "sys_open") >= 1, "the segment file");
    let _ = fs::remove_dir_all(&dir);
}
