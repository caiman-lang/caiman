//! Lane 139: the CAIMAN_MIR_OPT switch (K4) and the static check counts of `--mir-stats` on the benchmark kernels (C3).
//! The checks themselves are tested in `src/mir_check_tests.rs`; the corpus differential is `tests/mir_diff.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().expect("repo root")
}

fn run(args: &[&str], opt: Option<&str>) -> (i32, String, String) {
    let mut c = Command::new(BIN);
    c.args(args).env_remove("CAIMAN_MIR_OPT");
    if let Some(v) = opt {
        c.env("CAIMAN_MIR_OPT", v);
    }
    let o = c.output().expect("run caiman-proto");
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

fn field(line: &str, key: &str) -> usize {
    line.split_whitespace().find_map(|w| w.strip_prefix(&format!("{}=", key))).unwrap_or_else(|| panic!("no {} in {}", key, line)).parse().expect("a number")
}

#[test]
fn the_switch_is_off_unset_and_at_zero_on_at_one_and_an_error_otherwise() {
    let f = root().join("prototype/examples/producer_consumer.cm");
    let f = f.to_str().expect("utf-8 path");
    for v in [None, Some("0"), Some("1")] {
        let (rc, _, err) = run(&["--run-mir", f], v);
        assert_eq!(rc, 0, "CAIMAN_MIR_OPT={:?}: {}", v, err);
    }
    for v in ["2", "", "true", "on", "-1"] {
        let (rc, _, err) = run(&["--run-mir", f], Some(v));
        assert_eq!(rc, 2, "CAIMAN_MIR_OPT={:?} must be an error", v);
        assert!(err.contains("CAIMAN_MIR_OPT must be 0 or 1"), "{}", err);
    }
}

#[test]
fn mir_stats_reports_the_static_checks_removed_per_kind() {
    let dir = root().join("scratch");
    std::fs::create_dir_all(&dir).expect("scratch");
    let f = dir.join("mir_checks_for_loop.cm");
    std::fs::write(
        &f,
        "pub fn main() {\n var buf = bytes_new(8);\n var s = 0;\n for i in 0..bytes_len(buf) {\n bytes_set(buf, i, 7);\n s = s + widen(bytes_get(buf, i));\n }\n print(s)\n}\n",
    )
    .expect("write");
    let f = f.to_str().expect("utf-8 path");
    let (rc, off, _) = run(&["--mir-stats", f], None);
    assert_eq!(rc, 0);
    assert_eq!((field(&off, "checks_bounds"), field(&off, "removed_bounds"), field(&off, "removed_overflow")), (2, 0, 0), "off: nothing is removed");
    let (rc, on, _) = run(&["--mir-stats", f], Some("1"));
    assert_eq!(rc, 0);
    assert_eq!(field(&on, "checks_bounds"), 2);
    assert_eq!(field(&on, "removed_bounds"), 2, "the for-loop bounds checks go");
    assert!(field(&on, "removed_overflow") >= 1, "the for#idx + 1 overflow check goes: {}", on);
    let _ = std::fs::remove_file(f);
}

#[test]
fn every_kernel_loses_at_least_one_static_check_at_level_one() {
    for k in ["k1/kernel.cm", "k2/kernel.cm", "k4/kernel_a.cm"] {
        let f = root().join("bench/kernels").join(k);
        let f = f.to_str().expect("utf-8 path");
        let (rc, off, _) = run(&["--mir-stats", f], Some("0"));
        assert_eq!(rc, 0);
        let (rc, on, _) = run(&["--mir-stats", f], Some("1"));
        assert_eq!(rc, 0);
        let (before, removed) = (field(&off, "checks_bounds") + field(&off, "checks_overflow"), field(&on, "removed_bounds") + field(&on, "removed_overflow"));
        assert!(before > 0 && removed >= 1, "{}: {} checks, {} removed", k, before, removed);
        assert_eq!((field(&off, "removed_bounds"), field(&off, "removed_overflow")), (0, 0), "{}", k);
    }
}
