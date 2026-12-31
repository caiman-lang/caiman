//! Lane 305 (B-970) check C3, C engine only (the interpreter has no counters): a table that grows through the D1 pattern
//! (`m = hk_grown(m, hk_next_cap(m, limit))` after a put that answered false) holds memory in proportion to its size,
//! and a table with a limit holds the same memory however many keys arrive.
//!
//! Each program is emitted as C, built with `gcc -O0 -fsanitize=undefined,address -Wall -Werror` and run with
//! `CAIMAN_STATS_JSON` set and `ASAN_OPTIONS=detect_leaks=1`; the run must print no sanitizer report. Checks:
//!  - 100,000 distinct keys from capacity 4, no limit in reach, for `hk_` (key width 8), `hk_` (key width 0, Bytes keys of
//!    8 bytes) and `mi_`: `peak_live_bytes` is at most 2 times the byte length of the final table plus 65,536 (the old and
//!    the new table live together during a regrow, so about 1.5 times is expected).
//!  - limit 1,000, then 5,000 and 50,000 keys: the two `peak_live_bytes` differ by at most 4,096.
//! No time is measured. Generated files go to `scratch/map_grow_305/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/map_grow_305");
    fs::create_dir_all(&dir).expect("create scratch/map_grow_305");
    dir
}

/// A program that inserts `n` distinct keys from capacity 4 under `limit` and prints: table byte length, entries,
/// capacity, regrows.
fn program(kind: &str, n: u64, limit: u64) -> String {
    let (new, put, grown, next, cap, len, key) = match kind {
        "hk8" => ("hk_new(4, 8)", "hk_put", "hk_grown", "hk_next_cap", "hk_capacity", "hk_len", "let k: Int = i * 7919 + 13;"),
        "hkv" => (
            "hk_new(4, 0)",
            "hk_put",
            "hk_grown",
            "hk_next_cap",
            "hk_capacity",
            "hk_len",
            "var k = bytes_with_cap(8); bytes_push_be(k, 8, i * 7919 + 13);",
        ),
        "mi" => ("mi_new(4)", "mi_put", "mi_grown", "mi_next_cap", "mi_capacity", "mi_len", "let k: Int = i * 7919 + 13;"),
        _ => panic!("unknown kind {kind}"),
    };
    format!(
        "import std.io;\nimport std.data;\n\npub fn main() {{\n    let n = {n};\n    let limit = {limit};\n    var m = {new};\n    var regrows = 0;\n    \
         var i = 0;\n    while i < n {{\n        {key}\n        if !{put}(m, k, i) {{\n            if {cap}(m) < limit {{\n                \
         m = {grown}(m, {next}(m, limit));\n                regrows = regrows + 1;\n                discard {put}(m, k, i);\n            }}\n        \
         }}\n        i = i + 1;\n    }}\n    print(bytes_len(m));\n    print({len}(m));\n    print({cap}(m));\n    print(regrows);\n}}\n"
    )
}

/// What a run answers: the four printed numbers and `peak_live_bytes`.
struct Run {
    table_bytes: u64,
    entries: u64,
    capacity: u64,
    regrows: u64,
    peak: u64,
}

fn run(name: &str, text: &str) -> Run {
    let dir = scratch();
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, text).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let json = dir.join(format!("{name}.json"));
    let _ = fs::remove_file(&json);
    let out = Command::new("timeout")
        .arg("300")
        .arg(&bin)
        .env("CAIMAN_TRACE", "on")
        .env("CAIMAN_STATS_JSON", &json)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run the program");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("runtime error:"), "{name}: sanitizer report: {err}");
    assert!(out.status.success(), "{name}: the program failed ({:?}): {err}", out.status.code());
    let nums: Vec<u64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("step ").and_then(|r| r.split(" prints: ").nth(1)).map(|v| v.trim().to_string()))
        .map(|v| v.parse().expect("a printed number"))
        .collect();
    assert_eq!(nums.len(), 4, "{name}: four printed numbers expected, got {nums:?}");
    Run { table_bytes: nums[0], entries: nums[1], capacity: nums[2], regrows: nums[3], peak: peak_of(&json) }
}

fn peak_of(json: &Path) -> u64 {
    let text = fs::read_to_string(json).expect("the stats record");
    let rest = text.split("\"peak_live_bytes\":").nth(1).expect("peak_live_bytes in the record");
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().expect("a number")
}

fn growth(kind: &str) {
    let r = run(&format!("grow_{kind}"), &program(kind, 100_000, 100_000_000));
    eprintln!(
        "{kind}: entries={} capacity={} regrows={} table_bytes={} peak_live_bytes={} ratio={:.3}",
        r.entries,
        r.capacity,
        r.regrows,
        r.table_bytes,
        r.peak,
        r.peak as f64 / r.table_bytes as f64
    );
    assert_eq!(r.entries, 100_000);
    // 4 * 2^15 = 131072 is the smallest power of two times 4 at or above 100,000: 15 regrows
    assert_eq!((r.capacity, r.regrows), (131_072, 15));
    assert!(r.peak <= 2 * r.table_bytes + 65_536, "{kind}: peak {} above 2 * {} + 65536", r.peak, r.table_bytes);
}

#[test]
fn hk_fixed_width_growth_holds_memory_in_proportion() {
    growth("hk8");
}

#[test]
fn hk_variable_width_growth_holds_memory_in_proportion() {
    growth("hkv");
}

#[test]
fn mi_growth_holds_memory_in_proportion() {
    growth("mi");
}

#[test]
fn a_limit_bounds_memory_however_many_keys_arrive() {
    for kind in ["hk8", "hkv", "mi"] {
        let a = run(&format!("limit_{kind}_5000"), &program(kind, 5_000, 1_000));
        let b = run(&format!("limit_{kind}_50000"), &program(kind, 50_000, 1_000));
        eprintln!("{kind}: limit 1000: peak {} at 5,000 keys, {} at 50,000 keys", a.peak, b.peak);
        assert_eq!((a.entries, a.capacity), (1_000, 1_000));
        assert_eq!((b.entries, b.capacity), (1_000, 1_000));
        assert!(a.peak.abs_diff(b.peak) <= 4_096, "{kind}: peaks differ by more than 4096: {} and {}", a.peak, b.peak);
    }
}
