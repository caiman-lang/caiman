//! Lane 360 (B-1056, B-1122, DECISIONS 117.360): the 16 gap probes of tools/caiman/gaps run in the gate. The rule lives in
//! tools/caiman/test_gaps.py (one source); this file runs it with the test binary, checks the count of probes, and runs
//! the script on seeded probe directories to show that a probe whose expectation fails is reported, that a
//! `// pending: lane NNN` header excuses a probe only while lanes/done/NNN-HANDOFF.md is absent, and that a malformed
//! header fails.

use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Runs tools/caiman/test_gaps.py with the test binary; `dirs` is Some((GAPS_DIR, GAPS_DONE_DIR)) for a seeded run.
fn run_gaps(dirs: Option<(&Path, &Path)>) -> (bool, String) {
    let mut cmd = Command::new("python3");
    cmd.arg(repo().join("tools/caiman/test_gaps.py")).current_dir(repo()).env("CAIMAN_PROTO", BIN);
    if let Some((gaps, done)) = dirs {
        cmd.env("GAPS_DIR", gaps).env("GAPS_DONE_DIR", done);
    }
    let o = common::output_within(&mut cmd, common::scaled(120), "python3 tools/caiman/test_gaps.py").expect("test_gaps.py ends in time");
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

/// A seeded scratch directory (git-ignored scratch/gap_probes/...) that is removed when the test ends.
struct Seed(PathBuf);

impl Drop for Seed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A scratch directory with `probes` (file name, text) in gaps/ and `done` handoff file names in done/.
fn seeded(tag: &str, probes: &[(&str, &str)], done: &[&str]) -> (Seed, PathBuf, PathBuf) {
    let root = repo().join("scratch/gap_probes").join(format!("{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (gaps, dn) = (root.join("gaps"), root.join("done"));
    std::fs::create_dir_all(&gaps).unwrap();
    std::fs::create_dir_all(&dn).unwrap();
    for (name, text) in probes {
        std::fs::write(gaps.join(name), text).unwrap();
    }
    for d in done {
        std::fs::write(dn.join(d), "handoff\n").unwrap();
    }
    (Seed(root), gaps, dn)
}

const SHOWS: &str = "// expect: run: hello\npub fn main() {\n    print(\"hello\");\n}\n";
const NOT_SHOWN: &str = "// expect: compile error: E9999\npub fn main() {\n    print(\"hello\");\n}\n";

/// The real table: all 16 probes show what they say, and the count is 16 (a deleted probe fails here).
#[test]
fn the_16_gap_probes_show_what_they_say() {
    let (ok, out) = run_gaps(None);
    assert!(ok, "tools/caiman/test_gaps.py failed:\n{}", out);
    assert!(out.contains("16 gap programs, 0 no longer show their gap"), "{}", out);
    // B-1500: g05's `// expect: run:` only reads stdout; pin that `eprint` writes to stderr as well.
    let g05 = repo().join("tools/caiman/gaps/g05_no_stderr.cm");
    let g05_out = Command::new(BIN).arg(&g05).current_dir(repo()).output().unwrap();
    assert!(g05_out.status.success(), "g05 failed: {}", String::from_utf8_lossy(&g05_out.stderr));
    let stdout = String::from_utf8_lossy(&g05_out.stdout);
    let stderr = String::from_utf8_lossy(&g05_out.stderr);
    assert!(stdout.contains("after eprint") && !stdout.contains("usage: backlog list"), "g05 stdout={stdout:?}");
    assert!(stderr.contains("usage: backlog list"), "g05 stderr={stderr:?}");
}

#[test]
fn a_probe_whose_expectation_fails_is_reported() {
    let (_seed, gaps, done) = seeded("fails", &[("g90_a.cm", SHOWS), ("g91_b.cm", NOT_SHOWN)], &[]);
    let (ok, out) = run_gaps(Some((&gaps, &done)));
    assert!(!ok, "{}", out);
    assert!(out.contains("FAIL g91_b.cm") && !out.contains("FAIL g90_a.cm"), "{}", out);
    assert!(out.contains("2 gap programs, 1 no longer show their gap"), "{}", out);
}

#[test]
fn a_pending_probe_is_excused_until_the_lane_handoff_exists() {
    let pending = format!("// pending: lane 976\n{}", NOT_SHOWN);
    let (_seed, gaps, done) = seeded("pending_open", &[("g92_p.cm", &pending)], &[]);
    let (ok, out) = run_gaps(Some((&gaps, &done)));
    assert!(ok, "a pending probe whose lane is not done is excused:\n{}", out);
    assert!(out.contains("PENDING g92 (lane 976): no longer shows its gap"), "{}", out);
    let shows = format!("// pending: lane 976\n{}", SHOWS);
    let (_seed, gaps, done) = seeded("pending_shows", &[("g92_p.cm", &shows)], &[]);
    let (ok, out) = run_gaps(Some((&gaps, &done)));
    assert!(ok && out.contains("PENDING g92 (lane 976): shows its gap"), "{}", out);
    let (_seed, gaps, done) = seeded("pending_done", &[("g92_p.cm", &pending)], &["976-HANDOFF.md"]);
    let (ok, out) = run_gaps(Some((&gaps, &done)));
    assert!(!ok && out.contains("FAIL g92_p.cm"), "once lanes/done/976-HANDOFF.md exists the header excuses nothing:\n{}", out);
}

#[test]
fn a_malformed_or_repeated_pending_header_fails() {
    for (tag, header) in [
        ("two_digits", "// pending: lane 76\n"),
        ("no_lane", "// pending: soon\n"),
        ("no_space", "// pending:lane 076\n"),
        ("empty", "// pending:\n"),
        ("twice", "// pending: lane 976\n// pending: lane 977\n"),
    ] {
        for base in [NOT_SHOWN, SHOWS] {
            let text = format!("{}{}", header, base);
            let (_seed, gaps, done) = seeded(tag, &[("g93_m.cm", &text)], &[]);
            let (ok, out) = run_gaps(Some((&gaps, &done)));
            assert!(!ok && out.contains("FAIL g93_m.cm") && out.contains("pending"), "{}: {}", tag, out);
        }
    }
}

#[test]
fn a_probe_without_an_expect_line_fails() {
    let (_seed, gaps, done) = seeded("no_expect", &[("g94_n.cm", "pub fn main() {}\n")], &[]);
    let (ok, out) = run_gaps(Some((&gaps, &done)));
    assert!(!ok && out.contains("no `// expect:` line"), "{}", out);
}
