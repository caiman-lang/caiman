//! Helpers shared by the integration tests that must not hang or flake on a loaded machine (lane 069):
//! a load factor to scale time limits, a bounded wait for child processes with a clear failure message, and free
//! loopback ports so two gates on one machine do not collide. `#![allow(dead_code)]`: each test crate uses a subset.
#![allow(dead_code)]

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Lane 577: the result ledger of the corpus gate steps (diff_c, fuzz_tail); `tests/gate_ledger.rs` holds its tests.
pub mod ledger;

/// Lane 503 (D1): one process-wide lock around every window in which a socket of `free_ports` is open or a child lies between
/// its fork and its exec. A `fork` on another thread copies each fd that is open at that instant and the copy lives until the
/// child's exec, so a listener `free_ports` closed could stay in LISTEN inside the child and a test's peer would connect to it.
/// `free_ports` holds the lock from its first bind to the drop of its listeners; `spawn_locked` holds it for the length of
/// `spawn`. A lock poisoned by a panic in another test is recovered, so one failing test cannot fail the others.
pub static FORK_LOCK: Mutex<()> = Mutex::new(());

fn fork_guard() -> MutexGuard<'static, ()> {
    FORK_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// `cmd.spawn()` under `FORK_LOCK`. The lock is released as soon as `spawn` returns, which is after the exec succeeded (std waits
/// for it on a close-on-exec pipe), so no copy of an fd of this process outlives the call inside the child. A test that
/// starts a child while another thread may call `free_ports` spawns through this function.
pub fn spawn_locked(cmd: &mut Command) -> std::io::Result<Child> {
    let _g = fork_guard();
    cmd.spawn()
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn getloadavg(loadavg: *mut f64, nelem: i32) -> i32;
}

#[cfg(target_os = "macos")]
extern "C" {
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut std::ffi::c_void, buffersize: i32) -> i32;
}

/// Lane 802: true unless the system says that no process has this id. It asks with `kill(pid, 0)`, which sends nothing:
/// only the answer "no such process" (ESRCH, 3 on Linux and macOS) means dead. A process of another user, or one the
/// sandbox hides (EPERM), counts as alive, and so does an id that is no process id (0, or one that does not fit an `i32`),
/// so nothing is ever removed on the account of a process that may be running. Linux `/proc/<pid>` gave the same answers;
/// macOS has no `/proc`. A child that ended and was not yet reaped is still alive here, as it was there.
pub fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 {
            return true;
        }
        // SAFETY: `kill` with signal 0 only checks that the process exists and may be signalled.
        if unsafe { kill(pid as i32, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(3)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Lane 802: the 1-minute load average: the first field of `/proc/loadavg` where that file exists (Linux), else
/// `getloadavg` (macOS and the BSDs). `None` when neither answers.
pub fn load_avg_1m() -> Option<f64> {
    if let Some(v) = std::fs::read_to_string("/proc/loadavg").ok().and_then(|s| s.split_whitespace().next().and_then(|w| w.parse::<f64>().ok())) {
        return Some(v);
    }
    #[cfg(unix)]
    {
        let mut avg = [0f64; 3];
        // SAFETY: `avg` holds three doubles and the call is told so.
        if unsafe { getloadavg(avg.as_mut_ptr(), 3) } >= 1 {
            return Some(avg[0]);
        }
    }
    None
}

/// Lane 802: how many descriptors process `pid` has open: the entries of `/proc/<pid>/fd` on Linux, the list
/// `proc_pidinfo(PROC_PIDLISTFDS)` gives on macOS (8 bytes for each descriptor). `None` when the process is gone or may not
/// be read.
pub fn open_fd_count(pid: u32) -> Option<usize> {
    if let Ok(dir) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
        return Some(dir.count());
    }
    #[cfg(target_os = "macos")]
    {
        const PROC_PIDLISTFDS: i32 = 1;
        const FDINFO_BYTES: usize = 8;
        // SAFETY: a null buffer of size 0 asks for the size of the list.
        let need = unsafe { proc_pidinfo(pid as i32, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if need <= 0 {
            return None;
        }
        // Room for descriptors opened between the two calls.
        let mut buf = vec![0u8; need as usize + 64 * FDINFO_BYTES];
        // SAFETY: the buffer is `buf.len()` bytes long and the call is told so.
        let got = unsafe { proc_pidinfo(pid as i32, PROC_PIDLISTFDS, 0, buf.as_mut_ptr() as *mut std::ffi::c_void, buf.len() as i32) };
        if got <= 0 {
            return None;
        }
        return Some(got as usize / FDINFO_BYTES);
    }
    #[allow(unreachable_code)]
    None
}

/// How much slower than an idle machine this one is: the 1-minute load average divided by the core count, rounded up,
/// at least 1 and at most 8. `CAIMAN_TEST_LOAD_FACTOR` overrides it (a positive integer). Limits are multiplied by it,
/// so a loaded laptop gets a longer wait before a hang is declared; an idle one keeps the base limit.
pub fn load_factor() -> u64 {
    if let Some(v) = std::env::var("CAIMAN_TEST_LOAD_FACTOR").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0) {
        return v;
    }
    let load = load_avg_1m().unwrap_or(0.0);
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    ((load / cores).ceil() as u64).clamp(1, 8)
}

/// `base_secs` scaled by the load factor.
pub fn scaled(base_secs: u64) -> Duration {
    Duration::from_secs(base_secs * load_factor())
}

/// Run `cmd` and wait at most `limit` for it to end. On expiry the child is killed and the error names the program,
/// the limit and the load factor, so a timeout reads as a timeout and not as a failed assertion about the output.
pub fn output_within(cmd: &mut Command, limit: Duration, what: &str) -> Result<Output, String> {
    let mut child = spawn_locked(cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()))
        .map_err(|e| format!("{what}: cannot start: {e}"))?;
    let mut out = child.stdout.take().expect("stdout pipe");
    let mut err = child.stderr.take().expect("stderr pipe");
    let t_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let t_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = t_out.join();
                let _ = t_err.join();
                return Err(format!("TIMEOUT: {what} did not finish within {} s (load factor {})", limit.as_secs(), load_factor()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("{what}: wait failed: {e}")),
        }
    };
    Ok(Output { status, stdout: t_out.join().unwrap_or_default(), stderr: t_err.join().unwrap_or_default() })
}

/// Clock ticks per second of the CPU times in /proc/<pid>/stat (USER_HZ, 100 on Linux); the macOS path converts to the same unit.
const CLOCK_TICKS_PER_SEC: u64 = 100;

/// The CPU time of process `pid`, user plus system, in clock ticks (fields 14 and 15 of /proc/<pid>/stat, all its threads),
/// or `None` where that file cannot be read or parsed. The command name (field 2) is in parentheses and may hold spaces, so
/// the fields are counted from the last `)`.
#[cfg(target_os = "linux")]
pub fn proc_cpu_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    // `fields[0]` is field 3 (the state), so field 14 (utime) is `fields[11]` and field 15 (stime) is `fields[12]`.
    Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
}

/// The macOS counterpart: `proc_pid_rusage(RUSAGE_INFO_V2)` user plus system time, which is in Mach absolute time units,
/// converted with `mach_timebase_info` to the same 1/100 s ticks. `None` when the process cannot be read (gone, or not ours).
#[cfg(not(target_os = "linux"))]
pub fn proc_cpu_ticks(pid: u32) -> Option<u64> {
    let r = rusage_v2(pid)?;
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }
    let mut t = Timebase { numer: 0, denom: 0 };
    // SAFETY: `t` is a valid `mach_timebase_info_data_t` (two u32).
    if unsafe { mach_timebase_info(&mut t) } != 0 || t.denom == 0 {
        return None;
    }
    let ns = (r.ri_user_time as u128 + r.ri_system_time as u128) * t.numer as u128 / t.denom as u128;
    Some((ns / 10_000_000) as u64)
}

/// `struct rusage_info_v2` of <sys/resource.h> (flavor `RUSAGE_INFO_V2` = 2): the fields are all u64 after the 16-byte uuid.
#[cfg(not(target_os = "linux"))]
#[repr(C)]
#[derive(Default)]
pub struct RusageInfoV2 {
    pub ri_uuid: [u8; 16],
    pub ri_user_time: u64,
    pub ri_system_time: u64,
    pub ri_pkg_idle_wkups: u64,
    pub ri_interrupt_wkups: u64,
    pub ri_pageins: u64,
    pub ri_wired_size: u64,
    pub ri_resident_size: u64,
    pub ri_phys_footprint: u64,
    pub ri_proc_start_abstime: u64,
    pub ri_proc_exit_abstime: u64,
    pub ri_child_user_time: u64,
    pub ri_child_system_time: u64,
    pub ri_child_pkg_idle_wkups: u64,
    pub ri_child_interrupt_wkups: u64,
    pub ri_child_pageins: u64,
    pub ri_child_elapsed_abstime: u64,
    pub ri_diskio_bytesread: u64,
    pub ri_diskio_byteswritten: u64,
}

#[cfg(not(target_os = "linux"))]
pub fn rusage_v2(pid: u32) -> Option<RusageInfoV2> {
    extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV2) -> i32;
    }
    let mut r = RusageInfoV2::default();
    // SAFETY: `r` has the layout of `rusage_info_v2`, which `proc_pid_rusage` fills for flavor 2.
    if unsafe { proc_pid_rusage(pid as i32, 2, &mut r) } == 0 {
        Some(r)
    } else {
        None
    }
}

/// Lane 358 (B-1187, DECISIONS 117.358 D3): run `cmd` as `output_within` does, bounded by the child's own CPU time instead of
/// by wall time. Two rules, read from /proc/<pid>/stat every 100 ms: the child is killed with `TIMEOUT: cpu` once its CPU
/// time (user plus system) exceeds `cpu_limit`, which does not depend on the host's load, and with `TIMEOUT: stalled` once
/// its CPU time did not grow for `stall_wall` of wall time (a deadlocked child uses no CPU; a slow child on a loaded host
/// still does). Where /proc/<pid>/stat cannot be read, the wait is `output_within`'s, with `stall_wall` as its wall limit.
pub fn output_within_cpu(cmd: &mut Command, cpu_limit: Duration, stall_wall: Duration, what: &str) -> Result<Output, String> {
    if proc_cpu_ticks(std::process::id()).is_none() {
        return output_within(cmd, stall_wall, what);
    }
    let mut child = spawn_locked(cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()))
        .map_err(|e| format!("{what}: cannot start: {e}"))?;
    let mut out = child.stdout.take().expect("stdout pipe");
    let mut err = child.stderr.take().expect("stderr pipe");
    let t_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let t_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let pid = child.id();
    let limit_ticks = cpu_limit.as_millis() as u64 * CLOCK_TICKS_PER_SEC / 1000;
    let secs = |ticks: u64| ticks as f64 / CLOCK_TICKS_PER_SEC as f64;
    let start = Instant::now();
    let (mut ticks, mut grown_at, mut next_sample) = (0u64, start, start);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return Err(format!("{what}: wait failed: {e}")),
        }
        let now = Instant::now();
        if now >= next_sample {
            next_sample = now + Duration::from_millis(100);
            let verdict = match proc_cpu_ticks(pid) {
                Some(t) => {
                    if t > ticks {
                        (ticks, grown_at) = (t, now);
                    }
                    if t > limit_ticks {
                        Some(format!(
                            "TIMEOUT: cpu: {what} used {:.2} s of CPU time, over its limit of {} s (after {:.1} s of wall time, load factor {})",
                            secs(t),
                            cpu_limit.as_secs(),
                            start.elapsed().as_secs_f64(),
                            load_factor()
                        ))
                    } else if now.duration_since(grown_at) >= stall_wall {
                        Some(format!(
                            "TIMEOUT: stalled: {what} used no CPU time for {} s of wall time ({:.2} s of CPU in all, load factor {})",
                            stall_wall.as_secs(),
                            secs(ticks),
                            load_factor()
                        ))
                    } else {
                        None
                    }
                }
                // The file of a child that is not yet reaped stays readable; this is `output_within`'s wall rule as a fallback.
                None if now.duration_since(start) >= stall_wall => {
                    Some(format!("TIMEOUT: {what} did not finish within {} s (load factor {})", stall_wall.as_secs(), load_factor()))
                }
                None => None,
            };
            if let Some(msg) = verdict {
                let _ = child.kill();
                let _ = child.wait();
                let _ = t_out.join();
                let _ = t_err.join();
                return Err(msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(Output { status, stdout: t_out.join().unwrap_or_default(), stderr: t_err.join().unwrap_or_default() })
}

/// `n` distinct free loopback TCP ports, chosen below the kernel's ephemeral range (`ip_local_port_range`, default
/// 32768 and up), which the kernel hands to every outgoing connection: a port taken from that range between the check
/// and the server's own bind was lost to another process under load (gate run, lane 069). Candidates are random in
/// 15000 up to the range start; each is checked by binding it, and all are released together. Without room below the
/// range the kernel picks (the old behaviour).
pub fn free_ports(n: usize) -> Vec<u16> {
    // Held until the listeners are dropped (`held` is declared after the guard, so it drops first).
    let _g = fork_guard();
    let low: u32 = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|w| w.parse().ok()))
        .unwrap_or(32768);
    let mut held: Vec<std::net::TcpListener> = Vec::new();
    if low > 16000 {
        let mut x: u64 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) ^ ((std::process::id() as u64) << 32) | 1;
        let span = (low - 15000) as u64;
        for _ in 0..(n * 200) {
            if held.len() == n {
                break;
            }
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let port = 15000 + (x % span) as u32;
            // A port already held cannot be bound again, so the ports collected are distinct.
            if let Ok(l) = std::net::TcpListener::bind(("127.0.0.1", port as u16)) {
                held.push(l);
            }
        }
    }
    while held.len() < n {
        held.push(std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind a free loopback port"));
    }
    let ports: Vec<u16> = held.iter().map(|l| l.local_addr().expect("local address").port()).collect();
    drop(held);
    ports
}

/// `src` with every 77xx number (a whole token) replaced by a free port; the pairs (written, actual). Moved here from
/// tests/host_c.rs by lane 358 (B-918, DECISIONS 117.358 D4) as it was, so tests/std_lib.rs gives its c-only programs
/// free ports the way host_c.rs does for its programs since lane 069.
///
/// B-2036 / B-2034: `tests/audit_343.rs` runs static `--audit` inspection only and never executes fixtures or listens on any
/// port/socket (in particular `tests/audit_343/peers.cm` names 9092/8080 in uncalled `serve_loopback`/`serve_all` only
/// and `main()` never listens), so it does not use `with_free_ports`.
pub fn with_free_ports(src: &str) -> (String, Vec<(u16, u16)>) {
    let mut written: Vec<u16> = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let tok = &bytes[i..i + 4];
        let before = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
        let after = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_alphanumeric() && bytes[i + 4] != b'_';
        if before && after && tok[0] == b'7' && tok[1] == b'7' && tok[2].is_ascii_digit() && tok[3].is_ascii_digit() {
            let p: u16 = std::str::from_utf8(tok).expect("ascii digits").parse().expect("digits");
            if !written.contains(&p) {
                written.push(p);
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    let actual = free_ports(written.len());
    let pairs: Vec<(u16, u16)> = written.iter().copied().zip(actual).collect();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let hit = pairs.iter().find(|(w, _)| {
            let t = w.to_string();
            bytes[i..].starts_with(t.as_bytes())
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
                && (i + 4 == bytes.len() || !bytes[i + 4].is_ascii_alphanumeric() && bytes[i + 4] != b'_')
        });
        match hit {
            Some((_, a)) => {
                out.push_str(&a.to_string());
                i += 4;
            }
            None => {
                let ch = src[i..].chars().next().expect("a char");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    (out, pairs)
}

/// A scratch directory private to this test process: `<parent>/<label>-<pid>`. Two gates in one worktree (an intermediate
/// fast run beside a full one) used to write the same generated files and read each other's half-written C text. The
/// directories of processes that no longer exist are removed on the way.
pub fn private_dir(parent: &std::path::Path, label: &str) -> std::path::PathBuf {
    let _ = std::fs::create_dir_all(parent);
    let mine = std::process::id();
    let prefix = format!("{label}-");
    if let Ok(entries) = std::fs::read_dir(parent) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(pid) = name.strip_prefix(&prefix).and_then(|p| p.parse::<u32>().ok()) {
                if pid != mine && !pid_alive(pid) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
    }
    let dir = parent.join(format!("{prefix}{mine}"));
    std::fs::create_dir_all(&dir).expect("create the private scratch directory");
    dir
}

/// Lane 924 (B-2245, B-2271): Apple's AddressSanitizer aborts before `main` on `ASAN_OPTIONS=detect_leaks=1` ("detect_leaks is not
/// supported on this platform"). A harness that sees this line in a program's stderr ran it with Apple's clang, so the message names
/// the setup instead of a `stdout differs` failure. `None` when the line is absent.
pub fn sanitizer_setup_error(stderr: &str) -> Option<String> {
    if stderr.contains("detect_leaks is not supported on this platform") {
        Some(
            "wrong setup: cc/gcc is Apple clang; run through tools/macos_check.sh or put tools/macos/bin first on PATH (AGENTS.md, docs/SETUP.md section 5)"
                .to_string(),
        )
    } else {
        None
    }
}

/// Lane 924 (B-2276): the result of one live-block run: the live Caiman blocks at exit (`CAIMAN_STATS=1`), the lines the program
/// printed (from its `CAIMAN_TRACE=on` trace), and the copy of the program with its count set (`let n = <n>;`), which the interpreter
/// runs for comparison.
pub struct LiveRun {
    pub live: u64,
    pub printed: String,
    pub copy: std::path::PathBuf,
}

/// Lane 924 (B-2276): builds `src` with its `let n = 200;` line set to `n`, as C with `cc -O2 -Wall -Werror`, and runs it. Caiman keeps
/// every block on `rt_blocks` until exit, so LeakSanitizer cannot see a leaked block: only the live count at exit can. Panics with the
/// program's name when the build or the run fails. The generated files go to `scratch/live_blocks/` (git-ignored).
pub fn live_run(src: &std::path::Path, n: u32) -> LiveRun {
    const COUNT_LINE: &str = "let n = 200;";
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let stem = format!("{}_{}", src.file_stem().and_then(|s| s.to_str()).expect("a program file name"), seq);
    let body = std::fs::read_to_string(src).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{stem} has no `{COUNT_LINE}` line to set the count");
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/live_blocks");
    std::fs::create_dir_all(&dir).expect("create scratch/live_blocks");
    let copy = dir.join(format!("{stem}_{n}.cm"));
    std::fs::write(&copy, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{stem}_{n}.c"));
    let emit = std::process::Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .env("CAIMAN_TRACE", "on")
        .arg("--emit-c")
        .arg(&copy)
        .arg("-o")
        .arg(&c)
        .output()
        .expect("run --emit-c");
    assert!(emit.status.success(), "{stem} at n={n}: --emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let exe = dir.join(format!("{stem}_{n}"));
    let built = std::process::Command::new("cc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm").output().expect("run cc");
    assert!(built.status.success(), "{stem} at n={n}: cc failed: {}", String::from_utf8_lossy(&built.stderr));
    let _ = std::fs::remove_file(&c);
    let out = std::process::Command::new(&exe).current_dir(&dir).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = std::fs::remove_file(&exe);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{stem} at n={n}: exit {:?}: {}", out.status.code(), err.chars().take(800).collect::<String>());
    let printed: String = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split(" prints: ").nth(1))
        .map(|v| format!("{v}\n"))
        .collect();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    LiveRun { live: live.parse().expect("live is a number"), printed, copy }
}

/// Lane 924 (B-2276): the live Caiman blocks of `src` with its count set to `n` (see `live_run`).
pub fn live_blocks(src: &std::path::Path, n: u32) -> u64 {
    live_run(src, n).live
}
