//! Lane 016: the programs in `examples/*.cm` (repository root) run in the interpreter and in the C backend (gcc -O0
//! with ASan and UBSan); the two must print the same, exit 0, and the program output (raw lines and `print` lines,
//! without the scheduler trace) must equal `examples/<name>.expected`. Generated files go to `scratch/examples_std/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Program output only: `print` lines lose their trace prefix, other trace lines are dropped.
fn program_output(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("step ") {
            if let Some(i) = rest.find(" prints: ") {
                out.push_str(&rest[i + " prints: ".len()..]);
                out.push('\n');
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn run_both(src: &Path, scratch: &Path) -> Result<String, String> {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let i = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(src).current_dir(scratch).output().map_err(|e| e.to_string())?;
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
    let o = Command::new("timeout").env("CAIMAN_TRACE", "on")
        .arg("60")
        .arg(&bin)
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
    Ok(program_output(&is))
}

#[test]
fn lane_016_examples_agree_and_match_expected() {
    let dir = root().join("examples");
    let scratch = root().join("scratch/examples_std");
    fs::create_dir_all(&scratch).expect("scratch");
    let mut progs: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("examples/ exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map_or(false, |x| x == "cm"))
        .collect();
    progs.sort();
    assert!(progs.len() >= 3, "expected at least 3 examples, found {}", progs.len());
    let mut failures = Vec::new();
    for p in &progs {
        let expected = fs::read_to_string(p.with_extension("expected")).unwrap_or_default();
        match run_both(p, &scratch) {
            Ok(out) if out == expected => {}
            Ok(out) => failures.push(format!("{}: output differs from .expected\n--- got\n{}--- expected\n{}", p.display(), out, expected)),
            Err(e) => failures.push(format!("{}: {}", p.display(), e)),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
