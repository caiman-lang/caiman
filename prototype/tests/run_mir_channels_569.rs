//! Lane 569 (B-1271, B-1334): `--run-mir` writes where the interpreter writes.
//!
//! * `seeded_*` (B-1271): under `--seed N` the interpreter sends an `eprint` entry of the trace (the private prefix
//!   `\u{1}eprint\u{1}` and the text) to stderr as the bare text; `--run-mir --seed N` printed the entry raw on stdout.
//!   Now stdout holds no U+0001 byte and stdout, stderr, the exit status and the `trace-hash:` line equal the interpreter's.
//! * `runtime_stop_*` (B-1334): a run-time stop of main, and a failed riverflow other than main, go through
//!   `diag::emit_phase(.., "run")` in the interpreter (one JSON document of phase run under `--diagnostics=json`);
//!   `--run-mir` wrote a bare `error: ...` line. Now both engines print the same bytes in the human and in the JSON mode.
//! * `pin_*`: programs with no `eprint`, no stop and no seed (and the same seeded, and at CAIMAN_MIR_OPT=1) print the
//!   bytes that the base build printed (the expected text was written before the change).
//!
//! DECISIONS 117.54: every program runs in about a second, with no arguments and deterministic output; the programs are
//! built under the git-ignored scratch/ at the repository root, in a directory of this file's own.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/run_mir_channels_569");
    fs::create_dir_all(&d).expect("create scratch/run_mir_channels_569");
    d
}

fn write(name: &str, src: &str) -> PathBuf {
    let p = scratch().join(format!("{}.cm", name));
    fs::write(&p, src).expect("write program");
    p
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// One run: `engine` is "ast" or "mir"; `opts` come before the file (`--seed N`, or `--diagnostics=json`, which the
/// binary reads right after the mode flag); `mir_opt` sets CAIMAN_MIR_OPT=1.
fn run(engine: &str, opts: &[&str], file: &PathBuf, mir_opt: bool) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_TRACE").env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_OPS");
    if mir_opt {
        c.env("CAIMAN_MIR_OPT", "1");
    }
    if engine == "mir" {
        c.arg("--run-mir");
    }
    c.args(opts).arg(file).output().expect("run caiman-proto")
}

fn status(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

/// Both engines print the same stdout, stderr and exit status. Returns the interpreter's output.
fn same(name: &str, opts: &[&str], file: &PathBuf) -> Output {
    let a = run("ast", opts, file, false);
    let m = run("mir", opts, file, false);
    assert_eq!(text(&m.stdout), text(&a.stdout), "{} {:?}: stdout differs (mir vs interpreter)", name, opts);
    assert_eq!(text(&m.stderr), text(&a.stderr), "{} {:?}: stderr differs (mir vs interpreter)", name, opts);
    assert_eq!(status(&m), status(&a), "{} {:?}: exit status differs (mir vs interpreter)", name, opts);
    a
}

fn hash_line(o: &Output) -> String {
    text(&o.stdout).lines().filter(|l| l.starts_with("trace-hash:")).collect::<Vec<_>>().join("\n")
}

// ---------------------------------------------------------------- C1: B-1271, a seeded eprint

const EPRINT_ONE: &str = "pub fn main() {\n    eprint(\"err 2 x\");\n    print(\"out\");\n}\n";
const EPRINT_THREE: &str = "pub fn main() {\n    print(\"before\");\n    eprint(\"err\", 2, \"x\");\n    print(\"after\");\n}\n";
const EPRINT_SPAWN: &str = "fn worker() with Suspend {\n    yield();\n    eprint(\"from\", \"worker\");\n    print(\"worker done\");\n}\n\
pub fn main() with Spawn, Suspend {\n    spawn worker();\n    print(\"main start\");\n    yield();\n    yield();\n    yield();\n    print(\"main done\");\n}\n";

fn seeded_case(name: &str, src: &str, want_err: &str) {
    let file = write(name, src);
    for seed in ["1", "7"] {
        let opts = ["--seed", seed];
        let a = same(name, &opts, &file);
        let m = run("mir", &opts, &file, false);
        assert!(!m.stdout.contains(&1u8), "{} seed {}: the private prefix reached stdout: {:?}", name, seed, text(&m.stdout));
        assert_eq!(text(&m.stderr), want_err, "{} seed {}: stderr", name, seed);
        assert_eq!(hash_line(&m), hash_line(&a), "{} seed {}: trace-hash", name, seed);
        assert!(!hash_line(&m).is_empty(), "{} seed {}: no trace-hash line", name, seed);
        assert_eq!(status(&m), 0, "{} seed {}", name, seed);
    }
}

#[test]
fn seeded_eprint_of_one_text_goes_to_stderr() {
    seeded_case("seeded_one", EPRINT_ONE, "err 2 x\n");
}

#[test]
fn seeded_eprint_of_three_arguments_is_one_line_on_stderr() {
    seeded_case("seeded_three", EPRINT_THREE, "err 2 x\n");
}

#[test]
fn seeded_eprint_inside_a_spawned_riverflow_goes_to_stderr() {
    seeded_case("seeded_spawn", EPRINT_SPAWN, "from worker\n");
}

// ---------------------------------------------------------------- C2: B-1334, a run-time stop

const OVERFLOW: &str = "pub fn main() {\n    let x = 1000;\n    print(\"start\");\n    print(x * x * x * x * x * x * x);\n}\n";
const BYTES_RANGE: &str = "pub fn main() {\n    let b = bytes_new(2);\n    print(\"start\");\n    print(bytes_get(b, 5));\n}\n";
// a detached riverflow fails; main finishes (lane 284 F3): the exit status stays 0
const DETACHED: &str = "fn div(a: Int, b: Int): Int { a / b }\nfn bad(k: Int) with Suspend {\n    yield();\n    print(div(1, k));\n}\n\
pub fn main() with Spawn, Suspend {\n    spawn bad(0);\n    yield();\n    yield();\n    print(\"main goes on\");\n}\n";

fn stop_case(name: &str, src: &str, want_status: i32, want_out: &str, want_err_has: &str) {
    let file = write(name, src);
    // the human mode
    let a = same(name, &[], &file);
    assert_eq!(status(&a), want_status, "{}: exit status", name);
    assert_eq!(text(&a.stdout), want_out, "{}: stdout", name);
    assert!(text(&a.stderr).contains(want_err_has), "{}: stderr {:?} lacks {:?}", name, text(&a.stderr), want_err_has);
    // the JSON mode: one document per stop, phase run, stdout untouched
    let j = same(name, &["--diagnostics=json"], &file);
    let err = text(&j.stderr);
    assert_eq!(status(&j), want_status, "{} json: exit status", name);
    assert_eq!(text(&j.stdout), want_out, "{} json: stdout", name);
    assert_eq!(err.lines().count(), 1, "{} json: one document: {}", name, err);
    assert!(err.starts_with("{\"schema\": 1, \"diagnostics\": [{") && err.contains("\"phase\": \"run\""), "{} json: {}", name, err);
    assert_eq!(err.matches("\"phase\": \"run\"").count(), 1, "{} json: one stop, one entry: {}", name, err);
}

#[test]
fn runtime_stop_of_main_by_an_integer_overflow() {
    stop_case("stop_overflow", OVERFLOW, 1, "start\n", "integer overflow");
}

#[test]
fn runtime_stop_of_main_by_a_bytes_index_out_of_range() {
    stop_case("stop_bytes", BYTES_RANGE, 1, "start\n", "bytes index out of range");
}

#[test]
fn runtime_stop_of_a_detached_riverflow_keeps_the_exit_status() {
    stop_case("stop_detached", DETACHED, 0, "main goes on\n", "runtime error in riverflow 1 (`bad`)");
}

// ---------------------------------------------------------------- C3: pins (the base build's bytes)

const PLAIN: &str = "fn sq(n: Int): Int { n * n }\npub fn main() {\n    print(\"a\", sq(7));\n    print(\"b\");\n}\n";

/// The bytes of PLAIN: unseeded, seeded (the whole trace and the hash), and at CAIMAN_MIR_OPT=1.
fn pin(name: &str, opts: &[&str], mir_opt: bool, want_out: &str) {
    let file = write(name, PLAIN);
    let m = run("mir", opts, &file, mir_opt);
    assert_eq!(text(&m.stdout), want_out, "{}: stdout", name);
    assert_eq!(text(&m.stderr), "", "{}: stderr", name);
    assert_eq!(status(&m), 0, "{}", name);
    let a = run("ast", opts, &file, false);
    assert_eq!(text(&a.stdout), want_out, "{} (interpreter): stdout", name);
}

#[test]
fn pin_unseeded_program_without_eprint_or_stop() {
    pin("pin_plain", &[], false, "a 49\nb\n");
}

#[test]
fn pin_seeded_program_without_eprint_or_stop() {
    pin("pin_seeded", &["--seed", "3"], false, "step 1: riverflow 0 runs\nstep 2: riverflow 0 prints: a 49\nstep 3: riverflow 0 prints: b\nstep 4: riverflow 0 finishes\ntrace-hash: 0a5e8d0ed345ee38\n");
}

#[test]
fn pin_program_without_eprint_or_stop_at_mir_opt_1() {
    pin("pin_opt", &[], true, "a 49\nb\n");
}
