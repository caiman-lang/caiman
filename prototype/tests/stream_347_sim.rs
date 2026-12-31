//! Lane 347 (B-987 second part), check C2 at its full size: recovery equality by simulation (DECISIONS 117.68, as 117.54).
//!
//! The unit file `tests/testing/std/streamstore_347_sim.cm` holds the whole simulation but runs small defaults (the event
//! count `N_EVENTS`, the cases per test `CASES` and the input of the conflict test `N_CONFLICT`), because the runner steps
//! of the gate run every runner unit on the debug binary inside one step limit, and the full C2 (a generated input of 3,000
//! events, 200 seeded cases of crash event, snapshot interval and tear mode, on both engines) takes minutes on the release
//! binary and far longer on the debug one. This test writes a copy of the unit file with the full C2 values into a
//! directory of its own, runs it with `caiman-proto test <copy> --engine both` split with `--shard I/N` over N parallel
//! child processes (N is the available parallelism, at most 8), and requires every shard to end `test result: ok` with 0
//! failed, 0 errors and 0 engine diffs, and the passed units summed over the shards to equal the unit count of the file.
//!
//! Only the three `static` sizes change in the copy, and the `/tmp/ss347_` and `/tmp/ss558_` prefixes of the paths the C side writes become
//! prefixes inside the test's own directory (so two checkouts, or this test and the runner step, never share a path; the
//! units already have a path each, so the shards never share one either). The copy lives under `scratch/` at the
//! repository root because an import is resolved by walking up from the importing file to the repository's `std/`. The
//! shard of a unit is a hash of its `file:line` key, so the children run with the copy's directory as the working directory
//! and a relative file name: the split is the same on every run. The directory is removed when the test passes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// The unit file and the name of its copy (the name is also the key prefix the shard hash sees).
const UNIT: &str = "tests/testing/std/streamstore_347_sim.cm";
const COPY: &str = "streamstore_347_sim.cm";

/// The full C2 values of lane 347: 3,000 events, 25 cases in each of the 8 tests (200 cases), 3,000 events in the conflict test.
const FULL: [(&str, u64); 3] = [("N_EVENTS", 3000), ("CASES", 25), ("N_CONFLICT", 3000)];
const FULL_CASES: u64 = 200;

/// The limit of one child. The gate's step limit is 3,600 s; the children run side by side, so one limit bounds the wall time.
const CHILD_LIMIT: Duration = Duration::from_secs(3000);

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The text of `src` with `static NAME: Int = <old>;` replaced by `static NAME: Int = <value>;` (a trailing comment stays).
fn set_static(src: &str, name: &str, value: u64) -> String {
    let head = format!("static {}: Int = ", name);
    assert_eq!(src.matches(&head).count(), 1, "the unit file must declare `{}` exactly once", head);
    let at = src.find(&head).unwrap() + head.len();
    let end = at + src[at..].find(';').expect("the declaration ends with a semicolon");
    assert!(src[at..end].trim().parse::<u64>().is_ok(), "`{}` must be a plain number in the unit file", head);
    format!("{}{}{}", &src[..at], value, &src[end..])
}

/// The full-size copy of the unit file: the three sizes replaced, the paths moved into `dir`.
fn full_text(src: &str, dir: &Path) -> String {
    let mut t = src.to_string();
    for (name, v) in FULL {
        t = set_static(&t, name, v);
    }
    for prefix in ["/tmp/ss347_", "/tmp/ss558_"] {
        assert!(t.contains(prefix), "the unit file writes its C-side files under {}", prefix);
        let stem = prefix.strip_prefix("/tmp/").unwrap();
        t = t.replace(prefix, &format!("{}/{}", dir.display(), stem));
    }
    t
}

/// The number of units the copy holds, as `caiman-proto test --list` counts them.
fn unit_count(dir: &Path) -> usize {
    let o = common::output_within(Command::new(BIN).current_dir(dir).args(["test", COPY, "--list"]), Duration::from_secs(600), "--list")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(o.status.success(), "--list failed: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with("test ")).count()
}

/// The units passed, from the summary line of one shard; panics unless the shard ended well on both engines.
fn passed_in(shard: usize, n: usize, out: &std::process::Output) -> usize {
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    let line = so.lines().rev().find(|l| l.starts_with("test result:")).unwrap_or_else(|| panic!("shard {}/{} printed no summary\n{}{}", shard, n, so, se));
    assert!(out.status.success(), "shard {}/{} failed (exit {:?})\n{}{}", shard, n, out.status.code(), so, se);
    assert!(line.starts_with("test result: ok. "), "shard {}/{}: {}\n{}", shard, n, line, so);
    for must in ["; 0 failed;", "; 0 errors;", "; 0 engine diffs;", "engines interp+c"] {
        assert!(line.contains(must), "shard {}/{}: the summary lacks `{}`: {}\n{}", shard, n, must, line, so);
    }
    let rest = &line["test result: ok. ".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    assert!(rest[digits.len()..].starts_with(" passed;"), "shard {}/{}: cannot read the passed count: {}", shard, n, line);
    digits.parse().unwrap()
}

#[test]
fn recovery_equality_by_simulation_at_the_full_c2_size_on_both_engines() {
    let src = fs::read_to_string(root().join("prototype").join(UNIT)).expect("read the unit file");
    // C2 is 8 tests of 25 cases: the file must still have the 8 case tests the full sizes are made for.
    let case_tests = src.lines().filter(|l| l.starts_with("test \"200 seeded crash cases, cases ")).count() as u64;
    assert_eq!(case_tests * FULL[1].1, FULL_CASES, "{} case tests of {} cases are not the 200 cases of C2", case_tests, FULL[1].1);

    let dir = root().join("scratch").join(format!("stream_347_sim_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the scratch directory");
    let dir = fs::canonicalize(&dir).expect("canonical scratch directory");
    fs::write(dir.join(COPY), full_text(&src, &dir)).expect("write the full-size copy");

    let units = unit_count(&dir);
    assert!(units >= 16, "the copy holds {} units", units);
    let n = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
    let results: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = (1..=n)
            .map(|i| {
                let dir = dir.clone();
                s.spawn(move || {
                    let shard = format!("{}/{}", i, n);
                    common::output_within(
                        Command::new(BIN).current_dir(&dir).args(["test", COPY, "--engine", "both", "--timeout-ms", "3000000", "--shard", &shard]),
                        CHILD_LIMIT,
                        &format!("shard {}", shard),
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("shard thread")).collect()
    });
    let mut passed = 0;
    for (i, r) in results.iter().enumerate() {
        let out = r.as_ref().unwrap_or_else(|e| panic!("{e}"));
        passed += passed_in(i + 1, n, out);
    }
    assert_eq!(passed, units, "the {} shards passed {} units; the file has {}", n, passed, units);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_unit_file_declares_its_sizes_and_the_full_copy_changes_only_those() {
    let src = fs::read_to_string(root().join("prototype").join(UNIT)).expect("read the unit file");
    let dir = Path::new("/x");
    let full = full_text(&src, dir);
    let (a, b): (Vec<&str>, Vec<&str>) = (src.lines().collect(), full.lines().collect());
    assert_eq!(a.len(), b.len(), "the copy has as many lines as the file (the units keep their lines)");
    let changed: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    let sizes = changed.iter().filter(|&&i| a[i].starts_with("static ")).count();
    assert_eq!(sizes, FULL.len(), "three size declarations change");
    for &i in &changed {
        if a[i].starts_with("static ") {
            continue;
        }
        // every other changed line differs only by the path prefixes
        let expected = a[i]
            .replace("/tmp/ss347_", "/x/ss347_")
            .replace("/tmp/ss558_", "/x/ss558_");
        assert_eq!(expected, b[i], "line {} changed in more than the path prefix", i + 1);
    }
}
