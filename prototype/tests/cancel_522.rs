//! Lane 522 (B-1209, lane 077a FINDING 77a-2): a riverflow cancelled before its first step unwinds the values it was given,
//! as it does when it is cancelled at its first suspension (R-OWN-9): each resource parameter runs its on_unwind once (a
//! host resource closes its descriptor), in the interpreter, the MIR executor and C.
//!
//! The test names start with the prefix of their family, so a cargo filter (which matches substrings) selects one family:
//! `unwind_` (every engine prints the unwind lines), `seed_` (seeded schedules, interpreter against C), `host_` (the Conn and
//! the File of a never-started riverflow are closed in C), `san_` (ASan and UBSan builds), `loop_` (live blocks of the
//! loops) and `pin_` (shapes that were right on the base and stay right). No name holds another family's prefix.
//!
//! Programs: `tests/programs/cancel522_*.cm` and `tests/host/cancel522_*.cm`. Generated files go to `scratch/cancel_522/`
//! (git-ignored). `CAIMAN_522_BIN` names another compiler binary (the base binary, to show a test failing on the base).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const HEAD_BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const N_LINE: &str = "let n = 200;";
const LIMIT_SECS: u64 = 120;
const SAN: [&str; 4] = ["-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer"];

/// The compiler under test: this build, or the binary `CAIMAN_522_BIN` names.
fn bin() -> String {
    std::env::var("CAIMAN_522_BIN").unwrap_or_else(|_| HEAD_BIN.to_string())
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/cancel_522"), "run"))
}

fn tests_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn output(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// The lines of a program's stdout.
fn lines_of(o: &Output) -> Vec<String> {
    text(&o.stdout).lines().map(|l| l.to_string()).collect()
}

/// A program of `tests/programs` with its loop count set to n, written to the scratch directory; the path.
fn variant(name: &str, n: u32) -> PathBuf {
    let src = fs::read_to_string(tests_dir().join("programs").join(format!("{name}.cm"))).expect("read the program");
    let body = if n == 200 { src } else {
        assert!(src.contains(N_LINE), "{name} has no `{N_LINE}` line");
        src.replace(N_LINE, &format!("let n = {n};"))
    };
    let path = scratch().join(format!("{name}_n{n}.cm"));
    fs::write(&path, body).expect("write the program");
    path
}

/// Which engine runs a program.
#[derive(Clone, Copy, Debug)]
enum Engine {
    Interp,
    Mir(u8),
}

fn run_engine(e: Engine, src: &Path) -> Output {
    let mut cmd = Command::new(bin());
    match e {
        Engine::Interp => {}
        Engine::Mir(o) => {
            cmd.env("CAIMAN_MIR_OPT", o.to_string()).arg("--run-mir");
        }
    }
    output(cmd.arg(src), &format!("{e:?} {}", src.display()))
}

/// `src` emitted as C and built by gcc with `flags` (and `-Wall -Werror`); returns the binary. `tag` names the build.
fn build_c(src: &Path, tag: &str, flags: &[&str]) -> PathBuf {
    let c = src.with_extension(format!("{tag}.c"));
    let emit = output(Command::new(bin()).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c), "--emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let exe = src.with_extension(tag);
    let cc = output(Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm"), "gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    exe
}

/// A sanitizer report in stderr names itself.
fn assert_clean(o: &Output, what: &str) {
    let err = text(&o.stderr);
    for report in ["runtime error: ", "AddressSanitizer", "LeakSanitizer"] {
        assert!(!err.contains(report), "{what}: sanitizer report: {}", err.lines().next().unwrap_or(""));
    }
}

/// The live blocks at exit from the stats line.
fn stat(stderr: &[u8], key: &str) -> u64 {
    let t = text(stderr);
    let line = t.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let tail = line.split(&format!(" {key}=")).nth(1).unwrap_or_else(|| panic!("no {key} in {line}"));
    tail.split(' ').next().expect("a count").parse().expect("a number")
}

/// The head lines of one program of F2 (the lines the unwind prints plus main's), at loop count n.
fn expected(name: &str, n: u32) -> Vec<String> {
    let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match name {
        "cancel522_a01_unwind_one_link" => l(&["unwound 5", "main done"]),
        "cancel522_a02_unwind_two_links" => l(&["unwound 2", "unwound 1", "main done"]),
        "cancel522_a03_unwind_result_link" => l(&["unwound 3", "main done"]),
        "cancel522_a04_unwind_link_and_bytes" => l(&["unwound 7", "main done"]),
        "cancel522_a05_unwind_moved_in_callee" => l(&["unwound 8", "starter 1", "main done"]),
        "cancel522_a06_unwind_with_deadline" => l(&["unwinding fd 12", "main done"]),
        "cancel522_a07_unwind_worker_without_suspension" => l(&["unwound 9", "main done"]),
        "cancel522_a08_unwind_loop" | "cancel522_c08_control_loop" => {
            let mut v: Vec<String> = (0..n).map(|i| format!("unwound {i}")).collect();
            v.push(format!("done {n}"));
            v
        }
        "cancel522_c01_control_one_link" => l(&["unwound 6", "main done"]),
        "cancel522_c02_control_two_links" => l(&["unwound 2", "unwound 1", "main done"]),
        "cancel522_p3_pin_abandoned_at_exit" => l(&["main done"]),
        "cancel522_p1_pin_bytes_param_loop" | "cancel522_p2_pin_no_param_loop" => l(&[&format!("done {n}")]),
        other => panic!("no expected lines for {other}"),
    }
}

/// One program in the four engines (the interpreter, `--run-mir` at CAIMAN_MIR_OPT=0 and 1, C via gcc -O2): each prints
/// `want` and exits 0. Returns the stats line of the C run (`CAIMAN_STATS=1`).
fn four_engines(name: &str, n: u32) -> Output {
    let src = variant(name, n);
    let want = expected(name, n);
    let what = format!("{name} n={n}");
    for e in [Engine::Interp, Engine::Mir(0), Engine::Mir(1)] {
        let o = run_engine(e, &src);
        assert!(o.status.success(), "{what}: {e:?} failed: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{what}: {e:?} prints other lines than the head's");
    }
    let exe = build_c(&src, "o2", &["-O2"]);
    let run = output(Command::new(&exe).env("CAIMAN_STATS", "1"), "the C program");
    assert!(run.status.success(), "{what}: C failed: {}", text(&run.stderr));
    assert_eq!(lines_of(&run), want, "{what}: C (gcc -O2) prints other lines than the head's");
    run
}

fn unwind_case(name: &str, n: u32) {
    four_engines(name, n);
}

#[test]
fn unwind_a01_one_link() {
    unwind_case("cancel522_a01_unwind_one_link", 200);
}

#[test]
fn unwind_a02_two_links_last_parameter_first() {
    unwind_case("cancel522_a02_unwind_two_links", 200);
}

#[test]
fn unwind_a03_result_holding_a_link() {
    unwind_case("cancel522_a03_unwind_result_link", 200);
}

#[test]
fn unwind_a04_link_and_bytes_the_body_never_runs() {
    unwind_case("cancel522_a04_unwind_link_and_bytes", 200);
}

#[test]
fn unwind_a05_link_moved_in_inside_a_callee() {
    unwind_case("cancel522_a05_unwind_moved_in_callee", 200);
}

#[test]
fn unwind_a06_on_unwind_with_a_deadline() {
    unwind_case("cancel522_a06_unwind_with_deadline", 200);
}

#[test]
fn unwind_a07_worker_without_a_suspension() {
    unwind_case("cancel522_a07_unwind_worker_without_suspension", 200);
}

#[test]
fn unwind_a08_cancelled_at_200() {
    unwind_case("cancel522_a08_unwind_loop", 200);
}

#[test]
fn unwind_a08_cancelled_at_400() {
    unwind_case("cancel522_a08_unwind_loop", 400);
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

/// The C binary's seeded output, without a first line `trace: stack ...` (the runtime prints it on stderr, and a build that
/// prints it on stdout loses it here).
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

/// For seeds 1 to 20 the interpreter's and C's seeded outputs are equal, and every seed whose trace does not end in
/// `riverflow 1 abandoned at exit` holds each unwind line once, as a trace line, in `order`. The abandoned seeds are read from
/// each run's own trace.
fn seed_case(name: &str, order: &[&str]) {
    let src = variant(name, 200);
    let exe = build_c(&src, "seeded", &["-O2"]);
    let (mut same, mut full, mut abandoned) = (0, 0, 0);
    for seed in 1..=20u64 {
        let want = seeded_interp(&src, seed);
        let got = seeded_c(&exe, seed);
        assert_eq!(got, want, "{name} seed {seed}: the C trace differs from the interpreter's");
        same += 1;
        if want.contains("riverflow 1 abandoned at exit") {
            abandoned += 1;
            continue;
        }
        full += 1;
        let at: Vec<usize> = order
            .iter()
            .map(|l| {
                let needle = format!("riverflow 1 prints: {l}\n");
                assert_eq!(want.matches(&needle).count(), 1, "{name} seed {seed}: `{l}` is not printed once as a trace line:\n{want}");
                want.find(&needle).expect("found")
            })
            .collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{name} seed {seed}: the unwind lines are out of order:\n{want}");
    }
    eprintln!("{name}: seeds 1 to 20, C equals the interpreter in {same} of 20; {full} seeds unwind, {abandoned} abandon the worker at exit");
    assert_eq!(same, 20);
    assert!(full > 0, "{name}: no seed dispatches the worker, so the test checks nothing");
}

#[test]
fn seed_a01_traces_equal_and_unwound_once() {
    seed_case("cancel522_a01_unwind_one_link", &["unwound 5"]);
}

#[test]
fn seed_a02_traces_equal_and_unwound_in_order() {
    seed_case("cancel522_a02_unwind_two_links", &["unwound 2", "unwound 1"]);
}

// ----- host resources -----

/// `src` with every 77xx number (a whole token) replaced by a free port (the method of host_c.rs).
fn with_free_ports(src: &str) -> String {
    let mut written: Vec<String> = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let tok = &src[i..i + 4];
        let before = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
        let after = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_alphanumeric() && bytes[i + 4] != b'_';
        if before && after && tok.starts_with("77") && tok.bytes().all(|b| b.is_ascii_digit()) {
            if !written.iter().any(|w| w == tok) {
                written.push(tok.to_string());
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    let actual = common::free_ports(written.len());
    let mut out = src.to_string();
    for (w, a) in written.iter().zip(actual) {
        out = out.replace(w.as_str(), &a.to_string());
    }
    out
}

/// `tests/host/<name>.cm` with its ports swapped, built as C with `flags`.
fn build_host(name: &str, tag: &str, flags: &[&str]) -> PathBuf {
    let orig = fs::read_to_string(tests_dir().join("host").join(format!("{name}.cm"))).expect("read the host program");
    let src = scratch().join(format!("{name}_{tag}.cm"));
    fs::write(&src, with_free_ports(&orig)).expect("write the host program");
    build_c(&src, tag, flags)
}

/// The Conn program: it exits 0 within the limit and prints `c2 0` and `Ok(0)`.
fn conn_run(exe: &Path, env: &[(&str, &str)], what: &str) {
    let o = output_limit(Command::new(exe).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1"), 20, what);
    assert_clean(&o, what);
    let out = text(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{what}: exit {:?}, stdout {out:?}, stderr {}", o.status.code(), text(&o.stderr));
    // A seeded run prints each line as a trace line (`step N: riverflow 0 prints: c2 0`).
    let printed = |want: &str| out.lines().any(|l| l == want || l.ends_with(&format!(" prints: {want}")));
    assert!(printed("c2 0"), "{what}: no `c2 0` line: {out:?}");
    assert!(printed("Ok(0)"), "{what}: no `Ok(0)` line: {out:?}");
    assert!(!out.contains("should not"), "{what}: the cancelled riverflow ran: {out:?}");
}

/// As `output`, with the limit in seconds times the load factor.
fn output_limit(cmd: &mut Command, secs: u64, what: &str) -> Output {
    common::output_within(cmd, common::scaled(secs), what).unwrap_or_else(|m| panic!("{m}"))
}

#[test]
fn host_conn_given_to_a_cancelled_riverflow_is_closed() {
    let san = build_host("cancel522_conn_before_run", "o0", &["-O0", "-fsanitize=undefined,address"]);
    let o2 = build_host("cancel522_conn_before_run", "o2", &["-O2"]);
    for (exe, tag) in [(&san, "-O0 sanitizers"), (&o2, "-O2")] {
        for epoll in ["0", "1"] {
            conn_run(exe, &[("CAIMAN_EPOLL", epoll)], &format!("the Conn program ({tag}, CAIMAN_EPOLL={epoll})"));
        }
    }
}

#[test]
fn host_conn_given_to_a_cancelled_riverflow_is_closed_in_a_seeded_run() {
    let o2 = build_host("cancel522_conn_before_run", "o2s", &["-O2"]);
    conn_run(&o2, &[("CAIMAN_SEED", "3")], "the Conn program (-O2, CAIMAN_SEED=3)");
}

/// The File loop at loop count n under a descriptor limit of 64: every round opens its file and closes it.
fn file_loop(n: u32) -> u64 {
    let orig = fs::read_to_string(tests_dir().join("host/cancel522_file_loop.cm")).expect("read the host program");
    let dir = scratch().join(format!("files_n{n}"));
    fs::create_dir_all(&dir).expect("make the run directory");
    let src = dir.join("file_loop.cm");
    fs::write(&src, orig.replace(N_LINE, &format!("let n = {n};"))).expect("write the host program");
    fs::write(dir.join("f.txt"), b"").expect("make the file");
    let exe = build_c(&src, "o2", &["-O2"]);
    // The soft and hard descriptor limits are set for the child only (`ulimit -n` sets both).
    let o = output_limit(
        Command::new("sh").current_dir(&dir).arg("-c").arg("ulimit -n 64 && exec \"$0\" \"$@\"").arg(&exe).arg("f.txt").env("CAIMAN_STATS", "1"),
        60,
        "the File loop",
    );
    assert_eq!(o.status.code(), Some(0), "n={n}: {}", text(&o.stderr));
    assert_eq!(lines_of(&o), vec![format!("opened {n} of {n}")], "n={n}: some round could not open its file");
    let (open, close) = (stat(&o.stderr, "sys_open"), stat(&o.stderr, "sys_close"));
    assert_eq!(open, n as u64, "n={n}: sys_open");
    assert_eq!(close, open, "n={n}: sys_close {close} differs from sys_open {open}: a descriptor stayed open");
    stat(&o.stderr, "live")
}

#[test]
fn host_file_given_to_a_cancelled_riverflow_is_closed_under_a_descriptor_limit() {
    let (a, b) = (file_loop(200), file_loop(400));
    eprintln!("the File loop: live blocks {a} at n=200 and {b} at n=400");
    assert_eq!(a, b, "the live blocks grow with n");
}

// ----- sanitizers -----

/// A program in an ASan and UBSan build at -O0 and -O2 (`detect_leaks=1`): the lines of `want`, exit 0, no report.
fn san_program(name: &str, n: u32) {
    let src = variant(name, n);
    let want = expected(name, n);
    for (opt, tag) in [("-O0", "san0"), ("-O2", "san2")] {
        let mut flags = vec![opt];
        flags.extend(SAN);
        let exe = build_c(&src, tag, &flags);
        let o = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        assert_clean(&o, &format!("{name} {opt}"));
        assert_eq!(o.status.code(), Some(0), "{name} {opt}: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), want, "{name} {opt}: other lines than the head's");
    }
}

#[test]
fn san_programs_a01_to_a07() {
    for name in [
        "cancel522_a01_unwind_one_link",
        "cancel522_a02_unwind_two_links",
        "cancel522_a03_unwind_result_link",
        "cancel522_a04_unwind_link_and_bytes",
        "cancel522_a05_unwind_moved_in_callee",
        "cancel522_a06_unwind_with_deadline",
        "cancel522_a07_unwind_worker_without_suspension",
    ] {
        san_program(name, 200);
    }
}

#[test]
fn san_program_a08_at_both_sizes() {
    san_program("cancel522_a08_unwind_loop", 200);
    san_program("cancel522_a08_unwind_loop", 400);
}

#[test]
fn san_conn_program() {
    for (opt, tag) in [("-O0", "s0"), ("-O2", "s2")] {
        let mut flags = vec![opt];
        flags.extend(SAN);
        let exe = build_host("cancel522_conn_before_run", tag, &flags);
        conn_run(&exe, &[], &format!("the Conn program (sanitizers {opt})"));
    }
}

#[test]
fn san_file_run_program() {
    let orig = fs::read_to_string(tests_dir().join("host/cancel522_file_loop.cm")).expect("read the host program");
    let dir = scratch().join("files_san");
    fs::create_dir_all(&dir).expect("make the run directory");
    let src = dir.join("file_loop.cm");
    fs::write(&src, orig).expect("write the host program");
    fs::write(dir.join("f.txt"), b"").expect("make the file");
    for (opt, tag) in [("-O0", "s0"), ("-O2", "s2")] {
        let mut flags = vec![opt];
        flags.extend(SAN);
        let exe = build_c(&src, tag, &flags);
        let o = output(Command::new(&exe).current_dir(&dir).arg("f.txt").env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        assert_clean(&o, &format!("the File loop {opt}"));
        assert_eq!(o.status.code(), Some(0), "{opt}: {}", text(&o.stderr));
        assert_eq!(lines_of(&o), vec!["opened 200 of 200".to_string()], "{opt}");
    }
}

// ----- loops: live blocks -----

/// The live blocks at exit of a loop program's C -O2 run (no check of its lines: the loops and pins that use it pass on
/// the base too, whatever the lines of the head are).
fn live(name: &str, n: u32) -> u64 {
    let exe = build_c(&variant(name, n), "o2", &["-O2"]);
    let run = output(Command::new(&exe).env("CAIMAN_STATS", "1"), "the C program");
    assert!(run.status.success(), "{name} n={n}: C failed: {}", text(&run.stderr));
    stat(&run.stderr, "live")
}

#[test]
fn loop_unwound_riverflows_leave_the_live_blocks_of_their_control() {
    let mut seen = Vec::new();
    for n in [200, 400] {
        let (a, c) = (live("cancel522_a08_unwind_loop", n), live("cancel522_c08_control_loop", n));
        eprintln!("a08 at n={n}: live {a}, control live {c}");
        assert_eq!(a, c, "n={n}: the loop leaks beside its control");
        seen.push(a);
    }
    assert_eq!(seen[0], seen[1], "the live blocks grow with n");
}

// ----- pins: right on the base, right after the lane -----

/// A Bytes parameter and a worker with no parameter free what they were given: the same live blocks at both sizes, and
/// the same as each other.
#[test]
fn pin_bytes_parameter_of_a_never_started_riverflow_is_freed() {
    let (a, b) = (live("cancel522_p1_pin_bytes_param_loop", 200), live("cancel522_p1_pin_bytes_param_loop", 400));
    let none = live("cancel522_p2_pin_no_param_loop", 200);
    eprintln!("Bytes loop: live {a} and {b}; no-parameter loop: live {none}");
    assert_eq!(a, b, "the live blocks grow with n");
    assert_eq!(a, none, "the Bytes parameter is not freed");
}

#[test]
fn pin_worker_with_no_parameter_leaves_constant_live_blocks() {
    let (a, b) = (live("cancel522_p2_pin_no_param_loop", 200), live("cancel522_p2_pin_no_param_loop", 400));
    assert_eq!(a, b, "the live blocks grow with n");
}

#[test]
fn pin_control_with_one_link_prints_its_unwound_line_once() {
    four_engines("cancel522_c01_control_one_link", 200);
}

#[test]
fn pin_control_with_two_links_prints_each_unwound_line_once() {
    four_engines("cancel522_c02_control_two_links", 200);
}

#[test]
fn pin_riverflow_abandoned_at_exit_is_not_unwound() {
    four_engines("cancel522_p3_pin_abandoned_at_exit", 200);
    let src = variant("cancel522_p3_pin_abandoned_at_exit", 200);
    let o = output(Command::new(bin()).arg("--seed").arg("1").arg(&src), "caiman-proto --seed");
    // No seed is needed to reach the abandon: main never yields. The line belongs to the interpreter's trace too.
    assert!(text(&o.stdout).contains("riverflow 1 abandoned at exit"), "the trace has no abandon line:\n{}", text(&o.stdout));
    assert!(!text(&o.stdout).contains("unwound"), "an abandoned riverflow printed an unwind line");
}

#[test]
fn pin_every_added_program_lowers_to_verified_mir() {
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in ["programs", "host"] {
        for e in fs::read_dir(tests_dir().join(dir)).expect("read the directory") {
            let p = e.expect("an entry").path();
            if p.file_name().and_then(|n| n.to_str()).map_or(false, |n| n.starts_with("cancel522_") && n.ends_with(".cm")) {
                files.push(p);
            }
        }
    }
    assert!(files.len() >= 16, "expected the 14 programs and the 2 host programs, found {}", files.len());
    for f in files {
        let o = output(Command::new(bin()).arg("--mir-stats").arg(&f), "--mir-stats");
        let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
        assert!(all.contains("verify_errors=0"), "{}: no `verify_errors=0` in the --mir-stats output: {all}", f.display());
    }
}
