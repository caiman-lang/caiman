//! Lane 049: the bench core (`caiman-proto bench`, BENCH_DESIGN sections 2 and 6). Every test runs the real binary on a file
//! written here. Checks: C1 (a process per row, the slope, a seeded broken bench flagged non-linear, a failing `=> want`),
//! C2 (instructions:u noise over 5 rounds under the pre-registered bound, the fallbacks when the counters are unavailable).

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn write(name: &str, text: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_core");
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn bench(path: &PathBuf, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(BIN);
    c.arg("bench").arg(path).args(args).current_dir(manifest());
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().expect("run caiman-proto bench")
}

/// The json lines of a run as (name, text) pairs: a tiny scanner, no JSON crate in the prototype.
fn rows(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with('{')).map(|l| l.to_string()).collect()
}

fn field(row: &str, key: &str) -> Option<String> {
    let at = row.find(&format!("\"{}\":", key))? + key.len() + 3;
    let rest = &row[at..];
    let end = rest.find(|c| c == ',' || c == '}').unwrap_or(rest.len());
    Some(rest[..end].trim_matches('"').to_string())
}

fn instr(row: &str) -> Option<f64> {
    let at = row.find("\"per_call\":{\"instr\":")? + "\"per_call\":{\"instr\":".len();
    let rest = &row[at..];
    rest[..rest.find(',')?].parse().ok()
}

const SRC: &str = r#"
fn ident(x: Int): Int { x }

fn sum_to(n: Int): Int {
    var i = 0;
    var s = 0;
    while i < n {
        s = s + i;
        i = i + 1;
    }
    s
}

fn scan_push(w: var Bytes, x: Int): Int {
    bytes_push_be(w, 8, x);
    var i = 0;
    var s = 0;
    while i < bytes_len(w) / 8 {
        s = s + bytes_get_be(w, i * 8, 8);
        i = i + 1;
    }
    s
}

bench ident { 7; }
bench sum_to { 100; 1000 => 499500; }
bench scan_push { (bytes_with_cap(64), 3); }
"#;

/// C1: a row per process, the loop is emitted by the compiler, the slope is the per-call cost.
#[test]
fn c1_rows_are_timed_with_a_slope_and_the_want_is_checked() {
    let p = write("c1.cm", SRC);
    let o = bench(&p, &["--json", "--no-resources"], &[]);
    let r = rows(&o);
    assert_eq!(r.len(), 4, "{}", String::from_utf8_lossy(&o.stdout));
    if field(&r[0], "metric_source").unwrap() == "wall" {
        eprintln!("no PMU or valgrind on this host: instruction assertions skipped");
    } else {
        // sum_to(100) costs about 100 loop turns; sum_to(1000) about ten times that: the slope tracks the work, not the loop count
        let (a, b) = (instr(&r[1]).unwrap(), instr(&r[2]).unwrap());
        assert!(b / a > 8.0 && b / a < 12.0, "sum_to(100) {} instr, sum_to(1000) {} instr", a, b);
        // an identity function costs the loop and the barrier only: under the pre-registered 12 instructions (L049-P5)
        assert!(instr(&r[0]).unwrap() < 12.0, "ident {}", instr(&r[0]).unwrap());
    }
    // N is a power of two, at least 16, and every row said where the number came from
    for row in &r {
        let n: u64 = field(row, "n").unwrap().parse().unwrap();
        assert!(n >= 16 && n.is_power_of_two(), "{}", row);
        assert!(["counters", "callgrind", "wall"].contains(&field(row, "metric_source").unwrap().as_str()), "{}", row);
        assert!(row.contains("\"schema\":\"caiman-bench/1\"") && row.contains("\"build_profile\":\"release\""), "{}", row);
    }
    // the rebuild row (a `var` parameter) pays for its setup and subtracts it
    assert!(r[3].contains("\"rebuild\":true"), "{}", r[3]);
    if field(&r[0], "metric_source").unwrap() == "wall" {
        eprintln!("no PMU or valgrind on this host: the rebuild setup_instr assertion skipped");
    } else {
        assert!(r[3].contains("\"setup_instr\":") && !r[3].contains("\"setup_instr\":null"), "{}", r[3]);
    }
    if field(&r[0], "metric_source").unwrap() == "wall" {
        eprintln!("no PMU or valgrind on this host: the rebuilt-row linearity check skipped (wall noise)");
    } else {
        assert!(!r[3].contains("non-linear"), "a rebuilt row must stay linear: {}", r[3]);
    }
}

#[test]
fn c1_a_row_whose_want_does_not_hold_fails_without_timing() {
    let p = write("c1_want.cm", "fn ident(x: Int): Int { x }\nbench ident { 7 => 8; 9 => 9; }\n");
    let o = bench(&p, &["--json", "--no-resources"], &[]);
    let r = rows(&o);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(field(&r[0], "verdict").unwrap(), "fail", "{}", r[0]);
    assert!(r[0].contains("did not hold") && r[0].contains("\"per_call\":null"), "{}", r[0]);
    assert_eq!(field(&r[1], "verdict").unwrap(), "pass", "the other row is still measured: {}", r[1]);
}

/// C1: the seeded broken bench. State that grows across iterations (every cell reused, as a hand-written loop would) turns a
/// linear row into a quadratic one; the N versus 2N check flags it and it never gates.
#[test]
fn c1_a_seeded_broken_bench_is_flagged_non_linear() {
    let p = write("c1_seed.cm", SRC);
    let healthy = rows(&bench(&p, &["--json", "--no-resources", "--pilot-ms", "5"], &[]));
    // wall-clock timer noise can push a healthy row past the 0.01 threshold, so the healthy-row check needs counters
    if field(&healthy[0], "metric_source").unwrap() == "wall" {
        eprintln!("no PMU or valgrind on this host: the healthy-row not-flagged check skipped");
    } else {
        assert!(!healthy[3].contains("non-linear"), "{}", healthy[3]);
    }
    let broken = rows(&bench(&p, &["--json", "--no-resources", "--pilot-ms", "5"], &[("CAIMAN_BENCH_REUSE", "1")]));
    assert!(broken[3].contains("\"non-linear\""), "{}", broken[3]);
    // and the rows that do not grow are not flagged by the same switch (wall-clock noise cannot prove "not flagged", so only with counters)
    if field(&broken[0], "metric_source").unwrap() == "wall" {
        eprintln!("no PMU or valgrind on this host: the not-flagged check on the short rows skipped");
    } else {
        assert!(!broken[0].contains("non-linear") && !broken[1].contains("non-linear"), "{} {}", broken[0], broken[1]);
    }
}

/// C2: instructions:u over 5 rounds. Pre-registered bound (predictions.json L049-P1): spread under 0.1 percent.
#[test]
fn c2_instruction_counts_are_stable_over_five_rounds() {
    let p = write("c2.cm", SRC);
    let o = bench(&p, &["--json", "--no-resources", "--rounds", "5"], &[]);
    for row in rows(&o) {
        if field(&row, "metric_source").unwrap() != "counters" {
            continue; // a host without the PMU takes the callgrind test below
        }
        let at = row.find("\"instr_runs\":[").unwrap() + "\"instr_runs\":[".len();
        let list = &row[at..at + row[at..].find(']').unwrap()];
        let v: Vec<f64> = list.split(',').map(|x| x.parse().unwrap()).collect();
        assert_eq!(v.len(), 5, "{}", row);
        let (lo, hi) = (v.iter().cloned().fold(f64::MAX, f64::min), v.iter().cloned().fold(0.0, f64::max));
        let med = v[2].max(1.0);
        assert!((hi - lo) / med < 0.001, "spread {} of {:?} in {}", (hi - lo) / med, v, row);
    }
}

fn have_valgrind() -> bool {
    Command::new("valgrind").arg("--version").output().map_or(false, |o| o.status.success())
}

/// C2: the counters-unavailable path. `CAIMAN_BENCH_NO_COUNTERS=1` makes the runtime report no PMU (as in a container
/// without CAP_PERFMON); the runner then reads the same loop under callgrind, and the two agree.
#[test]
fn c2_without_counters_callgrind_gives_the_same_instructions() {
    if !have_valgrind() {
        eprintln!("valgrind missing: callgrind fallback not tested here");
        return;
    }
    let p = write("c2_cg.cm", "fn sum_to(n: Int): Int {\n var i = 0;\n var s = 0;\n while i < n { s = s + i; i = i + 1; }\n s\n}\nbench sum_to { 100; }\n");
    let native = rows(&bench(&p, &["--json", "--no-resources"], &[]));
    if field(&native[0], "metric_source").unwrap() != "counters" {
        return; // this host has no PMU: the run above was already the fallback
    }
    let cg = rows(&bench(&p, &["--json", "--no-resources", "--pilot-ms", "1"], &[("CAIMAN_BENCH_NO_COUNTERS", "1")]));
    assert_eq!(field(&cg[0], "metric_source").unwrap(), "callgrind", "{}", cg[0]);
    let (a, b) = (instr(&native[0]).unwrap(), instr(&cg[0]).unwrap());
    assert!((a - b).abs() / a < 0.001, "counters {} vs callgrind {}", a, b);
}

/// C2: no counters and no valgrind: wall time only, no instruction count, flagged, never a baseline.
#[test]
fn c2_without_counters_or_valgrind_the_run_is_wall_only() {
    let p = write("c2_wall.cm", "fn ident(x: Int): Int { x }\nbench ident { 7; }\n");
    let r = rows(&bench(&p, &["--json", "--no-resources", "--pilot-ms", "5"], &[("CAIMAN_BENCH_NO_COUNTERS", "1"), ("CAIMAN_BENCH_NO_VALGRIND", "1")]));
    assert_eq!(r.len(), 1);
    assert_eq!(field(&r[0], "metric_source").unwrap(), "wall", "{}", r[0]);
    assert!(r[0].contains("\"instr\":null") && r[0].contains("wall-only"), "{}", r[0]);
}

#[test]
fn explicit_wall_source_never_reports_instructions() {
    let p = write("c2_wall2.cm", "fn ident(x: Int): Int { x }\nbench ident { 7; }\n");
    let r = rows(&bench(&p, &["--json", "--no-resources", "--pilot-ms", "5", "--source", "wall"], &[]));
    assert_eq!(field(&r[0], "metric_source").unwrap(), "wall", "{}", r[0]);
    assert!(r[0].contains("\"instr\":null") && r[0].contains("wall-only"), "{}", r[0]);
}

/// A program with bench items runs exactly like one without them (R: erased by every other build).
#[test]
fn bench_items_are_erased_by_every_other_build() {
    let with = write("erase_a.cm", "fn double(x: Int): Int { x * 2 }\nfn main() { print(double(21)); }\nbench double { 21; }\n");
    let without = write("erase_b.cm", "fn double(x: Int): Int { x * 2 }\nfn main() { print(double(21)); }\n");
    let run = |p: &PathBuf| {
        let o = Command::new(BIN).arg(p).current_dir(manifest()).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).to_string())
    };
    assert_eq!(run(&with), run(&without));
    let emit = |p: &PathBuf| {
        let o = Command::new(BIN).arg("--emit-c").arg(p).current_dir(manifest()).output().unwrap();
        // the file name appears in `#line` directives: the two files differ only there
        String::from_utf8_lossy(&o.stdout).replace(p.file_name().unwrap().to_str().unwrap(), "F.cm").replace(p.file_stem().unwrap().to_str().unwrap(), "F")
    };
    assert_eq!(emit(&with), emit(&without), "the C text must not change when bench items are present");
}
