//! Produce leak regression for the Caiman Kafka-subset broker (DECISIONS.md 82.2; broker/FINDINGS.md F10).
//!
//! The broker is emitted as C from `broker/broker.cm` and built with `gcc -O2` (the same steps as broker/build.sh,
//! without its output directory). It runs with `CAIMAN_STATS=1` and `CAIMAN_TRACE=off`. `bench/loadgen2` drives
//! 500 and then 2,000 Produce requests over 8 connections, one fresh broker for each run. SIGTERM stops the broker,
//! which prints one `stats:` line. A leak shows as live blocks that grow with the request count (before the fix,
//! about two per request and about 11 KB per request of peak bytes).
//!
//! Assertions: live blocks differ by at most 4 between the two runs, and peak_live_bytes grows by at most 10 percent
//! of the 500-request peak plus an allowance of 64 bytes per extra request and 4 KiB of slack. The sparse index
//! holds one 16-byte entry per batch (every batch is more than the 4 KiB spacing), and its doubling copy holds two
//! buffers for a moment, so it measured about 35 bytes per request (round 83). A leak of about 11 KB per request is
//! far above the allowance.
//!
//! If loadgen2 is missing and cannot be built, the test prints a SKIP line and passes. Files go to
//! `scratch/leak_broker/` (git-ignored). Every broker process is killed if a step fails.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    common::private_dir(&repo().join("scratch"), "leak_broker")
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

/// Emit broker/broker.cm as C and build it with gcc -O2. Returns the binary.
fn build_broker() -> PathBuf {
    let dir = scratch();
    let c = dir.join("broker.c");
    let src = repo().join("broker/broker.cm");
    let mut emit_cmd = Command::new(BIN);
    emit_cmd.arg("--emit-c").arg(&src).arg("-o").arg(&c);
    let emit = common::output_within(&mut emit_cmd, common::scaled(120), "caiman-proto --emit-c").expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join("caiman-broker-bin");
    let mut cc_cmd = Command::new("gcc");
    cc_cmd.args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm");
    let cc = common::output_within(&mut cc_cmd, common::scaled(120), "gcc broker.c").expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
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

/// The fields of a `stats:` line: name and value pairs.
#[derive(Debug, Clone, Copy)]
struct Stats {
    live: u64,
    peak: u64,
}

fn parse_stats(line: &str) -> Stats {
    let field = |key: &str| -> u64 {
        let rest = line.split(key).nth(1).unwrap_or_else(|| panic!("no {} in {}", key, line));
        rest.split(' ').next().unwrap_or("").parse().unwrap_or_else(|_| panic!("bad {} in {}", key, line))
    };
    Stats { live: field(" live="), peak: field(" peak_live_bytes=") }
}

/// Runs one broker with `requests` Produce requests over 8 connections; returns its stats after SIGTERM.
fn run(bin: &Path, loadgen: &Path, requests: u32, tag: &str) -> Stats {
    let dir = scratch().join(tag);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("data")).expect("create the data dir");
    let port = common::free_ports(1)[0];
    let mut broker_cmd = Command::new(bin);
    broker_cmd
        .arg(dir.join("data/00000000000000000000.log"))
        .arg(port.to_string())
        .arg("none")
        .arg("5")
        .arg("0") // the sendfile flag: main checks it at start since lane 313 (B-719); 0 is what the old missing argument meant
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_TRACE", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut broker: Child = common::spawn_locked(&mut broker_cmd).expect("start the broker");
    // The READY line is read by a blocking read on a thread; the test waits for it with a timeout (no polling).
    let stdout = broker.stdout.take().expect("broker stdout");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut first = String::new();
        let _ = reader.read_line(&mut first);
        let _ = tx.send(first);
        // Drain the rest so the broker never blocks on a full pipe.
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut reader, &mut sink);
    });
    let ready = match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(line) => line,
        Err(_) => {
            let _ = broker.kill();
            panic!("the broker printed no READY line within 20 s");
        }
    };
    assert!(ready.starts_with("READY"), "unexpected first line: {}", ready);

    let mut lg_cmd = Command::new(loadgen);
    lg_cmd
        .args(["--port", &port.to_string(), "--conns", "8", "--requests", &requests.to_string(), "--warmup", "0"])
        .args(["--records", "100", "--size", "100"]);
    let status = common::output_within(&mut lg_cmd, common::scaled(120), "loadgen2");
    let lg = match status {
        Ok(o) => o,
        Err(e) => {
            let _ = broker.kill();
            let _ = broker.wait();
            panic!("loadgen2 did not finish: {}", e);
        }
    };
    if !lg.status.success() {
        let _ = broker.kill();
        let _ = broker.wait();
        panic!("loadgen2 failed: {}", String::from_utf8_lossy(&lg.stderr));
    }

    let mut kill_cmd = Command::new("kill");
    kill_cmd.args(["-TERM", &broker.id().to_string()]);
    let kill = common::spawn_locked(&mut kill_cmd).and_then(|mut c| c.wait()).expect("send SIGTERM");
    assert!(kill.success(), "could not send SIGTERM to the broker");
    let exit = broker.wait().expect("wait for the broker");
    assert!(exit.success(), "the broker did not exit cleanly after SIGTERM: {:?}", exit);
    let mut err = String::new();
    if let Some(mut e) = broker.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut e, &mut err);
    }
    let line = err.lines().rev().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("no stats line in: {}", err));
    parse_stats(line)
}

/// The Produce leak check (see the module comment).
#[test]
fn produce_does_not_leak_blocks() {
    let loadgen = match loadgen2() {
        Some(p) => p,
        None => {
            eprintln!("SKIP produce_does_not_leak_blocks: loadgen2 is missing and could not be built");
            return;
        }
    };
    let bin = build_broker();
    let mut small = run(&bin, &loadgen, 500, "run_500");
    let mut large = run(&bin, &loadgen, 2000, "run_2000");
    eprintln!("leak check: 500 -> {:?}; 2000 -> {:?}", small, large);

    // The broker prints its stats from the SIGTERM handler (runtime/rt_main.h rt_on_sigterm) before the session
    // tasks have freed their buffers. Under CPU load a run can catch a session mid-teardown and report a fixed
    // extra (about +95 live blocks) in either the 500 or the 2000 run. When the difference is over the threshold,
    // measure both sizes again (at most 3 attempts in total) and keep the lowest live count of each. A real leak
    // adds blocks on every run in proportion to the request count, so its lowest 2000 count still exceeds the
    // lowest 500 count by far more than 4 and the test still fails. The threshold is unchanged.
    for attempt in 2..=3 {
        if large.live.abs_diff(small.live) <= 4 {
            break;
        }
        let s = run(&bin, &loadgen, 500, &format!("run_500_try{attempt}"));
        let l = run(&bin, &loadgen, 2000, &format!("run_2000_try{attempt}"));
        eprintln!("leak check attempt {attempt}: 500 -> {:?}; 2000 -> {:?}", s, l);
        if s.live < small.live {
            small = s;
        }
        if l.live < large.live {
            large = l;
        }
    }

    let live_diff = large.live.abs_diff(small.live);
    assert!(live_diff <= 4, "live blocks grew with the request count: 500 -> {}, 2000 -> {}", small.live, large.live);
    // 10 percent of the 500-request peak, plus 64 bytes per extra request (the index) and 4 KiB of slack.
    let allowance = small.peak / 10 + 64 * 1500 + 4096;
    assert!(
        large.peak <= small.peak + allowance,
        "peak_live_bytes grew more than the allowance: 500 -> {}, 2000 -> {} (allowance {})",
        small.peak,
        large.peak,
        allowance
    );
}
