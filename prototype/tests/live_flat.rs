//! Lane 924 (B-2276; check C4 of the goal): the corpus-wide live-block guard.
//!
//! LeakSanitizer cannot see a leaked Caiman block (the runtime keeps every block on `rt_blocks` until exit), so a leak that a loop
//! repeats is measured by the live count at exit. For every `tests/programs/*.cm` with a code line holding `let n = 200;`, the
//! program is built as C at n=200 and n=400 (`common::live_blocks`) and the two counts must be equal, except for the programs of
//! `tests/live_flat_known.tsv` (name, live at 200, live at 400, backlog row; tab separated). A listed program must still show the
//! listed counts: a fix that changes them, or makes it flat, fails until its line is removed. A listed name that no longer has the
//! line fails, and so does a row that is not a `B-###` id of BACKLOG.md. `CAIMAN_LIVE_FLAT_ONLY=<prefix>` runs the names that start
//! with it (the style of CAIMAN_DIFF_C_ONLY). The programs run on a pool of `available_parallelism` threads.

#[allow(dead_code)]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const COUNT_LINE: &str = "let n = 200;";
/// The refusal probes of lane 924 (`e_a2b2_*`) are refused by the checker, so they have no C to measure: own_contract_a2b2.rs pins
/// their refusals. A program of this prefix is never a candidate here.
const REFUSED_PREFIX: &str = "e_a2b2_";

fn prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// True when a code line (not a `//` comment) holds the count line.
fn has_count_line(body: &str) -> bool {
    body.lines().any(|l| {
        let t = l.trim_start();
        !t.starts_with("//") && t.contains(COUNT_LINE)
    })
}

/// The known list: name -> (live at 200, live at 400, backlog row). `#` lines and blank lines are skipped.
fn known_list() -> BTreeMap<String, (u64, u64, String)> {
    let path = prototype().join("tests/live_flat_known.tsv");
    let text = std::fs::read_to_string(&path).expect("read tests/live_flat_known.tsv");
    let mut map = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        assert_eq!(f.len(), 4, "live_flat_known.tsv line {}: want 4 tab-separated fields, got {}", i + 1, f.len());
        let a: u64 = f[1].parse().unwrap_or_else(|_| panic!("live_flat_known.tsv line {}: live at 200 is not a number", i + 1));
        let b: u64 = f[2].parse().unwrap_or_else(|_| panic!("live_flat_known.tsv line {}: live at 400 is not a number", i + 1));
        assert!(map.insert(f[0].to_string(), (a, b, f[3].to_string())).is_none(), "live_flat_known.tsv: {} is listed twice", f[0]);
    }
    map
}

/// Every listed row must be a backlog id that BACKLOG.md has as a table row (`| B-### |`).
fn backlog_ids_ok(known: &BTreeMap<String, (u64, u64, String)>) -> Vec<String> {
    let backlog = std::fs::read_to_string(prototype().join("../BACKLOG.md")).ok();
    let mut bad = Vec::new();
    for (name, (_, _, row)) in known {
        let digits = row.strip_prefix("B-").unwrap_or("");
        let is_id = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        if !is_id || !backlog.as_ref().map_or(true, |bl| bl.contains(&format!("| {row} |"))) {
            bad.push(format!("{name}: row `{row}` is not a valid B-### id"));
        }
    }
    bad
}

/// The candidate programs: sorted `(name, path)` of every `.cm` with the count line, filtered by CAIMAN_LIVE_FLAT_ONLY.
fn candidates(only: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(prototype().join("tests/programs")).expect("read tests/programs").flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("cm") {
            continue;
        }
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if !name.starts_with(only) || name.starts_with(REFUSED_PREFIX) {
            continue;
        }
        let body = std::fs::read_to_string(&path).expect("read the program");
        if has_count_line(&body) {
            out.push((name, path));
        }
    }
    out.sort();
    out
}

/// The live counts at n=200 and n=400 of every candidate, computed on a pool of threads, in candidate order. A candidate whose build
/// or run fails (a panic in `common::live_blocks`) is an `Err` with its message, so one failure does not hide the others.
fn measure(items: &[(String, PathBuf)]) -> Vec<Result<(u64, u64), String>> {
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).max(1);
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<Result<(u64, u64), String>>>> = Mutex::new(vec![None; items.len()]);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= items.len() {
                    break;
                }
                let path: &Path = &items[i].1;
                let pair = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (common::live_blocks(path, 200), common::live_blocks(path, 400))))
                    .map_err(|e| e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default());
                slots.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(pair);
            });
        }
    });
    slots.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().map(|v| v.expect("every program was measured")).collect()
}

#[test]
fn live_counts_are_flat_except_the_known_list() {
    let only = std::env::var("CAIMAN_LIVE_FLAT_ONLY").unwrap_or_default();
    let known = known_list();
    let mut fails: Vec<String> = backlog_ids_ok(&known);
    let items = candidates(&only);
    let counts = measure(&items);
    let mut seen = std::collections::BTreeSet::new();
    for ((name, _), count) in items.iter().zip(counts.iter()) {
        seen.insert(name.clone());
        let (small, large) = match count {
            Ok(pair) => *pair,
            Err(msg) => {
                fails.push(format!("{name}: the build or the run failed: {msg}"));
                continue;
            }
        };
        match known.get(name) {
            Some((k200, k400, _)) => {
                if (small, large) != (*k200, *k400) {
                    fails.push(format!("{name}: listed with live {k200}/{k400} at n=200/400, measured {small}/{large}: the counts changed; update or remove its line"));
                }
            }
            None => {
                if small != large {
                    fails.push(format!("{name}: live blocks grow with the count (n=200: {small}, n=400: {large}) and the program is not in tests/live_flat_known.tsv"));
                }
            }
        }
    }
    for name in known.keys() {
        if !name.starts_with(only.as_str()) {
            continue;
        }
        if !seen.contains(name) {
            fails.push(format!("{name}: listed in tests/live_flat_known.tsv but it no longer exists or no longer has the `{COUNT_LINE}` line"));
        }
    }
    eprintln!("live_flat: {} programs measured, {} listed, {} failing", items.len(), known.len(), fails.len());
    assert!(fails.is_empty(), "{} live-block failures:\n{}", fails.len(), fails.join("\n"));
}
