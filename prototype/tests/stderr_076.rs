//! Lane 076 C2 to C4: `eprint(...)` writes its arguments, joined by single spaces, as one plain line on file descriptor 2
//! (docs/spec/STD_BUILTINS.md R-OUT-4). It is not a trace step and not subject to CAIMAN_TRACE; it keeps program order among
//! itself and, with `CAIMAN_TRACE=stderr`, with the trace lines; it never reaches stdout and never moves a step number or the
//! seeded `trace-hash:`. Both engines (the interpreter and `--run-c`) are checked on the same programs.
//!
//! Generated files go to `scratch/stderr_076/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn prog(name: &str) -> PathBuf {
    manifest().join("tests/stderr_076").join(name)
}

fn scratch() -> PathBuf {
    let d = manifest().join("../scratch/stderr_076");
    fs::create_dir_all(&d).expect("create scratch/stderr_076");
    d
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn run(engine: &str, path: &Path, trace: Option<&str>, args: &[&str]) -> Output {
    let mut c = Command::new(BIN);
    if engine == "c" {
        c.arg("--run-c");
    }
    c.args(args).arg(path).env_remove("CAIMAN_TRACE");
    if let Some(t) = trace {
        c.env("CAIMAN_TRACE", t);
    }
    c.output().expect("run caiman-proto")
}

const MODES: [Option<&str>; 4] = [None, Some("on"), Some("stderr"), Some("off")];

fn want_stdout(mode: Option<&str>) -> &'static str {
    match mode {
        None => "one\nraw\nthree\n",
        Some("on") => "step 1: riverflow 0 runs\nstep 2: riverflow 0 prints: one\nraw\nstep 3: riverflow 0 logs: two\nstep 4: riverflow 0 prints: three\nstep 5: riverflow 0 finishes\n",
        _ => "raw\n",
    }
}

fn want_stderr(mode: Option<&str>) -> &'static str {
    match mode {
        Some("stderr") => "step 1: riverflow 0 runs\nstep 2: riverflow 0 prints: one\nerr 2 x\nstep 3: riverflow 0 logs: two\nerr2\nstep 4: riverflow 0 prints: three\nstep 5: riverflow 0 finishes\n",
        _ => "err 2 x\nerr2\n",
    }
}

#[test]
fn eprint_matrix_order_and_invariance() {
    let order = prog("order.cm");
    let plain = prog("order_plain.cm");
    let (mut no_text, mut exact, mut same_out) = (0, 0, 0);
    let mut stderr_mode = Vec::new();
    for engine in ["interp", "c"] {
        for mode in MODES {
            let o = run(engine, &order, mode, &[]);
            assert_eq!(o.status.code(), Some(0), "{} {:?}: {}", engine, mode, text(&o.stderr));
            // The C runtime's own note `trace: stack N MiB (big)` (rt_main.h, written when tracing is on or on stderr) is on the base
            // and is not part of the program's output: it is dropped here (handoff note on C2).
            let err: String = text(&o.stderr).lines().filter(|l| !l.starts_with("trace: stack ")).map(|l| format!("{}\n", l)).collect();
            let out = text(&o.stdout);
            if !out.contains("err") {
                no_text += 1;
            }
            assert_eq!(out, want_stdout(mode), "{} {:?} stdout", engine, mode);
            if err == want_stderr(mode) {
                exact += 1;
            }
            assert_eq!(err, want_stderr(mode), "{} {:?} stderr", engine, mode);
            let p = run(engine, &plain, mode, &[]);
            if text(&p.stdout) == out {
                same_out += 1;
            }
            if mode == Some("stderr") {
                stderr_mode.push(err);
            }
        }
    }
    println!("eprint matrix: stdout without eprint text {} of 8, stderr exact {} of 8", no_text, exact);
    assert_eq!(stderr_mode[0], stderr_mode[1]);
    println!("eprint order (CAIMAN_TRACE=stderr): interpreter and c equal, {} stderr lines in program order", stderr_mode[0].lines().count());
    println!("eprint stdout invariance: stdout equal to the program without the eprint calls in {} of 8 runs", same_out);
    assert_eq!((no_text, exact, same_out), (8, 8, 8));
}

fn hash_of(o: &Output) -> String {
    text(&o.stdout).lines().last().expect("a last line").to_string()
}

#[test]
fn eprint_seeded_trace_hash_is_unchanged() {
    let base = run("interp", &prog("seed_base.cm"), None, &["--seed", "7"]);
    let with = run("interp", &prog("seed.cm"), None, &["--seed", "7"]);
    assert!(base.status.success() && with.status.success(), "{} {}", text(&base.stderr), text(&with.stderr));
    let (hb, hw) = (hash_of(&base), hash_of(&with));
    assert!(hb.starts_with("trace-hash: "), "{}", hb);
    assert_eq!(hb, hw, "eprint moves the seeded trace-hash");
    assert_eq!(text(&with.stderr), "between\n", "the eprint line goes to stderr");
    assert!(!text(&with.stdout).contains("between"), "eprint reached stdout");
    println!("eprint seeded: {} with and without eprint calls", hb.replace("trace-hash: ", "trace-hash "));
}

/// Emits and builds `leak.cm` with the loop count `n`; returns the binary.
fn build_leak(n: u32, flags: &[&str]) -> PathBuf {
    let src = fs::read_to_string(prog("leak.cm")).expect("read leak.cm");
    assert!(src.contains("let n = 10;"), "leak.cm lost its count line");
    let dir = scratch();
    let tag = format!("leak_{}_{}", n, if flags.len() > 2 { "asan" } else { "o2" });
    let cm = dir.join(format!("{}.cm", tag));
    fs::write(&cm, src.replace("let n = 10;", &format!("let n = {};", n))).unwrap();
    let c = dir.join(format!("{}.c", tag));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("--emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let bin = dir.join(&tag);
    let cc = Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    fs::remove_file(&c).ok();
    fs::remove_file(&cm).ok();
    bin
}

fn live_of(n: u32) -> u64 {
    let bin = build_leak(n, &["-O2"]);
    let o = Command::new(&bin).env("CAIMAN_TRACE", "off").env("CAIMAN_STATS", "1").output().expect("run");
    fs::remove_file(&bin).ok();
    assert!(o.status.success(), "{}", text(&o.stderr));
    let err = text(&o.stderr);
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("number")
}

#[test]
fn eprint_does_not_leak_an_owned_bytes_temporary() {
    let (a, b) = (live_of(10), live_of(3000));
    println!("live={} (10 iterations), live={} (3000 iterations)", a, b);
    assert_eq!(a, b);
    println!("eprint leak: live 10 iterations equals live 3000 iterations");
}

#[test]
fn eprint_is_clean_under_asan_and_ubsan() {
    let bin = build_leak(10, &["-O0", "-fsanitize=undefined,address"]);
    let o = Command::new(&bin).env_remove("CAIMAN_TRACE").env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    fs::remove_file(&bin).ok();
    let err = text(&o.stderr);
    let reports = err.matches("ERROR: AddressSanitizer").count() + err.matches("LeakSanitizer").count() + err.matches("runtime error:").count();
    assert!(o.status.success() && reports == 0, "status {:?}: {}", o.status.code(), err);
    assert_eq!(text(&o.stdout), "done\n");
    println!("eprint asan: {} reports", reports);
}

fn check_src(name: &str, src: &str, engine: &str) -> Output {
    let p = scratch().join(format!("{}.cm", name));
    fs::write(&p, src).unwrap();
    run(engine, &p, None, &[])
}

#[test]
fn rules() {
    // An idempotent fn that calls eprint: E0408, like raw_line.
    let o = check_src("idem", "idempotent fn f(b: borrow Bytes): Int { eprint(b); 1 }\npub fn main() { let b = bytes_from_str(\"q\"); print(f(b)) }\n", "interp");
    assert!(text(&o.stderr).contains("E0408") && text(&o.stderr).contains("`eprint`"), "{}", text(&o.stderr));
    // The seed is a UInt32: an Int variable is E1401.
    let o = check_src("seed_int", "pub fn main() {\n    let b = bytes_from_str(\"abc\");\n    let s: Int = 0;\n    print(crc32c_update(s, b, 0, 3))\n}\n", "interp");
    assert!(text(&o.stderr).contains("E1401"), "{}", text(&o.stderr));
    // Three arguments: E1403, and crc32c keeps its text for two.
    let o = check_src("three", "pub fn main() {\n    let b = bytes_from_str(\"abc\");\n    print(crc32c_update(0, b, 0))\n}\n", "interp");
    assert!(text(&o.stderr).contains("E1403") && text(&o.stderr).contains("`crc32c_update` takes 4 argument(s), found 3"), "{}", text(&o.stderr));
    let o = check_src("two", "pub fn main() {\n    let b = bytes_from_str(\"abc\");\n    print(crc32c(b, 0))\n}\n", "interp");
    assert!(text(&o.stderr).contains("`crc32c` takes 3 argument(s), found 2"), "{}", text(&o.stderr));
    // A plain fn with no effect may call eprint.
    let o = check_src("plain", "fn f(n: Int): Int { eprint(\"n\", n); n + 1 }\npub fn main() { print(f(1)) }\n", "interp");
    assert!(o.status.success(), "{}", text(&o.stderr));
    assert_eq!((text(&o.stdout), text(&o.stderr)), ("2\n".to_string(), "n 1\n".to_string()));
    // A range past the end stops both engines with the crc32c text.
    let src = "pub fn main() {\n    let b = bytes_from_str(\"abc\");\n    print(crc32c_update(0, b, 1, 5))\n}\n";
    let (i, c) = (check_src("range", src, "interp"), check_src("range", src, "c"));
    for o in [&i, &c] {
        assert_eq!(o.status.code(), Some(1));
        assert!(text(&o.stderr).contains("error: runtime error in `main`: bytes index out of range"), "{}", text(&o.stderr));
    }
    println!("rules: idempotent eprint E0408, crc32c_update with Int seed E1401, crc32c_update with 3 arguments E1403, eprint in a fn with no effect compiles, crc32c_update range error equal in interpreter and c");
}

#[test]
fn b1272_eprint_flushes_before_infinite_loop_or_timeout() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let src = scratch().join("b1272_loop.cm");
    fs::write(&src, "pub fn main() {\n    eprint(\"flushed before loop\");\n    while true {}\n}\n").unwrap();
    for (label, extra) in [("interp", &[][..]), ("mir", &["--run-mir"][..])] {
        let mut child = Command::new(BIN)
            .args(extra)
            .arg(&src)
            .env_remove("CAIMAN_TRACE")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        let stderr = child.stderr.take().expect("piped stderr");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut rdr = BufReader::new(stderr);
            let mut line = String::new();
            let _ = rdr.read_line(&mut line);
            let _ = tx.send(line);
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap_or_else(|e| {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{label}: timed out waiting for immediate eprint flush: {e}");
        });
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(got, "flushed before loop\n", "{label}: expected immediate eprint line");
    }
}

#[test]
fn b1272_eprint_survives_full_or_broken_stderr() {
    let src = scratch().join("b1272_full.cm");
    fs::write(
        &src,
        "pub fn main() {\n    print(\"out1\");\n    eprint(\"err1\");\n    raw_line(bytes_from_str(\"raw1\"));\n    print(\"out2\");\n}\n",
    )
    .unwrap();
    for (label, extra) in [("interp", &[][..]), ("mir", &["--run-mir"][..])] {
        // Direct /dev/full check when present (Linux):
        if Path::new("/dev/full").exists() {
            let full = fs::OpenOptions::new().write(true).open("/dev/full").expect("open /dev/full");
            let o = Command::new(BIN)
                .args(extra)
                .arg(&src)
                .env_remove("CAIMAN_TRACE")
                .stderr(full)
                .output()
                .expect("run /dev/full");
            assert_eq!(o.status.code(), Some(0), "{label} /dev/full exited {:?}", o.status.code());
            assert_eq!(text(&o.stdout), "out1\nraw1\nout2\n", "{label} /dev/full stdout");
        }
        // Broken stderr pipe (EPIPE with SIGPIPE ignored) + zero-size file (EFBIG with SIGXFSZ ignored):
        let err_file = scratch().join(format!("b1272_fsize0_{label}.txt"));
        let py = "import os, resource, signal, subprocess, sys
binp, src, errp, *extra = sys.argv[1:]
with open(errp, 'wb') as ef:
    r1 = subprocess.run([binp, *extra, src], stdout=subprocess.PIPE, stderr=ef, text=True,
                        preexec_fn=lambda: (signal.signal(signal.SIGXFSZ, signal.SIG_IGN), resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))))
rfd, wfd = os.pipe()
os.close(rfd)
try:
    r2 = subprocess.run([binp, *extra, src], stdout=subprocess.PIPE, stderr=wfd, text=True,
                        preexec_fn=lambda: signal.signal(signal.SIGPIPE, signal.SIG_IGN))
finally:
    os.close(wfd)
assert r1.returncode == 0 and r1.stdout == 'out1\\nraw1\\nout2\\n', (r1.returncode, r1.stdout)
assert r2.returncode == 0 and r2.stdout == 'out1\\nraw1\\nout2\\n', (r2.returncode, r2.stdout)
";
        let mut cmd = Command::new("python3");
        cmd.arg("-c").arg(py).arg(BIN).arg(&src).arg(&err_file).args(extra).env_remove("CAIMAN_TRACE");
        let o = cmd.output().expect("python3 stderr write-error check");
        let _ = fs::remove_file(&err_file);
        assert!(o.status.success(), "{label}: {}", text(&o.stderr));
    }
}
