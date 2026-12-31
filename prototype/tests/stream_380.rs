//! Lane 380 (B-1090): the 20,000-operation history of lane 346's table unit, kept on the C engine alone.
//!
//! The unit "20,000 seeded operations over 300 keys with 64 rows agree with the model" of
//! prototype/tests/testing/std/stream_346_table_b.cm was split into four units of 5,000 operations because it took 12 to 22 s
//! of the 30 s default on a loaded interpreter. `caiman test` has no marker that puts an ordinary unit on the C engine alone,
//! so the long run lives here: prototype/tests/stream_380/long_run.cm (copies of `lcg`, `msweep`, `check_all`, `run_ops_min`
//! and `cfg64`) is built with the C backend (gcc -O0, UBSan and ASan, `detect_leaks=1`, as stream_346.rs) and run with the
//! argument 20000. A second test compares the text of the five copied functions with the table file, so the copy cannot drift.
//! Without cargo, set CAIMAN_PROTO_BIN and run from the repository root.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> String {
    match option_env!("CARGO_BIN_EXE_caiman-proto") {
        Some(b) => b.to_string(),
        None => std::env::var("CAIMAN_PROTO_BIN").expect("set CAIMAN_PROTO_BIN to the caiman-proto binary"),
    }
}

fn root() -> PathBuf {
    match option_env!("CARGO_MANIFEST_DIR") {
        Some(d) => PathBuf::from(d).join(".."),
        None => std::env::current_dir().unwrap(),
    }
}

fn long_run() -> PathBuf {
    root().join("prototype/tests/stream_380/long_run.cm")
}

fn table_file() -> PathBuf {
    root().join("prototype/tests/testing/std/stream_346_table_b.cm")
}

const COPIED: [&str; 5] = ["lcg", "msweep", "check_all", "run_ops_min", "cfg64"];

/// The text of `fn NAME` in `src`: from its `fn NAME(` line to the closing `}` at column 0 (a one-line function ends on its own line).
fn fn_text(src: &str, name: &str) -> String {
    let head = format!("fn {}(", name);
    let mut out = String::new();
    let mut inside = false;
    for line in src.lines() {
        if !inside && line.starts_with(&head) {
            inside = true;
        }
        if inside {
            out.push_str(line);
            out.push('\n');
            if line == "}" || (line.starts_with("fn ") && line.ends_with('}')) {
                return out;
            }
        }
    }
    panic!("no `{}` in the text", head);
}

fn value(out: &str, prefix: &str) -> i64 {
    let l = out.lines().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no `{}` line in {}", prefix, out));
    l[prefix.len()..].trim().parse().unwrap_or_else(|_| panic!("not a number: {}", l))
}

#[test]
fn long_history_of_20000_operations_agrees_with_the_model_on_the_c_engine() {
    let dir = root().join(format!("scratch/stream_380/run_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch");
    let (c, exe) = (dir.join("long_run.c"), dir.join("long_run"));
    let emit = Command::new(bin()).arg("--emit-c").arg(long_run()).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let run = Command::new(&exe).arg("20000").env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    let (out, err) = (String::from_utf8_lossy(&run.stdout).to_string(), String::from_utf8_lossy(&run.stderr).to_string());
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:"), "sanitizer report: {}", err);
    assert_eq!(run.status.code(), Some(0), "exit status: {}{}", out, err);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(value(&out, "mism "), 0, "the engine and the model disagree: {}", out);
    assert!(value(&out, "refused ") >= 50, "refused floor (the floor of the old unit): {}", out);
    assert!(value(&out, "evicted ") >= 500, "evicted floor (the floor of the old unit): {}", out);
}

#[test]
fn table_unit_stays_fast_in_both_engines() {
    let o = Command::new(bin()).arg("test").arg(long_run()).output().expect("caiman-proto test");
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "caiman-proto test long_run.cm failed:\n{text}");
    assert!(text.contains("test result: ok") && text.contains("0 engine diffs"), "{text}");
}

#[test]
fn copied_functions_equal_the_table_file() {
    let (long, table) = (fs::read_to_string(long_run()).unwrap(), fs::read_to_string(table_file()).unwrap());
    for name in COPIED {
        assert_eq!(fn_text(&long, name), fn_text(&table, name), "`fn {}` differs between long_run.cm and stream_346_table_b.cm", name);
    }
}
