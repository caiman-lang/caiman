//! Lane 044: a successful compile and run prints nothing but what the program prints (docs/design/SIMPLICITY_DOCTRINE.md section 9,
//! action 1). `CAIMAN_TRACE=on` brings back the scheduler trace and the compile notes; `off` prints no `print` text.
//! Both engines (the interpreter and the C backend through `--run-c`) are checked on the same programs.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

// A private function (it used to cause a `note: inferred effects` line), two prints and a raw_line.
const PROGRAM: &str = "fn helper(n: Int): Int {\n    n + 1\n}\nfn main() {\n    print(\"fruit:\", helper(2));\n    print(7);\n    raw_line(bytes_from_str(\"bare\"));\n}\n";

fn scratch(name: &str, src: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/quiet_output");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{}.cm", name));
    std::fs::write(&p, src).unwrap();
    p
}

fn run(engine: &str, path: &PathBuf, trace: Option<&str>) -> Output {
    let mut c = Command::new(BIN);
    if engine == "c" {
        c.arg("--run-c");
    }
    c.arg(path).env_remove("CAIMAN_TRACE");
    if let Some(t) = trace {
        c.env("CAIMAN_TRACE", t);
    }
    c.output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

#[test]
fn default_output_is_the_programs_own_lines_and_nothing_on_stderr() {
    let p = scratch("default", PROGRAM);
    for engine in ["interp", "c"] {
        let o = run(engine, &p, None);
        assert!(o.status.success(), "{}: {}", engine, text(&o.stderr));
        assert_eq!(text(&o.stdout), "fruit: 3\n7\nbare\n", "{}", engine);
        assert_eq!(text(&o.stderr), "", "{}: a successful run writes nothing to stderr", engine);
    }
}

#[test]
fn trace_on_restores_the_steps_and_the_notes() {
    let p = scratch("traced", PROGRAM);
    for engine in ["interp", "c"] {
        for setting in ["on", "stdout"] {
            let o = run(engine, &p, Some(setting));
            let out = text(&o.stdout);
            assert!(out.contains("step 1: riverflow 0 runs"), "{} {}: {}", engine, setting, out);
            assert!(out.contains("riverflow 0 prints: fruit: 3"), "{} {}: {}", engine, setting, out);
            assert!(out.contains("riverflow 0 finishes"), "{} {}: {}", engine, setting, out);
            assert!(out.lines().any(|l| l == "bare"), "{} {}: {}", engine, setting, out);
        }
    }
    let o = run("interp", &p, Some("on"));
    assert!(text(&o.stderr).contains("note: inferred effects of private `helper`"), "{}", text(&o.stderr));
}

/// B-1259: the compile notes show the display name of a package function (`io.put`), on the MIR executor as on the interpreter;
/// the internal name `io$put` never reaches the user. std.io has a private generic `put` (lane 282); a program that imports a package that imports std.io
/// and defines its own `put` makes the loader qualify the two names, which is when the internal name `io$put` exists.
#[test]
fn notes_show_display_names_on_the_interpreter_and_the_mir_executor() {
    let p = scratch("names", "import std.csv;\nfn put(n: Int): Int {\n    n + 1\n}\nfn main() {\n    print(put(1));\n}\n");
    let mut notes = Vec::new();
    for flag in [None, Some("--run-mir")] {
        let mut c = Command::new(BIN);
        if let Some(f) = flag {
            c.arg(f);
        }
        let o = c.arg(&p).env("CAIMAN_TRACE", "on").output().expect("run caiman-proto");
        assert!(o.status.success(), "{:?}: {}", flag, text(&o.stderr));
        let err = text(&o.stderr);
        assert!(err.contains("note: inferred effects of private `io.put`"), "{:?}: {}", flag, err);
        assert!(!err.contains("io$put"), "{:?}: an internal name reached the user: {}", flag, err);
        notes.push(err);
    }
    assert_eq!(notes[0], notes[1], "the notes are the same on both engines");
}

#[test]
fn trace_stderr_moves_the_trace_and_off_drops_print_but_not_raw_line() {
    let p = scratch("sinks", PROGRAM);
    for engine in ["interp", "c"] {
        let o = run(engine, &p, Some("stderr"));
        assert_eq!(text(&o.stdout), "bare\n", "{}", engine);
        assert!(text(&o.stderr).contains("riverflow 0 prints: fruit: 3"), "{}: {}", engine, text(&o.stderr));
        let o = run(engine, &p, Some("off"));
        assert_eq!(text(&o.stdout), "bare\n", "{}", engine);
        assert_eq!(text(&o.stderr), "", "{}", engine);
    }
}

#[test]
fn a_log_line_is_trace_only() {
    let p = scratch("log", "fn main() {\n    log(\"hidden\");\n    print(\"shown\");\n}\n");
    for engine in ["interp", "c"] {
        let o = run(engine, &p, None);
        assert_eq!(text(&o.stdout), "shown\n", "{}", engine);
        let o = run(engine, &p, Some("on"));
        assert!(text(&o.stdout).contains("logs: hidden"), "{}: {}", engine, text(&o.stdout));
    }
}

#[test]
fn a_failing_run_keeps_the_lines_printed_before_the_failure_and_the_error_on_stderr() {
    let p = scratch("fails", "fn big(n: Int): Int {\n    n * 4611686018427387904\n}\nfn main() {\n    print(\"before\");\n    print(big(3));\n    print(\"after\");\n}\n");
    for engine in ["interp", "c"] {
        let o = run(engine, &p, None);
        assert_eq!(o.status.code(), Some(1), "{}", engine);
        assert_eq!(text(&o.stdout), "before\n", "{}", engine);
        assert!(text(&o.stderr).contains("error:"), "{}: {}", engine, text(&o.stderr));
    }
}

#[test]
fn a_compile_error_still_reports_on_stderr() {
    let p = scratch("bad", "fn main() {\n    print(missing);\n}\n");
    let o = run("interp", &p, None);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(text(&o.stdout), "");
    assert!(text(&o.stderr).contains("missing"), "{}", text(&o.stderr));
}

/// B-743: a package error (here E1606, a `// allow:` with an unknown rule) prints its own `error[...]` prefix once, on the
/// default run and on `--run-c` (the two modes this test runs); never `error: error[`. The contexts report has no fixture
/// that makes it print an `error[` line (its load is `load_world`, whose messages never start `error[`); the rule itself is
/// checked by `pkg_tests::package_errors_print_one_error_prefix` (B-1078).
#[test]
fn a_package_error_has_one_error_prefix() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/quiet_output/one_prefix");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("caiman.toml"), "package = \"app\"\nlayer = 1\nexposes = [\"main\"]\n").unwrap();
    let p = dir.join("main.cm");
    std::fs::write(&p, "// allow: fn-too-long\nfn main() { print(1); }\n").unwrap();
    for args in [vec![], vec!["--run-c"]] {
        let mut c = Command::new(BIN);
        let o = c.args(&args).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        let err = text(&o.stderr);
        assert_ne!(o.status.code(), Some(0), "{:?}: {}", args, err);
        assert!(err.starts_with("error[E1606]:"), "{:?}: {}", args, err);
        assert_eq!(err.matches("error").count(), 1, "{:?}: {}", args, err);
    }
}

/// Lane 359 (B-726): a malformed `// allow:` (no reason, an empty reason, an unknown rule) is `error[E1606]` in the default
/// package too, once, on the run and the C run; a well-formed one is accepted there and the limits stay off.
#[test]
fn a_malformed_allow_is_refused_in_the_default_package() {
    for (name, src) in [
        ("no_reason", "// allow: too_long\nfn f(n: Int): Int { n + 1 }\nfn main() { print(f(1)); }\n"),
        ("empty_reason", "// allow: too_long reason=\"\"\nfn f(n: Int): Int { n + 1 }\nfn main() { print(f(1)); }\n"),
        ("unknown_rule", "// allow: fn-too-long reason=\"x\"\nfn f(n: Int): Int { n + 1 }\nfn main() { print(f(1)); }\n"),
    ] {
        let p = scratch(&format!("default_pkg_{}", name), src);
        for args in [vec![], vec!["--run-c"]] {
            let o = Command::new(BIN).args(&args).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
            let err = text(&o.stderr);
            assert_ne!(o.status.code(), Some(0), "{} {:?}: {}", name, args, err);
            assert_eq!(err.matches("error[E1606]").count(), 1, "{} {:?}: {}", name, args, err);
            assert_eq!(err.matches("error").count(), 1, "{} {:?}: {}", name, args, err);
            assert_eq!(text(&o.stdout), "", "{} {:?}", name, args);
        }
    }
    let ok = scratch("default_pkg_good", "// allow: too_long reason=\"a long one\"\nfn f(n: Int): Int { n + 1 }\nfn main() { print(f(1)); }\n");
    let o = Command::new(BIN).arg(&ok).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(text(&o.stdout), "2\n");
}

/// Lane 359 (B-726): `--lint-report --all` names a malformed `// allow:` of the default package as `error[E1606]`.
#[test]
fn the_lint_report_names_a_malformed_allow() {
    let p = scratch("lint_report_bad_allow", "// allow: too_long\nfn f(n: Int): Int { n + 1 }\nfn main() { print(f(1)); }\n");
    let o = Command::new(BIN).args(["--lint-report", "--all"]).arg(&p).output().unwrap();
    assert_eq!(text(&o.stdout).matches("error[E1606]").count(), 1, "{}", text(&o.stdout));
    let ok = scratch("lint_report_good_allow", "// allow: too_long reason=\"x\"\nfn f(n: Int): Int { n + 1 }\nfn main() { print(f(1)); }\n");
    let o = Command::new(BIN).args(["--lint-report", "--all"]).arg(&ok).output().unwrap();
    assert!(!text(&o.stdout).contains("E1606"), "{}", text(&o.stdout));
}
