//! Lane 075 (DECISIONS 103.76 AD5): `dir_lock`, `file_rename` and `file_replace`. Checks C1 (lock), C2 (kill and recover),
//! C3 (call order under strace) and C4 (semantics in both engines, negative tests, descriptor check) of
//! lanes/queue/075-fs-lock-replace.md. Scratch files go under the git-ignored `scratch/fs_lock_replace_075/`.
//! A durability claim is only what C2 (process death) and C3 (the order of calls) run; power loss is not tested.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/fs_lock_replace_075"), "run")
}

fn program(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fs_lock_replace_075").join(name)
}

/// Emit `tests/fs_lock_replace_075/<name>.cm` as C and compile it with `flags`; the binary's path.
fn build(name: &str, flags: &[&str]) -> PathBuf {
    let dir = scratch().join("bin");
    fs::create_dir_all(&dir).expect("bin dir");
    let tag = flags.join("").replace(['-', '=', ','], "");
    let c = dir.join(format!("{name}_{tag}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(program(&format!("{name}.cm"))).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c {name} failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{name}_{tag}"));
    let cc = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc {name} failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

const SAN: [&str; 4] = ["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"];
const FAST: [&str; 3] = ["-O2", "-Wall", "-Werror"];

/// A fresh empty directory under the private scratch directory.
fn fresh(label: &str) -> PathBuf {
    let d = scratch().join("work").join(label);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("work dir");
    d
}

fn text(o: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// (interpreter output, C output) of semantics.cm, each in a fresh working directory. Computed once per test process.
fn semantics() -> &'static (String, String) {
    static CACHE: OnceLock<(String, String)> = OnceLock::new();
    CACHE.get_or_init(|| {
        let dir = fresh("sem_interp");
        let i = common::output_within(Command::new(BIN).current_dir(&dir).arg(program("semantics.cm")), common::scaled(120), "semantics.cm on the interpreter").expect("interpreter run");
        let bin = build("semantics", &SAN);
        let dir = fresh("sem_c");
        let c = common::output_within(&mut Command::new(&bin).current_dir(&dir), common::scaled(120), "semantics.cm in C").expect("C run");
        let c_out = text(&c);
        assert!(!c_out.contains("Sanitizer") && !c_out.contains("runtime error"), "sanitizer report: {c_out}");
        (text(&i), c_out)
    })
}

/// The cause word of row `row` ("11", "12", "13") of a semantics output: `Err(Failed)`, `Ok`.
fn row_result(out: &str, row: &str) -> String {
    let line = out.lines().find(|l| l.starts_with(row)).unwrap_or_else(|| panic!("no row {row} in:\n{out}"));
    let rest = line.splitn(3, ' ').nth(2).unwrap_or("");
    match rest.strip_prefix("Err ") {
        Some(c) => format!("Err({c})"),
        None => rest.to_string(),
    }
}

fn lock_line(label: &str, out: &str) -> String {
    format!(
        "lock {label}: second holder {}, after close {}, missing directory {}",
        row_result(out, "11"),
        row_result(out, "12"),
        row_result(out, "13")
    )
}

fn spawn_piped(bin: &Path, cwd: &Path, args: &[&str]) -> Child {
    Command::new(bin).current_dir(cwd).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().expect("spawn")
}

/// Reads one line from the child's stdout with a blocking read.
fn read_line(child: &mut Child) -> String {
    let out = child.stdout.take().expect("stdout pipe");
    let mut r = BufReader::new(out);
    let mut s = String::new();
    r.read_line(&mut s).expect("read a line");
    child.stdout = Some(r.into_inner());
    s.trim().to_string()
}

/// C1: the lock in the interpreter, in C, and across processes (a kill -9 of the holder frees it).
#[test]
fn lock_c1() {
    let (interp, c) = semantics();
    let il = lock_line("interp", interp);
    let cl = lock_line("c", c);
    let want = |l: &str, who: &str| {
        assert_eq!(l, format!("lock {who}: second holder Err(Failed), after close Ok, missing directory Err(NotFound)"), "full output:\n{interp}\n---\n{c}");
    };
    want(&il, "interp");
    want(&cl, "c");
    println!("{il}");
    println!("{cl}");
    let holder = build("holder", &SAN);
    let tryer = build("trylock", &SAN);
    let dir = fresh("lock_proc");
    fs::create_dir_all(dir.join("ld")).expect("ld");
    let (mut refused, mut released) = (0, 0);
    let trials = 20;
    for _ in 0..trials {
        let mut h = spawn_piped(&holder, &dir, &["ld"]);
        assert_eq!(read_line(&mut h), "READY", "the holder did not get the lock");
        let second = common::output_within(Command::new(&tryer).current_dir(&dir).arg("ld"), common::scaled(60), "second process").expect("second");
        if text(&second).trim() == "refused Failed" {
            refused += 1;
        }
        h.kill().expect("kill -9 the holder");
        h.wait().expect("reap the holder");
        let third = common::output_within(Command::new(&tryer).current_dir(&dir).arg("ld"), common::scaled(60), "third process").expect("third");
        if text(&third).trim() == "granted" {
            released += 1;
        }
    }
    println!("lock c process: holder running, second process refused, kill -9 of the holder, third process granted; trials {trials} released {released}");
    assert_eq!(refused, trials, "second process refused");
    assert_eq!(released, trials, "third process granted");
}

// ---------- C2 ----------

fn crc32c(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
        }
    }
    !c
}

fn generation(g: i64) -> Vec<u8> {
    let mut b = vec![0u8; 65536];
    b[..8].copy_from_slice(&(g as u64).to_be_bytes());
    for i in 8..65532usize {
        b[i] = ((g * 131 + (i as i64) * 7 + (i as i64) / 256) % 256) as u8;
    }
    let crc = crc32c(&b[..65532]);
    b[65532..].copy_from_slice(&crc.to_be_bytes());
    b
}

/// The generation the file holds, `None` when it is torn (wrong length, derived bytes or checksum) and `Err` when absent.
fn whole(path: &Path) -> Result<Option<i64>, ()> {
    let d = match fs::read(path) {
        Ok(d) => d,
        Err(_) => return Err(()),
    };
    if d.len() != 65536 {
        return Ok(None);
    }
    let g = u64::from_be_bytes(d[..8].try_into().expect("8 bytes")) as i64;
    Ok(if generation(g) == d { Some(g) } else { None })
}

struct Seeded(u64);
impl Seeded {
    /// splitmix64.
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn delay_ms(&mut self) -> u64 {
        self.next() % 401
    }
}

/// Reads `n` lines from the child's stdout with one buffered reader, so a second line read together with the first is kept.
fn read_lines(child: &mut Child, n: usize) -> Vec<String> {
    let out = child.stdout.take().expect("stdout pipe");
    let mut r = BufReader::new(out);
    let mut v = Vec::new();
    for _ in 0..n {
        let mut s = String::new();
        r.read_line(&mut s).expect("read a line");
        v.push(s.trim().to_string());
    }
    child.stdout = Some(r.into_inner());
    v
}

/// One kill trial: pre-seed generation 0, start the writer, wait for READY (generation 0 replaced) and LOOP (its first loop
/// write done, so the load of the host cannot put the kill before the loop), sleep `delay`, SIGKILL. Returns `(whole, loop_seen, tmp_existed)`.
fn kill_trial_detail(bin: &Path, dir: &Path, mode: &str, delay: u64) -> (Result<Option<i64>, ()>, bool, bool) {
    let f = dir.join("seg.dat");
    let tmp = dir.join("seg.dat.tmp");
    let _ = fs::remove_file(&tmp);
    fs::write(&f, generation(0)).expect("pre-seed generation 0");
    let mut w = spawn_piped(bin, dir, &["seg.dat", mode]);
    let lines = read_lines(&mut w, 2);
    let loop_seen = lines == ["READY", "LOOP"];
    assert!(loop_seen, "the writer did not start its loop: {lines:?}");
    std::thread::sleep(Duration::from_millis(delay));
    w.kill().expect("SIGKILL the writer");
    w.wait().expect("reap the writer");
    let tmp_existed = tmp.exists();
    (whole(&f), loop_seen, tmp_existed)
}

/// One kill trial returning only the final file state (for control trials).
fn kill_trial(bin: &Path, dir: &Path, mode: &str, delay: u64) -> Result<Option<i64>, ()> {
    kill_trial_detail(bin, dir, mode, delay).0
}

/// C2: kill the writer at seeded points; the replaced file is always a whole generation.
#[test]
fn replace_kill_c2() {
    let bin = build("writer", &FAST);
    let dir = fresh("kill");
    let mut rng = Seeded(75);
    let (mut whole_n, mut torn, mut absent, mut loop_seen_n, mut tmp_existed_n) = (0, 0, 0, 0, 0);
    for _ in 0..100 {
        let d = rng.delay_ms();
        let (res, loop_seen, tmp_existed) = kill_trial_detail(&bin, &dir, "replace", d);
        if loop_seen {
            loop_seen_n += 1;
        }
        if tmp_existed {
            tmp_existed_n += 1;
        }
        match res {
            Ok(Some(_)) => whole_n += 1,
            Ok(None) => torn += 1,
            Err(()) => absent += 1,
        }
    }
    println!("replace kill (seed 75): trials 100 whole {whole_n} torn {torn} absent {absent} loop_seen {loop_seen_n} tmp_existed {tmp_existed_n}");
    let dir = fresh("control");
    let mut rng = Seeded(75);
    let mut ctl_torn = 0;
    for _ in 0..100 {
        let d = rng.delay_ms();
        if !matches!(kill_trial(&bin, &dir, "inplace", d), Ok(Some(_))) {
            ctl_torn += 1;
        }
    }
    println!("replace control in place (seed 75): trials 100 torn {ctl_torn}");
    // A stale temporary file is overwritten by the next replace and is gone after it.
    let dir = fresh("leftover");
    fs::write(dir.join("seg.dat.tmp"), b"stale").expect("stale tmp");
    let o = common::output_within(Command::new(&bin).current_dir(&dir).args(["seg.dat", "once"]), common::scaled(60), "writer once").expect("once");
    assert!(o.status.success(), "writer once: {}", text(&o));
    let ok = whole(&dir.join("seg.dat")) == Ok(Some(0)) && !dir.join("seg.dat.tmp").exists();
    println!("replace leftover: next replace overwrote the stale tmp, tmp {}", if ok { "absent" } else { "PRESENT or file wrong" });
    assert!(ok, "leftover");
    assert_eq!((whole_n, torn, absent), (100, 0, 0));
    assert_eq!(loop_seen_n, 100, "LOOP seen {loop_seen_n} of 100");
    assert!(tmp_existed_n >= 1, "no kill landed while seg.dat.tmp existed (tmp_existed {tmp_existed_n} of 100)");
    assert!(ctl_torn >= 1, "the control never showed a torn file");
}

// ---------- C3 ----------

/// Parse the calls between the two marker opens of an `order.cm` strace log.
fn parse_strace_order(trace: &str) -> String {
    let mut on = false;
    let mut words: Vec<String> = Vec::new();
    for l in trace.lines() {
        let call = l.splitn(2, ' ').nth(1).unwrap_or("");
        if call.starts_with("openat(") && call.contains("\"mark_a075\"") {
            on = true;
            continue;
        }
        if call.starts_with("openat(") && call.contains("\"mark_b075\"") {
            break;
        }
        if !on {
            continue;
        }
        let name = call.split('(').next().unwrap_or("");
        let w = match name {
            "openat" if call.contains("\"sdir\"") => "openat(dir)".to_string(),
            "openat" if call.contains(".tmp\"") => "openat(tmp)".to_string(),
            "openat" => format!("openat(other:{call})"),
            "rename" | "renameat" | "renameat2" => "rename".to_string(),
            other => other.to_string(),
        };
        words.push(w);
    }
    words.join(" ")
}

/// Run an strace-like invocation up to 2 times, retrying once on transient empty output and surfacing real failure details.
fn strace_order_with<F>(which: &str, mut run_once: F) -> Result<String, String>
where
    F: FnMut(usize) -> Result<(Option<i32>, bool, String, String, String), String>,
{
    for attempt in 0..2 {
        let (code, ok, stdout, stderr, trace) = run_once(attempt)?;
        if !ok {
            let reason = format!(
                "strace {which} failed (attempt {}): exit={code:?}, stderr={:?}, stdout={:?}, trace_bytes={}",
                attempt + 1,
                stderr.trim(),
                stdout.trim(),
                trace.len(),
            );
            if attempt == 0 && stderr.trim().is_empty() && stdout.trim().is_empty() && trace.trim().is_empty() {
                continue;
            }
            return Err(reason);
        }
        let parsed = parse_strace_order(&trace);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
        if attempt == 1 {
            return Err(format!(
                "strace {which} produced empty syscall order after 2 attempts: exit={code:?}, stderr={:?}, stdout={:?}, trace_bytes={}",
                stderr.trim(),
                stdout.trim(),
                trace.len(),
            ));
        }
    }
    unreachable!()
}

/// The calls between the two marker opens of an strace of order.cm, in the words of the lane file.
fn strace_order(which: &str) -> String {
    let bin = build("order", &FAST);
    strace_order_with(which, |attempt| {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        let dir = fresh(&format!("strace_{which}_{attempt}"));
        let log = dir.join("trace.txt");
        let st = Command::new("strace")
            .args(["-f", "-o"])
            .arg(&log)
            .args(["-e", "trace=openat,write,fdatasync,fsync,flock,rename,renameat,renameat2,close"])
            .arg(&bin)
            .arg(which)
            .current_dir(&dir)
            .output()
            .map_err(|e| format!("strace must be installed: {e}"))?;
        let trace = fs::read_to_string(&log).unwrap_or_else(|e| format!("<unreadable trace {}: {e}>", log.display()));
        Ok((
            st.status.code(),
            st.status.success(),
            String::from_utf8_lossy(&st.stdout).to_string(),
            String::from_utf8_lossy(&st.stderr).to_string(),
            trace,
        ))
    })
    .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn strace_order_retries_transient_empty_and_reports_errors() {
    // Transient empty output on attempt 0 succeeds on retry.
    let ok = strace_order_with("dir_lock", |attempt| {
        if attempt == 0 {
            Ok((Some(0), true, String::new(), String::new(), String::new()))
        } else {
            let trace = "123 openat(AT_FDCWD, \"mark_a075\", O_RDONLY) = 3\n\
                         123 openat(AT_FDCWD, \"sdir\", O_RDONLY) = 4\n\
                         123 flock(4, LOCK_EX) = 0\n\
                         123 openat(AT_FDCWD, \"mark_b075\", O_RDONLY) = 5\n";
            Ok((Some(0), true, String::new(), String::new(), trace.to_string()))
        }
    })
    .expect("retry on transient empty trace must succeed");
    assert_eq!(ok, "openat(dir) flock");

    // Non-zero exit status surfaces exit code and stderr instead of a blank failure.
    let err_status = strace_order_with("dir_lock", |_| {
        Ok((Some(1), false, String::new(), "strace: attach failed under load".to_string(), String::new()))
    })
    .expect_err("non-zero strace status must fail");
    assert!(err_status.contains("exit=Some(1)") && err_status.contains("strace: attach failed under load"), "{err_status}");

    // Repeated empty output fails with diagnostic context rather than a blank string.
    let err_empty = strace_order_with("dir_lock", |_| {
        Ok((Some(0), true, String::new(), "warning: no events".to_string(), String::new()))
    })
    .expect_err("persistent empty strace output must fail");
    assert!(err_empty.contains("empty syscall order after 2 attempts") && err_empty.contains("warning: no events"), "{err_empty}");
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "needs strace (Linux syscall order)")]
fn strace_order_c3() {
    for (which, label, want) in [
        ("lock", "dir_lock", "openat(dir) flock"),
        ("rename", "file_rename", "rename openat(dir) fsync close"),
        ("replace", "file_replace", "openat(tmp) write fdatasync close rename openat(dir) fsync close"),
    ] {
        let got = strace_order(which);
        println!("strace order {label}: {got}");
        assert_eq!(got, want, "{label}");
    }
}

// ---------- C4 ----------

/// (name, a function body that uses the builtin; each needs exactly the Disk effect).
const DISK_BUILTINS: [(&str, &str); 3] = [
    ("dir_lock", "match dir_lock(\"d\") { Ok(f) => { discard f.close(); 1 }, Err(_) => 0 }"),
    ("file_rename", "match file_rename(\"a\", \"b\") { Ok(_) => 1, Err(_) => 0 }"),
    ("file_replace", "match file_replace(\"a\", bytes_from_str(\"x\"), 0, 1) { Ok(_) => 1, Err(_) => 0 }"),
];

fn neg_run(text_: &str, run_c: bool) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = scratch().join("neg");
    fs::create_dir_all(&dir).expect("neg dir");
    let src = dir.join(format!("neg_{}.cm", NEXT.fetch_add(1, Ordering::SeqCst)));
    fs::write(&src, text_).expect("write");
    let mut cmd = Command::new(BIN);
    if run_c {
        cmd.arg("--run-c");
    }
    let o = cmd.arg(&src).current_dir(&dir).stdin(Stdio::null()).output().expect("run");
    text(&o)
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "fdcheck.cm counts descriptors in /proc/self/fd (macOS: /dev/fd); the program is hashed in emit_c_baseline.tsv, so it is not edited for macOS")]
fn semantics_c4() {
    let want = fs::read_to_string(program("semantics.expected")).expect("expected");
    let (interp, c) = semantics();
    assert_eq!(interp, &want, "interpreter output differs from semantics.expected");
    assert_eq!(c, &want, "C output differs from semantics.expected");
    println!("semantics: interpreter and C equal semantics.expected ({} rows)", want.lines().count());
    let (mut e_i, mut e_c, mut e_i2) = (0, 0, 0);
    for (name, body) in DISK_BUILTINS {
        let no_disk = format!("fn f(): Int with Clock {{ {body} }}\npub fn main() {{}}\n");
        if neg_run(&no_disk, false).contains("E0301") {
            e_i += 1;
        } else {
            println!("{name}: no E0301 in the interpreter");
        }
        if neg_run(&no_disk, true).contains("E0301") {
            e_c += 1;
        } else {
            println!("{name}: no E0301 with --run-c");
        }
        let idem = format!("idempotent fn f(): Int with Disk {{ {body} }}\npub fn main() {{}}\n");
        if neg_run(&idem, false).contains("E0408") {
            e_i2 += 1;
        } else {
            println!("{name}: no E0408 in an idempotent fn");
        }
        // With Disk the program is accepted.
        let ok = format!("fn f(): Int with Disk {{ {body} }}\npub fn main() {{}}\n");
        let out = neg_run(&ok, false);
        assert!(!out.contains("error"), "{name} with Disk: {out}");
    }
    println!("negative: E0301 {e_i} of 3 interpreter, {e_c} of 3 --run-c, E0408 {e_i2} of 3");
    assert_eq!((e_i, e_c, e_i2), (3, 3, 3));
    let bin = build("fdcheck", &SAN);
    let dir = fresh("fd");
    let o = common::output_within(Command::new(&bin).current_dir(&dir), common::scaled(300), "fdcheck").expect("fdcheck");
    let out = text(&o);
    assert!(!out.contains("Sanitizer"), "{out}");
    let field = |k: &str| -> i64 { out.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse().ok()).unwrap_or(-99) };
    assert!(field("before=") > 0 && field("before=") == field("after="), "descriptors differ: {out}");
    assert_eq!((field("locked="), field("replaced=")), (1000, 1000), "{out}");
    println!("fd check: 1000 lock and close cycles and 1000 replace cycles, descriptors before equal after");
}

#[test]
fn b1268_c4_and_path_edge_cases_agree_across_engines() {
    // Verify all 13 existing C4 rows in semantics.cm match semantics.expected across interp, --run-mir, and C:
    let want = fs::read_to_string(program("semantics.expected")).expect("expected");
    let (interp, c) = semantics();
    assert_eq!(interp, &want, "interpreter output differs from semantics.expected");
    assert_eq!(c, &want, "C output differs from semantics.expected");
    let mir_dir = fresh("sem_mir");
    let mir_out = common::output_within(
        Command::new(BIN).current_dir(&mir_dir).arg("--run-mir").arg(program("semantics.cm")),
        common::scaled(120),
        "semantics.cm on --run-mir",
    )
    .expect("mir run");
    assert!(mir_out.status.success(), "{}", text(&mir_out));
    assert_eq!(text(&mir_out), want, "--run-mir output differs from semantics.expected");

    // Edge cases from B-1268 across interp, --run-mir, and --run-c:
    let abs_root = fresh("b1268_abs_root");
    let abs_root_str = abs_root.to_str().expect("utf8 scratch");
    let edge_prog = r#"
fn cause(e: IoError): Str {
    match e {
        IoError::NotFound => "NotFound",
        IoError::Denied => "Denied",
        IoError::Closed => "Closed",
        IoError::Failed => "Failed",
        IoError::TimedOut => "TimedOut",
    }
}
fn unit(r: Result[IoError, Unit]): Str {
    match r { Ok(_) => "ok", Err(e) => "err " + cause(e) }
}
fn lock_st(r: Result[IoError, File]): Str with Disk {
    match r { Ok(f) => { discard f.close(); "ok" }, Err(e) => "err " + cause(e) }
}
fn rep(c: Str, n: Int): Str {
    var s = "";
    var i = 0;
    while i < n { s = s + c; i = i + 1; }
    s
}
fn rep_call(p: Str): Str with Disk {
    unit(file_replace(p, bytes_from_str("v"), 0, 1))
}
pub fn main() with Disk {
    let abs_root = arg(0);
    discard dir_create("d/sub");
    print("lock d/.", lock_st(dir_lock("d/.")));
    print("lock d/sub/..", lock_st(dir_lock("d/sub/..")));
    print("lock ./d/.", lock_st(dir_lock("./d/.")));
    print("lock missing/.", lock_st(dir_lock("missing/.")));
    print("lock abs", lock_st(dir_lock(abs_root)));
    print("lock abs missing", lock_st(dir_lock(abs_root + "/missing")));
    match dir_lock("d") {
        Ok(h) => {
            print("lock d while d/.", lock_st(dir_lock("d/.")));
            discard h.close();
        }
        Err(e) => print("lock d fail", cause(e)),
    }
    print("rep ./r", rep_call("./r"), "read r", match file_open_read("r") { Ok(h) => { discard h.close(); "ok" } Err(e) => "err " + cause(e) });
    print("rep d/./r2", rep_call("d/./r2"), "read d/r2", match file_open_read("d/r2") { Ok(h) => { discard h.close(); "ok" } Err(e) => "err " + cause(e) });
    print("rep d/sub/../r3", rep_call("d/sub/../r3"), "read d/r3", match file_open_read("d/r3") { Ok(h) => { discard h.close(); "ok" } Err(e) => "err " + cause(e) });
    print("rep abs", rep_call(abs_root + "/r_abs"));
    print("rep abs missing", rep_call(abs_root + "/no_dir/r_abs"));

    let n251 = rep("a", 251);
    let n252 = rep("b", 252);
    let n255 = rep("c", 255);
    let n256 = rep("d", 256);
    let n300 = rep("e", 300);
    print("rep 251", rep_call(n251));
    print("rep 252", rep_call(n252));
    print("rep 255", rep_call(n255));
    print("rep 256", rep_call(n256));
    print("ren 300->x", unit(file_rename(n300, "x")));
    print("ren x->300", unit(file_rename(n251, n300)));
    print("lock 255", lock_st(dir_lock(n255)));
    print("lock 256", lock_st(dir_lock(n256)));
    print("rep d/", rep_call("d/"));
    print("rep miss/", rep_call("miss/"));

    match dir_lock("d") {
        Ok(h) => {
            var buf = bytes_new(8);
            let r = match file_read_at(h, 0, buf, 0, 8) { Ok(n) => "ok " + int_str(n), Err(e) => "err " + cause(e) };
            let sz = match file_size(h) { Ok(n) => n >= 0, Err(_) => false };
            let sy = unit(file_sync(h));
            let ap = match file_append(h, bytes_from_str("x"), 0, 1) { Ok(_) => "ok", Err(e) => "err " + cause(e) };
            let tr = unit(file_truncate(h, 0));
            discard h.close();
            print("lock ops", "read", r, "sz>=0", sz, "sync", sy, "app", ap, "tr", tr);
        }
        Err(_) => print("lock ops fail"),
    }
}
"#;
    let src_dir = fresh("b1268_src");
    let src = src_dir.join("edge.cm");
    fs::write(&src, edge_prog).expect("write");
    let mut outputs = Vec::new();
    for (mode, args) in [("interp", vec![]), ("mir", vec!["--run-mir"]), ("c", vec!["--run-c"])] {
        let dir = fresh(&format!("b1268_{mode}"));
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&dir);
        for a in &args {
            cmd.arg(a);
        }
        cmd.arg(&src).arg(abs_root_str).stdin(Stdio::null());
        let o = cmd.output().expect("run");
        assert!(o.status.success(), "b1268 ({mode}) failed:\n{}", text(&o));
        outputs.push((mode, text(&o)));
    }
    assert_eq!(outputs[0].1, outputs[1].1, "b1268: interp vs --run-mir differed:\ninterp:\n{}\nmir:\n{}", outputs[0].1, outputs[1].1);
    assert_eq!(outputs[0].1, outputs[2].1, "b1268: interp vs --run-c differed:\ninterp:\n{}\nc:\n{}", outputs[0].1, outputs[2].1);
}

#[test]
fn b1267_lock_cancel_and_unwind_agree_across_engines() {
    // 1. Exact 075a lockcancel probe across interpreter, --run-mir, and --run-c:
    let lockcancel = include_str!("../../lanes/done/075a-probes/lockcancel.cm.txt");
    let src_dir = fresh("b1267_lc_src");
    let lc_src = src_dir.join("lockcancel.cm");
    fs::write(&lc_src, lockcancel).expect("write");
    let mut lc_outs = Vec::new();
    for (mode, args) in [("interp", vec![]), ("mir", vec!["--run-mir"]), ("c", vec!["--run-c"])] {
        let dir = fresh(&format!("b1267_lc_{mode}"));
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&dir);
        for a in &args {
            cmd.arg(a);
        }
        cmd.arg(&lc_src).stdin(Stdio::null());
        let o = cmd.output().expect("run");
        assert!(o.status.success(), "lockcancel ({mode}) failed:\n{}", text(&o));
        lc_outs.push((mode, text(&o)));
    }
    assert!(lc_outs[0].1.contains("while held: refused"), "expected refused while held:\n{}", lc_outs[0].1);
    assert!(lc_outs[0].1.contains("after cancel: granted"), "expected granted after cancel:\n{}", lc_outs[0].1);
    assert_eq!(lc_outs[0].1, lc_outs[1].1, "lockcancel: interp vs --run-mir differed:\n{}\n---\n{}", lc_outs[0].1, lc_outs[1].1);
    assert_eq!(lc_outs[0].1, lc_outs[2].1, "lockcancel: interp vs --run-c differed:\n{}\n---\n{}", lc_outs[0].1, lc_outs[2].1);

    // 2. Main lock survives sibling cancel; child cancel and child SM-frame failure release child lock:
    let extra_prog = r#"
fn try_lock(p: Str): Str with Disk {
    match dir_lock(p) {
        Ok(f) => { discard f.close(); "granted" },
        Err(_) => "refused",
    }
}
fn hold_child(p: Str): Int with Disk, Suspend {
    match dir_lock(p) {
        Ok(h) => {
            yield();
            print("child resumed unexpectedly");
            discard h.close();
            1
        },
        Err(_) => 0,
    }
}
fn idle_child(): Int with Suspend {
    yield();
    1
}
fn fail_holding_lock(p: Str): Int with Disk, Suspend {
    match dir_lock(p) {
        Ok(h) => {
            yield();
            var b = bytes_new(1);
            // Deliberate bounds error in an SM frame so the riverflow fails and unwinds h:
            print(widen(bytes_get(b, 5)));
            discard h.close();
            1
        },
        Err(_) => 0,
    }
}
pub fn main() with Disk, Suspend, Spawn {
    discard dir_create("m_lk");
    discard dir_create("c_lk");
    discard dir_create("f_lk");
    match dir_lock("m_lk") {
        Ok(main_lock) => {
            // Cancelling an unrelated riverflow must NOT release main's lock:
            let idle = spawn idle_child();
            yield();
            cancel(idle);
            yield();
            print("main after idle cancel", try_lock("m_lk"));

            // Cancelling a riverflow holding c_lk releases c_lk while keeping m_lk held:
            let ch = spawn hold_child("c_lk");
            yield();
            print("c_lk while held", try_lock("c_lk"));
            cancel(ch);
            yield();
            print("c_lk after cancel", try_lock("c_lk"));
            print("main after child cancel", try_lock("m_lk"));

            // Failing a riverflow holding f_lk in an SM frame unwinds and releases f_lk:
            let fh = spawn fail_holding_lock("f_lk");
            yield();
            yield();
            yield();
            print("f_lk after fail", try_lock("f_lk"));
            discard fh;
            discard main_lock.close();
            print("main after close", try_lock("m_lk"));
        },
        Err(_) => print("main lock failed"),
    }
}
"#;
    let ex_src = src_dir.join("extra.cm");
    fs::write(&ex_src, extra_prog).expect("write");
    let mut ex_outs = Vec::new();
    for (mode, args) in [("interp", vec![]), ("mir", vec!["--run-mir"]), ("c", vec!["--run-c"])] {
        let dir = fresh(&format!("b1267_ex_{mode}"));
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&dir);
        for a in &args {
            cmd.arg(a);
        }
        cmd.arg(&ex_src).stdin(Stdio::null());
        let o = cmd.output().expect("run");
        assert!(o.status.success(), "b1267 extra ({mode}) failed:\n{}", text(&o));
        // Ignore stderr runtime error detail of child failure; stdout must match across engines.
        let stdout = String::from_utf8_lossy(&o.stdout).to_string();
        ex_outs.push((mode, stdout));
    }
    assert_eq!(ex_outs[0].1, ex_outs[1].1, "b1267 extra: interp vs --run-mir differed:\n{}\n---\n{}", ex_outs[0].1, ex_outs[1].1);
    assert_eq!(ex_outs[0].1, ex_outs[2].1, "b1267 extra: interp vs --run-c differed:\n{}\n---\n{}", ex_outs[0].1, ex_outs[2].1);
}
