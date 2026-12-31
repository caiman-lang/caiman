//! Lane 533 (B-1026, lane 315 FINDING 1): a riverflow cancelled or failed unwinds a resource held in an `Option` as it unwinds
//! the resource held bare (R-OWN-9): the `Some` payload runs its `on_unwind` once (a host resource closes its descriptor), and a
//! payload that was moved out or closed is not unwound again; in the interpreter, the MIR executor and C.
//!
//! The test names start with the prefix of their family, so a cargo filter (which matches substrings) selects one family:
//! `live_` (loops: unwind lines and live blocks against a control), `seed_` (seeded schedules, interpreter against C), `fail_`
//! (a failed riverflow), `host_` (an `Option[File]` is closed in C), `san_` (ASan and UBSan builds), `pin_` (every added
//! program lowers to verified MIR), `buf_` (the T62 interaction fix: an `Option` of a resource that owns a buffer, whose
//! handler reads the buffer; see the section) and `node_` (the T66 fix round 2, ruling 118.48: an `Option` of a resource that
//! holds a counted node runs in C as on main, with no unwind; see the section). No name holds another family's prefix.
//!
//! Programs: `tests/programs/c533_*.cm` and `leak533_*.cm` (the shapes themselves run in diff_c.rs, every engine, traced). The
//! failing-riverflow and File programs are strings here (s14 stops on a checked division, which diff_c's unchecked run would not
//! check; the File programs open real files), run in a private directory under `scratch/unwind_533/` (git-ignored).
//! `CAIMAN_533_BIN` names another compiler binary (the base binary, to show a test failing on the base).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const HEAD_BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const N_LINE: &str = "let n = 200;";
const LIMIT_SECS: u64 = 120;
const SAN: [&str; 4] = ["-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer"];

/// The compiler under test: this build, or the binary `CAIMAN_533_BIN` names.
fn bin() -> String {
    std::env::var("CAIMAN_533_BIN").unwrap_or_else(|_| HEAD_BIN.to_string())
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/unwind_533"), "run"))
}

fn tests_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn output(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

fn output_limit(cmd: &mut Command, secs: u64, what: &str) -> Output {
    common::output_within(cmd, common::scaled(secs), what).unwrap_or_else(|m| panic!("{m}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn lines_of(o: &Output) -> Vec<String> {
    text(&o.stdout).lines().map(|l| l.to_string()).collect()
}

/// A program of `tests/programs` with its loop count set to n, written to the scratch directory; the path.
fn variant(name: &str, n: u32) -> PathBuf {
    let src = fs::read_to_string(tests_dir().join("programs").join(format!("{name}.cm"))).expect("read the program");
    let body = if n == 200 {
        src
    } else {
        assert!(src.contains(N_LINE), "{name} has no `{N_LINE}` line");
        src.replace(N_LINE, &format!("let n = {n};"))
    };
    let path = scratch().join(format!("{name}_n{n}.cm"));
    fs::write(&path, body).expect("write the program");
    path
}

/// A program given as text, written to the scratch directory under `name`; the path.
fn write_src(name: &str, src: &str) -> PathBuf {
    let path = scratch().join(format!("{name}.cm"));
    fs::write(&path, src).expect("write the program");
    path
}

#[derive(Clone, Copy, Debug)]
enum Engine {
    Interp,
    Mir(u8),
}

fn run_engine(e: Engine, src: &Path, trace: bool) -> Output {
    let mut cmd = Command::new(bin());
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    match e {
        Engine::Interp => {}
        Engine::Mir(o) => {
            cmd.env("CAIMAN_MIR_OPT", o.to_string()).arg("--run-mir");
        }
    }
    output(cmd.arg(src), &format!("{e:?} {}", src.display()))
}

/// `src` emitted as C (with the trace) and built by gcc with `flags` (and `-Wall -Werror`); returns the binary.
fn build_c(src: &Path, tag: &str, flags: &[&str]) -> PathBuf {
    let c = src.with_extension(format!("{tag}.c"));
    let emit = output(Command::new(bin()).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c), "--emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let exe = src.with_extension(tag);
    let cc = output(Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm"), "gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    exe
}

fn san_flags(opt: &str) -> Vec<&str> {
    let mut flags = vec![opt];
    flags.extend(SAN);
    flags
}

/// A sanitizer report in stderr names itself.
fn assert_clean(o: &Output, what: &str) {
    let err = text(&o.stderr);
    for report in ["runtime error: ", "AddressSanitizer", "LeakSanitizer"] {
        assert!(!err.contains(report), "{what}: sanitizer report: {}", err.lines().next().unwrap_or(""));
    }
}

/// A counter of the stats line (`CAIMAN_STATS=1`).
fn stat(stderr: &[u8], key: &str) -> u64 {
    let t = text(stderr);
    let line = t.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let tail = line.split(&format!(" {key}=")).nth(1).unwrap_or_else(|| panic!("no {key} in {line}"));
    tail.split(' ').next().expect("a count").parse().expect("a number")
}

/// The count of printed `uw` lines of a run's stdout.
fn uw_lines(o: &Output) -> usize {
    lines_of(o).iter().filter(|l| l.starts_with("uw ")).count()
}

/// The head lines of a loop program at loop count n.
fn loop_lines(name: &str, n: u32) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    if name.starts_with("leak533_01") {
        v.extend((0..n).map(|i| format!("uw {i}")));
    }
    v.push(format!("done {n}"));
    v
}

/// A loop in the interpreter, `--run-mir` at OPT 0 and 1 and C (-O2): each prints the head lines; returns (the `uw` count in
/// C, the live blocks of the C run).
fn loop_run(name: &str, n: u32) -> (usize, u64) {
    // Three tests run the control program at the same n in parallel threads; each wrote and built the same scratch paths,
    // so one could exec the binary while another rewrote it ("cannot start: No such file", seen on macOS). One run per
    // (program, n), shared: the result is deterministic, and the lock keeps the paths of a key to one writer at a time.
    static RUNS: OnceLock<std::sync::Mutex<std::collections::HashMap<(String, u32), (usize, u64)>>> = OnceLock::new();
    let mut runs = RUNS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = runs.get(&(name.to_string(), n)) {
        return *r;
    }
    let r = loop_run_once(name, n);
    runs.insert((name.to_string(), n), r);
    r
}

fn loop_run_once(name: &str, n: u32) -> (usize, u64) {
    let src = variant(name, n);
    let want = loop_lines(name, n);
    for e in [Engine::Interp, Engine::Mir(0), Engine::Mir(1)] {
        let o = run_engine(e, &src, false);
        assert!(o.status.success(), "{name} n={n}: {e:?} failed: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{name} n={n}: {e:?} prints other lines than the head's");
    }
    let exe = build_c(&src, "o2", &["-O2"]);
    let run = output(Command::new(&exe).env("CAIMAN_STATS", "1"), "the C program");
    assert!(run.status.success(), "{name} n={n}: C failed: {}", text(&run.stderr));
    let (uw, live) = (uw_lines(&run), stat(&run.stderr, "live"));
    assert_eq!(uw as u32, want.len() as u32 - 1, "{name} n={n}: C prints {uw} `uw` lines, the interpreter {}", want.len() - 1);
    assert_eq!(lines_of(&run), want, "{name} n={n}: C prints other lines than the head's");
    (uw, live)
}

// ----- loops: unwind lines and live blocks -----

#[test]
fn live_option_loop_unwinds_every_payload_and_leaves_the_live_blocks_of_its_control() {
    let mut seen = Vec::new();
    for n in [200, 400] {
        let (uw, live) = loop_run("leak533_01_option_loop", n);
        let (cuw, clive) = loop_run("leak533_01_ctl_bare_link_loop", n);
        eprintln!("l01 at n={n}: {uw} uw lines, live {live}; control {cuw} uw lines, live {clive}");
        assert_eq!(uw as u32, n);
        assert_eq!(cuw as u32, n);
        assert_eq!(live, clive, "n={n}: the loop leaves other live blocks than its control");
        seen.push(live);
    }
    assert_eq!(seen[0], seen[1], "the live blocks grow with n");
}

#[test]
fn live_payload_closed_before_the_yields_prints_no_unwind_line() {
    let mut seen = Vec::new();
    for n in [200, 400] {
        let (uw, live) = loop_run("leak533_02_payload_closed_before_yields", n);
        let (_, clive) = loop_run("leak533_01_ctl_bare_link_loop", n);
        eprintln!("l02 at n={n}: {uw} uw lines, live {live}; control live {clive}");
        assert_eq!(uw, 0);
        assert_eq!(live, clive, "n={n}: other live blocks than the control's");
        seen.push(live);
    }
    assert_eq!(seen[0], seen[1], "the live blocks grow with n");
}

#[test]
fn live_option_moved_into_a_closer_prints_no_unwind_line() {
    let mut seen = Vec::new();
    for n in [200, 400] {
        let (uw, live) = loop_run("leak533_03_option_moved_into_closer", n);
        let (_, clive) = loop_run("leak533_01_ctl_bare_link_loop", n);
        eprintln!("l03 at n={n}: {uw} uw lines, live {live}; control live {clive}");
        assert_eq!(uw, 0);
        assert_eq!(live, clive, "n={n}: other live blocks than the control's");
        seen.push(live);
    }
    assert_eq!(seen[0], seen[1], "the live blocks grow with n");
}

// ----- seeded schedules -----

/// `--seed s` output of the interpreter without its last `trace-hash:` line.
fn seeded_interp(src: &Path, seed: u64) -> String {
    let o = output(Command::new(bin()).arg("--seed").arg(seed.to_string()).arg(src), "caiman-proto --seed");
    assert!(o.status.success(), "{}", text(&o.stderr));
    let t = text(&o.stdout);
    let mut lines: Vec<&str> = t.lines().collect();
    let last = lines.pop().expect("a trace-hash line");
    assert!(last.starts_with("trace-hash: "), "the interpreter's last line is the hash, got {last:?}");
    format!("{}\n", lines.join("\n"))
}

/// The C binary's seeded output without a first line `trace: stack ...`.
fn seeded_c(exe: &Path, seed: u64) -> String {
    let o = output(Command::new(exe).env("CAIMAN_SEED", seed.to_string()).env("CAIMAN_TRACE", "on"), "the seeded C program");
    assert!(o.status.success(), "seed {seed}: {}", text(&o.stderr));
    let t = text(&o.stdout);
    let mut lines: Vec<&str> = t.lines().collect();
    if lines.first().map_or(false, |l| l.starts_with("trace: stack")) {
        lines.remove(0);
    }
    format!("{}\n", lines.join("\n"))
}

/// For seeds 1 to 20 the interpreter's and C's seeded outputs are equal; `unwinds` of them must hold the `uw` line(s) in
/// `order` once each (a seed that cancels before the `let` holds none).
fn seed_case(name: &str, order: &[&str]) {
    let src = variant(name, 200);
    let exe = build_c(&src, "seeded", &["-O2"]);
    let (mut same, mut full) = (0, 0);
    for seed in 1..=20u64 {
        let want = seeded_interp(&src, seed);
        let got = seeded_c(&exe, seed);
        assert_eq!(got, want, "{name} seed {seed}: the C trace differs from the interpreter's");
        same += 1;
        if order.iter().all(|l| want.contains(&format!("prints: {l}\n"))) {
            full += 1;
            for l in order {
                assert_eq!(want.matches(&format!("prints: {l}\n")).count(), 1, "{name} seed {seed}: `{l}` is not printed once:\n{want}");
            }
        }
    }
    eprintln!("{name}: seeds 1 to 20, C equals the interpreter in {same} of 20; {full} seeds hold the unwind line(s)");
    assert_eq!(same, 20);
    assert!(full > 0, "{name}: no seed reaches the unwind, so the test checks nothing");
}

#[test]
fn seed_f1_option_binding_traces_equal() {
    seed_case("c533_01_option_binding_held_across_cancel", &["uw 7"]);
}

#[test]
fn seed_s13_three_bindings_traces_equal() {
    seed_case("c533_13_three_bindings_in_order", &["uw 3", "uw 2", "uw 1"]);
}

#[test]
fn seed_p12_bare_link_control_traces_equal() {
    seed_case("c533_31_pin_bare_link_control", &["uw 7"]);
}

// ----- a failed riverflow -----

const LINK: &str = "resource type Link closes AppError { fd: Int, on_unwind(self) { print(\"uw\", self.fd); discard self.close(); } }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }
enum AppError { Refused }
";

const FAIL_MAIN: &str = "pub fn main() with Spawn, Suspend {
    let h = spawn work(7);
    yield();
    yield();
    yield();
    yield();
    yield();
    yield();
    print(\"done\")
}
";

/// s14 (a riverflow that fails on a checked division while it holds `Some(Link)`) or its control (a bare `Link`): the same
/// traced stdout, with one `uw 7`, in the interpreter, `--run-mir` at OPT 0 and 1 and C at -O0 and -O2 under ASan and UBSan.
fn fail_case(name: &str, holder: &str, tail: &str) {
    let src = write_src(name, &format!("{LINK}fn work(n: Int): Int with Suspend {{\n{holder}    yield();\n    let q = 10 / (n - 7);\n    {tail}\n}}\n{FAIL_MAIN}"));
    let want = {
        let o = run_engine(Engine::Interp, &src, true);
        assert!(o.status.success(), "{name}: the interpreter failed: {}", text(&o.stderr));
        text(&o.stdout)
    };
    let one = |trace: &str| trace.lines().filter(|l| l.ends_with("prints: uw 7")).count();
    assert_eq!(one(&want), 1, "{name}: the interpreter's trace has no single `uw 7`:\n{want}");
    for e in [Engine::Mir(0), Engine::Mir(1)] {
        let o = run_engine(e, &src, true);
        assert_eq!(text(&o.stdout), want, "{name}: {e:?} prints another trace than the interpreter");
    }
    for (opt, tag) in [("-O0", "f0"), ("-O2", "f2")] {
        let exe = build_c(&src, tag, &san_flags(opt));
        let o = output(Command::new(&exe).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1"), "the C program");
        assert_clean(&o, &format!("{name} {opt}"));
        assert!(text(&o.stderr).contains("division by zero or overflow"), "{name} {opt}: no failure message: {}", text(&o.stderr));
        assert_eq!(text(&o.stdout), want, "{name} {opt}: C prints another trace than the interpreter's (one `uw 7` expected)");
    }
}

#[test]
fn fail_option_payload_of_a_failed_riverflow_is_unwound() {
    fail_case(
        "s14_option",
        "    let o = Some(Link { fd: n });\n",
        "match o { Some(l) => { discard l.close(); q }, None => 0 }",
    );
}

#[test]
fn fail_bare_link_control_of_a_failed_riverflow_is_unwound() {
    fail_case("s14_control", "    let l = Link { fd: n };\n", "discard l.close();\n    q");
}

// ----- the host resource -----

/// The F3 program: n rounds, each opens the file (the path is the first argument), gives `Option[File]` (or, for the control,
/// the bare `File`) to a riverflow that holds it across 50 yields, and cancels that riverflow.
const FILE_OPTION: &str = "fn work(o: Option[File]): Int with Disk, Suspend {
    var i = 0;
    while i < 50 { yield(); i = i + 1; }
    match o { Some(f) => { discard f.close(); 1 }, None => 0 }
}
pub fn main() with Disk, Spawn, Suspend {
    let n = 200;
    var ok = 0;
    var k = 0;
    while k < n {
        let o = match file_open(arg(0)) { Ok(f) => Some(f), Err(_) => None };
        if o is Some(_) { ok = ok + 1; }
        let h = spawn work(o);
        yield();
        yield();
        cancel(h);
        yield();
        yield();
        k = k + 1;
    }
    print(\"opened\", ok, \"of\", n)
}
";

const FILE_BARE: &str = "fn work(f: File): Int with Disk, Suspend {
    var i = 0;
    while i < 50 { yield(); i = i + 1; }
    discard f.close();
    1
}
pub fn main() with Disk, Spawn, Suspend {
    let n = 200;
    var ok = 0;
    var k = 0;
    while k < n {
        match file_open(arg(0)) {
            Ok(f) => {
                ok = ok + 1;
                let h = spawn work(f);
                yield();
                yield();
                cancel(h);
                yield();
                yield();
            },
            Err(_) => {},
        };
        k = k + 1;
    }
    print(\"opened\", ok, \"of\", n)
}
";

/// A File program in its own directory (with an empty `f.txt`); the path of the source and the directory.
fn file_dir(label: &str, src: &str, n: u32) -> (PathBuf, PathBuf) {
    let dir = scratch().join(label);
    fs::create_dir_all(&dir).expect("make the run directory");
    let path = dir.join("file_loop.cm");
    fs::write(&path, src.replace(N_LINE, &format!("let n = {n};"))).expect("write the program");
    fs::write(dir.join("f.txt"), b"").expect("make the file");
    (path, dir)
}

/// The File program at loop count n under a descriptor limit of 64 (soft and hard, set for the child only): every round
/// opens its file and closes it. Returns the live blocks of the run.
fn file_loop(label: &str, src: &str, n: u32) -> u64 {
    let (path, dir) = file_dir(&format!("{label}_n{n}"), src, n);
    let exe = build_c(&path, "o2", &["-O2"]);
    let o = output_limit(
        Command::new("sh").current_dir(&dir).arg("-c").arg("ulimit -n 64 && exec \"$0\" \"$@\"").arg(&exe).arg("f.txt").env("CAIMAN_STATS", "1"),
        60,
        "the File loop",
    );
    assert_eq!(o.status.code(), Some(0), "{label} n={n}: {}", text(&o.stderr));
    assert_eq!(lines_of(&o), vec![format!("opened {n} of {n}")], "{label} n={n}: some round could not open its file");
    let (open, close) = (stat(&o.stderr, "sys_open"), stat(&o.stderr, "sys_close"));
    assert_eq!(open, n as u64, "{label} n={n}: sys_open");
    assert_eq!(close, open, "{label} n={n}: sys_close {close} differs from sys_open {open}: a descriptor stayed open");
    stat(&o.stderr, "live")
}

#[test]
fn host_option_of_a_file_given_to_a_cancelled_riverflow_is_closed_under_a_descriptor_limit() {
    let (a, b) = (file_loop("opt", FILE_OPTION, 200), file_loop("opt", FILE_OPTION, 400));
    eprintln!("the Option[File] loop: live blocks {a} at n=200 and {b} at n=400");
    assert_eq!(a, b, "the live blocks grow with n");
}

#[test]
fn host_bare_file_control_is_closed_under_a_descriptor_limit() {
    let (a, b) = (file_loop("bare", FILE_BARE, 200), file_loop("bare", FILE_BARE, 400));
    eprintln!("the bare File loop: live blocks {a} at n=200 and {b} at n=400");
    assert_eq!(a, b, "the live blocks grow with n");
}

// ----- sanitizers -----

/// A loop program in an ASan and UBSan build at -O0 and -O2 (`detect_leaks=1`): the head lines, exit 0, no report.
fn san_loop(name: &str) {
    let src = variant(name, 200);
    let want = loop_lines(name, 200);
    for (opt, tag) in [("-O0", "san0"), ("-O2", "san2")] {
        let exe = build_c(&src, tag, &san_flags(opt));
        let o = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        assert_clean(&o, &format!("{name} {opt}"));
        assert_eq!(o.status.code(), Some(0), "{name} {opt}: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{name} {opt}: other lines than the head's");
    }
}

#[test]
fn san_the_four_loops() {
    for name in [
        "leak533_01_option_loop",
        "leak533_01_ctl_bare_link_loop",
        "leak533_02_payload_closed_before_yields",
        "leak533_03_option_moved_into_closer",
    ] {
        san_loop(name);
    }
}

#[test]
fn san_the_file_option_program_without_a_limit() {
    let (path, dir) = file_dir("san_file", FILE_OPTION, 200);
    for (opt, tag) in [("-O0", "s0"), ("-O2", "s2")] {
        let exe = build_c(&path, tag, &san_flags(opt));
        let o = output(Command::new(&exe).current_dir(&dir).arg("f.txt").env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        assert_clean(&o, &format!("the Option[File] program {opt}"));
        assert_eq!(o.status.code(), Some(0), "{opt}: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), vec!["opened 200 of 200".to_string()], "{opt}");
    }
}

// ----- MIR -----

#[test]
fn pin_every_added_program_lowers_to_verified_mir() {
    let mut files: Vec<PathBuf> = Vec::new();
    for e in fs::read_dir(tests_dir().join("programs")).expect("read the directory") {
        let p = e.expect("an entry").path();
        if p.file_name().and_then(|n| n.to_str()).map_or(false, |n| (n.starts_with("c533_") || n.starts_with("leak533_")) && n.ends_with(".cm")) {
            files.push(p);
        }
    }
    assert!(files.len() >= 30, "expected 26 c533 programs and 4 leak533 programs, found {}", files.len());
    let mut more = vec![
        write_src("mir_s14", &format!("{LINK}fn work(n: Int): Int with Suspend {{\n    let o = Some(Link {{ fd: n }});\n    yield();\n    let q = 10 / (n - 7);\n    match o {{ Some(l) => {{ discard l.close(); q }}, None => 0 }}\n}}\n{FAIL_MAIN}")),
        write_src("mir_file_option", FILE_OPTION),
        write_src("mir_file_bare", FILE_BARE),
    ];
    files.append(&mut more);
    for f in files {
        let o = output(Command::new(bin()).arg("--mir-stats").arg(&f), "--mir-stats");
        let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
        assert!(all.contains("verify_errors=0"), "{}: no `verify_errors=0` in the --mir-stats output: {all}", f.display());
    }
}

// ----- an `Option` of a resource that owns a buffer (the T62 interaction fix) -----
//
// The T62 pre-merge review (F1, B-1026): once lane 533 registered the `Some` payload of every `Option` of a resource, a cancelled
// or failed riverflow's frame drop freed the payload's Bytes or Vec buffer, and the queued `on_unwind` then read it through its
// copy (heap-use-after-free under ASan; a double free when the handler takes the field). The frame's drop now leaves a payload
// that a queued copy holds to that copy. Every handler here reads the buffer. On fd0022a9 each `buf_` test fails except the
// three that check a free (`buf_frees_`): the frame still frees a payload that no queued copy holds (a waiting `send`'s value,
// what an abandoned handler or its callee holds), which main and fd0022a9 already do.

const BUF_HDR: &str = "impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }
enum AppError { Refused }
";

/// A resource that owns a buffer; its handler reads the buffer (the length and the second byte, 66 for \"ABCDEFGH\") and closes it.
const BUF_READS: &str = "resource type Buf closes AppError { fd: Int, buf: Bytes, on_unwind(self) { print(\"uwb\", self.fd, bytes_len(self.buf), widen(bytes_get(self.buf, 1))); discard self.close(); } }
";

/// The same resource with a handler that takes the field: the handler owns the buffer and frees it at its end.
const BUF_TAKES: &str = "resource type Buf closes AppError { fd: Int, buf: Bytes, on_unwind(self) { let Buf { fd, buf } = self; print(\"uwb\", fd, bytes_len(buf), widen(bytes_get(buf, 1))); } }
";

/// `work(n)` holds `Some(Buf)` across two yields, then closes the payload.
const BUF_WORK: &str = "fn work(n: Int): Int with Suspend {
    let o = Some(Buf { fd: n, buf: bytes_from_str(\"ABCDEFGH\") });
    yield();
    yield();
    match o { Some(b) => { discard b.close(); 1 }, None => 0 }
}
";

const BUF_MAIN: &str = "pub fn main() with Spawn, Suspend {
    let h = spawn work(7);
    yield();
    cancel(h);
    yield();
    yield();
    print(\"done\")
}
";

/// n rounds of a spawn of `work(i)` and its cancel.
const BUF_LOOP_MAIN: &str = "pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print(\"done\", n)
}
";

/// `src` emitted with `--debug-heap` and built by gcc -O2; returns the binary.
fn build_dh(src: &Path) -> PathBuf {
    let c = src.with_extension("dh.c");
    let emit = output(Command::new(bin()).args(["--emit-c", "--debug-heap"]).arg(src).arg("-o").arg(&c), "--emit-c --debug-heap");
    assert!(emit.status.success(), "--emit-c --debug-heap failed: {}", text(&emit.stderr));
    let exe = src.with_extension("dh");
    let cc = output(Command::new("gcc").args(["-O2", "-o"]).arg(&exe).arg(&c).arg("-lm"), "gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    exe
}

/// `src` built at -O0 and -O2 under ASan and UBSan and run with `detect_leaks=1`: exit 0, no report, and `want` printed; when `tr`
/// is given, the traced run prints it too (the interpreter's traced stdout).
fn buf_san(name: &str, src: &Path, want: &[String], tr: Option<&str>) {
    for (opt, tag) in [("-O0", "b0"), ("-O2", "b2")] {
        let exe = build_c(src, tag, &san_flags(opt));
        let o = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        assert_clean(&o, &format!("{name} {opt}"));
        assert_eq!(o.status.code(), Some(0), "{name} {opt}: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{name} {opt}: C prints other lines than the interpreter");
        if let Some(tr) = tr {
            let t = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on"), "the traced sanitizer build");
            assert_clean(&t, &format!("{name} {opt} traced"));
            assert_eq!(text(&t.stdout), tr, "{name} {opt}: the C trace differs from the interpreter's");
        }
    }
}

/// One shape: the interpreter prints `want`, and `--run-mir` at OPT 0 and 1 the same (`mir`; a Vec form is not lowered to MIR);
/// C at -O0 and -O2 under the sanitizers prints it with no report and the interpreter's trace (`buf_san`); the debug-heap build
/// prints it and frees no block twice (a `not live` line).
fn buf_case(name: &str, src: &str, want: &[&str], mir: bool) {
    let path = write_src(name, src);
    let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
    let o = run_engine(Engine::Interp, &path, false);
    assert!(o.status.success(), "{name}: the interpreter failed: {}", text(&o.stderr));
    assert_eq!(lines_of(&o), want, "{name}: the interpreter");
    let t = run_engine(Engine::Interp, &path, true);
    assert!(t.status.success(), "{name}: the traced interpreter failed: {}", text(&t.stderr));
    let tr = text(&t.stdout);
    assert!(tr.contains("runs on_unwind["), "{name}: the interpreter's trace runs no on_unwind:\n{tr}");
    if mir {
        for e in [Engine::Mir(0), Engine::Mir(1)] {
            let m = run_engine(e, &path, false);
            assert!(m.status.success(), "{name}: {e:?} failed: {}", text(&m.stderr));
            assert_eq!(lines_of(&m), want, "{name}: {e:?} prints other lines than the interpreter");
        }
    }
    buf_san(name, &path, &want, Some(&tr));
    let exe = build_dh(&path);
    // The dump and the report a debug-heap run writes at exit go next to the program, never to the current directory.
    let d = output(
        Command::new(&exe)
            .current_dir(scratch())
            .env("CAIMAN_HEAP_DUMP", path.with_extension("dump.jsonl"))
            .env("CAIMAN_ALLOC_REPORT", path.with_extension("report.json")),
        "the debug-heap build",
    );
    let err = text(&d.stderr);
    assert!(!err.contains("not live"), "{name}: the debug heap: {}", err.lines().find(|l| l.contains("not live")).unwrap_or(""));
    assert_eq!(d.status.code(), Some(0), "{name}: the debug-heap build: {err}");
    assert_eq!(lines_of(&d), want, "{name}: the debug-heap build prints other lines than the interpreter");
}

#[test]
fn buf_cancelled_option_payload_is_read_by_its_handler() {
    buf_case("b01_cancelled", &format!("{BUF_HDR}{BUF_READS}{BUF_WORK}{BUF_MAIN}"), &["uwb 7 8 66", "done"], true);
}

#[test]
fn buf_handler_that_takes_the_field_frees_it_once() {
    buf_case("b02_takes_the_field", &format!("{BUF_HDR}{BUF_TAKES}{BUF_WORK}{BUF_MAIN}"), &["uwb 7 8 66", "done"], true);
}

#[test]
fn buf_failed_riverflow_unwinds_the_payload() {
    let work = "fn work(n: Int): Int with Suspend {
    let o = Some(Buf { fd: n, buf: bytes_from_str(\"ABCDEFGH\") });
    yield();
    let q = 10 / (n - 7);
    match o { Some(b) => { discard b.close(); q }, None => 0 }
}
";
    let main = "pub fn main() with Spawn, Suspend {
    let h = spawn work(7);
    yield();
    yield();
    yield();
    yield();
    print(\"done\")
}
";
    buf_case("b03_failed", &format!("{BUF_HDR}{BUF_READS}{work}{main}"), &["uwb 7 8 66", "done"], true);
}

#[test]
fn buf_cancelled_before_its_first_step() {
    let prog = "fn work(o: Option[Buf]): Int with Suspend {
    yield();
    match o { Some(b) => { discard b.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let h = spawn work(Some(Buf { fd: 5, buf: bytes_from_str(\"ABCDEFGH\") }));
    cancel(h);
    yield();
    yield();
    print(\"done\")
}
";
    buf_case("b04_before_start", &format!("{BUF_HDR}{BUF_READS}{prog}"), &["uwb 5 8 66", "done"], true);
}

#[test]
fn buf_vec_field_is_read_by_its_handler() {
    let bag = "resource type Bag closes AppError { fd: Int, v: Vec[Int], on_unwind(self) { print(\"uwv\", self.fd, vec_len(self.v), self.v[1]); discard self.close(); } }
fn work(n: Int): Int with Suspend {
    var v: Vec[Int] = [];
    vec_push(v, 10);
    vec_push(v, 20);
    let o = Some(Bag { fd: n, v: v });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
";
    buf_case("b05_vec_field", &format!("{BUF_HDR}{bag}{BUF_MAIN}"), &["uwv 7 2 20", "done"], false);
}

#[test]
fn buf_field_of_a_destructured_holder() {
    let prog = "resource type OB closes AppError { inn: Option[Buf], on_unwind(self) { print(\"uwob\"); let OB { inn } = self; match inn { Some(b) => { discard b.close(); }, None => {} } } }
fn work(n: Int): Int with Suspend {
    let w = OB { inn: Some(Buf { fd: n, buf: bytes_from_str(\"ABCDEFGH\") }) };
    let OB { inn } = w;
    yield();
    yield();
    match inn { Some(b) => { discard b.close(); 1 }, None => 0 }
}
";
    buf_case("b06_destructured_holder", &format!("{BUF_HDR}{BUF_READS}{prog}{BUF_MAIN}"), &["uwb 7 8 66", "done"], true);
}

#[test]
fn buf_moved_into_a_spawned_child() {
    let prog = "fn child(o: Option[Buf]): Int with Suspend {
    yield();
    yield();
    match o { Some(b) => { discard b.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let o = Some(Buf { fd: 9, buf: bytes_from_str(\"ABCDEFGH\") });
    let c = spawn child(o);
    yield();
    cancel(c);
    yield();
    yield();
    print(\"done\")
}
";
    buf_case("b07_spawned_child", &format!("{BUF_HDR}{BUF_READS}{prog}"), &["uwb 9 8 66", "done"], true);
}

#[test]
fn buf_bare_and_option_in_one_frame() {
    let work = "fn work(n: Int): Int with Suspend {
    let a = Some(Buf { fd: n, buf: bytes_from_str(\"ABCDEFGH\") });
    let b = Buf { fd: n + 1, buf: bytes_from_str(\"abcdefgh\") };
    yield();
    yield();
    discard b.close();
    match a { Some(x) => { discard x.close(); 1 }, None => 0 }
}
";
    buf_case("b08_bare_and_option", &format!("{BUF_HDR}{BUF_READS}{work}{BUF_MAIN}"), &["uwb 8 8 98", "uwb 7 8 66", "done"], true);
}

/// A loop program (`let n = 200;`) given as text, at loop count n, in the scratch directory; the path.
fn buf_variant(name: &str, src: &str, n: u32) -> PathBuf {
    assert!(src.contains(N_LINE), "{name} has no `{N_LINE}` line");
    write_src(&format!("{name}_n{n}"), &src.replace(N_LINE, &format!("let n = {n};")))
}

/// A loop at n: the interpreter's lines, `--run-mir` at OPT 0 and 1 the same, and C (-O2, CAIMAN_STATS=1) the same; returns (the
/// number of `uwb` lines, the live blocks of the C run).
fn buf_loop(name: &str, src: &str, n: u32) -> (usize, u64) {
    let path = buf_variant(name, src, n);
    let i = run_engine(Engine::Interp, &path, false);
    assert!(i.status.success(), "{name} n={n}: the interpreter failed: {}", text(&i.stderr));
    let want = lines_of(&i);
    for e in [Engine::Mir(0), Engine::Mir(1)] {
        let m = run_engine(e, &path, false);
        assert!(m.status.success(), "{name} n={n}: {e:?} failed: {}", text(&m.stderr));
        assert_eq!(lines_of(&m), want, "{name} n={n}: {e:?} prints other lines than the interpreter");
    }
    let exe = build_c(&path, "o2", &["-O2"]);
    let run = output(Command::new(&exe).env("CAIMAN_STATS", "1"), "the C program");
    assert!(run.status.success(), "{name} n={n}: C failed: {}", text(&run.stderr));
    assert_eq!(lines_of(&run), want, "{name} n={n}: C prints other lines than the interpreter");
    (want.iter().filter(|l| l.starts_with("uwb ")).count(), stat(&run.stderr, "live"))
}

/// The loop at n=200 under the sanitizers (`buf_san`, without the trace).
fn buf_san_loop(name: &str, src: &str) {
    let path = buf_variant(name, src, 200);
    let i = run_engine(Engine::Interp, &path, false);
    assert!(i.status.success(), "{name}: the interpreter failed: {}", text(&i.stderr));
    buf_san(name, &path, &lines_of(&i), None);
}

#[test]
fn buf_loop_leaves_the_blocks_of_its_bare_control() {
    // D1 of the fix: the unwound copy owns the buffer as a bare resource's copy does, so a handler that only closes leaves the
    // buffer, one block a round, as the bare control does (B-1605); fd0022a9 freed it under the copy (6 blocks, ASan reports).
    let opt = format!("{BUF_HDR}{BUF_READS}{BUF_WORK}{BUF_LOOP_MAIN}");
    let bare = format!(
        "{BUF_HDR}{BUF_READS}fn work(n: Int): Int with Suspend {{\n    let b = Buf {{ fd: n, buf: bytes_from_str(\"ABCDEFGH\") }};\n    yield();\n    yield();\n    discard b.close();\n    1\n}}\n{BUF_LOOP_MAIN}"
    );
    for n in [200, 400] {
        let (uw, live) = buf_loop("bl01_option_loop", &opt, n);
        let (cuw, clive) = buf_loop("bl01_ctl_bare_loop", &bare, n);
        eprintln!("bl01 at n={n}: {uw} uwb lines, live {live}; bare control {cuw} uwb lines, live {clive}");
        assert_eq!(uw as u32, n);
        assert_eq!(cuw as u32, n);
        assert_eq!(live, clive, "n={n}: the Option loop leaves other live blocks than its bare control");
    }
    buf_san_loop("bl01_option_loop_san", &opt);
}

#[test]
fn buf_loop_whose_handler_takes_the_field_frees_every_buffer() {
    let src = format!("{BUF_HDR}{BUF_TAKES}{BUF_WORK}{BUF_LOOP_MAIN}");
    let mut seen = Vec::new();
    for n in [200, 400] {
        let (uw, live) = buf_loop("bl02_takes_the_field_loop", &src, n);
        eprintln!("bl02 at n={n}: {uw} uwb lines, live {live}");
        assert_eq!(uw as u32, n);
        seen.push(live);
    }
    assert_eq!(seen[0], seen[1], "the live blocks grow with n");
    buf_san_loop("bl02_takes_the_field_loop_san", &src);
}

/// A loop that no queued copy covers: every engine prints the same lines and C's live blocks stay level from n=200 to n=400 (the
/// frame's drop frees the payload), with no sanitizer report.
fn buf_frees_case(name: &str, src: &str) {
    let (_, a) = buf_loop(name, src, 200);
    let (_, b) = buf_loop(name, src, 400);
    eprintln!("{name}: live blocks {a} at n=200 and {b} at n=400");
    assert_eq!(a, b, "{name}: the live blocks grow with n");
    buf_san_loop(&format!("{name}_san"), src);
}

#[test]
fn buf_frees_a_waiting_send_value_that_no_copy_holds() {
    // The value of a `send` that waits when its riverflow is cancelled is not unwound (in no engine): the frame's drop frees it.
    let prog = "fn work(tx: Sender[Option[Buf]], k: Int): Int with Suspend {
    discard send(tx, Some(Buf { fd: k, buf: bytes_from_str(\"ABCDEFGH\") }));
    1
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    let (tx, rx) = channel(1, Block);
    discard send(tx, None);
    var i = 0;
    while i < n {
        let h = spawn work(tx, i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    let g = recv(rx);
    match g { Some(b) => { discard b.close(); }, None => {} };
    print(\"done\", n)
}
";
    buf_frees_case("bp01_waiting_send", &format!("{BUF_HDR}{BUF_READS}{prog}"));
}

#[test]
fn buf_frees_what_an_abandoned_handler_holds() {
    // The handler registers the `Option` it destructures, and its deadline abandons it: no second unwind runs, so its frame frees it.
    let prog = "resource type OB closes AppError { inn: Option[Buf], on_unwind(self) deadline 6 {
    let OB { inn } = self;
    var i = 0;
    while i < 100 { i = i + 1; }
    match inn { Some(b) => { discard b.close(); }, None => {} }
    print(\"never\");
} }
fn work(k: Int): Int with Suspend {
    let w = OB { inn: Some(Buf { fd: k, buf: bytes_from_str(\"ABCDEFGH\") }) };
    yield();
    yield();
    let OB { inn } = w;
    match inn { Some(b) => { discard b.close(); 1 }, None => 0 }
}
";
    buf_frees_case("bp02_abandoned_handler", &format!("{BUF_HDR}{BUF_READS}{prog}{BUF_LOOP_MAIN}"));
}

#[test]
fn buf_frees_what_an_abandoned_handlers_callee_holds() {
    // The same through a suspending callee of the handler: the callee's frame holds the registered `Option` when the deadline ends it.
    let prog = "fn hold(o: Option[Buf]): Int with Suspend {
    yield();
    var i = 0;
    while i < 100 { i = i + 1; }
    match o { Some(b) => { discard b.close(); 1 }, None => 0 }
}
resource type Link closes AppError { fd: Int, on_unwind(self) deadline 30 {
    let r = hold(Some(Buf { fd: self.fd, buf: bytes_from_str(\"ABCDEFGH\") }));
    print(\"never\", r);
    discard self.close();
} }
fn work(k: Int): Int with Suspend {
    let l = Link { fd: k };
    yield();
    yield();
    discard l.close();
    1
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        yield();
        i = i + 1;
    }
    print(\"done\", n)
}
";
    buf_frees_case("bp03_abandoned_callee", &format!("{BUF_HDR}{BUF_READS}{prog}"));
}

// ----- an `Option` of a resource that holds a counted node (T66 fix round 2, ruling 118.48; lane 590, ruling 118.48 (4)) -----
//
// The T66 combination check (`~/.cache/caiman/review/T66-max/REVIEW.md`, F1): with lane 533's registration, the frame drop of a
// cancelled or failed riverflow released the counted node inside the payload of an `Option`-held resource (the `rcl` helper; the
// `uwq` guard of the T62 fix covers only `dyn:` entries) after `rt_begin_unwind` had queued a copy of the payload, and the queued
// `on_unwind` then retained and released the freed node: a heap-use-after-free under ASan, a not-live free in the debug heap,
// SIGSEGV or SIGABRT at -O2. The bare and `Result` forms did the same on main (base bug BK1, B-2043). Ruling 118.48 took
// direction (c) as a stopgap: `opt_res_of` named no resource type that holds a counted node, so C ran these shapes as main after
// T61 did, with no memory error and no `on_unwind` line, and these seven tests pinned that. Lane 590 (DECISIONS 117.590, the BK1
// root fix) lifts the exception: a frame drop leaves the counted fields of a queued payload to its copy, for bare, `Result` and
// `Option` holders, so the seven programs now print the interpreter's lines in C on every leg with no report. Their pins were
// recorded again by a run of `node_legs` on the lane 590 head (`cargo test --release --test unwind_533 node_ -- --nocapture`),
// never typed by hand; the test names keep the T66 wording ("runs as main"). The two controls (a payload that holds no node) keep
// their unwind and their legs as recorded on 86d01e31 (ruling 118.40's class: the bare control's live blocks, no report). On the
// lane's base (45fbd00b, the stopgap) the seven pins fail and the two controls pass.

/// One recorded leg: its name, the exit code (`None` for a signal), stdout (the `node_digest` of it for the n=200 and n=400
/// legs), the live blocks of the stats line (the n=200 and n=400 legs) and whether the run reported a memory error (a sanitizer
/// report, or a `not live` line of the debug heap).
type Want = (&'static str, Option<i32>, &'static str, Option<u64>, bool);

#[derive(Debug, PartialEq)]
struct Leg {
    leg: &'static str,
    code: Option<i32>,
    out: String,
    live: Option<u64>,
    report: bool,
}

/// The loop count line of every program here; the n=200 and n=400 legs rewrite it.
const NODE_N5: &str = "    let n = 5;";

/// A long stdout in short: its line count, its `uw` lines and its last line.
fn node_digest(out: &str) -> String {
    let lines: Vec<&str> = out.lines().collect();
    let uw = lines.iter().filter(|l| l.starts_with("uw")).count();
    format!("{} lines, {} uw, last {}", lines.len(), uw, lines.last().copied().unwrap_or(""))
}

/// The live count of the stats line (`CAIMAN_STATS=1`), if the run printed one (a run killed by a signal prints none).
fn node_live(stderr: &[u8]) -> Option<u64> {
    let t = text(stderr);
    let line = t.lines().find(|l| l.starts_with("stats:"))?;
    line.split(" live=").nth(1)?.split(' ').next()?.parse().ok()
}

/// The legs of one program, as `want.py` records them: the interpreter, `--run-mir` at OPT 0 and 1, C at -O0 and -O2 under ASan
/// and UBSan (detect_leaks=1), the debug heap (-O2), and C at -O2 with the loop count at 200 and at 400 (CAIMAN_STATS=1).
fn node_legs(name: &str, src: &str) -> Vec<Leg> {
    let path = write_src(name, src);
    let mut legs = Vec::new();
    for (leg, e) in [("interp", Engine::Interp), ("mir0", Engine::Mir(0)), ("mir1", Engine::Mir(1))] {
        let o = run_engine(e, &path, false);
        legs.push(Leg { leg, code: o.status.code(), out: text(&o.stdout), live: None, report: false });
    }
    for (leg, opt, tag) in [("c_o0_san", "-O0", "n0"), ("c_o2_san", "-O2", "n2")] {
        let exe = build_c(&path, tag, &san_flags(opt));
        let o = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        let err = text(&o.stderr);
        let report = ["runtime error: ", "AddressSanitizer", "LeakSanitizer"].iter().any(|r| err.contains(r));
        legs.push(Leg { leg, code: o.status.code(), out: text(&o.stdout), live: None, report });
    }
    let exe = build_dh(&path);
    // The dump and the report a debug-heap run writes at exit go next to the program, never to the current directory.
    let d = output(
        Command::new(&exe)
            .current_dir(scratch())
            .env("CAIMAN_HEAP_DUMP", path.with_extension("dump.jsonl"))
            .env("CAIMAN_ALLOC_REPORT", path.with_extension("report.json")),
        "the debug-heap build",
    );
    let report = text(&d.stderr).contains("not live") || text(&d.stdout).contains("not live");
    legs.push(Leg { leg: "dh_o2", code: d.status.code(), out: text(&d.stdout), live: None, report });
    assert_eq!(src.matches(NODE_N5).count(), 1, "{name} has no single `{NODE_N5}` line");
    for (leg, n) in [("c_o2_n200", 200), ("c_o2_n400", 400)] {
        let p = write_src(&format!("{name}_n{n}"), &src.replacen(NODE_N5, &format!("    let n = {n};"), 1));
        let exe = build_c(&p, "o2", &["-O2"]);
        let o = output(Command::new(&exe).env("CAIMAN_STATS", "1"), "the C program");
        legs.push(Leg { leg, code: o.status.code(), out: node_digest(&text(&o.stdout)), live: node_live(&o.stderr), report: false });
    }
    legs
}

/// One program: every leg equals the recorded run `want`.
fn node_case(name: &str, src: &str, want: &[Want]) {
    let seen = node_legs(name, src);
    for l in &seen {
        eprintln!("{name} {}: code {:?}, live {:?}, report {}, out {:?}", l.leg, l.code, l.live, l.report, l.out);
    }
    let want: Vec<Leg> = want.iter().map(|&(leg, code, out, live, report)| Leg { leg, code, out: out.to_string(), live, report }).collect();
    assert_eq!(seen, want, "{name}: a leg differs from the recorded run");
}

#[test]
fn node_n01_node_with_str_bytes_and_result_fields_runs_as_main() {
    node_case("nd_n01", NODE_N01_SRC, NODE_N01_HEAD);
}

#[test]
fn node_x01_handler_reads_the_node_fields_runs_as_main() {
    node_case("nd_x01", NODE_X01_SRC, NODE_X01_HEAD);
}

#[test]
fn node_x02_handler_reads_nothing_runs_as_main() {
    node_case("nd_x02", NODE_X02_SRC, NODE_X02_HEAD);
}

#[test]
fn node_x04_bytes_only_node_runs_as_main() {
    node_case("nd_x04", NODE_X04_SRC, NODE_X04_HEAD);
}

#[test]
fn node_x09_riverflow_that_stops_on_a_division_runs_as_main() {
    node_case("nd_x09", NODE_X09_SRC, NODE_X09_HEAD);
}

#[test]
fn node_x10_node_behind_an_option_field_of_the_payload_runs_as_main() {
    node_case("nd_x10", NODE_X10_SRC, NODE_X10_HEAD);
}

#[test]
fn node_x11_option_parameter_of_the_spawned_function_runs_as_main() {
    node_case("nd_x11", NODE_X11_SRC, NODE_X11_HEAD);
}

#[test]
fn node_x03_control_record_with_bytes_keeps_its_unwind() {
    node_case("nd_x03", NODE_X03_SRC, NODE_X03_86D01E31);
}

#[test]
fn node_x05_control_record_with_a_str_keeps_its_unwind() {
    node_case("nd_x05", NODE_X05_SRC, NODE_X05_86D01E31);
}

/// `~/.cache/caiman/review/T66-max/new/n01_option_resource_holding_a_node_cancelled_n.cm` (less its first line).
const NODE_N01_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
fn sp(a: borrow Str, n: Int): Int { let c = a + "!"; len(c) + n }
fn sz(b: borrow Bytes): Int { bytes_len(b) }
unique type Nd { s: Str, buf: Bytes, r: Result[ConvertError, Bytes], k: Int, next: Option[Nd] }
fn mkd(i: Int): Nd { Nd { s: int_str(i) + "nd", buf: bytes_new(3 + i % 2), r: Ok(bytes_new(5)), k: i, next: None } }
resource type RN closes AppError { nd: Nd, fd: Int, on_unwind(self) { print("uwrn", self.fd, bytes_len(self.nd.buf), self.nd.s); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { nd: mkd(k), fd: k });
    yield();
    yield();
    match o { Some(x) => { let t = bytes_len(x.nd.buf); discard x.close(); t }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x01_node_payload_on_unwind_reads_fields.cm` (less its first line).
const NODE_X01_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Nd { s: Str, buf: Bytes, r: Result[ConvertError, Bytes], k: Int, next: Option[Nd] }
fn mkd(i: Int): Nd { Nd { s: int_str(i) + "nd", buf: bytes_new(3 + i % 2), r: Ok(bytes_new(5)), k: i, next: None } }
resource type RN closes AppError { nd: Nd, fd: Int, on_unwind(self) { print("uwrn", self.fd, bytes_len(self.nd.buf), self.nd.s); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { nd: mkd(k), fd: k });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x02_node_payload_on_unwind_reads_nothing.cm` (less its first line).
const NODE_X02_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Nd { s: Str, buf: Bytes, r: Result[ConvertError, Bytes], k: Int, next: Option[Nd] }
fn mkd(i: Int): Nd { Nd { s: int_str(i) + "nd", buf: bytes_new(3 + i % 2), r: Ok(bytes_new(5)), k: i, next: None } }
resource type RN closes AppError { nd: Nd, fd: Int, on_unwind(self) { print("uwrn", self.fd); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { nd: mkd(k), fd: k });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x04_unique_node_bytes_only_on_unwind_reads_nothing.cm` (less its first line).
const NODE_X04_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Un { buf: Bytes, k: Int, next: Option[Un] }
fn mkn(i: Int): Un { Un { buf: bytes_new(3 + i % 2), k: i, next: None } }
resource type RN closes AppError { u: Un, fd: Int, on_unwind(self) { print("uwrn", self.fd); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { u: mkn(k), fd: k });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x09_node_payload_riverflow_fails.cm` (less its first line).
const NODE_X09_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Un { buf: Bytes, k: Int, next: Option[Un] }
fn mkn(i: Int): Un { Un { buf: bytes_new(3 + i % 2), k: i, next: None } }
resource type RN closes AppError { u: Un, fd: Int, on_unwind(self) { print("uwrn", self.fd); discard self.close(); } }
fn div(a: Int, b: Int): Int { a / b }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { u: mkn(k), fd: k });
    yield();
    let q = div(10, k - k);
    match o { Some(x) => { discard x.close(); q }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x10_option_node_field_in_payload_cancelled.cm` (less its first line).
const NODE_X10_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Un { buf: Bytes, k: Int, next: Option[Un] }
fn mkn(i: Int): Un { Un { buf: bytes_new(3 + i % 2), k: i, next: None } }
resource type RN closes AppError { u: Option[Un], fd: Int, on_unwind(self) { print("uwrn", self.fd); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { u: Some(mkn(k)), fd: k });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x11_option_param_node_payload_cancelled.cm` (less its first line).
const NODE_X11_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Un { buf: Bytes, k: Int, next: Option[Un] }
fn mkn(i: Int): Un { Un { buf: bytes_new(3 + i % 2), k: i, next: None } }
resource type RN closes AppError { u: Un, fd: Int, on_unwind(self) { print("uwrn", self.fd); discard self.close(); } }
fn work(o: Option[RN]): Int with Suspend {
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(Some(RN { u: mkn(i), fd: i }));
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x03_unique_record_payload_on_unwind_reads_nothing.cm` (less its first line).
const NODE_X03_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type U { buf: Bytes, k: Int }
fn mku(i: Int): U { U { buf: bytes_new(3 + i % 2), k: i } }
resource type RN closes AppError { u: U, fd: Int, on_unwind(self) { print("uwru", self.fd); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { u: mku(k), fd: k });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;
/// `~/.cache/caiman/review/T66-max/new/min/x05_unique_record_with_str_on_unwind_reads_nothing.cm` (less its first line).
const NODE_X05_SRC: &str = r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
unique type Us { s: Str, k: Int }
fn mks(i: Int): Us { Us { s: int_str(i) + "us", k: i } }
resource type RN closes AppError { u: Us, fd: Int, on_unwind(self) { print("uwrs", self.fd); discard self.close(); } }
fn work(k: Int): Int with Suspend {
    let o = Some(RN { u: mks(k), fd: k });
    yield();
    yield();
    match o { Some(x) => { discard x.close(); 1 }, None => 0 }
}
pub fn main() with Spawn, Suspend {
    let n = 5;
    var i = 0;
    while i < n {
        let h = spawn work(i);
        yield();
        cancel(h);
        yield();
        yield();
        i = i + 1;
    }
    print("done", n)
}
"#;

/// n01_option_resource_holding_a_node_cancelled_n on the lane 590 head (D1 and D2, 3fbc34cf), updated for B-1945 (Str in Nd is now released: flat 6/6).
const NODE_N01_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x01_node_payload_on_unwind_reads_fields on the lane 590 head (D1 and D2, 3fbc34cf), updated for B-1945 (Str in Nd is now released: flat 6/6).
const NODE_X01_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0 3 0nd\nuwrn 1 4 1nd\nuwrn 2 3 2nd\nuwrn 3 4 3nd\nuwrn 4 3 4nd\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x02_node_payload_on_unwind_reads_nothing on the lane 590 head (D1 and D2, 3fbc34cf), updated for B-1945 (Str in Nd is now released: flat 6/6).
const NODE_X02_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x04_unique_node_bytes_only_on_unwind_reads_nothing on the lane 590 head (D1 and D2, 3fbc34cf), recorded by a run of `node_legs`.
const NODE_X04_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x09_node_payload_riverflow_fails on the lane 590 head (D1 and D2, 3fbc34cf), recorded by a run of `node_legs`.
const NODE_X09_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x10_option_node_field_in_payload_cancelled on the lane 590 head (D1 and D2, 3fbc34cf), recorded by a run of `node_legs`.
const NODE_X10_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x11_option_param_node_payload_cancelled on the lane 590 head (D1 and D2, 3fbc34cf), recorded by a run of `node_legs`.
const NODE_X11_HEAD: &[Want] = &[
    ("interp", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrn 0\nuwrn 1\nuwrn 2\nuwrn 3\nuwrn 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(6), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(6), false),
];
/// x03_unique_record_payload_on_unwind_reads_nothing on the T66 head 86d01e31, recorded by `want.py b86`.
const NODE_X03_86D01E31: &[Want] = &[
    ("interp", Some(0), "uwru 0\nuwru 1\nuwru 2\nuwru 3\nuwru 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwru 0\nuwru 1\nuwru 2\nuwru 3\nuwru 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwru 0\nuwru 1\nuwru 2\nuwru 3\nuwru 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwru 0\nuwru 1\nuwru 2\nuwru 3\nuwru 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwru 0\nuwru 1\nuwru 2\nuwru 3\nuwru 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwru 0\nuwru 1\nuwru 2\nuwru 3\nuwru 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(206), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(406), false),
];
/// `x05_unique_record_with_str_on_unwind_reads_nothing` on the T66 head 86d01e31, recorded by `want.py b86`.
const NODE_X05_86D01E31: &[Want] = &[
    ("interp", Some(0), "uwrs 0\nuwrs 1\nuwrs 2\nuwrs 3\nuwrs 4\ndone 5\n", None, false),
    ("mir0", Some(0), "uwrs 0\nuwrs 1\nuwrs 2\nuwrs 3\nuwrs 4\ndone 5\n", None, false),
    ("mir1", Some(0), "uwrs 0\nuwrs 1\nuwrs 2\nuwrs 3\nuwrs 4\ndone 5\n", None, false),
    ("c_o0_san", Some(0), "uwrs 0\nuwrs 1\nuwrs 2\nuwrs 3\nuwrs 4\ndone 5\n", None, false),
    ("c_o2_san", Some(0), "uwrs 0\nuwrs 1\nuwrs 2\nuwrs 3\nuwrs 4\ndone 5\n", None, false),
    ("dh_o2", Some(0), "uwrs 0\nuwrs 1\nuwrs 2\nuwrs 3\nuwrs 4\ndone 5\n", None, false),
    ("c_o2_n200", Some(0), "201 lines, 200 uw, last done 200", Some(206), false),
    ("c_o2_n400", Some(0), "401 lines, 400 uw, last done 400", Some(406), false),
];

// ----- B-2297 (RT2-04): self-cancellation at user-call entry -----

fn build_c_with(src: &Path, tag: &str, from_mir: bool, flags: &[&str]) -> PathBuf {
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("prog");
    let c = scratch().join(format!("{stem}.{tag}.c"));
    let mut cmd = Command::new(bin());
    cmd.env("CAIMAN_TRACE", "on").arg("--emit-c");
    if from_mir {
        cmd.arg("--from-mir");
    }
    let emit = output(cmd.arg(src).arg("-o").arg(&c), "--emit-c");
    assert!(emit.status.success(), "--emit-c (from_mir={from_mir}) failed: {}", text(&emit.stderr));
    let exe = scratch().join(format!("{stem}.{tag}"));
    let cc = output(Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm"), "gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    exe
}

#[test]
fn rt2_04_self_cancel_call_runs_unwind_once_and_matches_all_engines() {
    let repro = tests_dir().join("testing/redteam_tw9/rt2_04_self_cancel_call_leak.cm");
    let src_extra = write_src(
        "rt2_04_extra",
        r#"
enum AppErr { Bad }
impl Error for AppErr { code: "E_APP", retryable: false, personal: false }

resource type Guard closes AppErr {
    id: Int,
    on_unwind(self) {
        print("UNWOUND", self.id);
        discard self.close();
    }
}

enum List { Nil, Cons(Int, List) }

fn consume(g: Guard, b: Bytes, v: Vec[Int], xs: List): Int {
    discard g.close();
    let vl = vec_len(v);
    match xs {
        List::Cons(x, _) => x + bytes_len(b) + vl,
        List::Nil => bytes_len(b) + vl,
    }
}

fn consume_opt(o: Option[Guard]): Int {
    match o {
        Some(g) => { discard g.close(); 1 },
        None => 0,
    }
}

fn peek_guard(g: borrow Guard): Int { g.id }

fn peek_opt(o: borrow Option[Guard]): Int {
    discard o;
    1
}

fn self_cancel_older_arg(ch: Channel[Handle[Int]], id: Int): Int with Suspend {
    let g1 = Guard { id: id * 10 + 1 };
    let g2 = Guard { id: id * 10 + 2 };
    let b = bytes_new(64);
    var v: Vec[Int] = vec_new();
    vec_push(v, id);
    let xs = List::Cons(id, List::Nil);
    let me = recv(ch);
    cancel(me);
    let r = consume(g1, b, v, xs);
    discard g2.close();
    r
}

fn self_cancel_in_arg(ch: Channel[Handle[Int]], id: Int): Int with Suspend {
    let g = Guard { id: id * 10 + 3 };
    let b = bytes_new(64);
    var v: Vec[Int] = vec_new();
    vec_push(v, id);
    let xs = List::Cons(id, List::Nil);
    let me = recv(ch);
    consume({ cancel(me); g }, b, v, xs)
}

fn self_cancel_older_opt_arg(ch: Channel[Handle[Int]], id: Int): Int with Suspend {
    let g1 = Guard { id: id * 10 + 4 };
    let g2 = Guard { id: id * 10 + 5 };
    let me = recv(ch);
    cancel(me);
    let r = consume_opt(Some(g1));
    discard g2.close();
    r
}

fn self_cancel_borrow_temp_res(ch: Channel[Handle[Int]], id: Int): Int with Suspend {
    let me = recv(ch);
    cancel(me);
    peek_guard(Guard { id: id * 10 + 6 })
}

fn self_cancel_borrow_temp_opt(ch: Channel[Handle[Int]], id: Int): Int with Suspend {
    let me = recv(ch);
    cancel(me);
    peek_opt(Some(Guard { id: id * 10 + 7 }))
}

fn self_cancel_borrow_named(ch: Channel[Handle[Int]], id: Int): Int with Suspend {
    let g = Guard { id: id * 10 + 8 };
    let me = recv(ch);
    cancel(me);
    let r = peek_guard(g);
    discard g.close();
    r
}

pub fn main() with Spawn, Suspend {
    var i = 0;
    while i < 3 {
        let ch1 = channel(1, Block);
        let h1 = spawn self_cancel_older_arg(ch1, i + 1);
        discard send(ch1, h1);
        yield();
        yield();
        let ch2 = channel(1, Block);
        let h2 = spawn self_cancel_in_arg(ch2, i + 1);
        discard send(ch2, h2);
        yield();
        yield();
        let ch3 = channel(1, Block);
        let h3 = spawn self_cancel_older_opt_arg(ch3, i + 1);
        discard send(ch3, h3);
        yield();
        yield();
        let ch4 = channel(1, Block);
        let h4 = spawn self_cancel_borrow_temp_res(ch4, i + 1);
        discard send(ch4, h4);
        yield();
        yield();
        let ch5 = channel(1, Block);
        let h5 = spawn self_cancel_borrow_temp_opt(ch5, i + 1);
        discard send(ch5, h5);
        yield();
        yield();
        let ch6 = channel(1, Block);
        let h6 = spawn self_cancel_borrow_named(ch6, i + 1);
        discard send(ch6, h6);
        yield();
        yield();
        i = i + 1;
    }
    print("extra_done");
}
"#,
    );

    for (label, path, args) in [("repro", repro.as_path(), &["5"][..]), ("extra", src_extra.as_path(), &[][..])] {
        let want = {
            let o = output(Command::new(bin()).env("CAIMAN_TRACE", "on").arg(path).args(args), "interp");
            assert!(o.status.success(), "{label} interp: {}", text(&o.stderr));
            text(&o.stdout)
        };
        for opt_lvl in ["0", "1"] {
            let o = output(
                Command::new(bin()).env("CAIMAN_TRACE", "on").env("CAIMAN_MIR_OPT", opt_lvl).arg("--run-mir").arg(path).args(args),
                "mir",
            );
            assert!(o.status.success(), "{label} mir{opt_lvl}: {}", text(&o.stderr));
            assert_eq!(text(&o.stdout), want, "{label}: mir{opt_lvl} trace differs from interpreter");
        }
        for (from_mir, mir_tag) in [(false, "ast"), (true, "mir")] {
            let opts: &[(&str, &str)] = if label == "repro" { &[("-O0", "o0"), ("-O2", "o2")] } else { &[("-O2", "o2")] };
            for &(opt, opt_tag) in opts {
                let tag = format!("{label}_{mir_tag}_{opt_tag}");
                let exe = build_c_with(path, &tag, from_mir, &san_flags(opt));
                let o = output(
                    Command::new(&exe).args(args).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1"),
                    &tag,
                );
                assert!(o.status.success(), "{tag}: {}", text(&o.stderr));
                assert_clean(&o, &tag);
                assert_eq!(text(&o.stdout), want, "{tag}: C trace differs from interpreter");
                if label == "repro" && opt == "-O2" {
                    let o5 = output(
                        Command::new(&exe).arg("5").env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=1"),
                        "stats5",
                    );
                    assert!(o5.status.success(), "stats5 {mir_tag}: {}", text(&o5.stderr));
                    assert_clean(&o5, &format!("stats5_{mir_tag}"));
                    let o200 = output(
                        Command::new(&exe).arg("200").env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=1"),
                        "stats200",
                    );
                    assert!(o200.status.success(), "stats200 {mir_tag}: {}", text(&o200.stderr));
                    assert_clean(&o200, &format!("stats200_{mir_tag}"));
                    let uw200 = text(&o200.stdout).lines().filter(|l| l.starts_with("UNWOUND ")).count();
                    assert_eq!(uw200, 200, "{mir_tag}: expected 200 UNWOUND lines, got {uw200}");
                    let live5 = stat(&o5.stderr, "live");
                    let live200 = stat(&o200.stderr, "live");
                    assert_eq!(live5, live200, "{mir_tag}: self-cancelled call leaked blocks (live5={live5}, live200={live200})");
                }
            }
        }
    }
}

#[test]
fn rt2_04_self_cancel_closes_os_file_descriptors() {
    let file_src = r#"
enum List { Nil, Cons(Int, List) }

fn consume_file(f: File, b: Bytes, v: Vec[Int], xs: List): Int {
    discard f.close();
    let vl = vec_len(v);
    match xs {
        List::Cons(x, _) => x + bytes_len(b) + vl,
        List::Nil => bytes_len(b) + vl,
    }
}

fn self_cancel_file(ch: Channel[Handle[Int]], path: Str, id: Int): Int with Disk, Suspend {
    match file_open(path) {
        Ok(f) => {
            let b = bytes_new(64);
            var v: Vec[Int] = vec_new();
            vec_push(v, id);
            let xs = List::Cons(id, List::Nil);
            let me = recv(ch);
            cancel(me);
            consume_file(f, b, v, xs)
        },
        Err(_) => 0,
    }
}

pub fn main() with Disk, Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let ch = channel(1, Block);
        let h = spawn self_cancel_file(ch, arg(0), i + 1);
        discard send(ch, h);
        yield();
        yield();
        i = i + 1;
    }
    print("file_rounds", n);
}
"#;
    for (from_mir, mir_tag) in [(false, "ast"), (true, "mir")] {
        let (path5, dir5) = file_dir(&format!("rt2_04_file_{mir_tag}_n5"), file_src, 5);
        let (path200, dir200) = file_dir(&format!("rt2_04_file_{mir_tag}_n200"), file_src, 200);
        let exe5 = build_c_with(&path5, &format!("san_{mir_tag}_n5"), from_mir, &san_flags("-O2"));
        let exe200 = build_c_with(&path200, &format!("san_{mir_tag}_n200"), from_mir, &san_flags("-O2"));
        let o5 = output_limit(
            Command::new("sh")
                .current_dir(&dir5)
                .arg("-c")
                .arg("ulimit -n 64 && exec \"$0\" \"$@\"")
                .arg(&exe5)
                .arg("f.txt")
                .env("CAIMAN_STATS", "1")
                .env("ASAN_OPTIONS", "detect_leaks=1"),
            60,
            "rt2_04_file_5",
        );
        assert_eq!(o5.status.code(), Some(0), "rt2_04_file_5 {mir_tag}: {}", text(&o5.stderr));
        assert_clean(&o5, &format!("rt2_04_file_5_{mir_tag}"));
        let o200 = output_limit(
            Command::new("sh")
                .current_dir(&dir200)
                .arg("-c")
                .arg("ulimit -n 64 && exec \"$0\" \"$@\"")
                .arg(&exe200)
                .arg("f.txt")
                .env("CAIMAN_STATS", "1")
                .env("ASAN_OPTIONS", "detect_leaks=1"),
            60,
            "rt2_04_file_200",
        );
        assert_eq!(o200.status.code(), Some(0), "rt2_04_file_200 {mir_tag}: {}", text(&o200.stderr));
        assert_clean(&o200, &format!("rt2_04_file_200_{mir_tag}"));
        assert_eq!(lines_of(&o200), vec!["file_rounds 200".to_string()]);
        let open = stat(&o200.stderr, "sys_open");
        let close = stat(&o200.stderr, "sys_close");
        assert_eq!(open, 200, "{mir_tag}: sys_open");
        assert_eq!(close, open, "{mir_tag}: sys_close {close} != sys_open {open}");
        let live5 = stat(&o5.stderr, "live");
        let live200 = stat(&o200.stderr, "live");
        assert_eq!(live5, live200, "{mir_tag}: live5={live5} != live200={live200}");
    }
}

#[test]
fn rt2_05_contained_fail_plain_frame_repro() {
    let repro = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testing/redteam_tw9/rt2_05_contained_fail_plain_frame_leak.cm");
    for (from_mir, mir_tag) in [(false, "ast"), (true, "mir")] {
        for &(opt, opt_tag) in &[("-O0", "o0"), ("-O2", "o2")] {
            let tag = format!("rt2_05_repro_{mir_tag}_{opt_tag}");
            let exe = build_c_with(&repro, &tag, from_mir, &san_flags(opt));
            let dir5 = scratch().join(format!("{tag}_d5"));
            let dir50 = scratch().join(format!("{tag}_d50"));
            let _ = fs::remove_dir_all(&dir5);
            let _ = fs::remove_dir_all(&dir50);
            fs::create_dir_all(&dir5).expect("dir5");
            fs::create_dir_all(&dir50).expect("dir50");
            let o5 = output(
                Command::new(&exe)
                    .current_dir(&dir5)
                    .arg("5")
                    .env("CAIMAN_STATS", "1")
                    .env("ASAN_OPTIONS", "detect_leaks=1"),
                &format!("{tag}_5"),
            );
            assert_eq!(o5.status.code(), Some(0), "{tag}_5: {}", text(&o5.stderr));
            assert_clean(&o5, &format!("{tag}_5"));
            let o50 = output(
                Command::new(&exe)
                    .current_dir(&dir50)
                    .arg("50")
                    .env("CAIMAN_STATS", "1")
                    .env("ASAN_OPTIONS", "detect_leaks=1"),
                &format!("{tag}_50"),
            );
            assert_eq!(o50.status.code(), Some(0), "{tag}_50: {}", text(&o50.stderr));
            assert_clean(&o50, &format!("{tag}_50"));
            assert_eq!(
                lines_of(&o50),
                vec!["relock_after_worker_crash ACQUIRED".to_string(), "arena_crash_rounds 50".to_string()],
                "{tag}_50 stdout"
            );
            assert_eq!(stat(&o50.stderr, "sys_open"), 2, "{tag}_50 sys_open");
            assert_eq!(stat(&o50.stderr, "sys_close"), 2, "{tag}_50 sys_close");
            let live5 = stat(&o5.stderr, "live");
            let live50 = stat(&o50.stderr, "live");
            assert_eq!(live5, live50, "{tag}: leaked blocks across worker panics (live5={live5}, live50={live50})");
        }
    }
}

#[test]
fn rt2_05_plain_and_wrapped_frames_unwind_all_resources_on_fail() {
    let src = r#"
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
enum List { Nil, Cons(Int, List) }
unique type CellHolder { c: Cell[Bytes], x: Int }
struct Note { msg: Str }
resource type PlainGuard closes AppError {
    id: Int,
    buf: Bytes,
    on_unwind(self) {
        print("UNWOUND", self.id, bytes_len(self.buf));
        let PlainGuard { id, buf } = self;
        discard id;
        discard buf;
    }
}

fn ok_child(): Int { 7 }

fn deep_plain_fail(
    path: Str,
    lock_dir: Str,
    tx: Sender[Str],
    g_owned: PlainGuard,
    xs: List,
    child: Handle[Int],
    zero: Int,
    id: Int
): Int with Disk, Spawn {
    let _f2_opt = file_open(path);
    match _f2_opt {
        Ok(f2) => {
            let r = try {
                with _lk = dir_lock(lock_dir)? {
                    let g_local = PlainGuard { id: id * 10 + 2, buf: bytes_from_str("local") };
                    let s_local = int_str(id) + "_plain_rc";
                    let s_alias = s_local;
                    let list2 = List::Cons(id, xs);
                    let _tx_hold = tx;
                    arena a {
                        var b = bytes_new_in(a, 64);
                        bytes_set(b, 0, bytes_get(b, 0));
                        let _note = Note.new_in(a, msg: s_alias);
                        let _holder = CellHolder.new_in(a, c: bytes_new(32), x: id);
                        let q = 10 / zero;
                        discard _holder.c.get();
                        discard match list2 { List::Cons(h, _) => h, List::Nil => 0 };
                        discard g_local.close();
                        q + bytes_len(b)
                    }
                };
                Ok(0)
            };
            discard f2.close();
            discard g_owned.close();
            discard child;
            match r { Ok(v) => v, Err(_) => 0 }
        },
        Err(_) => {
            discard tx;
            discard g_owned.close();
            discard child;
            0
        }
    }
}

fn wrap_worker(path: Str, lock_dir: Str, tx: Sender[Str], zero: Int, id: Int, child: Handle[Int]): Int with Disk, Spawn {
    match file_open(path) {
        Ok(f1) => {
            let g1 = PlainGuard { id: id * 10 + 1, buf: bytes_from_str("owned") };
            let xs = List::Cons(id * 10, List::Nil);
            let r = deep_plain_fail(path, lock_dir, tx, g1, xs, child, zero, id);
            discard f1.close();
            r
        },
        Err(_) => {
            discard child;
            0
        }
    }
}

pub fn main() with Disk, Spawn, Suspend {
    let n = 5;
    let file_path = arg(0);
    let lock_dir = arg(1);
    let (tx, rx) = channel(2, Block);
    var i = 0;
    while i < n {
        let ch = spawn ok_child();
        let h = spawn wrap_worker(file_path, lock_dir, tx, 0, i + 1, ch);
        yield();
        yield();
        yield();
        yield();
        discard h;
        i = i + 1;
    }
    discard tx;
    discard rx;
    discard try {
        with lk = dir_lock(lock_dir)? {
            print("LOCK_ACQUIRED", n);
        };
        Ok(0)
    };
}
"#;
    let make_case = |label: &str, n: u32| -> (PathBuf, PathBuf, PathBuf) {
        let case_dir = scratch().join(label);
        let _ = fs::remove_dir_all(&case_dir);
        fs::create_dir_all(&case_dir).expect("case_dir");
        let file = case_dir.join("data.txt");
        let lock = case_dir.join("lkdir");
        fs::write(&file, "hello").expect("write file");
        fs::create_dir_all(&lock).expect("lock dir");
        let p = write_src(label, &src.replace("    let n = 5;", &format!("    let n = {n};")));
        (p, file, lock)
    };
    let (p5, f5, l5) = make_case("rt2_05_all_n5", 5);
    let (p60, f60, l60) = make_case("rt2_05_all_n60", 60);
    let want5: Vec<String> = (1..=5)
        .flat_map(|i| [format!("UNWOUND {} 5", i * 10 + 2), format!("UNWOUND {} 5", i * 10 + 1)])
        .chain(std::iter::once("LOCK_ACQUIRED 5".to_string()))
        .collect();

    for (from_mir, mir_tag) in [(false, "ast"), (true, "mir")] {
        for &(opt, opt_tag) in &[("-O0", "o0"), ("-O2", "o2")] {
            let exe5 = build_c_with(&p5, &format!("{mir_tag}_{opt_tag}"), from_mir, &san_flags(opt));
            let o5 = output_limit(
                Command::new("sh")
                    .arg("-c")
                    .arg("ulimit -n 64 && exec \"$0\" \"$@\"")
                    .arg(&exe5)
                    .arg(&f5)
                    .arg(&l5)
                    .env("CAIMAN_STATS", "1")
                    .env("ASAN_OPTIONS", "detect_leaks=1"),
                60,
                &format!("rt2_05_all_{mir_tag}_{opt_tag}_n5"),
            );
            assert_eq!(o5.status.code(), Some(0), "{mir_tag}_{opt_tag}_n5: {}", text(&o5.stderr));
            assert_clean(&o5, &format!("{mir_tag}_{opt_tag}_n5"));
            assert_eq!(lines_of(&o5), want5, "{mir_tag}_{opt_tag}_n5 stdout mismatch");

            if opt == "-O2" {
                let exe60 = build_c_with(&p60, &format!("{mir_tag}_{opt_tag}"), from_mir, &san_flags(opt));
                let o60 = output_limit(
                    Command::new("sh")
                        .arg("-c")
                        .arg("ulimit -n 64 && exec \"$0\" \"$@\"")
                        .arg(&exe60)
                        .arg(&f60)
                        .arg(&l60)
                        .env("CAIMAN_STATS", "1")
                        .env("ASAN_OPTIONS", "detect_leaks=1"),
                    60,
                    &format!("rt2_05_all_{mir_tag}_n60"),
                );
                assert_eq!(o60.status.code(), Some(0), "{mir_tag}_n60: {}", text(&o60.stderr));
                assert_clean(&o60, &format!("{mir_tag}_n60"));
                let uw60 = lines_of(&o60).iter().filter(|l| l.starts_with("UNWOUND ")).count();
                assert_eq!(uw60, 120, "{mir_tag}_n60 UNWOUND count");
                assert_eq!(lines_of(&o60).last().map(String::as_str), Some("LOCK_ACQUIRED 60"));
                assert_eq!(stat(&o60.stderr, "sys_open"), 181, "{mir_tag}_n60 sys_open");
                assert_eq!(stat(&o60.stderr, "sys_close"), 181, "{mir_tag}_n60 sys_close");
                let live5 = stat(&o5.stderr, "live");
                let live60 = stat(&o60.stderr, "live");
                assert_eq!(live5, live60, "{mir_tag}: leaked blocks across n=5..60 (live5={live5}, live60={live60})");
            }
        }
    }
}

#[test]
fn rt2_05_failed_arena_bytes_resets_hp_arena_pending() {
    let src = r#"
fn bad_alloc(): Int {
    arena a {
        let b = bytes_new_in(a, -1);
        bytes_len(b)
    }
}
fn worker(): Int { bad_alloc() }
pub fn main() with Spawn, Suspend {
    var i = 0;
    while i < 10 {
        let h = spawn worker();
        yield();
        yield();
        discard h;
        arena m {
            var b = bytes_new_in(m, 32);
            bytes_set(b, 0, bytes_get(b, 0));
        };
        i = i + 1;
    }
    print("hp_pending_ok");
}
"#;
    let p = write_src("rt2_05_hp_pending", src);
    for (profile, from_mir, tag) in [(true, false, "hp_ast"), (false, false, "san_ast"), (false, true, "san_mir")] {
        let c = p.with_extension(format!("{tag}.c"));
        let mut emit_cmd = Command::new(bin());
        emit_cmd.arg("--emit-c");
        if from_mir {
            emit_cmd.arg("--from-mir");
        }
        if profile {
            emit_cmd.arg("--profile");
        }
        let emit = output(emit_cmd.arg(&p).arg("-o").arg(&c), &format!("emit {tag}"));
        assert!(emit.status.success(), "emit {tag}: {}", text(&emit.stderr));
        let exe = p.with_extension(tag);
        let mut cc_cmd = Command::new("gcc");
        cc_cmd.args(san_flags("-O2")).args(["-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm");
        let cc = output(&mut cc_cmd, &format!("gcc {tag}"));
        assert!(cc.status.success(), "gcc {tag}: {}", text(&cc.stderr));
        let prof_out = scratch().join(format!("rt2_05_{tag}.prof"));
        let mut run_cmd = Command::new(&exe);
        run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        if profile {
            run_cmd
                .env("CAIMAN_PROF", "heap")
                .env("CAIMAN_PROF_HEAP_RATE", "1")
                .env("CAIMAN_PROF_OUT", &prof_out);
        }
        let run = output(&mut run_cmd, &format!("run {tag}"));
        assert_eq!(run.status.code(), Some(0), "run {tag}: {}", text(&run.stderr));
        assert_clean(&run, tag);
        assert_eq!(lines_of(&run), vec!["hp_pending_ok".to_string()]);
    }
}

fn b2220_build_c_mode(src: &Path, tag: &str, from_mir: bool, mir_opt: &str, flags: &[&str], trace: bool) -> PathBuf {
    let c = src.with_extension(format!("{tag}.c"));
    let mut cmd = Command::new(bin());
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    cmd.arg("--emit-c");
    if from_mir {
        cmd.arg("--from-mir").env("CAIMAN_MIR_OPT", mir_opt);
    }
    let emit = output(cmd.arg(src).arg("-o").arg(&c), "--emit-c");
    assert!(emit.status.success(), "--emit-c ({tag}) failed: {}", text(&emit.stderr));
    let exe = src.with_extension(tag);
    let cc = output(Command::new("cc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm"), "cc");
    assert!(cc.status.success(), "cc ({tag}) failed: {}", text(&cc.stderr));
    exe
}

#[test]
fn b2220_y15_resource_result_unwinds_and_closes_in_all_engines() {
    // DECISIONS 118.72 / B-2220: y15_resource_result + dropped handle, cancelled holder, race loser.
    let y15 = r#"
resource type Holder closes AppError {
    buf: Bytes,
    on_unwind(self) {
        print("uw", bytes_len(self.buf));
        discard self.close();
    }
}
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
fn worker(): Holder with Suspend {
    yield();
    Holder { buf: bytes_new(3) }
}
fn holder_cancel(): Int with Spawn, Suspend {
    let h = spawn worker();
    yield();
    yield();
    yield();
    1
}
fn ra(): Holder with Suspend {
    yield();
    Holder { buf: bytes_new(3) }
}
fn rb(): Holder with Suspend {
    yield();
    Holder { buf: bytes_new(3) }
}
fn do_race(): Int with Spawn, Suspend {
    let w = race(ra, rb);
    let l = bytes_len(w.buf);
    discard w.close();
    l
}
pub fn main() with Spawn, Suspend {
    // 1) Dropped handle (y15_resource_result)
    {
        let h = spawn worker();
        yield();
        yield();
    }
    // 2) Detached spawn statement
    spawn worker();
    yield();
    yield();
    // 3) Cancelled holder whose spawned worker already returned a resource
    let ch = spawn holder_cancel();
    yield();
    yield();
    yield();
    cancel(ch);
    yield();
    // 4) Race where loser finishes with a resource result
    print(do_race());
}
"#;
    let p = write_src("y15_resource_result", y15);
    let want = vec!["uw 3".to_string(), "uw 3".to_string(), "uw 3".to_string(), "uw 3".to_string(), "3".to_string()];
    for e in [Engine::Interp, Engine::Mir(0), Engine::Mir(1)] {
        let o = run_engine(e, &p, false);
        assert!(o.status.success(), "{e:?} failed: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{e:?}: missing uw or wrong output");
    }
    for (from_mir, mir_opt, prefix) in [(false, "0", "y15"), (true, "0", "y15_mir0"), (true, "1", "y15_mir1")] {
        for (opt, opt_tag) in [("-O0", "o0"), ("-O2", "o2")] {
            let tag = format!("{prefix}_{opt_tag}");
            let exe = b2220_build_c_mode(&p, &tag, from_mir, mir_opt, &san_flags(opt), false);
            let run = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("run {tag}"));
            if let Some(msg) = common::sanitizer_setup_error(&text(&run.stderr)) {
                panic!("{tag}: {msg}");
            }
            assert_clean(&run, &tag);
            assert_eq!(run.status.code(), Some(0), "run {tag}: {}", text(&run.stderr));
            assert_eq!(lines_of(&run), want, "{tag}: C output differs");
        }
    }

    // Loop leak check (n=200 vs n=400) for dropped handle, detached spawn, and race loser.
    let loop_src = r#"
resource type Holder closes AppError {
    buf: Bytes,
    on_unwind(self) {
        print("uw", bytes_len(self.buf));
        discard self.close();
    }
}
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
fn worker(): Holder with Suspend {
    yield();
    Holder { buf: bytes_new(3) }
}
fn ra(): Holder with Suspend {
    yield();
    Holder { buf: bytes_new(3) }
}
fn rb(): Holder with Suspend {
    yield();
    Holder { buf: bytes_new(3) }
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let h = spawn worker();
        yield();
        yield();
        let w = race(ra, rb);
        let Holder { buf } = w;
        discard bytes_len(buf);
        i = i + 1;
    }
    print("done", n);
}
"#;
    for (from_mir, mir_opt, mode) in [(false, "0", "ast"), (true, "0", "mir0"), (true, "1", "mir1")] {
        let mut lives = Vec::new();
        for n in [200u32, 400u32] {
            let lp = buf_variant(&format!("b2220_y15_loop_{mode}"), loop_src, n);
            let exe = b2220_build_c_mode(&lp, &format!("{mode}_o2"), from_mir, mir_opt, &["-O2"], false);
            let run = output(Command::new(&exe).env("CAIMAN_STATS", "1"), &format!("loop {mode} n={n}"));
            assert_eq!(run.status.code(), Some(0), "loop {mode} n={n}: {}", text(&run.stderr));
            let uw = uw_lines(&run);
            assert_eq!(uw, (n * 2) as usize, "loop {mode} n={n}: expected {} uw lines, got {uw}", n * 2);
            lives.push(stat(&run.stderr, "live"));
        }
        assert_eq!(lives[0], lives[1], "b2220 y15 loop ({mode}) leaked blocks: n=200={} n=400={}", lives[0], lives[1]);
    }
}

#[test]
fn b2220_option_result_and_host_resource_results_unwind_on_abandon() {
    // Covers Option[R], Result[AppError, R], resource record holding Bytes, recursive node resource holding R,
    // and host File result closed on abandon under ASan/UBSan + detect_leaks=1.
    let src = r#"
resource type Doc closes AppError {
    fd: Int,
    on_unwind(self) {
        print("uw_doc", self.fd);
        discard self.close();
    }
}
resource type NodeRes closes AppError {
    inn: Option[Doc],
    next: Option[NodeRes],
    on_unwind(self) {
        print("uw_node");
        let NodeRes { inn, next } = self;
        match inn { Some(d) => { discard d.close(); }, None => {} }
        match next { Some(nx) => { discard nx.close(); }, None => {} }
    }
}
unique type Nd { s: Str, buf: Bytes, next: Option[Nd] }
resource type RN closes AppError {
    nd: Nd,
    fd: Int,
    on_unwind(self) {
        print("uwrn", self.fd, bytes_len(self.nd.buf), self.nd.s);
        discard self.close();
    }
}
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }

fn opt_some(): Option[Doc] with Suspend { yield(); Some(Doc { fd: 11 }) }
fn opt_none(): Option[Doc] with Suspend { yield(); None }
fn res_ok(): Result[AppError, Doc] with Suspend { yield(); Ok(Doc { fd: 22 }) }
fn res_err(): Result[AppError, Doc] with Suspend { yield(); Err(AppError::Refused) }
fn node_res(): Option[NodeRes] with Suspend { yield(); Some(NodeRes { inn: Some(Doc { fd: 33 }), next: None }) }
fn rn_opt(): Option[RN] with Suspend { yield(); Some(RN { nd: Nd { s: "ok", buf: bytes_new(4), next: None }, fd: 44 }) }

pub fn main() with Spawn, Suspend {
    spawn opt_some();
    yield(); yield();
    spawn opt_none();
    yield(); yield();
    spawn res_ok();
    yield(); yield();
    spawn res_err();
    yield(); yield();
    spawn node_res();
    yield(); yield();
    spawn rn_opt();
    yield(); yield();
    print("done");
}
"#;
    let p = write_src("b2220_shapes", src);
    let want = vec![
        "uw_doc 11".to_string(),
        "uw_doc 22".to_string(),
        "uw_node".to_string(),
        "uwrn 44 4 ok".to_string(),
        "done".to_string(),
    ];
    for e in [Engine::Interp, Engine::Mir(0), Engine::Mir(1)] {
        let o = run_engine(e, &p, false);
        assert!(o.status.success(), "{e:?} failed: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{e:?}: output differs");
    }
    for (from_mir, mir_opt, prefix) in [(false, "0", "s"), (true, "0", "s_mir0"), (true, "1", "s_mir1")] {
        for (opt, opt_tag) in [("-O0", "0"), ("-O2", "2")] {
            let tag = format!("{prefix}{opt_tag}");
            let exe = b2220_build_c_mode(&p, &tag, from_mir, mir_opt, &san_flags(opt), false);
            let run = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("run {tag}"));
            if let Some(msg) = common::sanitizer_setup_error(&text(&run.stderr)) {
                panic!("{tag}: {msg}");
            }
            assert_clean(&run, &tag);
            assert_eq!(run.status.code(), Some(0), "run {tag}: {}", text(&run.stderr));
            assert_eq!(lines_of(&run), want, "{tag}: C output differs");
        }
    }

    // Host File returned in Result[IoError, File] and never joined must close its fd so a descriptor-limited loop passes.
    let file_src = r#"
fn open_it(p: Str): Result[IoError, File] with Disk, Suspend {
    yield();
    file_open(p)
}
pub fn main() with Disk, Spawn, Suspend {
    let p = arg(0);
    let n = 200;
    var i = 0;
    while i < n {
        spawn open_it(p);
        yield();
        yield();
        i = i + 1;
    }
    print("files_ok", n);
}
"#;
    let (fpath, fdir) = file_dir("b2220_file_res", file_src, 200);
    let i_out = output(Command::new(bin()).current_dir(&fdir).arg(&fpath).arg("f.txt"), "interp file res");
    assert!(i_out.status.success(), "{}", text(&i_out.stderr));
    assert_eq!(lines_of(&i_out), vec!["files_ok 200".to_string()]);
    for (from_mir, mir_opt, tag) in [(false, "0", "f_o2"), (true, "0", "f_mir0_o2"), (true, "1", "f_mir1_o2")] {
        let exe = b2220_build_c_mode(&fpath, tag, from_mir, mir_opt, &san_flags("-O2"), false);
        // Run under a tight NOFILE limit (40 < 200) to prove every unjoined File result closed its OS fd.
        let cmd_str = format!("ulimit -n 40 && '{}' f.txt", exe.display());
        let run = output(Command::new("sh").arg("-c").arg(cmd_str).current_dir(&fdir).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("host file fd limit {tag}"));
        assert_clean(&run, &format!("b2220_file_res_{tag}"));
        assert_eq!(run.status.code(), Some(0), "{tag} fd limit failed (leaked fd?): {}", text(&run.stderr));
        assert_eq!(lines_of(&run), vec!["files_ok 200".to_string()]);
    }
}
