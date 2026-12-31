//! Lane 119 (Task E): the fixtures of `caiman-proto fix --modes` in tests/fix_modes. Each `NN_<what>.cm.in` is an
//! old-spelling program that compiles and runs today, except fixture 15, which must fail to compile. `NN_<what>.cm.want`
//! is the file the tool must write for it. Fixture 14 has no `.want`: it needs no edit, so the tool writes no file.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// The fixture directory: `prototype/tests/fix_modes`.
fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fix_modes")
}

/// The repository root (the worktree), where `git status` runs.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The file name of a path.
fn file_name(p: &Path) -> String {
    p.file_name().expect("file name").to_string_lossy().to_string()
}

/// Every `NN_<what>.cm.in` input, sorted by name.
fn inputs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(fixture_dir())
        .expect("fixture directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| file_name(p).ends_with(".cm.in"))
        .collect();
    v.sort();
    v
}

/// The fixture's name without `.cm.in`, for example `03_borrow_counted`.
fn stem(input: &Path) -> String {
    file_name(input).trim_end_matches(".cm.in").to_string()
}

/// The expected rewrite of an input (`NN_<what>.cm.want`), when the fixture has one.
fn want_of(input: &Path) -> Option<PathBuf> {
    let want = input.with_file_name(format!("{}.cm.want", stem(input)));
    want.exists().then_some(want)
}

/// The file name of the input whose name starts with `nn` (for example `03_`).
fn fixture(nn: &str) -> String {
    inputs().iter().map(|p| file_name(p)).find(|n| n.starts_with(nn)).unwrap_or_else(|| panic!("no fixture {nn}"))
}

/// What a child process printed and how it ended.
struct Run {
    stdout: Vec<u8>,
    stderr: String,
    code: Option<i32>,
}

/// Run `caiman-proto fix --modes <args>` with `dir` as the current directory.
fn fix(dir: &Path, args: &[&str]) -> Run {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(dir).arg("fix").arg("--modes").args(args);
    let out = common::output_within(&mut cmd, common::scaled(120), "caiman-proto fix --modes").unwrap_or_else(|m| panic!("{m}"));
    Run { stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).to_string(), code: out.status.code() }
}

/// Run the interpreter on one program.
fn interp(src: &Path) -> Run {
    let what = format!("{}: the interpreter", file_name(src));
    let out = common::output_within(Command::new(BIN).arg(src), common::scaled(120), &what).unwrap_or_else(|m| panic!("{m}"));
    Run { stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).to_string(), code: out.status.code() }
}

/// The name and bytes of every file in `dir`.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .expect("fixture directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .map(|p| (file_name(&p), fs::read(&p).expect("readable file")))
        .collect()
}

/// `git status --porcelain` for the fixture directory, run from the repository root.
fn git_status() -> String {
    let out = Command::new("git")
        .current_dir(repo_root())
        .args(["status", "--porcelain", "--", "prototype/tests/fix_modes"])
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git status failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The first line where `actual` differs from `expected`, in unified-diff style (`-` expected, `+` actual).
fn first_difference(expected: &[u8], actual: &[u8]) -> String {
    let e = String::from_utf8_lossy(expected).to_string();
    let a = String::from_utf8_lossy(actual).to_string();
    let (el, al): (Vec<&str>, Vec<&str>) = (e.lines().collect(), a.lines().collect());
    for i in 0..el.len().max(al.len()) {
        if el.get(i) != al.get(i) {
            let x = el.get(i).copied().unwrap_or("<end of file>");
            let y = al.get(i).copied().unwrap_or("<end of file>");
            return format!("@@ line {} @@\n-{x}\n+{y}", i + 1);
        }
    }
    format!("same lines, different bytes (final newline or line endings): expected {} bytes, actual {}", expected.len(), actual.len())
}

/// The first `error[E....]` line of a diagnostic, as its code and its line (the `at line N` at the end of the line).
fn first_error(stderr: &str) -> Option<(String, u32)> {
    let line = stderr.lines().find(|l| l.starts_with("error[E"))?;
    let code = line.strip_prefix("error[")?.split(']').next()?.to_string();
    let (_, rest) = line.rsplit_once("at line ")?;
    Some((code, rest.trim().parse::<u32>().ok()?))
}

/// Each input is rewritten to its `.want` byte for byte; a fixture without a `.want` writes no file.
#[test]
fn rewrites_match_the_expected_files() {
    let dir = fixture_dir();
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fix_modes_rewrites");
    let _ = fs::remove_dir_all(&root);
    let mut failures = Vec::new();
    for input in inputs() {
        let name = file_name(&input);
        let out = root.join(stem(&input));
        fs::create_dir_all(&out).expect("create a fresh output directory");
        let out_s = out.to_string_lossy().to_string();
        let run = fix(&dir, &["--pass4", "--write-to", out_s.as_str(), name.as_str()]);
        match want_of(&input) {
            Some(want) => {
                let expected = fs::read(&want).expect("readable .want");
                match fs::read(out.join(&name)) {
                    Ok(actual) if actual == expected => {}
                    Ok(actual) => failures.push(format!("{name}: differs from {}\n{}", file_name(&want), first_difference(&expected, &actual))),
                    Err(_) => failures.push(format!("{name}: no file written (exit {:?})\n{}", run.code, run.stderr.trim_end())),
                }
            }
            None => {
                let wrote = fs::read_dir(&out).map(|d| d.count()).unwrap_or(0);
                if wrote > 0 {
                    failures.push(format!("{name}: has no .want, but the tool wrote {wrote} file(s)"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} fixture(s) do not match:\n{}", failures.len(), failures.join("\n"));
}

/// A dry run (no `--write-to`) writes nothing: the files and their bytes are unchanged, and `git status` shows no new
/// or changed file in the fixture directory beyond the ones it listed before the run.
#[test]
fn dry_run_writes_nothing() {
    let dir = fixture_dir();
    let before = snapshot(&dir);
    let status_before = git_status();
    // The directory walk the task names, then the inputs by name (a walk takes only `.cm` files, not `.cm.in`).
    let walk = fix(&dir, &["--pass4", "."]);
    let names: Vec<String> = inputs().iter().map(|p| file_name(p)).collect();
    let mut args: Vec<&str> = vec!["--pass4"];
    args.extend(names.iter().map(String::as_str));
    let listed = fix(&dir, &args);
    for (what, run) in [("walk of .", &walk), ("listed inputs", &listed)] {
        assert!(String::from_utf8_lossy(&run.stdout).contains("summary:"), "the dry run ({what}) printed no summary: {}", run.stderr);
    }
    assert_eq!(snapshot(&dir), before, "a dry run changed a file in {}", dir.display());
    let status_after = git_status();
    println!("git status --porcelain -- prototype/tests/fix_modes:\n{status_after}");
    for line in status_after.lines() {
        assert!(status_before.lines().any(|b| b == line), "the dry run changed git status: {line}\nbefore:\n{status_before}");
    }
}

/// The report of a dry run over all inputs lists the review items and the pass-4 candidate of the named fixtures.
#[test]
fn report_lists_review_items() {
    let dir = fixture_dir();
    let names: Vec<String> = inputs().iter().map(|p| file_name(p)).collect();
    let mut args: Vec<&str> = vec!["--pass4"];
    args.extend(names.iter().map(String::as_str));
    let run = fix(&dir, &args);
    let report = String::from_utf8_lossy(&run.stdout).to_string();
    // (line prefix, item kind, text the line must contain, fixture)
    let expected: Vec<(&str, &str, &str, String)> = vec![
        ("review ", "counted-borrow", "`c` of `fd_of`", fixture("03_")),
        ("review ", "counted-borrow", "", fixture("07_")),
        ("review ", "type-change", "", fixture("16_")),
        ("pass4 ", "", "", fixture("12_")),
        ("pass4 ", "", "own d of copy", fixture("17_")),
        ("pass4 ", "", "own s of take", fixture("18_")),
    ];
    let missing: Vec<String> = expected
        .iter()
        .filter(|(prefix, kind, text, f)| !report.lines().any(|l| l.starts_with(prefix) && l.contains(f.as_str()) && l.contains(kind) && l.contains(text)))
        .map(|(prefix, kind, text, f)| format!("{prefix}{kind} {text} {f}"))
        .collect();
    assert!(missing.is_empty(), "the report has no line for:\n{}\n--- report:\n{report}", missing.join("\n"));
    // Lane 322 (PM-3): a bare type parameter and a `unique dyn` parameter read or are types, so fixtures 09, 11, 17, 18, 19, 20,
    // 21 and 22 have no review line at all.
    let spurious: Vec<&str> = report
        .lines()
        .filter(|l| l.starts_with("review ") && ["09_", "11_", "17_", "18_", "19_", "20_", "21_", "22_"].iter().any(|n| l.contains(&fixture(n))))
        .collect();
    assert!(spurious.is_empty(), "unexpected review lines:\n{}", spurious.join("\n"));
}

/// Each input and its rewrite run alike: the same stdout and exit code. Fixture 15 fails in both with the same E-code,
/// and the rewrite's error is one line further down.
#[test]
fn inputs_and_rewrites_run_alike() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fix_modes_run_alike");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create the scratch directory");
    let mut failures = Vec::new();
    for input in inputs() {
        let Some(want) = want_of(&input) else { continue };
        let nn = stem(&input);
        let old = root.join(format!("{nn}_old.cm"));
        let new = root.join(format!("{nn}_new.cm"));
        fs::copy(&input, &old).expect("copy the input");
        fs::copy(&want, &new).expect("copy the rewrite");
        let (a, b) = (interp(&old), interp(&new));
        if nn.starts_with("15_") {
            match (first_error(&a.stderr), first_error(&b.stderr)) {
                (Some((ca, la)), Some((cb, lb))) if ca == cb && lb == la + 1 && a.code == Some(1) && b.code == Some(1) => {}
                (x, y) => failures.push(format!("{nn}: input error {x:?} (exit {:?}), rewrite error {y:?} (exit {:?})", a.code, b.code)),
            }
        } else if a.stdout != b.stdout || a.code != b.code || a.code != Some(0) {
            failures.push(format!(
                "{nn}: exit {:?} and {:?}\n--- input stdout:\n{}\n--- rewrite stdout:\n{}",
                a.code,
                b.code,
                String::from_utf8_lossy(&a.stdout),
                String::from_utf8_lossy(&b.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{} fixture pair(s) do not run alike:\n{}", failures.len(), failures.join("\n"));
}
