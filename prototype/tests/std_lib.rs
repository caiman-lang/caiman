//! Lane 006 std library tests: every `tests/std/*.cm` program runs in the interpreter and in the C backend
//! (gcc -O0 with ASan and UBSan), and the two must agree. The first line of a program says what it expects:
//!   `// expect: ok`           both exit 0, identical stdout, no line containing `FAIL`, a final `prints: done`
//!   `// expect: run <text>`   both exit 1 with identical stdout, and `<text>` in the error output of each
//!   `// expect: compile <E>`  the front end rejects it (interpreter and --emit-c) with code `<E>`
//!   `// expect: c-only ok`    only the C backend runs it (sockets: the interpreter has none); no `FAIL`, `done`
//! Generated files go to `scratch/std_lib/run-<pid>/` at the repository root (git-ignored; private to the process, lane 358).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn programs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(manifest_dir().join("tests/std"))
        .expect("tests/std exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map_or(false, |x| x == "cm"))
        .collect();
    v.sort();
    v
}

fn run_c(src: &Path, scratch: &Path, args: &[&str]) -> Result<(String, String, i32), String> {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let c = scratch.join(format!("{}.c", name));
    let bin = scratch.join(&name);
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c).output().map_err(|e| e.to_string())?;
    if !emit.status.success() {
        return Err(format!("emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr)));
    }
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .map_err(|e| e.to_string())?;
    if !cc.status.success() {
        return Err(format!("gcc failed: {}", String::from_utf8_lossy(&cc.stderr)));
    }
    let out = Command::new("timeout").env("CAIMAN_TRACE", "on")
        .arg("60")
        .arg(&bin)
        .args(args)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .current_dir(scratch)
        .output()
        .map_err(|e| e.to_string())?;
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if stderr.contains("AddressSanitizer") || stderr.contains("runtime error:") {
        return Err(format!("sanitizer report: {}", stderr));
    }
    Ok((String::from_utf8_lossy(&out.stdout).to_string(), stderr, out.status.code().unwrap_or(-1)))
}

fn check(src: &Path, scratch: &Path) -> Result<(), String> {
    let text = fs::read_to_string(src).map_err(|e| e.to_string())?;
    let expect = text.lines().next().and_then(|l| l.strip_prefix("// expect: ")).ok_or("no expect line")?.trim().to_string();
    let interp = || Command::new(BIN).env("CAIMAN_TRACE", "on").arg(src).current_dir(scratch).output().map_err(|e| e.to_string());
    if let Some(code) = expect.strip_prefix("compile ") {
        let i = interp()?;
        let all = format!("{}{}", String::from_utf8_lossy(&i.stdout), String::from_utf8_lossy(&i.stderr));
        if i.status.success() || !all.contains(code) {
            return Err(format!("interpreter did not reject with {}: {}", code, all));
        }
        let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(scratch.join("rej.c")).output().map_err(|e| e.to_string())?;
        let eall = format!("{}{}", String::from_utf8_lossy(&e.stdout), String::from_utf8_lossy(&e.stderr));
        if e.status.success() || !eall.contains(code) {
            return Err(format!("--emit-c did not reject with {}: {}", code, eall));
        }
        return Ok(());
    }
    if expect == "c-only ok" {
        // Lane 358 (B-918, DECISIONS 117.358 D4): the program is built from a copy in the worker's private scratch directory
        // with each fixed 77xx loopback port replaced by a free one (`common::with_free_ports`, as tests/host_c.rs does since
        // lane 069), so two runs of this test at once do not listen on one port. Its std import resolves from the toolchain.
        let copy = scratch.join(src.file_name().ok_or("no file name")?);
        fs::write(&copy, common::with_free_ports(&text).0).map_err(|e| format!("write {} with free ports: {e}", copy.display()))?;
        let (out, err, status) = run_c(&copy, scratch, &[])?;
        if status != 0 || out.contains("FAIL") || !out.contains("prints: done") {
            return Err(format!("c-only: status {} stdout {} stderr {}", status, out, err));
        }
        return Ok(());
    }
    let i = interp()?;
    let istdout = String::from_utf8_lossy(&i.stdout).to_string();
    let istderr = String::from_utf8_lossy(&i.stderr).to_string();
    let (cstdout, cstderr, cstatus) = run_c(src, scratch, &[])?;
    let istatus = i.status.code().unwrap_or(-1);
    if istatus != cstatus || istdout != cstdout {
        return Err(format!("engines differ: interp {} / C {}\n--- interp\n{}{}\n--- C\n{}{}", istatus, cstatus, istdout, istderr, cstdout, cstderr));
    }
    if expect == "ok" {
        if istatus != 0 || istdout.contains("FAIL") || !istdout.contains("prints: done") {
            return Err(format!("not ok: status {}\n{}{}", istatus, istdout, istderr));
        }
        return Ok(());
    }
    if let Some(msg) = expect.strip_prefix("run ") {
        if istatus != 1 || !(istderr.contains(msg) || istdout.contains(msg)) || !(cstderr.contains(msg) || cstdout.contains(msg)) {
            return Err(format!("expected run error {:?}: interp {} {}{} / C {} {}", msg, istatus, istdout, istderr, cstatus, cstderr));
        }
        return Ok(());
    }
    Err(format!("unknown expect {}", expect))
}

#[test]
fn std_library_programs_agree_in_both_engines() {
    // Lane 358 (B-918, D4): private to this process (`scratch/std_lib/run-<pid>`), so two runs in one worktree do not
    // write each other's C files and binaries.
    let scratch = common::private_dir(&manifest_dir().join("../scratch/std_lib"), "run");
    let mut progs = programs();
    // Lane 358 (DECISIONS 117.358 D5): `STD_LIB_ONLY=<text>` runs only the programs whose file name contains the text (a fast
    // subset, as CAIMAN_DIFF_C_ONLY in tests/diff_c.rs). The floor is for the whole set, so it is not checked for a subset;
    // a text that names no program fails, so a mistyped subset cannot pass with nothing run.
    let only = std::env::var("STD_LIB_ONLY").ok().filter(|v| !v.trim().is_empty());
    if let Some(text) = &only {
        progs.retain(|p| p.file_stem().map_or(false, |n| n.to_string_lossy().contains(text.as_str())));
        eprintln!("std_lib: STD_LIB_ONLY={text}: {} programs", progs.len());
        assert!(!progs.is_empty(), "STD_LIB_ONLY={text} names no program in tests/std");
    } else {
        assert!(progs.len() >= 96, "expected at least 60 std programs, found {}", progs.len());
    }
    let failures = std::sync::Mutex::new(Vec::new());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for w in 0..6 {
            let (progs, failures, next, scratch) = (&progs, &failures, &next, &scratch);
            s.spawn(move || loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if i >= progs.len() {
                    break;
                }
                let dir = scratch.join(format!("w{}", w));
                fs::create_dir_all(&dir).unwrap();
                if let Err(e) = check(&progs[i], &dir) {
                    failures.lock().unwrap().push(format!("{}: {}", progs[i].display(), e));
                }
            });
        }
    });
    let f = failures.into_inner().unwrap();
    assert!(f.is_empty(), "{} of {} std programs failed:\n{}", f.len(), progs.len(), f.join("\n\n"));
}

/// Lane 358 (B-918, DECISIONS 117.358 D4): the seven c-only programs that listen on a fixed 77xx loopback port, and the port.
const FIXED_PORT_PROGRAMS: [(&str, u16); 7] = [
    ("std_io_22_ok_tcp_frame_loopback", 7733),
    ("std_io_23_ok_tcp_read_exact_closed", 7734),
    ("std_io_24_ok_tcp_closed_before_first_byte", 7735),
    ("std145_io_01_ok_tcp_read_exact_cases", 7736),
    ("std145_io_02_ok_tcp_read_frame_cases", 7737),
    ("std192_iocause_04_c_only_closed", 7791),
    ("std_io_36_ok_yield_polls_descriptors", 7796),
];

/// The whole-token numbers of `text`: runs of digits with no letter, digit or `_` joined to either end.
fn number_tokens(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let joins = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut v = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let j = (i..b.len()).find(|&k| !b[k].is_ascii_digit()).unwrap_or(b.len());
        if (i == 0 || !joins(b[i - 1])) && (j == b.len() || !joins(b[j])) {
            v.push(&text[i..j]);
        }
        i = j;
    }
    v
}

/// `with_free_ports` takes every one of the seven literals out (in a text that names each twice, as a listener and its client
/// do, and in each of the seven programs), gives the two uses of one literal the same port, and leaves 77330 and the names
/// that contain 7733 as they were.
#[test]
fn with_free_ports_replaces_the_fixed_ports_and_nothing_else() {
    let mut src = String::new();
    for (_, p) in FIXED_PORT_PROGRAMS {
        src.push_str(&format!("    let l{p} = tcp_listen({p})?;\n    let n = client({p});\n"));
    }
    src.push_str("    let big = 77330;\n    let port_7733 = x7733y;\n");
    let (out, pairs) = common::with_free_ports(&src);
    let written: Vec<u16> = pairs.iter().map(|(w, _)| *w).collect();
    assert_eq!(written, FIXED_PORT_PROGRAMS.iter().map(|(_, p)| *p).collect::<Vec<_>>(), "{pairs:?}");
    for (w, a) in &pairs {
        assert!(!(7700..=7799).contains(a), "{w} became {a}, still a 77xx port");
        let listen = format!("    let l{w} = tcp_listen({a})?;\n");
        let client = format!("    let n = client({a});\n");
        assert!(out.contains(&format!("{listen}{client}")), "the two uses of {w} do not both use {a}:\n{out}");
    }
    let mut actual: Vec<u16> = pairs.iter().map(|(_, a)| *a).collect();
    actual.sort();
    actual.dedup();
    assert_eq!(actual.len(), FIXED_PORT_PROGRAMS.len(), "two literals got one port: {pairs:?}");
    for t in number_tokens(&out) {
        assert!(!(t.len() == 4 && t.starts_with("77")), "the whole-token literal {t} is still there:\n{out}");
    }
    assert!(out.contains("    let big = 77330;\n    let port_7733 = x7733y;\n"), "77330 or a name containing 7733 changed:\n{out}");
    for (name, p) in FIXED_PORT_PROGRAMS {
        let text = fs::read_to_string(manifest_dir().join("tests/std").join(format!("{name}.cm"))).expect("read the program");
        assert_eq!(text.lines().next(), Some("// expect: c-only ok"), "{name}");
        let uses = number_tokens(&text).iter().filter(|t| **t == p.to_string()).count();
        assert_eq!(uses, 2, "{name} names {p} {uses} times, not twice (tcp_listen and the client)");
        let (out, pairs) = common::with_free_ports(&text);
        assert_eq!(pairs.len(), 1, "{name}: {pairs:?}");
        assert_eq!(pairs[0].0, p, "{name}: {pairs:?}");
        assert!(!number_tokens(&out).iter().any(|t| t.len() == 4 && t.starts_with("77")), "{name} keeps a 77xx port");
        let port = pairs[0].1.to_string();
        let before = number_tokens(&text).iter().filter(|t| **t == port).count();
        assert_eq!(number_tokens(&out).iter().filter(|t| **t == port).count(), before + 2, "{name}: the two uses of {p} do not both use {port}");
    }
}

/// B-2032: `with_free_ports` must not panic when the program contains non-ASCII UTF-8 characters.
#[test]
fn with_free_ports_handles_non_ascii_characters() {
    let src = "// café — 7733\nlet p = 7733; // naïve 🎉\nlet q = 7734;\n";
    let (out, pairs) = common::with_free_ports(src);
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    assert_eq!(pairs[0].0, 7733);
    assert_eq!(pairs[1].0, 7734);
    assert!(out.contains("café — ") && out.contains("naïve 🎉"), "non-ASCII text mangled:\n{out}");
    assert!(!number_tokens(&out).iter().any(|t| *t == "7733" || *t == "7734"), "{out}");
    // Also when non-ASCII bytes directly abut the 77xx token (not ASCII alphanumeric or `_`).
    let adj = "—7735—\n";
    let (out_adj, pairs_adj) = common::with_free_ports(adj);
    assert_eq!(pairs_adj.len(), 1, "{pairs_adj:?}");
    assert_eq!(out_adj, format!("—{}—\n", pairs_adj[0].1));
}

/// B-1377: `io_tcp_read_exact` and `io_tcp_read_frame` distinguish peer reset (`ECONNRESET` -> `IoError::Closed` ->
/// `IoErr::Closed` before first byte / `IoErr::Short` mid-read or mid-frame) from deadline timeout (`IoError::TimedOut` -> `IoErr::Failed`).
#[test]
fn io_tcp_read_exact_and_frame_distinguish_reset_from_timeout() {
    use std::io::Write;
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;

    let set_rst_linger = |stream: &std::net::TcpStream| {
        #[repr(C)]
        struct Linger {
            l_onoff: i32,
            l_linger: i32,
        }
        extern "C" {
            fn setsockopt(fd: i32, level: i32, optname: i32, optval: *const Linger, optlen: u32) -> i32;
        }
        #[cfg(target_os = "macos")]
        const SOL_SOCKET: i32 = 0xffff;
        #[cfg(target_os = "macos")]
        const SO_LINGER: i32 = 0x0080;
        #[cfg(target_os = "linux")]
        const SOL_SOCKET: i32 = 1;
        #[cfg(target_os = "linux")]
        const SO_LINGER: i32 = 13;
        let lg = Linger { l_onoff: 1, l_linger: 0 };
        let rc = unsafe { setsockopt(stream.as_raw_fd(), SOL_SOCKET, SO_LINGER, &lg, std::mem::size_of::<Linger>() as u32) };
        assert_eq!(rc, 0, "setsockopt SO_LINGER failed: {}", std::io::Error::last_os_error());
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local_addr").port();
    let server = std::thread::spawn(move || {
        // 1. exact timeout: accept, hold silent briefly until client times out
        let (s1, _) = listener.accept().expect("accept 1");
        std::thread::sleep(std::time::Duration::from_millis(250));
        drop(s1);
        // 2. exact RST before first byte: SO_LINGER(1, 0) drop -> ECONNRESET
        let (s2, _) = listener.accept().expect("accept 2");
        set_rst_linger(&s2);
        drop(s2);
        // 3. exact RST after 2 bytes (want 4) -> IoErr::Short
        let (mut s3, _) = listener.accept().expect("accept 3");
        s3.write_all(b"hi").expect("write partial exact");
        s3.flush().ok();
        std::thread::sleep(std::time::Duration::from_millis(20));
        set_rst_linger(&s3);
        drop(s3);
        // 4. frame timeout: hold silent
        let (s4, _) = listener.accept().expect("accept 4");
        std::thread::sleep(std::time::Duration::from_millis(250));
        drop(s4);
        // 5. frame RST before first byte -> IoErr::Closed
        let (s5, _) = listener.accept().expect("accept 5");
        set_rst_linger(&s5);
        drop(s5);
        // 6. frame RST after 4-byte header + 1 byte body -> IoErr::Short
        let (mut s6, _) = listener.accept().expect("accept 6");
        s6.write_all(&[0, 0, 0, 6, b'x']).expect("write partial frame");
        s6.flush().ok();
        std::thread::sleep(std::time::Duration::from_millis(20));
        set_rst_linger(&s6);
        drop(s6);
    });

    let scratch = common::private_dir(&manifest_dir().join("../scratch/std_lib"), "b1377");
    let prog = scratch.join("b1377_reset_vs_timeout.cm");
    let code = format!(
        "import std.io;\n\
         fn label(e: IoErr): Str {{\n\
             match e {{\n\
                 IoErr::Closed => \"Closed\",\n\
                 IoErr::Short => \"Short\",\n\
                 IoErr::Failed => \"Failed\",\n\
                 IoErr::Full => \"Full\",\n\
             }}\n\
         }}\n\
         fn step_exact(port: Int, dl: Int): Str with Net, Suspend {{\n\
             let c = match tcp_connect(port) {{ Ok(c) => c, Err(_) => {{ return \"connect_err\"; }} }};\n\
             var buf = bytes_with_cap(16);\n\
             net_deadline(dl);\n\
             let r = io_tcp_read_exact(c, buf, 4);\n\
             net_deadline(0);\n\
             discard c.close();\n\
             match r {{ Ok(_) => \"Ok\", Err(e) => label(e) }}\n\
         }}\n\
         fn step_frame(port: Int, dl: Int): Str with Net, Suspend {{\n\
             let c = match tcp_connect(port) {{ Ok(c) => c, Err(_) => {{ return \"connect_err\"; }} }};\n\
             var buf = bytes_with_cap(16);\n\
             net_deadline(dl);\n\
             let r = io_tcp_read_frame(c, buf);\n\
             net_deadline(0);\n\
             discard c.close();\n\
             match r {{ Ok(_) => \"Ok\", Err(e) => label(e) }}\n\
         }}\n\
         pub fn main() with Net, Suspend {{\n\
             print(\"exact_timeout\", step_exact({port}, 50));\n\
             print(\"exact_rst_0\", step_exact({port}, 2000));\n\
             print(\"exact_rst_mid\", step_exact({port}, 2000));\n\
             print(\"frame_timeout\", step_frame({port}, 50));\n\
             print(\"frame_rst_0\", step_frame({port}, 2000));\n\
             print(\"frame_rst_mid\", step_frame({port}, 2000));\n\
         }}\n"
    );
    fs::write(&prog, code).expect("write b1377 test program");
    let (stdout, stderr, status) = run_c(&prog, &scratch, &[]).expect("run b1377 C binary");
    server.join().expect("server thread");
    let _ = fs::remove_dir_all(&scratch);
    assert_eq!(status, 0, "b1377 C failed: {stdout}\n{stderr}");
    for want in [
        "prints: exact_timeout Failed",
        "prints: exact_rst_0 Closed",
        "prints: exact_rst_mid Short",
        "prints: frame_timeout Failed",
        "prints: frame_rst_0 Closed",
        "prints: frame_rst_mid Short",
    ] {
        assert!(stdout.contains(want), "missing `{want}` in:\n{stdout}\n{stderr}");
    }
}
