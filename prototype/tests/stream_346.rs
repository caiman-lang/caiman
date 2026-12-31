//! Lane 346: examples/apps/stream_engine (std/stream.cm) on a file input, against an independent Python model
//! (prototype/tests/stream_346/model.py, written from docs/design/STREAM_CORE_DESIGN.md) and under sanitizers.
//!
//! Tests whose name starts with `file_` are check C3 (`cargo test --test stream_346 file`): three generated files,
//! chunk sizes 1, 4096 and 1048576, outputs equal each other and the model, the incomplete last line is not
//! processed, and the memory mode prints the same text on the interpreter and on C and equals main.expected.
//! Tests whose name starts with `mem_` are check C4: a flat allocation count at 10^5 and 10^6 churning events, a
//! stable `state crc32c`, and a hostile file. The C build is gcc -O0 with `-fsanitize=undefined,address` and
//! detect_leaks=1. Generated files go to `scratch/stream_346/` and the big ones are removed by the test that made them.
//! Without cargo, set CAIMAN_PROTO_BIN and run from the repository root (the file only uses std).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

fn bin() -> String {
    match option_env!("CARGO_BIN_EXE_caiman-proto") {
        Some(b) => b.to_string(),
        None => std::env::var("CAIMAN_PROTO_BIN").expect("set CAIMAN_PROTO_BIN to the caiman-proto binary"),
    }
}

fn root() -> PathBuf {
    match option_env!("CARGO_MANIFEST_DIR") {
        Some(d) => PathBuf::from(d).join(".."),
        None => std::env::current_dir().unwrap(),
    }
}

fn scratch() -> PathBuf {
    let d = root().join("scratch/stream_346");
    fs::create_dir_all(&d).expect("scratch");
    d
}

fn app() -> PathBuf {
    root().join("examples/apps/stream_engine/main.cm")
}

fn gen_py() -> PathBuf {
    root().join("prototype/tests/stream_346/gen_events.py")
}

fn model_py() -> PathBuf {
    root().join("prototype/tests/stream_346/model.py")
}

static BUILD: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The C build of the example (gcc -O0, UBSan and ASan), made once per test process.
fn built() -> PathBuf {
    let mut g = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = g.as_ref() {
        return p.clone();
    }
    let dir = scratch();
    let (c, exe) = (dir.join("stream_engine.c"), dir.join("stream_engine"));
    let emit = Command::new(bin()).arg("--emit-c").arg(app()).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    *g = Some(exe.clone());
    exe
}

fn run_app(args: &[&str], stats: Option<&Path>) -> Output {
    let mut cmd = Command::new(built());
    cmd.args(args).env("ASAN_OPTIONS", "detect_leaks=1").current_dir(scratch());
    if let Some(s) = stats {
        let _ = fs::remove_file(s);
        cmd.env("CAIMAN_STATS_JSON", s);
    }
    cmd.output().expect("run the C build")
}

/// Runs the app in file mode; asserts exit 0 and no sanitizer report; returns stdout.
fn file_mode(path: &Path, chunk: usize, extra: &[&str], stats: Option<&Path>) -> String {
    let (p, c) = (path.to_string_lossy().to_string(), chunk.to_string());
    let mut args = vec!["file", p.as_str(), c.as_str()];
    args.extend_from_slice(extra);
    let o = run_app(&args, stats);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:"), "sanitizer report: {}", err);
    assert_eq!(o.status.code(), Some(0), "exit status for {} chunk {}: {}", p, chunk, err);
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn gen(name: &str, args: &[&str]) -> PathBuf {
    let out = scratch().join(name);
    let o = Command::new("python3").arg("-I").arg(gen_py()).arg(&out).args(args).output().expect("python3");
    assert!(o.status.success(), "gen_events.py failed: {}", String::from_utf8_lossy(&o.stderr));
    out
}

/// The output of the model on `path` (alert lines, counters, resume, keys).
fn model(path: &Path, cfg: &[&str]) -> String {
    let o = Command::new("python3").arg("-I").arg(model_py()).args(cfg).arg(path).output().expect("python3");
    assert!(o.status.success(), "model.py failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// The app output without the lines the model does not compute (`ceiling`, `state crc32c`).
fn comparable(out: &str) -> String {
    out.lines().filter(|l| !l.starts_with("ceiling ") && !l.starts_with("state crc32c=")).map(|l| format!("{}\n", l)).collect()
}

fn line_value(out: &str, prefix: &str) -> u64 {
    let l = out.lines().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no {} line in {}", prefix, out));
    l[prefix.len()..].trim().split(' ').next().unwrap().parse().unwrap()
}

fn counter(out: &str, name: &str) -> u64 {
    let l = out.lines().find(|l| l.starts_with("counters ")).expect("counters line");
    let key = format!(" {}=", name);
    let rest = l.split(&key[..]).nth(1).unwrap_or_else(|| panic!("no {} in {}", name, l));
    rest.split(' ').next().unwrap().parse().unwrap()
}

fn lines_in(path: &Path) -> u64 {
    fs::read(path).unwrap().iter().filter(|b| **b == b'\n').count() as u64
}

#[test]
fn file_three_files_three_chunk_sizes_equal_each_other_and_the_model() {
    // seed 1: plain; seed 2: CR LF line ends; seed 3: no terminator on the last line
    let files = [
        gen("f1.txt", &["--seed", "1", "--n", "20000"]),
        gen("f2.txt", &["--seed", "2", "--n", "20000", "--crlf"]),
        gen("f3.txt", &["--seed", "3", "--n", "20000", "--no-final-newline"]),
    ];
    for f in &files {
        let want = model(f, &[]);
        let mut first: Option<String> = None;
        for chunk in [1usize, 4096, 1048576] {
            let out = file_mode(f, chunk, &[], None);
            assert_eq!(comparable(&out), want, "{}: chunk {} differs from the model", f.display(), chunk);
            match &first {
                None => first = Some(out),
                Some(o) => assert_eq!(&out, o, "{}: chunk {} differs from chunk 1 (whole output, crc included)", f.display(), chunk),
            }
        }
        let out = first.unwrap();
        eprintln!(
            "file {}: 3 chunk sizes byte-equal; model mismatch 0; {} lines; read={} late={} future={} bad={} evicted={} alerts={}",
            f.file_name().unwrap().to_string_lossy(),
            lines_in(f),
            counter(&out, "read"),
            counter(&out, "late"),
            counter(&out, "future"),
            counter(&out, "bad"),
            counter(&out, "evicted"),
            counter(&out, "alerts")
        );
        assert_eq!(counter(&out, "read"), lines_in(f), "events read must equal the complete lines");
        assert!(counter(&out, "late") > 100 && counter(&out, "future") > 10 && counter(&out, "bad") > 100);
        let _ = fs::remove_file(f);
    }
}

#[test]
fn file_tight_table_agrees_with_the_model() {
    let f = gen("f4.txt", &["--seed", "4", "--n", "20000", "--churn", "0.3"]);
    let want = model(&f, &["max_keys=64", "sweep_every=64"]);
    for chunk in [1usize, 777, 1048576] {
        let out = file_mode(&f, chunk, &["64"], None);
        assert_eq!(comparable(&out), want, "chunk {}", chunk);
        assert!(counter(&out, "refused") > 0 && counter(&out, "evicted") > 0, "{}", out);
    }
    let _ = fs::remove_file(&f);
}

#[test]
fn file_incomplete_last_line_is_not_processed_and_a_late_event_is_counted() {
    let f = scratch().join("small.txt");
    // two complete lines (12 bytes each), a 7-byte late line, a late event (1000000 - 60000 > 10) and an unfinished line
    fs::write(&f, b"1,1000000,5\n2,1000001,5\n1,10,5\n3,1000002,5").unwrap();
    for chunk in [1usize, 5, 4096] {
        let out = file_mode(&f, chunk, &[], None);
        assert_eq!(counter(&out, "read"), 3, "{}", out);
        assert_eq!(counter(&out, "late"), 1, "{}", out);
        assert_eq!(counter(&out, "applied"), 2, "{}", out);
        assert_eq!(line_value(&out, "resume "), 31, "the resume point stops before the unfinished line: {}", out);
        assert_eq!(comparable(&out), model(&f, &[]));
    }
    // a file without any line feed: nothing is processed
    fs::write(&f, b"1,1000000,5").unwrap();
    let out = file_mode(&f, 3, &[], None);
    assert_eq!((counter(&out, "read"), line_value(&out, "resume ")), (0, 0));
    let _ = fs::remove_file(&f);
}

#[test]
fn file_memory_mode_interpreter_equals_c_equals_expected() {
    let expected = fs::read_to_string(root().join("examples/apps/stream_engine/main.expected")).expect("main.expected");
    let i = Command::new("timeout").arg("120").arg(bin()).arg(app()).current_dir(scratch()).output().expect("interpreter");
    assert_eq!(i.status.code(), Some(0), "interpreter: {}", String::from_utf8_lossy(&i.stderr));
    let c = run_app(&[], None);
    assert_eq!(c.status.code(), Some(0));
    let err = String::from_utf8_lossy(&c.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:"), "sanitizer report: {}", err);
    let (is, cs) = (String::from_utf8_lossy(&i.stdout).to_string(), String::from_utf8_lossy(&c.stdout).to_string());
    assert_eq!(is, cs, "interpreter and C differ");
    assert_eq!(cs, expected, "output differs from main.expected");
    eprintln!("cmp interpreter C main.expected: identical ({} lines)", expected.lines().count());
}

/// Fields of one CAIMAN_STATS_JSON record.
fn stat(path: &Path, key: &str) -> u64 {
    let text = fs::read_to_string(path).expect("the stats record");
    let rest = text.split(key).nth(1).unwrap_or_else(|| panic!("no {} in {}", key, text));
    rest.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

#[test]
fn mem_allocs_and_peak_live_bytes_are_flat_at_1e5_and_1e6_churning_events() {
    let mut rows = Vec::new();
    for (n, name) in [(100000u64, "churn_1e5.txt"), (1000000u64, "churn_1e6.txt")] {
        // every line a never-seen key: n distinct keys over the run, 4,096 rows
        let f = gen(name, &["--seed", "9", "--n", &n.to_string(), "--churn", "1.0", "--bad-rate", "0"]);
        let json = scratch().join(format!("stats_{}.json", n));
        let out = file_mode(&f, 4096, &[], Some(&json));
        let ceiling = line_value(&out, "ceiling ");
        let rec = fs::read_to_string(&json).unwrap();
        eprintln!("stats record n={}: {}", n, rec.trim());
        assert_eq!(counter(&out, "read"), n);
        assert!(line_value(&out, "keys ") <= 4096);
        assert!(counter(&out, "evicted") > 0 || counter(&out, "refused") > 0);
        rows.push((n, stat(&json, "\"allocs\":"), stat(&json, "\"peak_live_bytes\":"), ceiling, stat(&json, "\"live\":")));
        let _ = fs::remove_file(&f);
    }
    eprintln!("rows (n, allocs, peak_live_bytes, ceiling, live at exit): {:?}", rows);
    assert_eq!(rows[0].1, rows[1].1, "allocs must not depend on the number of events");
    assert_eq!(rows[0].2, rows[1].2, "peak_live_bytes must not depend on the number of events");
    assert!(rows[1].2 <= rows[1].3 + 4096 + 4096, "peak {} above the ceiling {} plus the I/O buffer", rows[1].2, rows[1].3);
}

#[test]
fn mem_same_input_same_crc_and_different_configurations_differ() {
    let f = gen("det.txt", &["--seed", "7", "--n", "50000", "--churn", "0.2"]);
    let a = file_mode(&f, 4096, &[], None);
    let b = file_mode(&f, 4096, &[], None);
    assert_eq!(a, b, "two runs of the same file must print the same bytes");
    let crc = |o: &str| o.lines().find(|l| l.starts_with("state crc32c=")).unwrap().to_string();
    let small = file_mode(&f, 4096, &["64"], None);
    let mid = file_mode(&f, 4096, &["1024"], None);
    eprintln!("state crcs: 4096 keys {}, 64 keys {}, 1024 keys {}", crc(&a), crc(&small), crc(&mid));
    assert_ne!(crc(&a), crc(&small));
    assert_ne!(crc(&a), crc(&mid));
    assert_ne!(crc(&small), crc(&mid));
    let _ = fs::remove_file(&f);
}

#[test]
fn mem_hostile_file_exits_zero_and_counters_sum_to_the_complete_lines() {
    let f = gen("hostile.bin", &["--hostile", "--seed", "5"]);
    let complete = lines_in(&f);
    let want = model(&f, &[]);
    let mut first: Option<String> = None;
    for chunk in [1usize, 4096, 1048576] {
        let out = file_mode(&f, chunk, &[], None);
        let sum: u64 = ["applied", "late", "future", "bad", "refused"].iter().map(|n| counter(&out, n)).sum();
        assert_eq!(counter(&out, "read"), complete, "chunk {}", chunk);
        assert_eq!(sum, complete, "chunk {}: applied + late + future + bad + refused", chunk);
        assert_eq!(comparable(&out), want, "chunk {} differs from the model", chunk);
        match &first {
            None => first = Some(out),
            Some(o) => assert_eq!(&out, o, "chunk {}", chunk),
        }
    }
    eprintln!("hostile file: {} complete lines, exit 0, sanitizer clean, model mismatch 0, 3 chunk sizes equal", complete);
    let _ = fs::remove_file(&f);
}

/// B-1438: full 5,000-event policy model runs (trimmed in runner unit `stream_346_policy_c.cm` to stay <30 s under load)
/// stay covered on the C engine under ASan/UBSan + leak detection here.
#[test]
fn policy_c_full_5000_model_on_c_engine() {
    let src = fs::read_to_string(root().join("prototype/tests/testing/std/stream_346_policy_c.cm")).expect("read policy_c");
    let prefix = src.split("\ntest ").next().expect("policy_c helper prefix");
    let main_prog = format!(
        "{prefix}\n\
         pub fn main() {{\n\
             let ca = mk(60000, 10000, 60000, 1099511627776, 64, 100, 5);\n\
             var sa = se_new(ca);\n\
             let ma = run_model(ca, sa, 5000, 40, 346);\n\
             let cb = mk(30000, 5000, 20000, 30000, 16, 50, 3);\n\
             var sb = se_new(cb);\n\
             let mb = run_model(cb, sb, 5000, 40, 346);\n\
             let cc = mk(100000, 25000, 50000, 200000, 24, 24, 4);\n\
             var sc = se_new(cc);\n\
             let mc = run_model(cc, sc, 5000, 60, 346);\n\
             print(ma, mb, mc, se_stat(sb, 6), se_stat(sc, 5));\n\
         }}\n"
    );
    let dir = scratch();
    let cm = dir.join("policy_c_5000.cm");
    let c = dir.join("policy_c_5000.c");
    let exe = dir.join("policy_c_5000");
    fs::write(&cm, main_prog).expect("write policy_c_5000.cm");
    let emit = Command::new(bin()).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let run = Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    let err = String::from_utf8_lossy(&run.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("runtime error:"), "sanitizer: {err}");
    assert_eq!(run.status.code(), Some(0), "{err}");
    let out = String::from_utf8_lossy(&run.stdout).trim().to_string();
    let nums: Vec<i64> = out.split_whitespace().map(|s| s.parse().expect("int")).collect();
    assert_eq!((nums[0], nums[1], nums[2]), (0, 0, 0), "model mismatch in 5000-event run: {out}");
    assert!(nums[3] > 50 && nums[4] > 0, "expected evictions > 50 and refusals > 0: {out}");
    let _ = fs::remove_file(&cm);
    let _ = fs::remove_file(&c);
    let _ = fs::remove_file(&exe);
}
