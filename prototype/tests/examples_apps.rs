//! Lane 301: the example applications in `examples/apps/<name>/main.cm` run in the interpreter and in the C backend
//! (gcc -O0 with ASan and UBSan, detect_leaks=1); the two must print the same, exit 0, and the output must equal
//! `main.expected`. An optional `main.args` holds the program arguments on one line. Train T32 (lane 311): an app with
//! no `main.expected` but a `*_tests.cm` file (examples/apps/audit_log takes a directory argument, so it cannot run as a
//! plain app) is checked by `caiman-proto test` on those files, on both engines, with no failed unit and no engine
//! difference; an app with neither is an error, so a new app can never be skipped silently. A second test builds
//! `fraud_detect` with gcc -O2 and checks that memory does not grow with the number of events. Generated files go to
//! `scratch/examples_apps/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn args_of(dir: &Path) -> Vec<String> {
    let text = fs::read_to_string(dir.join("main.args")).unwrap_or_default();
    text.lines().next().unwrap_or("").split_whitespace().map(|s| s.to_string()).collect()
}

/// Emits the C of `src` and compiles it with `flags`; returns the binary path.
fn build_c(src: &Path, scratch: &Path, name: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let c = scratch.join(format!("{}.c", name));
    let bin = scratch.join(name);
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().map_err(|e| e.to_string())?;
    if !emit.status.success() {
        return Err(format!("emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr)));
    }
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(&c).arg("-lm").output().map_err(|e| e.to_string())?;
    if !cc.status.success() {
        return Err(format!("gcc failed: {}", String::from_utf8_lossy(&cc.stderr)));
    }
    Ok(bin)
}

fn run_both(src: &Path, scratch: &Path) -> Result<String, String> {
    let dir = src.parent().unwrap();
    let args = args_of(dir);
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let i = Command::new("timeout").arg("120").arg(BIN).arg(src).args(&args).current_dir(scratch).output().map_err(|e| e.to_string())?;
    let bin = build_c(src, scratch, &name, &["-O0", "-fsanitize=undefined,address"])?;
    let o = Command::new("timeout")
        .arg("60")
        .arg(&bin)
        .args(&args)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .current_dir(scratch)
        .output()
        .map_err(|e| e.to_string())?;
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    if err.contains("AddressSanitizer") || err.contains("runtime error:") {
        return Err(format!("sanitizer report: {}", err));
    }
    let (is, cs) = (String::from_utf8_lossy(&i.stdout).to_string(), String::from_utf8_lossy(&o.stdout).to_string());
    if i.status.code() != Some(0) || o.status.code() != Some(0) {
        return Err(format!("exit status: interp {:?} C {:?}\n{}\n{}", i.status.code(), o.status.code(), is, err));
    }
    if is != cs {
        return Err(format!("engines differ\n--- interp\n{}\n--- C\n{}", is, cs));
    }
    Ok(is)
}

/// `caiman-proto test FILE` (both engines): no failed unit, no error and no engine difference.
fn run_tests_file(file: &Path, scratch: &Path) -> Result<(), String> {
    let o = Command::new("timeout").arg("900").arg(BIN).arg("test").arg(file).current_dir(scratch).output().map_err(|e| e.to_string())?;
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let line = out.lines().rev().find(|l| l.starts_with("test result:")).unwrap_or("no `test result:` line").to_string();
    if o.status.code() != Some(0) || !line.contains("test result: ok.") || !line.contains(" 0 failed;") || !line.contains(" 0 errors;") || !line.contains(" 0 engine diffs;") || !line.contains("interp+c") {
        return Err(format!("`caiman-proto test` is not clean on both engines (exit {:?}): {}", o.status.code(), line));
    }
    Ok(())
}

#[test]
fn lane_301_apps_agree_and_match_expected() {
    let dir = root().join("examples/apps");
    let scratch = root().join("scratch/examples_apps");
    fs::create_dir_all(&scratch).expect("scratch");
    let mut apps: Vec<PathBuf> = fs::read_dir(&dir).expect("examples/apps/ exists").filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    apps.sort();
    assert!(apps.iter().any(|p| p.join("main.cm").is_file() && p.to_string_lossy().contains("fraud_detect")), "fraud_detect/main.cm is missing");
    let mut failures = Vec::new();
    let mut ran_tests_only = Vec::new();
    for app in &apps {
        let p = app.join("main.cm");
        let name = app.file_name().unwrap().to_string_lossy().to_string();
        if app.join("main.expected").is_file() {
            let expected = fs::read_to_string(app.join("main.expected")).unwrap_or_default();
            match run_both(&p, &scratch) {
                Ok(out) if out == expected => {}
                Ok(out) => failures.push(format!("{}: output differs from main.expected\n--- got\n{}--- expected\n{}", p.display(), out, expected)),
                Err(e) => failures.push(format!("{}: {}", p.display(), e)),
            }
            continue;
        }
        // No main.expected: the app is checked by its own `*_tests.cm` files, or it is an error.
        let mut tests: Vec<PathBuf> =
            fs::read_dir(app).expect("app dir").filter_map(|e| e.ok().map(|e| e.path())).filter(|f| f.file_name().map_or(false, |n| n.to_string_lossy().ends_with("_tests.cm"))).collect();
        tests.sort();
        if tests.is_empty() {
            failures.push(format!("{}: no main.expected and no *_tests.cm file, so nothing checks this app", app.display()));
            continue;
        }
        for t in &tests {
            if let Err(e) = run_tests_file(t, &scratch) {
                failures.push(format!("{}: {}", t.display(), e));
            }
        }
        ran_tests_only.push(name);
    }
    eprintln!("apps checked by their *_tests.cm files only: {:?}", ran_tests_only);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// `live` and `peak_live_bytes` of one stats record, and the program's stdout.
fn run_counted(bin: &Path, n: u32, scratch: &Path) -> (u64, u64, String) {
    let json = scratch.join(format!("stats_{}.json", n));
    let _ = fs::remove_file(&json);
    let o = Command::new(bin).arg(n.to_string()).env("CAIMAN_STATS_JSON", &json).current_dir(scratch).output().expect("run the C build");
    assert_eq!(o.status.code(), Some(0), "N={}: exit status {:?}", n, o.status.code());
    let text = fs::read_to_string(&json).expect("the stats record");
    let field = |key: &str| -> u64 {
        let rest = text.split(key).nth(1).unwrap_or_else(|| panic!("no {} in {}", key, text));
        rest.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("").parse().unwrap_or_else(|_| panic!("bad {} in {}", key, text))
    };
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    (field("\"live\":"), field("\"peak_live_bytes\":"), stdout)
}

/// Memory is a function of the table and channel sizes, not of the number of events (C via gcc -O2, counters of
/// runtime/rt_stats.h; the shape of leak_broker.rs). Also: the summary of the interpreter equals the C one at 100000.
#[test]
fn lane_301_fraud_detect_memory_is_flat() {
    let src = root().join("examples/apps/fraud_detect/main.cm");
    let scratch = root().join("scratch/examples_apps/memory");
    fs::create_dir_all(&scratch).expect("scratch");
    let bin = build_c(&src, &scratch, "fraud_detect_o2", &["-O2"]).expect("build");
    let (live_small, peak_small, _) = run_counted(&bin, 1000, &scratch);
    let (live_large, peak_large, out_large) = run_counted(&bin, 100000, &scratch);
    eprintln!("memory: N=1000 live {} peak {}; N=100000 live {} peak {}", live_small, peak_small, live_large, peak_large);
    assert!(live_large.abs_diff(live_small) <= 4, "live blocks grew: {} -> {}", live_small, live_large);
    assert!(peak_large <= peak_small + peak_small / 10 + 4096, "peak_live_bytes grew: {} -> {}", peak_small, peak_large);
    let i = Command::new("timeout").arg("120").arg(BIN).arg(&src).arg("100000").current_dir(&scratch).output().expect("interpreter");
    assert_eq!(i.status.code(), Some(0), "the interpreter did not finish N=100000 in 120 seconds");
    assert_eq!(String::from_utf8_lossy(&i.stdout), out_large, "interpreter and C differ at N=100000");
}

/// B-1233: `examples/apps/stream_recover` writes an audit segment before alerts and passes its rule-offset replay +
/// audit tests on both engines (`interp` and `c`).
#[test]
fn b1233_stream_recover_rules_replay_and_audit_both_engines() {
    let scratch = root().join("scratch/examples_apps_b1233");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).expect("scratch");
    let app = root().join("examples/apps/stream_recover/main.cm");
    // Demo run emits audit-000001.log entries before alerts in both interp (virtual) and C (on disk).
    let out = run_both(&app, &scratch).expect("stream_recover demo on both engines");
    let expected = fs::read_to_string(root().join("examples/apps/stream_recover/main.expected")).unwrap();
    assert_eq!(out, expected);
    assert!(scratch.join("stream_recover_demo/ref/audit-000001.log").is_file(), "expected audit-000001.log in ref state dir");
    // Run `caiman-proto test examples/apps/stream_recover/main.cm` on both engines.
    run_tests_file(&app, &scratch).expect("stream_recover tests on both engines");
    let _ = fs::remove_dir_all(&scratch);
}
