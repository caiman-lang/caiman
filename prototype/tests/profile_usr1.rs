//! Train T32 (the unit of `runtime.rt_main.rt_on_usr1`, the SIGUSR1 handler of a profile build,
//! runtime/rt_main.h): a program built with `--profile` that is waiting for standard input is sent SIGUSR1, and the profile
//! file (format caiman-prof v1, CAIMAN_PROF_OUT) appears while the program is still running. Without the handler SIGUSR1
//! ends the process and no file is written. A build without `--profile` installs no handler (checked by the emit test of
//! profile_cpu.rs: no `rt_on_usr1` text).
//!
//! Builds go to `scratch/prof_usr1/` at the repository root (git-ignored). The file is read with python3 (standard library).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/prof_usr1");
    fs::create_dir_all(&dir).expect("create scratch/prof_usr1");
    dir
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

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {}", what);
        sleep(Duration::from_millis(20));
    }
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "the CPU sampler (SIGPROF) is not ported to the macos rt_os yet: run.modes is [] there")]
fn sigusr1_makes_a_profile_build_write_its_profile_while_it_runs() {
    let dir = scratch();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profile/stdin_wait.cm");
    let (c, bin, out) = (dir.join("stdin_wait.c"), dir.join("stdin_wait"), dir.join("stdin_wait.prof.json"));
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
    assert!(fs::read_to_string(&c).unwrap().contains("rt_os_on_usr1(rt_on_usr1)"), "a profile build installs the handler");
    let cc = Command::new("gcc")
        .args(["-O2", "-g", "-fno-omit-frame-pointer", "-Wall", "-Werror", "-pthread", "-Wno-unused-function", "-Wno-unused-variable", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));

    let _ = fs::remove_file(&out);
    let mut child = Command::new(&bin)
        .env("CAIMAN_PROF", "cpu")
        .env("CAIMAN_PROF_HZ", "200")
        .env("CAIMAN_PROF_OUT", &out)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run stdin_wait");
    let pid = child.id();
    // The handler is installed by rt_init_process, before main; a signal sent earlier would end the process.
    wait_until("the handler of SIGUSR1", || catches(pid, SIGUSR1));
    sleep(Duration::from_millis(100)); // the program is now waiting in stdin_read
    assert!(!out.exists(), "the profile must not exist before the signal");
    let kill = Command::new("kill").args(["-USR1", &pid.to_string()]).status().expect("run kill");
    assert!(kill.success());
    wait_until("the profile file", || out.exists());
    sleep(Duration::from_millis(300)); // the handler writes with write(2) in pieces: let it finish
    assert!(child.try_wait().unwrap().is_none(), "the program must still be running after SIGUSR1");
    let check = Command::new("python3")
        .args(["-I", "-c", "import json, sys\nd = json.load(open(sys.argv[1]))\nassert d['format'] == 'caiman-prof' and d['version'] == 1, d['format']\nassert d['run']['modes'] == ['cpu'], d['run']\nprint('ok')"])
        .arg(&out)
        .output()
        .expect("run python3");
    assert!(check.status.success(), "{}{}", String::from_utf8_lossy(&check.stdout), String::from_utf8_lossy(&check.stderr));

    // End of input ends the program normally (it prints the byte count 0).
    drop(child.stdin.take());
    let r = child.wait_with_output().expect("wait for stdin_wait");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(String::from_utf8_lossy(&r.stdout).trim(), "0");
}
