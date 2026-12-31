//! Lane 050: bench follow-up (Suspend rows, --seeds, ...). Every test runs the real binary on a file written here.

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn write(name: &str, text: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_l050");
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

const SHAPES: &str = r#"
import std.sync;

// lane 050 replay 1: a channel round trip in one riverflow (std/sync.cm ch_send_int then ch_recv_sum)
fn sendrecv(n: Int): Int with Suspend {
    let ch = ch_int_new(n);
    var i = 0;
    while i < n {
        discard ch_send_int(ch, i);
        i = i + 1;
    }
    ch_recv_sum(ch, n)
}

fn sender(ch: Channel[Int], n: Int) with Suspend {
    var i = 0;
    while i < n {
        discard send(ch, i);
        i = i + 1;
    }
}

// lane 050 replay 2: `senders` riverflows send into one channel, the row's riverflow sums what arrives
fn fanin(senders: Int, n: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(64);
    var k = 0;
    while k < senders {
        spawn sender(ch, n);
        k = k + 1;
    }
    ch_recv_sum(ch, senders * n)
}

bench sendrecv { 100 => 4950; }
bench fanin { (1, 100) => 4950; (4, 100) => 19800; }
"#;

/// C1: both Suspend shapes bench with the counters, neither is flagged non-linear, and the numbers are printed.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "no PMU instruction counters on macOS (perf_event_open is Linux only)")]
fn c1_the_two_suspend_shapes_bench_with_counters_and_no_linearity_flag() {
    let p = write("c1_shapes.cm", SHAPES);
    let o = bench(&p, &["--json", "--no-resources"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 3, "{}", String::from_utf8_lossy(&o.stdout));
    for row in &r {
        assert_eq!(field(row, "verdict").unwrap(), "pass", "{}", row);
        assert_eq!(field(row, "metric_source").unwrap(), "counters", "{}", row);
        assert!(!row.contains("\"non-linear\""), "{}", row);
        let nl: f64 = field(row, "nonlinearity").unwrap().parse().unwrap();
        assert!(nl < 0.01, "{}", row);
        let x = instr(row).unwrap();
        assert!(x > 0.0, "{}", row);
        eprintln!("{} instr {:.1} nonlinearity {:.4}", field(row, "unit").unwrap(), x, nl);
    }
}

/// C1: a Suspend row whose `=> want` does not hold fails before any timing.
#[test]
fn c1_a_suspend_row_with_a_wrong_want_fails() {
    let body: String = SHAPES.lines().filter(|l| !l.starts_with("bench ")).collect::<Vec<_>>().join("\n");
    let p = write("c1_wrong.cm", &format!("{}\nbench sendrecv {{ 100 => 1; }}\n", body));
    let o = bench(&p, &["--json", "--no-resources"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(field(&r[0], "verdict").unwrap(), "fail", "{}", r[0]);
    assert!(r[0].contains("did not hold"), "{}", r[0]);
}

const RACE: &str = r#"
import std.sync;

fn racer(ch: Channel[Int], v: Int) with Suspend {
    discard send(ch, v);
}

// two riverflows race to send; the row returns the first value received (a seeded race)
fn first_recv(a: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(4);
    spawn racer(ch, a);
    spawn racer(ch, a + 1);
    recv(ch)
}

fn ident(x: Int): Int { x }

bench first_recv { 1; }
bench ident { 7 => 7; }
"#;

/// C2: the two deterministic Suspend shapes pass every seed and C; each row reports its eight seed units.
#[test]
fn c2_a_deterministic_suspend_spawn_row_passes_all_seeds_and_c() {
    let p = write("c2_shapes.cm", SHAPES);
    let o = bench(&p, &["--json", "--check-only"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 3, "{}", String::from_utf8_lossy(&o.stdout));
    for row in &r {
        assert_eq!(field(row, "verdict").unwrap(), "pass", "{}", row);
        assert_eq!(field(row, "seed_units").unwrap(), "8", "{}", row);
    }
}

/// C2: a racy row fails with its seed, and the reason names the seed and the reproduce command.
#[test]
fn c2_a_racy_row_fails_with_the_seed_and_the_reproduce_command() {
    let p = write("c2_race.cm", RACE);
    let o = bench(&p, &["--json", "--check-only"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 2, "{}", String::from_utf8_lossy(&o.stdout));
    let race = &r[0]; // the rows come in file order: `first_recv`, then `ident`
    assert_eq!(field(race, "verdict").unwrap(), "fail", "{}", race);
    let s: u64 = field(race, "seed").unwrap().parse().unwrap();
    assert!((1..=8).contains(&s), "{}", race);
    assert!(race.contains(&format!("seed {}:", s)) && race.contains("caiman-proto bench") && race.contains(&format!("--seeds {}..{}", s, s)), "{}", race);
    let at = race.find("\"reason\":\"").unwrap() + "\"reason\":\"".len();
    eprintln!("{}", &race[at..at + race[at..].find('"').unwrap()]);
}

/// C2: a row with neither Spawn nor Suspend runs no seed unit; the summary line counts the seed units of the file.
#[test]
fn c2_a_row_without_spawn_or_suspend_runs_no_seed_unit() {
    let p = write("c2_ident.cm", RACE);
    let o = bench(&p, &["--json", "--check-only"], &[]);
    let r = rows(&o);
    assert_eq!(r.len(), 2, "{}", String::from_utf8_lossy(&o.stdout));
    let ident = &r[1];
    assert_eq!(field(ident, "verdict").unwrap(), "pass", "{}", ident);
    assert_eq!(field(ident, "seed_units").unwrap(), "0", "{}", ident);
    let t = bench(&p, &["--check-only"], &[]);
    let out = String::from_utf8_lossy(&t.stdout).to_string();
    assert!(out.contains("seed unit(s)"), "{}", out);
    eprintln!("{}", out.lines().find(|l| l.contains("seed unit(s)")).unwrap_or(""));
}

/// C2: `--seeds off` runs no seed unit, so the racy row (which has no want) passes.
#[test]
fn c2_seeds_off_runs_none() {
    let p = write("c2_off.cm", RACE);
    let o = bench(&p, &["--json", "--check-only", "--seeds", "off"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(field(&r[0], "verdict").unwrap(), "pass", "{}", r[0]);
    assert_eq!(field(&r[0], "seed_units").unwrap(), "0", "{}", r[0]);
}

const VAR_ROW: &str = r#"
import std.sync;

// a `var` parameter: the row's cells are bound as a bench unit binds them, so the seed unit builds too (lane 050)
fn fill_from(ch: Channel[Int], v: var Bytes, n: Int): Int with Suspend {
    var got = 0;
    while got < n {
        let x = recv(ch);
        bytes_push_be(v, 8, x);
        got = got + 1;
    }
    got
}

fn sb2_filled(n: Int): Channel[Int] with Suspend {
    let ch = channel(n, Block);
    var i = 0;
    while i < n {
        discard send(ch, i);
        i = i + 1;
    }
    ch
}

bench fill_from { (sb2_filled(16), bytes_with_cap(256), 16) => 16; }
"#;

/// C2: a concurrent row with a `var` parameter builds its seed unit: its seeds run and it passes its `=> want` (lane 050).
#[test]
fn c2_a_concurrent_row_with_a_var_parameter_builds_its_seed_unit() {
    let p = write("c2_var.cm", VAR_ROW);
    let o = bench(&p, &["--json", "--check-only"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(field(&r[0], "verdict").unwrap(), "pass", "{}", r[0]);
    assert_eq!(field(&r[0], "seed_units").unwrap(), "8", "{}", r[0]);
}

const SPIN: &str = r#"
fn spin(n: Int): Int { var i = 0; var s = 0; while i < n { s = s + i * 3; i = i + 1; } s }
bench spin { 200; }
"#;

/// The `per_call` object of a record (it holds no nested object).
fn per_call(row: &str) -> &str {
    let at = row.find("\"per_call\":{").expect("a per_call object");
    let rest = &row[at..];
    &rest[..rest.find('}').expect("the end of per_call") + 1]
}

fn num(text: &str, key: &str) -> u64 {
    field(text, key).unwrap_or_else(|| panic!("no {} in {}", key, text)).parse().unwrap_or_else(|_| panic!("{} is not an integer", key))
}

/// C3: `--rate` fills the latency fields of a rate record: lat_p50_ns, lat_p99_ns and lat_p999_ns in per_call, as integers,
/// with p50 <= p99 <= p999 (lane 050).
#[test]
fn c3_rate_fills_the_latency_fields() {
    let p = write("c3_spin.cm", SPIN);
    let o = bench(&p, &["--rate", "50%", "--rate-ms", "200", "--json", "--no-resources", "--seeds", "off"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    let row = &r[0];
    assert_eq!(field(row, "mode").unwrap(), "rate", "{}", row);
    let pc = per_call(row);
    for key in ["lat_p50_ns", "lat_p99_ns", "lat_p999_ns"] {
        assert!(row.contains(&format!("\"{}\":", key)) && pc.contains(&format!("\"{}\":", key)), "{}", row);
    }
    let (p50, p99, p999) = (num(pc, "lat_p50_ns"), num(pc, "lat_p99_ns"), num(pc, "lat_p999_ns"));
    assert!(p50 <= p99 && p99 <= p999, "{}", row);
    eprintln!("c3 rate 50%: lat p50 {} p99 {} p999 {} ns", p50, p99, p999);
}

/// C3: no coordinated omission. At 200 percent of the closed-loop pilot the schedule falls behind and the backlog is counted: the
/// p99 is far above the closed-loop cost per call. At 25 percent the median stays near the service time: 10x below the 200 percent
/// median (lane 050).
#[test]
fn c3_open_loop_latency_has_no_coordinated_omission() {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let load_cap = (4.0 * cores).min(40.0);
    if let Some(load) = common::load_avg_1m().filter(|l| *l >= load_cap) {
        eprintln!("SKIPPED: 1-minute load average {load:.2} >= {load_cap:.2} (host too busy for open-loop latency ratio)");
        return;
    }
    let p = write("c3_spin_co.cm", SPIN);
    let run = |pct: &str| -> String {
        let o = bench(&p, &["--rate", pct, "--rate-ms", "1000", "--json", "--no-resources", "--seeds", "off"], &[]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let r = rows(&o);
        assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
        r[0].clone()
    };
    let mut last = None;
    for attempt in 0..3 {
        let a = run("200%");
        let b = run("25%");
        for (label, row) in [("200%", &a), ("25%", &b)] {
            let pc = per_call(row);
            eprintln!(
                "attempt {} c3 rate {}: p50 {} p99 {} p999 {} ns, late {}/{}, closed {} ns/call, achieved {} calls/s",
                attempt + 1,
                label,
                num(pc, "lat_p50_ns"),
                num(pc, "lat_p99_ns"),
                num(pc, "lat_p999_ns"),
                field(row, "late").unwrap(),
                field(row, "calls").unwrap(),
                field(row, "closed_wall_ns_per_call").unwrap(),
                field(pc, "ops_per_s").unwrap()
            );
        }
        let closed_a: f64 = field(&a, "closed_wall_ns_per_call").unwrap().parse().unwrap();
        let (a50, a99) = (num(per_call(&a), "lat_p50_ns"), num(per_call(&a), "lat_p99_ns"));
        let b50 = num(per_call(&b), "lat_p50_ns");
        if (a99 as f64 >= 10.0 * closed_a) && (b50 * 10 <= a50) {
            return;
        }
        last = Some((a, closed_a, a50, a99, b50));
    }
    if let Some(load) = common::load_avg_1m().filter(|l| *l >= 40.0) {
        eprintln!("SKIPPED: 1-minute load average {load:.2} >= 40.00 after 3 latency ratio attempts");
        return;
    }
    let (a, closed_a, a50, a99, b50) = last.unwrap();
    assert!(a99 as f64 >= 10.0 * closed_a, "p99 {} at 200% is not 10x the closed cost {}: {}", a99, closed_a, a);
    assert!(b50 * 10 <= a50, "the 25% median {} is not 10x below the 200% median {}", b50, a50);
}

/// C3: a run without --rate builds no rate code: its kept C has no rt_bench_rate; with --rate the kept C has the schedule's wait.
#[test]
fn a_run_without_rate_builds_no_rate_code() {
    let p = write("c3_spin_keep.cm", SPIN);
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_l050");
    let plain = base.join("keep_plain");
    let rate = base.join("keep_rate");
    let _ = std::fs::remove_dir_all(&plain);
    let _ = std::fs::remove_dir_all(&rate);
    let plain_s = plain.to_string_lossy().to_string();
    let rate_s = rate.to_string_lossy().to_string();
    let o = bench(&p, &["--check-only", "--seeds", "off"], &[("CAIMAN_BENCH_KEEP", plain_s.as_str())]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let c = std::fs::read_to_string(plain.join("bench0.c")).expect("the kept C of the plain build");
    assert!(!c.contains("rt_bench_rate"), "a run without --rate builds rate code");
    let o = bench(&p, &["--rate", "1000", "--rate-ms", "50", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_KEEP", rate_s.as_str())]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let c = std::fs::read_to_string(rate.join("bench0.c")).expect("the kept C of the rate build");
    assert!(c.contains("rt_bench_rate_wait"), "a --rate build has no schedule");
}

/// The `"workers":[...]` array of a record, split into its objects (each object holds arrays of numbers, no nested object) (lane 050, B4).
fn workers_objects(row: &str) -> Vec<String> {
    let at = row.find("\"workers\":[").expect("a workers array") + "\"workers\":".len();
    let mut objs = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (j, ch) in row[at..].char_indices() {
        let j = at + j;
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            '{' => {
                if depth == 1 {
                    start = j;
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 1 {
                    objs.push(row[start..=j].to_string());
                }
            }
            _ => {}
        }
    }
    objs
}

/// The items of a number array field of an object, `"key":[a,b]`, as text (lane 050, B4).
fn list(obj: &str, key: &str) -> Vec<String> {
    let at = obj.find(&format!("\"{}\":[", key)).unwrap_or_else(|| panic!("no {} array in {}", key, obj)) + key.len() + 4;
    let rest = &obj[at..];
    let end = rest.find(']').expect("the end of the array");
    rest[..end].split(',').filter(|x| !x.is_empty()).map(|x| x.to_string()).collect()
}

/// C4: `--workers 1,2,4` runs three counts, and each worker's instructions per call are within 1 percent of the count-1 value (lane 050, B4).
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "no PMU instruction counters on macOS (perf_event_open is Linux only)")]
fn c4_instructions_per_worker_do_not_depend_on_the_count() {
    let p = write("c4_spin.cm", SPIN);
    let o = bench(&p, &["--workers", "1,2,4", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    let row = &r[0];
    assert_eq!(field(row, "mode").unwrap(), "procs", "{}", row);
    let counts = workers_objects(row);
    assert_eq!(counts.len(), 3, "{}", row);
    let base: f64 = list(&counts[0], "instr_per_call")[0].parse().unwrap();
    assert!(base > 0.0, "{}", row);
    for obj in &counts {
        let c: usize = field(obj, "count").unwrap().parse().unwrap();
        let per: Vec<f64> = list(obj, "instr_per_call").iter().map(|x| x.parse().unwrap()).collect();
        assert_eq!(per.len(), c, "{}", obj);
        for x in &per {
            assert!((*x - base).abs() <= 0.01 * base, "count {}: {} is not within 1 percent of the count-1 value {}: {}", c, x, base, obj);
        }
        eprintln!("c4 count {}: instr/call/worker {:?} (count 1: {:.4}), ops/s {}", c, per, base, field(obj, "ops_per_s").unwrap());
    }
}

/// C4: the load part of the validity rule holds below 2 x N: with a 1.99 load (CAIMAN_BENCH_TEST_LOADAVG, just under 2 x 1) and full
/// cores, counts 1 and 2 are valid with no reason (lane 050, B4).
#[test]
fn c4_validity_load_part_holds_below_two_n() {
    let p = write("c4_load_ok.cm", SPIN);
    let o = bench(&p, &["--workers", "1,2", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_LOADAVG", "1.99"), ("CAIMAN_BENCH_TEST_CORE", "1.0")]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    let counts = workers_objects(&r[0]);
    assert_eq!(counts.len(), 2, "{}", r[0]);
    for obj in &counts {
        assert_eq!(field(obj, "valid").unwrap(), "true", "{}", obj);
        assert_eq!(field(obj, "reason").unwrap(), "null", "{}", obj);
    }
}

/// C4: the load part fails at 2 x N and only there: with a 2.0 load, count 1 has 2.0 >= 2 x 1 (invalid, with the reason) and count 2 has
/// 2.0 < 2 x 2 (valid) (lane 050, B4).
#[test]
fn c4_validity_load_part_fails_at_two_n() {
    let p = write("c4_load_bad.cm", SPIN);
    let o = bench(&p, &["--workers", "1,2", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_LOADAVG", "2.0"), ("CAIMAN_BENCH_TEST_CORE", "1.0")]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    let counts = workers_objects(&r[0]);
    assert_eq!(counts.len(), 2, "{}", r[0]);
    assert_eq!(field(&counts[0], "valid").unwrap(), "false", "{}", counts[0]);
    assert!(counts[0].contains("load average 2.00 >= 2 x 1"), "{}", counts[0]);
    assert_eq!(field(&counts[1], "valid").unwrap(), "true", "{}", counts[1]);
    assert_eq!(field(&counts[1], "reason").unwrap(), "null", "{}", counts[1]);
}

/// C4: the core part holds at 0.80: a worker that reached exactly 0.80 of a core is valid (lane 050, B4).
#[test]
fn c4_validity_core_part_holds_at_0_80() {
    let p = write("c4_core_ok.cm", SPIN);
    let o = bench(&p, &["--workers", "1,2", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_LOADAVG", "0.5"), ("CAIMAN_BENCH_TEST_CORE", "0.80")]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    let counts = workers_objects(&r[0]);
    assert_eq!(counts.len(), 2, "{}", r[0]);
    for obj in &counts {
        assert_eq!(field(obj, "valid").unwrap(), "true", "{}", obj);
        assert_eq!(field(obj, "reason").unwrap(), "null", "{}", obj);
    }
}

/// C4: the core part fails below 0.80: a worker at 0.79 of a core makes its count invalid, and the reason says so (lane 050, B4).
#[test]
fn c4_validity_core_part_fails_below_0_80() {
    let p = write("c4_core_bad.cm", SPIN);
    let o = bench(&p, &["--workers", "1,2", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_LOADAVG", "0.5"), ("CAIMAN_BENCH_TEST_CORE", "0.79")]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    let counts = workers_objects(&r[0]);
    assert_eq!(counts.len(), 2, "{}", r[0]);
    for obj in &counts {
        assert_eq!(field(obj, "valid").unwrap(), "false", "{}", obj);
        assert!(obj.contains("of a core (< 0.80)"), "{}", obj);
    }
}

/// C4: `--mode shards` is refused with exit 2 and the message names the design stage (lane 050, B4). `--mode riverflows` is built since
/// lane 399 (B-787): beside `--workers` it is refused, and the message names both flags.
#[test]
fn c4_mode_shards_is_refused_and_riverflows_does_not_go_with_workers() {
    let p = write("c4_mode.cm", SPIN);
    for (mode, named) in [("shards", vec!["S-D"]), ("riverflows", vec!["--mode riverflows", "--workers"])] {
        let o = bench(&p, &["--workers", "1", "--mode", mode, "--json", "--no-resources", "--seeds", "off"], &[]);
        let err = String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("").to_string();
        assert_eq!(o.status.code(), Some(2), "{}", err);
        for n in named {
            assert!(err.contains(n), "{}", err);
        }
    }
}

/// C4: a workers record is mode "procs" with a null per_call, so it never reaches a baseline (lane 050, B4).
#[test]
fn c4_a_workers_record_is_never_a_baseline() {
    let p = write("c4_base.cm", SPIN);
    let o = bench(&p, &["--workers", "1", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(field(&r[0], "mode").unwrap(), "procs", "{}", r[0]);
    assert_eq!(field(&r[0], "per_call").unwrap(), "null", "{}", r[0]);
}

/// The repository root: the parent of the prototype directory (the `--against` tests name their paths from it).
fn repo_root() -> PathBuf {
    manifest().parent().expect("the repository root").to_path_buf()
}

/// `caiman-proto bench` run from the repository root (the `--against` tests name the fixture from the root).
fn bench_from_root(args: &[&str]) -> Output {
    Command::new(BIN).arg("bench").args(args).current_dir(repo_root()).output().expect("run caiman-proto bench")
}

/// The output of a git command at the repository root, trimmed.
fn git(args: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(repo_root()).args(args).output().expect("run git");
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// The `--against` tests share the repository's scratch directory: one lock keeps one test from seeing another test's export.
static AGAINST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The paths of the repository's worktrees, and the `bench-against-` names in its scratch directory (lane 050, B5). The worktrees are
/// compared by path only: the list text carries each worktree's HEAD, which other sessions move all the time.
fn worktrees_and_leftovers() -> (BTreeSet<String>, BTreeSet<String>) {
    let paths: BTreeSet<String> = git(&["worktree", "list", "--porcelain"]).lines().filter_map(|l| l.strip_prefix("worktree ")).map(|p| p.to_string()).collect();
    let left: BTreeSet<String> = std::fs::read_dir(repo_root().join("scratch"))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("bench-against-")).collect())
        .unwrap_or_default();
    (paths, left)
}

/// Checks that no worktree under `scratch` (or named `bench-against`) and no `bench-against-` directory is new since `before`
/// (a pre-existing worktree or leftover from another session or validator is not this run's).
fn check_no_run_leftovers(
    scratch: &std::path::Path,
    before_paths: &BTreeSet<String>,
    after_paths: &BTreeSet<String>,
    before_left: &BTreeSet<String>,
    after_left: &BTreeSet<String>,
) {
    let new_inside: Vec<&String> = after_paths
        .difference(before_paths)
        .filter(|p| PathBuf::from(p.as_str()).starts_with(scratch) || p.contains("bench-against"))
        .collect();
    assert!(new_inside.is_empty(), "a worktree is left under scratch: {:?}", new_inside);
    let new: Vec<&String> = after_left.difference(before_left).collect();
    assert!(new.is_empty(), "left behind: {:?}", new);
}

/// After an `--against` run (lane 050, B5): no new worktree lies under the repository's scratch directory or has `bench-against` in its
/// path, and no `bench-against-` name is new since `before` (a pre-existing worktree or leftover of an earlier run is not this run's).
fn assert_no_run_leftovers(before: &(BTreeSet<String>, BTreeSet<String>)) {
    let scratch = repo_root().join("scratch");
    let (paths, left) = worktrees_and_leftovers();
    check_no_run_leftovers(&scratch, &before.0, &paths, &before.1, &left);
}

/// Whether the compiler's inputs in the working tree equal HEAD's (then `--against HEAD` reuses the binary).
fn compiler_inputs_clean() -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_root())
        .args(["diff", "--quiet", "HEAD", "--", "prototype/src", "prototype/build.rs", "prototype/Cargo.toml", "prototype/Cargo.lock", "runtime", "tools/default_cflags.txt"])
        .status()
        .expect("run git")
        .success()
}

/// The commit that made the fixture's `heavier` slower: the last commit that changed prototype/tests/bench_l050/against.cm with
/// `[l050-against-after]` in its message. The path keeps a later commit whose message only quotes the marker from matching (lane 050).
fn against_after_commit() -> String {
    let after = git(&["log", "--format=%H", "-n", "1", "--fixed-strings", "--grep", "[l050-against-after]", "--", "prototype/tests/bench_l050/against.cm"]);
    assert!(!after.is_empty(), "no commit changed the fixture with [l050-against-after] in its message: this test needs the lane 050 history");
    after
}

/// The table of an `--against` run: its lines from the `diff bench` header on (the normal output above it lists every row).
fn diff_table(out: &str) -> Vec<&str> {
    out.lines().skip_while(|l| !l.starts_with("diff bench ")).collect()
}

/// C5: `--profile` is built since lane 399 (B-786) and takes a directory: without one it is refused before anything runs (exit 2), and it
/// no longer names lane 024. `tests/bench_399.rs` runs it.
#[test]
fn c5_profile_without_a_directory_is_refused() {
    let p = write("c5_profile.cm", SPIN);
    for flag in ["--profile", "--profile="] {
        let o = bench(&p, &[flag], &[]);
        let err = String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("").to_string();
        assert_eq!(o.status.code(), Some(2), "{}", err);
        assert!(err.contains("--profile needs a") && !err.contains("lane 024"), "{}", err);
        assert!(o.stdout.is_empty(), "a refused run printed: {}", String::from_utf8_lossy(&o.stdout));
    }
}

/// C5: `--emit-unit DIR` writes the row's unit: one `argv:` line whose binary runs the row with the N it names, the C kept next to it,
/// and no measurement (lane 050, B5).
#[test]
fn c5_emit_unit_writes_a_binary_that_runs_the_row() {
    let p = write("c5_emit.cm", SPIN);
    let units = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_l050").join("c5_units");
    let _ = std::fs::remove_dir_all(&units);
    let dest = units.to_string_lossy().to_string();
    let o = bench(&p, &["--emit-unit", dest.as_str(), "--pilot-ms", "5"], &[]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let argv: Vec<&str> = out.lines().filter(|l| l.starts_with("argv: ")).collect();
    assert_eq!(argv.len(), 1, "{}", out);
    let words = argv[0]["argv: ".len()..].split("  ").next().unwrap_or("");
    let toks: Vec<&str> = words.split_whitespace().collect();
    assert_eq!(toks.len(), 4, "{}", argv[0]);
    assert!(toks[2].parse::<u64>().is_ok(), "{}", argv[0]);
    let run = Command::new(toks[0]).args(&toks[1..]).current_dir(manifest()).output().expect("run the unit");
    let err = String::from_utf8_lossy(&run.stderr).to_string();
    assert!(run.status.success(), "{}", err);
    assert!(err.contains(&format!("@@BENCH n={} ", toks[2])), "{}", err);
    assert!(units.join("c5_emit.c").is_file(), "no C next to the unit");
    eprintln!("{}", argv[0]);
}

/// C5: the option conflicts of `--against` and `--emit-unit` are refused with exit 2 before anything runs (lane 050, B5).
#[test]
fn c5_against_and_emit_unit_conflicts_are_refused() {
    let p = write("c5_conflicts.cm", SPIN);
    let units = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_l050").join("c5_conflict_units");
    let _ = std::fs::remove_dir_all(&units);
    let u = units.to_string_lossy().to_string();
    let cases: Vec<Vec<&str>> = vec![
        vec!["--against", "HEAD", "--rate", "100"],
        vec!["--against", "HEAD", "--workers", "1"],
        vec!["--against", "HEAD", "--emit-unit", u.as_str()],
        vec!["--against", "HEAD", "--check-only"],
        vec!["--emit-unit", u.as_str(), "--rate", "100"],
        vec!["--emit-unit", u.as_str(), "--workers", "1"],
        vec!["--emit-unit", u.as_str(), "--check-only"],
    ];
    for args in cases {
        let o = bench(&p, &args, &[]);
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert_eq!(o.status.code(), Some(2), "{:?}: {}", args, err);
        assert!(err.contains("closed-loop"), "{:?}: {}", args, err);
    }
    assert!(!units.exists(), "a refused run wrote units");
}

/// C4: `--against HEAD` on the fixture reuses the compiler when the compiler inputs are unchanged, changes nothing (0 regressed, 0
/// improved, 2 unchanged), and leaves no worktree under scratch and no new export behind (lane 050, B5).
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "no PMU instruction counters on macOS (perf_event_open is Linux only)")]
fn c4_against_head_reuses_the_binary_and_changes_nothing() {
    let _lock = AGAINST.lock().unwrap_or_else(|e| e.into_inner());
    let before = worktrees_and_leftovers();
    let o = bench_from_root(&["prototype/tests/bench_l050/against.cm", "--against", "HEAD", "--pilot-ms", "5", "--no-resources", "--seeds", "off"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    eprintln!("{}", out);
    assert!(o.status.success(), "exit {:?}: {}", o.status.code(), String::from_utf8_lossy(&o.stderr));
    let reused = "the current caiman-proto is reused";
    if compiler_inputs_clean() {
        assert!(out.contains(reused), "{}", out);
    } else {
        assert!(out.contains(reused) || out.contains("built caiman-proto from the export"), "{}", out);
    }
    assert!(out.contains("0 regressed, 0 improved, 2 unchanged, 0 new, 0 gone"), "{}", out);
    assert_no_run_leftovers(&before);
}

/// C4: the commit before `[l050-against-after]` runs `--against` on the fixture: exit 1, only `heavier` regressed and `steady` is
/// unchanged; the table names `heavier` as regressed and no table line names `steady`; no worktree is added under scratch and no new
/// export is left. It needs the lane's history (the commit with that message) and builds that commit's compiler, which takes a minute
/// or two (lane 050, B5).
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "builds historic commit c0125711, which predates the macos rt_os adapter")]
fn c4_against_the_commit_before_a_slower_function_shows_only_that_row_regressed() {
    let _lock = AGAINST.lock().unwrap_or_else(|e| e.into_inner());
    let after = against_after_commit();
    let rev = format!("{}^", after);
    let before = worktrees_and_leftovers();
    let o = bench_from_root(&["prototype/tests/bench_l050/against.cm", "--against", rev.as_str(), "--pilot-ms", "5", "--no-resources", "--seeds", "off"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    eprintln!("{}", out);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    let summary = out.lines().find(|l| l.contains(" regressed, ")).expect("the summary line");
    assert!(summary.contains("1 regressed, 0 improved") && summary.contains("1 unchanged"), "{}", summary);
    let table = diff_table(&out);
    assert!(table.iter().any(|l| l.contains("heavier") && l.contains("regressed")), "{}", out);
    assert!(!table.iter().any(|l| l.contains("steady")), "{}", out);
    assert_no_run_leftovers(&before);
}

/// C4: a `FILE:LINE` selector pairs its row when lines moved: the line is the working tree's, and the commit before `[l050-against-after]`
/// has `heavier` on another line, so the commit runs the whole file and only `heavier` is paired: exit 1, `heavier` regressed, no table
/// line names `steady`, and no worktree or export is left behind (lane 050, B5).
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "builds historic commit c0125711, which predates the macos rt_os adapter")]
fn c4_against_with_a_line_selector_pairs_the_row_when_lines_moved() {
    let _lock = AGAINST.lock().unwrap_or_else(|e| e.into_inner());
    let after = against_after_commit();
    let rev = format!("{}^", after);
    // the working tree's line of the `heavier` row, read from the fixture (the line that starts with `bench heavier`)
    let fixture = std::fs::read_to_string(repo_root().join("prototype/tests/bench_l050/against.cm")).expect("the fixture");
    let line = fixture.lines().position(|l| l.starts_with("bench heavier")).expect("a `bench heavier` line") + 1;
    let selector = format!("prototype/tests/bench_l050/against.cm:{}", line);
    let before = worktrees_and_leftovers();
    let o = bench_from_root(&[selector.as_str(), "--against", rev.as_str(), "--pilot-ms", "5", "--no-resources", "--seeds", "off"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    eprintln!("{}", out);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(out.contains("1 regressed, 0 improved, 0 unchanged, 0 new, 0 gone"), "{}", out);
    let table = diff_table(&out);
    assert!(table.iter().any(|l| l.contains("heavier") && l.contains("regressed")), "{}", out);
    assert!(!table.iter().any(|l| l.contains("steady")), "{}", out);
    assert_no_run_leftovers(&before);
}

/// B-1419: a pre-existing git worktree under `scratch/` (e.g. a validator's base worktree) is ignored by
/// `assert_no_run_leftovers`, while a new worktree created during the run still fails.
#[test]
fn c4_against_leftover_check_ignores_preexisting_scratch_worktrees() {
    let scratch = repo_root().join("scratch");
    let preexisting = scratch.join("validate-399/base").to_string_lossy().to_string();
    let before_paths = BTreeSet::from([preexisting.clone()]);
    let after_same = BTreeSet::from([preexisting.clone()]);
    let empty = BTreeSet::new();
    check_no_run_leftovers(&scratch, &before_paths, &after_same, &empty, &empty);
}

#[test]
#[should_panic(expected = "a worktree is left under scratch")]
fn c4_against_leftover_check_still_catches_new_scratch_worktrees() {
    let scratch = repo_root().join("scratch");
    let preexisting = scratch.join("validate-399/base").to_string_lossy().to_string();
    let added = scratch.join("new-worktree").to_string_lossy().to_string();
    let before_paths = BTreeSet::from([preexisting.clone()]);
    let after_added = BTreeSet::from([preexisting, added]);
    let empty = BTreeSet::new();
    check_no_run_leftovers(&scratch, &before_paths, &after_added, &empty, &empty);
}

/// B-1333: bench timing, calibration, `=> want`, rate, workers, and profile C runs must strip a parent `CAIMAN_SEED`.
/// With `CAIMAN_SEED=7`, a `Disk` bench (and an invalid `CAIMAN_SEED` on any bench) must match an unseeded run.
#[test]
fn b1333_parent_caiman_seed_is_stripped_from_timing_and_calibration_c_runs() {
    let disk_src = r#"
fn disk_step(n: Int): Int with Disk {
    disk_sync();
    n + 1
}
bench disk_step { 5 => 6; }
"#;
    let p = write("b1333_disk.cm", disk_src);
    let base = bench(&p, &["--json", "--no-resources", "--pilot-ms", "5"], &[]);
    assert!(base.status.success(), "unseeded disk bench: {}", String::from_utf8_lossy(&base.stderr));
    let base_rows = rows(&base);
    assert_eq!(base_rows.len(), 1);
    assert_eq!(field(&base_rows[0], "verdict").unwrap(), "pass", "{}", base_rows[0]);

    let seeded = bench(&p, &["--json", "--no-resources", "--pilot-ms", "5"], &[("CAIMAN_SEED", "7")]);
    assert!(seeded.status.success(), "CAIMAN_SEED=7 disk bench: {}", String::from_utf8_lossy(&seeded.stderr));
    let seeded_rows = rows(&seeded);
    assert_eq!(seeded_rows.len(), 1);
    assert_eq!(field(&seeded_rows[0], "verdict").unwrap(), "pass", "{}", seeded_rows[0]);
    assert_eq!(field(&seeded_rows[0], "metric_source"), field(&base_rows[0], "metric_source"));

    let bad = bench(&p, &["--json", "--no-resources", "--pilot-ms", "5"], &[("CAIMAN_SEED", "notanumber")]);
    assert!(bad.status.success(), "CAIMAN_SEED=notanumber disk bench: {}", String::from_utf8_lossy(&bad.stderr));
    let bad_rows = rows(&bad);
    assert_eq!(bad_rows.len(), 1);
    assert_eq!(field(&bad_rows[0], "verdict").unwrap(), "pass", "{}", bad_rows[0]);
}

/// B-1425: `--profile DIR` with two selected files having the same stem must fail before compiling or writing any profile.
#[test]
fn b1425_profile_duplicate_stem_refused_before_writing_profiles() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_l050").join("b1425_dup_stem");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("a")).unwrap();
    std::fs::create_dir_all(base.join("b")).unwrap();
    let f1 = base.join("a/dup.cm");
    let f2 = base.join("b/dup.cm");
    std::fs::write(&f1, SPIN).unwrap();
    std::fs::write(&f2, SPIN).unwrap();
    let out = base.join("prof_out");
    let o = Command::new(BIN)
        .args(["bench", f1.to_str().unwrap(), f2.to_str().unwrap(), "--profile", out.to_str().unwrap(), "--profile-ms", "50"])
        .current_dir(manifest())
        .output()
        .expect("run caiman-proto bench");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert_eq!(o.status.code(), Some(2), "{}", err);
    assert!(err.contains("dup.cm"), "{}", err);
    assert!(!out.exists(), "--profile must refuse duplicate stems before creating or writing {}", out.display());
}

/// B-1425: `--against HEAD --profile DIR` with a `FILE:LINE` selector for the second row (`steady` on line 31)
/// profiles ONLY that selected row on both sides so unit ids (`against-0.prof.json`) match on both sides.
#[test]
fn b1425_against_profile_with_file_line_profiles_only_selected_row() {
    let _lock = AGAINST.lock().unwrap_or_else(|e| e.into_inner());
    let before = worktrees_and_leftovers();
    let fixture = std::fs::read_to_string(repo_root().join("prototype/tests/bench_l050/against.cm")).expect("the fixture");
    let line = fixture.lines().position(|l| l.starts_with("bench steady")).expect("a `bench steady` line") + 1;
    let selector = format!("prototype/tests/bench_l050/against.cm:{}", line);
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_l050").join("b1425_file_line_prof");
    let _ = std::fs::remove_dir_all(&out);
    let o = bench_from_root(&[selector.as_str(), "--against", "HEAD", "--profile", out.to_str().unwrap(), "--profile-ms", "50", "--pilot-ms", "5", "--no-resources", "--seeds", "off"]);
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(o.status.code(), Some(0), "stderr: {}\nstdout: {}", String::from_utf8_lossy(&o.stderr), text);
    assert_no_run_leftovers(&before);

    let top_profs: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".prof.json"))
        .collect();
    assert_eq!(top_profs, vec!["against-0.prof.json".to_string()], "working tree profiles: {:?}\n{}", top_profs, text);

    let at_dir = std::fs::read_dir(&out)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("at-")))
        .expect("at-<rev> directory");
    let mut rev_profs: Vec<String> = std::fs::read_dir(&at_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    rev_profs.sort();
    assert_eq!(rev_profs, vec!["against-0.prof.json".to_string()], "REV profiles must only contain the single selected row (unit 0), got {:?}\n{}", rev_profs, text);

    let diff_heads: Vec<&str> = text.lines().filter(|l| l.starts_with("profile diff ")).collect();
    assert_eq!(diff_heads.len(), 1, "{}", text);
    assert!(diff_heads[0].contains("steady#0"), "{}", diff_heads[0]);
    assert!(diff_heads[0].contains("against-0.prof.json"), "{}", diff_heads[0]);
    assert!(!diff_heads[0].contains("against-1.prof.json"), "{}", diff_heads[0]);
}

/// B-712: rebuild bench rows subtract setup allocations so a non-allocating body reports 0 allocs/call.
#[test]
fn b712_rebuild_row_subtracts_setup_allocations() {
    let p = write(
        "b712_rebuild_allocs.cm",
        "fn consume_len(b: Bytes): Int {\n    bytes_len(b)\n}\nbench consume_len {\n    bytes_new(64) => 64;\n}\n",
    );
    let o = bench(&p, &["--json", "--pilot-ms", "5", "--seeds", "off"], &[]);
    assert!(o.status.success(), "stderr: {}\nstdout: {}", String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&o.stdout));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(field(&r[0], "rebuild").unwrap(), "true", "{}", r[0]);
    let allocs: f64 = field(&r[0], "allocs").unwrap().parse().unwrap();
    assert!(allocs.abs() < 1e-6, "expected 0 allocs/call after setup subtraction, got {allocs} in {}", r[0]);
}

/// B-781: provenance embeds compiler build commit (with `-dirty` if modified) even when run outside any git repository,
/// and records the target checkout's `run_commit` separately.
#[test]
fn b781_provenance_embeds_compiler_commit_even_outside_repo() {
    let outside = std::env::temp_dir().join(format!("caiman_b781_outside_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    let f = outside.join("outside.cm");
    std::fs::write(&f, SPIN).unwrap();
    let o = Command::new(BIN)
        .args(["bench", f.to_str().unwrap(), "--json", "--check-only", "--seeds", "off"])
        .current_dir(&outside)
        .output()
        .expect("run caiman-proto bench outside repo");
    let _ = std::fs::remove_dir_all(&outside);
    assert!(o.status.success(), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o.stdout));
    let head = git(&["rev-parse", "--short=8", "HEAD"]);
    let compiler_commit = field(&r[0], "compiler_commit").unwrap();
    let run_commit = field(&r[0], "run_commit").unwrap();
    assert!(!compiler_commit.is_empty() && compiler_commit != "unknown", "{}", r[0]);
    assert!(compiler_commit.starts_with(&head), "expected compiler_commit to start with {head}, got {compiler_commit} in {}", r[0]);
    assert_eq!(run_commit, "", "expected empty run_commit outside a git repo, got {run_commit} in {}", r[0]);
}

/// B-782: `--rate` runs 3 closed-loop pilots, records `closed_spread_pct`, and prints spread in the table output.
#[test]
fn b782_rate_records_and_prints_three_pilot_spread() {
    let p = write("b782_rate.cm", SPIN);
    let o_json = bench(&p, &["--rate", "50%", "--rate-ms", "50", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[]);
    assert!(o_json.status.success(), "stderr: {}", String::from_utf8_lossy(&o_json.stderr));
    let r = rows(&o_json);
    assert_eq!(r.len(), 1, "{}", String::from_utf8_lossy(&o_json.stdout));
    let spread: f64 = field(&r[0], "closed_spread_pct").unwrap().parse().unwrap();
    assert!(spread.is_finite() && spread >= 0.0, "spread={spread} in {}", r[0]);

    let o_txt = bench(&p, &["--rate", "50%", "--rate-ms", "50", "--pilot-ms", "5", "--no-resources", "--seeds", "off"], &[]);
    assert!(o_txt.status.success(), "stderr: {}", String::from_utf8_lossy(&o_txt.stderr));
    let txt = String::from_utf8_lossy(&o_txt.stdout).to_string();
    assert!(txt.contains("spread "), "expected spread in table output:\n{txt}");
}

/// B-784: `workers` records explicitly mark `test_override: true` whenever `CAIMAN_BENCH_TEST_LOADAVG` or
/// `CAIMAN_BENCH_TEST_CORE` is active, and `false` otherwise.
#[test]
fn b784_workers_record_marks_injected_test_env_vars() {
    let p = write("b784_workers.cm", SPIN);
    // 1. Neither override set: `test_override` is false.
    let mut cmd = Command::new(BIN);
    cmd.arg("bench")
        .arg(&p)
        .args(["--workers", "1", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"])
        .env_remove("CAIMAN_BENCH_TEST_LOADAVG")
        .env_remove("CAIMAN_BENCH_TEST_CORE")
        .current_dir(manifest());
    let plain = cmd.output().expect("run plain workers");
    assert!(plain.status.success(), "{}", String::from_utf8_lossy(&plain.stderr));
    let r_plain = rows(&plain);
    let c_plain = workers_objects(&r_plain[0]);
    assert_eq!(field(&c_plain[0], "test_override").unwrap(), "false", "{}", c_plain[0]);

    // 2. CAIMAN_BENCH_TEST_LOADAVG alone marks `test_override: true`.
    let o_load = bench(&p, &["--workers", "1", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_LOADAVG", "0.5")]);
    assert!(o_load.status.success(), "{}", String::from_utf8_lossy(&o_load.stderr));
    let c_load = workers_objects(&rows(&o_load)[0]);
    assert_eq!(field(&c_load[0], "test_override").unwrap(), "true", "{}", c_load[0]);

    // 3. CAIMAN_BENCH_TEST_CORE alone marks `test_override: true`.
    let o_core = bench(&p, &["--workers", "1", "--pilot-ms", "5", "--json", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_CORE", "1.0")]);
    assert!(o_core.status.success(), "{}", String::from_utf8_lossy(&o_core.stderr));
    let c_core = workers_objects(&rows(&o_core)[0]);
    assert_eq!(field(&c_core[0], "test_override").unwrap(), "true", "{}", c_core[0]);

    // 4. Both set (valid=true) still marks `test_override: true` in JSON and `[test-override]` in table text.
    let o_both = bench(&p, &["--workers", "1", "--pilot-ms", "5", "--no-resources", "--seeds", "off"], &[("CAIMAN_BENCH_TEST_LOADAVG", "0.5"), ("CAIMAN_BENCH_TEST_CORE", "1.0")]);
    assert!(o_both.status.success(), "{}", String::from_utf8_lossy(&o_both.stderr));
    let txt = String::from_utf8_lossy(&o_both.stdout).to_string();
    assert!(txt.contains("[test-override]"), "{txt}");
}

/// B-1676: `rb_fail_div` prints one folded runtime-error line with a count to stderr instead of thousands of lines.
#[test]
fn b1676_rt_bench_rb_fail_div_prints_one_folded_stderr_line() {
    let rt_bench = repo_root().join("bench/core/rt_bench.cm");
    let selector = format!("{}:200", rt_bench.display());
    let o = bench_from_root(&[selector.as_str(), "--no-resources", "--seeds", "off", "--pilot-ms", "2"]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(o.status.success(), "stderr:\n{err}");
    let err_lines: Vec<&str> = err.lines().filter(|l| l.starts_with("error: runtime error in riverflow")).collect();
    assert_eq!(err_lines.len(), 1, "expected 1 folded error line, got {}:\n{}", err_lines.len(), err);
    assert!(err_lines[0].contains("times)") && err_lines[0].contains("rb_div"), "{}", err_lines[0]);
}
