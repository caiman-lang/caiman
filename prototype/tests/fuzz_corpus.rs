//! Lane 026: regression corpus of the program fuzzer (tools/fuzz). Every program here was minimised from a program the
//! generator found; the file header says which seed and what the bug was.
//!
//! - `tests/fuzz_corpus/fixed/*.cm`: the AST interpreter, the MIR executor and the C backend (`-O0` under ASan and UBSan,
//!   `-O2` plain) must agree on stdout and exit status, with no sanitizer report.
//! - `tests/fuzz_corpus/open/*.cm`: bugs not fixed yet. The test asserts that they still disagree, so it fails when one is
//!   fixed (move the file to `fixed/`). Each file's header names its severity.
//! - `tests/fuzz_corpus/reject/*.cm`: programs the front end must reject (`// expect-reject: E....`), found by the
//!   mutation mode of the fuzzer; all engines must reject them.
//!
//! Generated files go to `scratch/fuzz_corpus/` at the repository root (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn programs_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().map_or(false, |x| x == "cm")).collect(),
        Err(_) => Vec::new(),
    };
    v.sort();
    v
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(cmd: &mut Command) -> Run {
    let o = cmd.output().expect("run");
    Run { code: o.status.code(), stdout: String::from_utf8_lossy(&o.stdout).to_string(), stderr: String::from_utf8_lossy(&o.stderr).to_string() }
}

fn without_notes(s: &str) -> String {
    s.lines().filter(|l| !l.starts_with("note:")).collect::<Vec<_>>().join("\n")
}

/// Compares every engine on one program; `Ok` when they agree, `Err(why)` otherwise.
fn compare(src: &Path, scratch: &Path) -> Result<(), String> {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let ast = run(Command::new(BIN).env("CAIMAN_TRACE", "on").arg(src));
    let mir = run(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--run-mir").arg(src));
    if (ast.code, &ast.stdout, without_notes(&ast.stderr)) != (mir.code, &mir.stdout, without_notes(&mir.stderr)) {
        return Err(format!("{}: the MIR executor differs from the interpreter", name));
    }
    let c_path = scratch.join(format!("{}.c", name));
    let emit = run(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c_path));
    if emit.code != Some(0) {
        return Err(format!("{}: --emit-c failed: {}", name, emit.stderr.trim()));
    }
    for (tag, args) in [("O0s", vec!["-O0", "-fsanitize=address,undefined"]), ("O2", vec!["-O2"])] {
        let bin = scratch.join(format!("{}_{}", name, tag));
        let cc = run(Command::new("gcc").args(&args).arg("-w").arg("-o").arg(&bin).arg(&c_path).arg("-lm"));
        if cc.code != Some(0) {
            return Err(format!("{}: gcc {} failed: {}", name, tag, cc.stderr.trim()));
        }
        let r = run(Command::new(&bin).env("CAIMAN_TRACE", "on").current_dir(scratch).env("ASAN_OPTIONS", "detect_leaks=1"));
        if r.stderr.contains("Sanitizer") || r.stderr.contains(".c:") && r.stderr.contains("runtime error:") {
            return Err(format!("{}: sanitizer report at {}: {}", name, tag, r.stderr.lines().next().unwrap_or("")));
        }
        if r.code != ast.code || r.stdout != ast.stdout {
            return Err(format!("{}: C {} differs from the interpreter (exit {:?} against {:?})", name, tag, r.code, ast.code));
        }
    }
    Ok(())
}

fn check_all(dir: &str, scratch_name: &str) -> Vec<(PathBuf, Result<(), String>)> {
    let scratch = manifest_dir().join("../scratch").join(scratch_name);
    fs::create_dir_all(&scratch).expect("scratch");
    let files = programs_in(&manifest_dir().join("tests/fuzz_corpus").join(dir));
    std::thread::scope(|s| {
        let handles: Vec<_> = files.iter().map(|f| (f.clone(), s.spawn(|| compare(f, &scratch)))).collect();
        handles.into_iter().map(|(f, h)| (f, h.join().expect("thread"))).collect()
    })
}

#[test]
fn fixed_fuzz_findings_stay_fixed() {
    let results = check_all("fixed", "fuzz_corpus_fixed");
    let bad: Vec<String> = results.iter().filter_map(|(_, r)| r.as_ref().err().cloned()).collect();
    assert!(bad.is_empty(), "regressions:\n{}", bad.join("\n"));
    assert!(!results.is_empty(), "the fixed corpus is empty");
}

#[test]
fn open_fuzz_findings_still_disagree() {
    let results = check_all("open", "fuzz_corpus_open");
    let fixed: Vec<String> = results.iter().filter(|(_, r)| r.is_ok()).map(|(f, _)| f.display().to_string()).collect();
    assert!(fixed.is_empty(), "these open findings now agree; move them to fixed/: {:?}", fixed);
}

#[test]
fn rejected_mutants_are_rejected_by_every_engine() {
    let files = programs_in(&manifest_dir().join("tests/fuzz_corpus/reject"));
    for f in &files {
        let text = fs::read_to_string(f).expect("read");
        let code = text.lines().find_map(|l| l.strip_prefix("// expect-reject: ")).expect("an expect-reject header").trim().to_string();
        for args in [vec![], vec!["--run-mir"]] {
            let r = run(Command::new(BIN).env("CAIMAN_TRACE", "on").args(&args).arg(f));
            assert_eq!(r.code, Some(1), "{} {:?}: {}", f.display(), args, r.stderr);
            assert!(r.stderr.contains(&format!("error[{}]", code)), "{} {:?}: wanted {}, got {}", f.display(), args, code, r.stderr);
        }
    }
}
