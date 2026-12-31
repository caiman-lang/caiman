//! Profiler integration tests (lane 024, docs/spec/PROFILING.md T4 and the build rules).
//!
//! (a) A recursion of depth 40 (`tests/profile/recurse.cm`): the CPU profile has `maxdepth_run` 40 for the recursive
//!     function and a sample whose logical stack holds 40 of its frames.
//! (b) A riverflow blocked in a socket read (`tests/profile/blocked_read.cm`): the wall-clock profile has a sample of that
//!     riverflow whose leaf is `(blocked: fd read)`, and the riverflow's blocked ticks are counted.
//! (c) The default `--emit-c` output has no profiler text; `--profile` (and CAIMAN_PROFILE=1) adds it.
//! (d) A release build (no `--profile`) has no profiler symbol; a profile build has them.
//! (e) `--profile` combines with `--alloc-profile`: both compile, both reports come out of one run.
//!
//! Builds and profiles go to `scratch/prof_tests/` at the repository root (git-ignored). The profile is read with
//! python3 (standard library), as the other integration tests do.

use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    let dir = root().join("scratch/prof_tests");
    fs::create_dir_all(&dir).expect("create scratch/prof_tests");
    dir
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profile").join(format!("{}.cm", name))
}

/// The fixture `name` with its fixed 77xx ports replaced by free ones (`common::with_free_ports`), written to scratch
/// as `<name>_free.cm`. Returns that copy and the port the program listens on (7747 in the fixture).
fn fixture_with_free_port(name: &str) -> (PathBuf, u16) {
    let text = fs::read_to_string(fixture(name)).expect("read the fixture");
    let (text, pairs) = common::with_free_ports(&text);
    let port = pairs.iter().find(|(w, _)| *w == 7747).map(|(_, a)| *a).expect("the fixture listens on 7747");
    let src = scratch().join(format!("{}_free.cm", name));
    fs::write(&src, text).expect("write the fixture copy");
    (src, port)
}

/// `caiman-proto --emit-c <extra> <src> -o <out>`: returns the C text. The profiler variables are removed from the
/// environment, so the default output is what the flags say.
fn emit_text(src: &Path, extra: &[&str], out: &str) -> String {
    let c = scratch().join(out);
    let r = Command::new(BIN)
        .arg("--emit-c")
        .args(extra)
        .arg(src)
        .arg("-o")
        .arg(&c)
        .env_remove("CAIMAN_PROFILE")
        .env_remove("CAIMAN_ALLOC")
        .output()
        .expect("run --emit-c");
    assert!(r.status.success(), "--emit-c {:?} failed: {}", extra, String::from_utf8_lossy(&r.stderr));
    fs::read_to_string(&c).expect("read the emitted C")
}

/// Compiles emitted C with the profile flags (frame pointers, symbols) and returns the binary.
fn compile(c_text: &str, name: &str, flags: &[&str]) -> PathBuf {
    let c = scratch().join(format!("{}.c", name));
    fs::write(&c, c_text).expect("write C");
    let bin = scratch().join(name);
    let cc = Command::new("gcc")
        .args(["-O2", "-g", "-fno-omit-frame-pointer", "-Wall", "-Werror", "-pthread"])
        .args(flags)
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Runs a python3 check (standard library, isolated mode) on a profile. Returns its stdout; panics with its stderr.
fn check(script: &str, profile: &Path) -> String {
    let r = Command::new("python3")
        .args(["-I", "-c", script])
        .arg(profile)
        .output()
        .expect("run python3");
    assert!(
        r.status.success(),
        "profile check failed: {}\n{}",
        String::from_utf8_lossy(&r.stderr),
        String::from_utf8_lossy(&r.stdout)
    );
    String::from_utf8_lossy(&r.stdout).to_string()
}

const CPU_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["format"] == "caiman-prof" and d["version"] == 1, "format"
fn = {f["id"]: f for f in d["functions"]}
spin = [i for i, f in fn.items() if f["name"].endswith(".spin")]
assert len(spin) == 1, [f["name"] for f in d["functions"]]
s = spin[0]
assert fn[s]["maxdepth_run"] == 40, fn[s]
assert fn[s]["maxdepth_seen"] == 40, fn[s]
deep = [x for x in d["cpu"] if x["s"].count(s) >= 40]
assert deep, "no cpu sample with 40 frames of spin"
assert d["run"]["modes"] == ["cpu"], d["run"]
print("ok samples=%d deep=%d" % (d["run"]["cpu_samples"], sum(x["n"] for x in deep)))
"#;

const WALL_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
names = {f["id"]: f["name"] for f in d["functions"]}
rf = [r for r in d["riverflows"] if r["name"] == "reader"]
assert rf, d["riverflows"]
t = rf[0]["id"]
leaf = [x for x in d["wall"] if x["t"] == t and x["s"] and names[x["s"][-1]] == "(blocked: fd read)"]
assert leaf, "no wall sample of the reader with the leaf (blocked: fd read)"
assert rf[0]["blocked_ticks"] > 0, rf[0]
print("ok blocked_ticks=%d leaf_samples=%d" % (rf[0]["blocked_ticks"], sum(x["n"] for x in leaf)))
"#;

/// The 40-deep recursion: its CPU profile shows the depth.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler sampling timers are Linux only (runtime/os/macos/sys.h has no sampling timer; BACKLOG B-2121)")]
fn a_recursion_of_depth_40_shows_in_the_cpu_profile() {
    let c = emit_text(&fixture("recurse"), &["--profile"], "recurse_cpu.c");
    let bin = compile(&c, "recurse_cpu", &["-Wno-unused-function", "-Wno-unused-variable"]);
    let out = scratch().join("recurse_cpu.prof.json");
    let _ = fs::remove_file(&out);
    let r = Command::new(&bin)
        .env("CAIMAN_PROF", "cpu")
        .env("CAIMAN_PROF_HZ", "1000")
        .env("CAIMAN_PROF_OUT", &out)
        .arg("150000000")
        .output()
        .expect("run recurse");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let got = check(CPU_CHECK, &out);
    assert!(got.starts_with("ok"), "{}", got);
}

/// The riverflow blocked in a read shows in the wall profile with its leaf.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler sampling timers are Linux only (runtime/os/macos/sys.h has no sampling timer; BACKLOG B-2121)")]
fn a_riverflow_blocked_in_a_socket_read_shows_in_the_wall_profile() {
    let (src, port) = fixture_with_free_port("blocked_read");
    let c = emit_text(&src, &["--profile"], "blocked_read_wall.c");
    let bin = compile(&c, "blocked_read_wall", &["-Wno-unused-function", "-Wno-unused-variable"]);
    let out = scratch().join("blocked_read_wall.prof.json");
    let _ = fs::remove_file(&out);
    let child = Command::new("timeout")
        .arg("60")
        .arg(&bin)
        .env("CAIMAN_PROF", "wall")
        .env("CAIMAN_PROF_HZ", "200")
        .env("CAIMAN_PROF_OUT", &out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run blocked_read");
    // The program listens on its port (a free one, from the fixture copy) once it runs; connect as soon as it does, then
    // hold the connection open with no bytes.
    let mut stream = None;
    for _ in 0..200 {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => sleep(Duration::from_millis(25)),
        }
    }
    let stream = stream.expect("the program did not listen on its port");
    sleep(Duration::from_millis(700));
    drop(stream); // the peer closes: the reader's read returns 0 and the program ends
    let r = child.wait_with_output().expect("wait for blocked_read");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let got = check(WALL_CHECK, &out);
    assert!(got.starts_with("ok"), "{}", got);
}

/// The default output has no profiler text; the profile flag adds it, and the environment variable is the same flag.
#[test]
fn the_default_emit_has_no_profiler_text_and_the_flag_adds_it() {
    let src = fixture("recurse");
    let plain = emit_text(&src, &[], "recurse_plain.c");
    for needle in ["RT_PROFILER", "rt_fn_tab", "rt_prof_anchor", "rt_sm_", "rt_sample"] {
        assert!(!plain.contains(needle), "the default emit contains {}", needle);
    }
    let prof = emit_text(&src, &["--profile"], "recurse_prof.c");
    assert!(prof.contains("#define RT_PROFILER 1"));
    assert!(prof.contains("rt_fn_tab[RT_NFN]") && prof.contains("void rt_prof_anchor(void)"));
    let c = scratch().join("recurse_env.c");
    let r = Command::new(BIN)
        .arg("--emit-c")
        .arg(&src)
        .arg("-o")
        .arg(&c)
        .env("CAIMAN_PROFILE", "1")
        .output()
        .expect("run --emit-c with CAIMAN_PROFILE=1");
    assert!(r.status.success());
    assert_eq!(fs::read_to_string(&c).unwrap(), prof, "CAIMAN_PROFILE=1 must match --profile");
}

/// A release build has no profiler symbol; a profile build has them.
#[test]
fn a_release_binary_has_no_profiler_symbol() {
    let src = fixture("recurse");
    let release = compile(&emit_text(&src, &[], "recurse_release.c"), "recurse_release", &[]);
    let profile = compile(&emit_text(&src, &["--profile"], "recurse_profile_nm.c"), "recurse_profile_nm", &["-Wno-unused-function", "-Wno-unused-variable"]);
    let nm = |bin: &Path| -> String {
        let o = Command::new("nm").arg(bin).output().expect("run nm");
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    let rel = nm(&release);
    for sym in ["rt_prof_anchor", "rt_sample", "rt_fn_tab", "rt_sm_"] {
        assert!(!rel.contains(sym), "release binary has the symbol {}", sym);
    }
    let prof = nm(&profile);
    assert!(prof.contains("rt_prof_anchor") && prof.contains("rt_fn_tab"), "the profile binary has no profiler symbol");
}

/// `--profile` and `--alloc-profile` together: one binary, both reports.
#[test]
fn the_profile_and_the_allocation_profile_combine() {
    let src = fixture("recurse");
    let c = emit_text(&src, &["--profile", "--alloc-profile"], "recurse_both.c");
    let bin = compile(&c, "recurse_both", &["-Wno-unused-function", "-Wno-unused-variable"]);
    let out = scratch().join("recurse_both.prof.json");
    let alloc = scratch().join("recurse_both.alloc.json");
    let _ = fs::remove_file(&out);
    let r = Command::new(&bin)
        .env("CAIMAN_PROF", "cpu")
        .env("CAIMAN_PROF_HZ", "200")
        .env("CAIMAN_PROF_OUT", &out)
        .env("CAIMAN_ALLOC_REPORT", &alloc)
        .arg("150000000")
        .output()
        .expect("run recurse with both profiles");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(alloc.exists(), "no allocation report");
    let got = check(
        r#"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["build"]["alloc_sites"] is True, d["build"]
print("ok")
"#,
        &out,
    );
    assert!(got.starts_with("ok"), "{}", got);
}

const SLOT_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
rf = {r["id"]: r["name"] for r in d["riverflows"]}
names = sorted(rf.values())
assert "alpha" in names and "beta" in names, d["riverflows"]
assert len(set(rf)) == len(rf), d["riverflows"]
ids = {n: i for i, n in rf.items()}
alpha, beta = ids["alpha"], ids["beta"]
assert alpha != beta, rf
# Every cpu sample names the riverflow that ran it by number: the two riverflows each own samples.
by = {}
for x in d["cpu"]:
    by[x["t"]] = by.get(x["t"], 0) + x["n"]
assert by.get(alpha, 0) > 0 and by.get(beta, 0) > 0, (by, rf)
print("ok riverflows=%d alpha=%d beta=%d" % (len(rf), by[alpha], by[beta]))
"#;

/// B-823: the sampler keys riverflows by number, so two riverflows that ran in one slot are two entries with their own names.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "profiler sampling timers are Linux only (runtime/os/macos/sys.h has no sampling timer; BACKLOG B-2121)")]
fn reused_slot_keeps_riverflows_apart() {
    let c = emit_text(&fixture("slot_reuse"), &["--profile"], "slot_reuse.c");
    let bin = compile(&c, "slot_reuse", &["-Wno-unused-function", "-Wno-unused-variable"]);
    let out = scratch().join("slot_reuse.prof.json");
    let _ = fs::remove_file(&out);
    let r = Command::new(&bin)
        .env("CAIMAN_PROF", "cpu")
        .env("CAIMAN_PROF_HZ", "1000")
        .env("CAIMAN_PROF_OUT", &out)
        .arg("40000000")
        .output()
        .expect("run slot_reuse");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let got = check(SLOT_CHECK, &out);
    assert!(got.starts_with("ok"), "{}", got);
}

/// Runs `file` with no argument under `timeout 10` on the three executors of the mir_diff walk (the AST engine,
/// `--run-mir`, and `--run-mir` with `CAIMAN_MIR_OPT=1`), stdin null, on the debug binary; returns the three stdouts.
/// Exit 124 is the timeout of `timeout`, so a program with a heavy default fails here.
fn no_argument_runs(file: &Path) -> Vec<(&'static str, String)> {
    let runs: [(&str, &[&str], &[(&str, &str)]); 3] = [("AST", &[], &[]), ("MIR", &["--run-mir"], &[]), ("MIR-O0", &["--run-mir"], &[("CAIMAN_MIR_OPT", "1")])];
    runs.iter()
        .map(|(label, args, env)| {
            let mut c = Command::new("timeout");
            c.arg("10").arg(BIN).args(*args).arg(file).stdin(Stdio::null());
            for (k, v) in *env {
                c.env(k, v);
            }
            let r = c.output().expect("run timeout");
            assert_eq!(r.status.code(), Some(0), "{}: {} (124 is the timeout)\n{}", label, file.display(), String::from_utf8_lossy(&r.stderr));
            (*label, String::from_utf8_lossy(&r.stdout).to_string())
        })
        .collect()
}

/// B-884 (DECISIONS 117.54, lane 329): recurse.cm takes its step count as its first argument; with no argument it runs a
/// small default, so the whole-corpus walk of tests/mir_diff.rs still compiles and runs it on all three executors. The
/// two tests above that run the binary pass 150000000. No engine disagrees on the default.
#[test]
fn recurse_has_a_small_default_with_no_arguments() {
    let out = no_argument_runs(&fixture("recurse"));
    for (label, text) in &out[1..] {
        assert_eq!(text, &out[0].1, "{} differs from {}", label, out[0].0);
    }
    assert!(out[0].1.trim().parse::<i64>().is_ok(), "one integer line expected: {:?}", out[0].1);
}
