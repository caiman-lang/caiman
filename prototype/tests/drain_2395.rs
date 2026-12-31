//! B-2395 (`std/ctx/drain.cm` + runtime reactor bridge): two-phase graceful SIGTERM/SIGINT drain
//! (`Running -> Draining(sig, dl) -> Stopped(sig)`), opt-in isolation, seeded `drain_sim_schedule`,
//! live subprocess accept-stop / in-flight completion / straggler unwind / `CAIMAN_STATS_JSON` flush under LSan.

mod common;

use common::{output_within, private_dir, scaled, spawn_locked};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the repository root")
        .to_path_buf()
}

fn run_cmd(args: &[&str], env: &[(&str, &str)], cwd: &Path, limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    #[cfg(target_os = "macos")]
    if Path::new("/opt/homebrew/opt/llvm/bin/clang").exists() {
        let mac_bin = repo().join("tools/macos/bin");
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = std::ffi::OsString::from(mac_bin.as_os_str());
        joined.push(":");
        joined.push(cur);
        cmd.env("PATH", joined);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_sanitized_c(name: &str, src: &str) -> (PathBuf, PathBuf) {
    let dir = private_dir(&repo().join("scratch/drain_2395"), name);
    let cm = dir.join(format!("{name}.cm"));
    let c_path = dir.join(format!("{name}.c"));
    let bin = dir.join(format!("{name}.bin"));
    fs::write(&cm, src).expect("write .cm");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let emit = run_cmd(
        &["--emit-c", "-o", c_path.to_str().unwrap(), cm.to_str().unwrap()],
        &[],
        &manifest_dir,
        scaled(60),
    );
    assert_eq!(emit.status.code(), Some(0), "--emit-c failed\n{}", report(&emit));

    let cc_bin = if cfg!(target_os = "macos") && Path::new("/opt/homebrew/opt/llvm/bin/clang").exists() {
        repo().join("tools/macos/bin/cc").to_string_lossy().into_owned()
    } else {
        std::env::var("CC").unwrap_or_else(|_| "gcc".to_string())
    };
    let mut cc = Command::new(&cc_bin);
    cc.args(["-std=gnu11", "-pthread"])
        .args(SAN_FLAGS.split_whitespace())
        .arg("-o")
        .arg(&bin)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(60), &format!("cc {name}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cc_out.status.code(), Some(0), "cc failed\n{}", report(&cc_out));
    (dir, bin)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_no_san(stderr: &str, context: &str) {
    for marker in MARKERS {
        assert!(
            !stderr.contains(marker),
            "sanitizer marker `{marker}` in {context}:\n{stderr}"
        );
    }
}

#[test]
fn t1_seeded_drain_sim_schedule_three_engine_parity() {
    let src = r#"
import std.ctx.ctx;
import std.ctx.drain;

fn run_sim(): Result[CtxErr, Unit] with Suspend, Clock {
    let dh = drain_install(500)?;
    drain_sim_schedule(DrainSignal::SigTerm, 5);
    drain_sim_schedule(DrainSignal::SigInt, 12);

    let s0 = match drain_state(dh) { DrainState::Running => 0, _ => -1 };
    let ev_ch = drain_events(dh);
    let e1 = recv(ev_ch);
    let s1 = match drain_state(dh) {
        DrainState::Draining(sig, dl) => {
            let sc = match sig { DrainSignal::SigTerm => 15, DrainSignal::SigInt => 2, DrainSignal::Programmatic => 0 };
            if dl > 0 { sc } else { -1 }
        },
        _ => -1,
    };
    let acc_done = ctx_is_done(drain_accept_ctx(dh));
    let inf_done1 = ctx_is_done(drain_inflight_ctx(dh));

    let e2 = recv(ev_ch);
    let s2 = match drain_state(dh) {
        DrainState::Stopped(sig) => match sig { DrainSignal::SigTerm => 15, DrainSignal::SigInt => 2, DrainSignal::Programmatic => 0 },
        _ => -1,
    };
    let inf_done2 = ctx_is_done(drain_inflight_ctx(dh));
    print(s0, e1, s1, acc_done, inf_done1, e2, s2, inf_done2);
    Ok({})
}

pub fn main() with Suspend, Clock {
    discard run_sim();
}
"#;
    let dir = private_dir(&repo().join("scratch/drain_2395"), "seeded_sim");
    let cm = dir.join("seeded_sim.cm");
    fs::write(&cm, src).expect("write seeded_sim.cm");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let interp = run_cmd(&["--seed", "77", cm.to_str().unwrap()], &[], &manifest_dir, scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    let mir = run_cmd(&["--run-mir", "--seed", "77", cm.to_str().unwrap()], &[], &manifest_dir, scaled(60));
    assert_eq!(mir.status.code(), Some(0), "{}", report(&mir));
    let run_c = run_cmd(
        &["--run-c", cm.to_str().unwrap()],
        &[
            ("CAIMAN_SEED", "77"),
            ("CAIMAN_CFLAGS", SAN_FLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
        ],
        &manifest_dir,
        scaled(120),
    );
    assert_eq!(run_c.status.code(), Some(0), "{}", report(&run_c));
    assert_no_san(&text(&run_c.stderr), "seeded_sim --run-c");

    let extract = |out: &Output| -> String {
        text(&out.stdout)
            .lines()
            .filter_map(|l| {
                if l.starts_with('[')
                    || l.starts_with("riverflow")
                    || l.starts_with("trace-hash:")
                {
                    None
                } else if l.starts_with("step ") {
                    l.split_once("prints: ").map(|(_, rhs)| rhs.trim())
                } else {
                    Some(l)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let want = "0 1 15 true false 2 2 true";
    assert_eq!(extract(&interp), want, "interp: {}", report(&interp));
    assert_eq!(extract(&mir), want, "mir: {}", report(&mir));
    assert_eq!(extract(&run_c), want, "c: {}", report(&run_c));
}

#[test]
fn t2_programmatic_drain_trigger_cancels_accept_and_preserves_inflight() {
    let src = r#"
import std.ctx.ctx;
import std.ctx.drain;

fn run_prog(): Result[CtxErr, Unit] with Suspend, Clock {
    let dh = drain_install(5000)?;
    let acc = drain_accept_ctx(dh);
    let inf = drain_inflight_ctx(dh);
    let ev_ch = drain_events(dh);
    drain_trigger(dh, 5000);
    let e1 = recv(ev_ch);
    let ready_code = match drain_state(dh) {
        DrainState::Draining(DrainSignal::Programmatic, dl) => if dl > 0 { 503 } else { 500 },
        _ => 200,
    };
    print(e1, ready_code, ctx_is_done(acc), ctx_is_done(inf));
    Ok({})
}

pub fn main() with Suspend, Clock {
    discard run_prog();
}
"#;
    let dir = private_dir(&repo().join("scratch/drain_2395"), "prog_trigger");
    let cm = dir.join("prog_trigger.cm");
    fs::write(&cm, src).expect("write prog_trigger.cm");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    for args in [&[cm.to_str().unwrap()][..], &["--run-mir", cm.to_str().unwrap()][..]] {
        let out = run_cmd(args, &[], &manifest_dir, scaled(60));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        assert_eq!(text(&out.stdout), "1 503 true false\n", "{}", report(&out));
    }
    let out_c = run_cmd(
        &["--run-c", cm.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        &manifest_dir,
        scaled(120),
    );
    assert_eq!(out_c.status.code(), Some(0), "{}", report(&out_c));
    assert_eq!(text(&out_c.stdout), "1 503 true false\n", "{}", report(&out_c));
    assert_no_san(&text(&out_c.stderr), "prog_trigger --run-c");
}

#[test]
fn t3_live_sigterm_two_phase_drain_accept_stop_inflight_finish_and_stats_json() {
    let src = r#"
import std.ctx.ctx;
import std.ctx.drain;

fn run_srv(): Result[CtxErr, Unit] with Net, Suspend, Clock {
    let dh = drain_install(4000)?;
    let l = match tcp_listen(0) { Ok(x) => x, Err(_) => { return Ok({}); } };
    let port = match tcp_listener_port(l) {
        Ok(p) => p,
        Err(_) => {
            discard l.close();
            return Ok({});
        },
    };
    let acc_ctx = drain_accept_ctx(dh);
    let inf_ctx = drain_inflight_ctx(dh);
    print("READY", port);

    // Accept loop bound by accept_ctx (stops immediately on SIGTERM)
    var accepted = 0;
    while !ctx_is_done(acc_ctx) {
        match ctx_timeout(acc_ctx, 5000) {
            Ok(sub) => {
                let _c = scope_ctx(sub);
                match tcp_accept(l) {
                    Ok(c) => {
                        accepted = accepted + 1;
                        // Finish in-flight response on inflight_ctx
                        match ctx_timeout(inf_ctx, 2000) {
                            Ok(inf_s) => {
                                let _ic = scope_ctx(inf_s);
                                let resp = bytes_from_str("OK\n");
                                discard tcp_write(c, resp, 0, bytes_len(resp));
                                discard deadline_scope_close(inf_s);
                            },
                            Err(_) => {},
                        }
                        discard c.close();
                    },
                    Err(_) => {
                        if ctx_is_done(acc_ctx) {
                            print("ACCEPT_STOPPED", accepted);
                        }
                    },
                }
                discard deadline_scope_close(sub);
            },
            Err(_) => {},
        }
    }
    discard l.close();
    let st = match drain_state(dh) {
        DrainState::Draining(DrainSignal::SigTerm, _) => "DRAINING_TERM",
        _ => "OTHER",
    };
    print("DONE", st, ctx_is_done(inf_ctx));
    Ok({})
}

pub fn main() with Net, Suspend, Clock {
    discard run_srv();
}
"#;
    let (dir, bin) = compile_sanitized_c("live_sigterm_drain", src);
    let stats_json = dir.join("stats.json");
    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS_JSON", &stats_json)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(&dir);

    let mut child = spawn_locked(&mut cmd).expect("spawn live_sigterm_drain");
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read READY line");
    let port: u16 = ready_line
        .trim()
        .strip_prefix("READY ")
        .expect("READY <port>")
        .parse()
        .expect("parse port");

    // Connect one client while Running -> verify OK response
    {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect client");
        let mut resp = String::new();
        s.read_to_string(&mut resp).expect("read OK");
        assert_eq!(resp, "OK\n");
    }

    // Wait briefly so server re-enters tcp_accept, then send SIGTERM
    std::thread::sleep(Duration::from_millis(50));
    let pid = child.id() as i32;
    unsafe { kill(pid, 15); }

    let deadline = Instant::now() + scaled(15);
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break st;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("live_sigterm_drain timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let mut rest_out = String::new();
    let mut rest_err = String::new();
    reader.read_to_string(&mut rest_out).ok();
    stderr.read_to_string(&mut rest_err).ok();

    assert_eq!(status.code(), Some(0), "stdout:\n{rest_out}\nstderr:\n{rest_err}");
    assert!(rest_out.contains("ACCEPT_STOPPED 1"), "stdout:\n{rest_out}");
    assert!(rest_out.contains("DONE DRAINING_TERM false"), "stdout:\n{rest_out}");
    assert_no_san(&rest_err, "live_sigterm_drain");
    assert!(stats_json.exists(), "CAIMAN_STATS_JSON not flushed on drain exit");
}

#[test]
fn t4_live_sigint_second_signal_immediate_stop_with_zero_leaks() {
    let src = r#"
import std.ctx.ctx;
import std.ctx.drain;

fn run_two_sig(): Result[CtxErr, Unit] with Suspend, Clock {
    let dh = drain_install(10000)?;
    let ev_ch = drain_events(dh);
    print("READY");
    let e1 = recv(ev_ch);
    print("PHASE1", e1);
    let e2 = recv(ev_ch);
    let sig_code = match drain_state(dh) {
        DrainState::Stopped(DrainSignal::SigInt) => 2,
        DrainState::Stopped(DrainSignal::SigTerm) => 15,
        _ => -1,
    };
    print("PHASE2", e2, sig_code, ctx_is_done(drain_inflight_ctx(dh)));
    Ok({})
}

pub fn main() with Suspend, Clock {
    discard run_two_sig();
}
"#;
    let (dir, bin) = compile_sanitized_c("live_two_signals", src);
    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(&dir);

    let mut child = spawn_locked(&mut cmd).expect("spawn live_two_signals");
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("READY");
    assert_eq!(line.trim(), "READY");

    let pid = child.id() as i32;
    unsafe { kill(pid, 2); } // SIGINT -> Draining
    line.clear();
    reader.read_line(&mut line).expect("PHASE1");
    assert_eq!(line.trim(), "PHASE1 1");

    unsafe { kill(pid, 2); } // second SIGINT -> immediate Stopped
    let status = child.wait().expect("wait");
    let mut rest_out = String::new();
    let mut rest_err = String::new();
    reader.read_to_string(&mut rest_out).ok();
    stderr.read_to_string(&mut rest_err).ok();

    assert_eq!(status.code(), Some(0), "stdout:\n{rest_out}\nstderr:\n{rest_err}");
    assert!(rest_out.contains("PHASE2 2 2 true"), "stdout:\n{rest_out}");
    assert_no_san(&rest_err, "live_two_signals");
}
