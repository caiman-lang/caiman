//! Lane 373 (B-1053, docs/spec/STATS_JSON.md section 5): the builtin `runtime_stat(i: Int): Int with Clock`, which reads
//! counter number i of the caiman-stats/1 record from inside a program.
//!
//! * C1 `c1_*`: the values on the C engine (`tests/host/runtime_stat.cm`, built with ASan and UBSan, both reactor modes): a
//!   loop of 1,000 `bytes_new` raises counter 3 by exactly 1,000, ten `file_append` calls raise counter 18 by exactly 10,
//!   one `file_create` raises counter 23 by exactly 1, counter 33 is 0, and the system-call kinds read last equal the
//!   record the run writes at exit.
//! * C2 `c2_*`: the interface and the engines (`tests/host/runtime_stat_range.cm` and small programs): -1 outside 0 to 33
//!   on the interpreter, `--run-mir` and C; 0 in range on the first two; E0301 without `Clock`; E0408 in an `idempotent fn`;
//!   the count and type errors; the name in `--emit-mir`; the same `ops:` as `monotonic_ms()`.
//! * C4 `c4_*`: the index table of docs/spec/STATS_JSON.md section 5 equals `rt_stats_names` of runtime/rt_stats.h.
//!
//! Generated files go to `scratch/runtime_stat_373/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&root().join("scratch/runtime_stat_373"), "run"))
}

fn host(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/host").join(format!("{name}.cm"))
}

fn write(name: &str, src: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let p = scratch().join(format!("{}_{}.cm", name, NEXT.fetch_add(1, Ordering::SeqCst)));
    fs::write(&p, src).expect("write the program");
    p
}

fn run(mut cmd: Command, what: &str) -> Output {
    common::output_within(&mut cmd, common::scaled(300), what).unwrap_or_else(|m| panic!("{m}"))
}

fn bin(args: &[&str], cm: &Path) -> Output {
    let mut c = Command::new(BIN);
    c.args(args).arg(cm).env_remove("CAIMAN_TRACE");
    run(c, "caiman-proto")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// `--emit-c`, then gcc with the sanitizers, as the other host tests do. Panics with the compiler's text on failure.
fn build_c(cm: &Path) -> PathBuf {
    let c = cm.with_extension("c");
    let emit = Command::new(BIN).arg("--emit-c").arg(cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit));
    let exe = cm.with_extension("");
    let cc = Command::new("gcc")
        .args(["-O0", "-g", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    exe
}

/// The integers a program printed, one per line (a trace prefix, if any, is dropped: the last word of the line is read).
fn ints(o: &Output) -> Vec<i64> {
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_whitespace().last()?.parse().ok()).collect()
}

/// The value of `key` in a one-line record.
fn record_value(rec: &str, key: &str) -> u64 {
    let at = rec.find(&format!("\"{key}\":")).unwrap_or_else(|| panic!("no {key} in {rec}")) + key.len() + 3;
    rec[at..].split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

const KINDS: [&str; 9] = ["sys_read", "sys_write", "sys_pread", "sys_fsync", "sys_poll", "sys_accept", "sys_open", "sys_close", "sys_other"];

/// C1: the values on the C engine, in both reactor modes.
#[test]
fn c1_the_counters_read_in_the_program_match_the_work_it_did_and_the_record() {
    let exe = build_c(&host("runtime_stat").pipe_copy("runtime_stat_c1"));
    for epoll in ["0", "1"] {
        let data = scratch().join(format!("c1_{epoll}.dat"));
        let json = scratch().join(format!("c1_{epoll}.json"));
        let _ = fs::remove_file(&json);
        let mut c = Command::new(&exe);
        c.arg(&data).env_remove("CAIMAN_TRACE").env("CAIMAN_EPOLL", epoll).env("CAIMAN_STATS_JSON", &json);
        let o = run(c, "runtime_stat");
        assert!(o.status.success(), "epoll {epoll}: {}", text(&o));
        let v = ints(&o);
        // 1000 bytes_new calls; at least 1000 allocs; the buffers' bytes; one file_create; ten file_append; frames_inline;
        // then allocs, frees, peak_live_bytes and the nine system-call kinds read last.
        assert_eq!(v.len(), 18, "epoll {epoll}: {v:?}");
        assert_eq!(v[0], 1000, "epoll {epoll}: counter 3 (bytes_new) moved by 1000");
        assert!(v[1] >= 1000, "epoll {epoll}: counter 0 (allocs) moved by {}", v[1]);
        assert_eq!(v[2], 8000);
        assert_eq!(v[3], 1, "epoll {epoll}: counter 23 (sys_open) moved by one file_create");
        assert_eq!(v[4], 10, "epoll {epoll}: counter 18 (sys_write) moved by ten file_append");
        assert_eq!(v[5], 0, "epoll {epoll}: counter 33 (frames_inline)");
        let rec = fs::read_to_string(&json).expect("the record");
        for (k, name) in KINDS.iter().enumerate() {
            assert_eq!(v[9 + k] as u64, record_value(&rec, name), "epoll {epoll}: {name} read in the program against the record at exit");
        }
        for (k, name) in [(6, "allocs"), (7, "frees"), (8, "peak_live_bytes")] {
            assert!(record_value(&rec, name) >= v[k] as u64, "epoll {epoll}: {name} of the record is below the value read in the program");
        }
    }
}

trait PipeCopy {
    fn pipe_copy(self, name: &str) -> PathBuf;
}

impl PipeCopy for PathBuf {
    /// The program copied to this test's scratch under `name`, so its build is its own.
    fn pipe_copy(self, name: &str) -> PathBuf {
        let dst = scratch().join(format!("{name}.cm"));
        fs::copy(&self, &dst).expect("copy the program");
        dst
    }
}

/// C1: without a path argument the file steps are skipped and the loop figures are the same.
#[test]
fn c1_without_an_argument_the_loop_figures_hold() {
    let exe = build_c(&host("runtime_stat").pipe_copy("runtime_stat_c1b"));
    let mut c = Command::new(&exe);
    c.env_remove("CAIMAN_TRACE");
    let o = run(c, "runtime_stat");
    assert!(o.status.success(), "{}", text(&o));
    let v = ints(&o);
    assert_eq!(v.len(), 18, "{v:?}");
    assert_eq!((v[0], v[2], v[3], v[4], v[5]), (1000, 8000, 0, 0, 0), "{v:?}");
}

/// C2: -1 outside 0 to 33 on the interpreter, `--run-mir` and C; 0 in range on the first two.
#[test]
fn c2_out_of_range_is_minus_one_on_every_engine_and_in_range_is_zero_without_counters() {
    let cm = host("runtime_stat_range");
    for engine in [&[][..], &["--run-mir"][..], &["--run-c"][..]] {
        let o = bin(engine, &cm);
        assert!(o.status.success(), "{engine:?}: {}", text(&o));
        let v = ints(&o);
        assert_eq!(v.len(), 4 + 34, "{engine:?}: {v:?}");
        assert_eq!(v[..4], [-1, -1, -1, -1], "{engine:?}");
        if engine.first() == Some(&"--run-c") {
            assert!(v[4..].iter().all(|n| *n >= 0), "{engine:?}: {v:?}");
            assert_eq!(v[4 + 33], 0, "{engine:?}: counter 33 is the zero slot");
        } else {
            assert!(v[4..].iter().all(|n| *n == 0), "{engine:?}: {v:?}");
        }
    }
}

/// C2: the effect, Idempotent, the argument count and type.
#[test]
fn c2_clock_effect_idempotence_and_argument_errors() {
    let no_clock = "pub fn main() {\n    print(runtime_stat(0));\n}\n";
    for (i, args) in [&[][..], &["--emit-c"][..]].iter().enumerate() {
        let cm = write(&format!("neg_clock_{i}"), no_clock);
        let o = bin(args, &cm);
        assert!(!o.status.success() && text(&o).contains("E0301"), "{args:?}: {}", text(&o));
    }
    let idem = "idempotent fn peek(): Int with Clock {\n    runtime_stat(0)\n}\npub fn main() with Clock {\n    print(peek());\n}\n";
    let o = bin(&[], &write("neg_idem", idem));
    assert!(!o.status.success() && text(&o).contains("E0408"), "{}", text(&o));
    // The same codes as the neighbour `monotonic_ms` / `bytes_len` give for the same mistakes.
    for (what, bad, code) in [("none", "runtime_stat()", "E1403"), ("two", "runtime_stat(1, 2)", "E1403"), ("bool", "runtime_stat(true)", "E14")] {
        let src = format!("pub fn main() with Clock {{\n    print({bad});\n}}\n");
        for (i, args) in [&[][..], &["--emit-c"][..]].iter().enumerate() {
            let o = bin(args, &write(&format!("neg_{what}_{i}"), &src));
            assert!(!o.status.success() && text(&o).contains(code), "{bad} {args:?}: {}", text(&o));
        }
    }
}

/// C2: the name is in the MIR text.
#[test]
fn c2_emit_mir_shows_the_name() {
    let src = "pub fn main() with Clock {\n    print(runtime_stat(3));\n}\n";
    let o = bin(&["--emit-mir"], &write("mir", src));
    assert!(o.status.success() && text(&o).contains("runtime_stat"), "{}", text(&o));
}

/// The `ops:` count of a run (stderr, with CAIMAN_OPS=1).
fn ops(args: &[&str], cm: &Path) -> String {
    let mut c = Command::new(BIN);
    c.args(args).arg(cm).env_remove("CAIMAN_TRACE").env("CAIMAN_OPS", "1");
    let o = run(c, "caiman-proto");
    assert!(o.status.success(), "{args:?}: {}", text(&o));
    String::from_utf8_lossy(&o.stderr).lines().find(|l| l.starts_with("ops: ")).unwrap_or_else(|| panic!("no ops line: {}", text(&o))).to_string()
}

/// C2: the call accounts what `monotonic_ms()` does, plus the one operation of its literal argument (the AST engine and
/// `--run-mir` count a literal as one operation, as for `int_str(3)`); the count does not depend on the index. The C engine
/// has no `ops:` line: its `self.tk(1)` is the same call as the clocks' (see the hunk in cgen.rs, checked by reading).
#[test]
fn c2_one_call_costs_the_ops_of_monotonic_ms_plus_its_literal() {
    let mk = |call: &str| format!("pub fn main() with Clock {{\n    let t = {call};\n    print(t - t);\n}}\n");
    let stat = write("ops_stat", &mk("runtime_stat(3)"));
    let stat33 = write("ops_stat33", &mk("runtime_stat(33)"));
    let mono = write("ops_mono", &mk("monotonic_ms()"));
    for engine in [&[][..], &["--run-mir"][..]] {
        let n: u64 = ops(engine, &mono)["ops: ".len()..].parse().unwrap();
        assert_eq!(ops(engine, &stat), format!("ops: {}", n + 1), "{engine:?}");
        assert_eq!(ops(engine, &stat33), format!("ops: {}", n + 1), "{engine:?}");
    }
}

/// C4: the 34 names of `rt_stats_names` in order.
fn names_of_the_runtime() -> Vec<String> {
    let h = fs::read_to_string(root().join("runtime/rt_stats.h")).expect("read runtime/rt_stats.h");
    let line = h.lines().find(|l| l.contains("rt_stats_names[RT_STATS_N] = {")).expect("the rt_stats_names line");
    let body = &line[line.find('{').unwrap() + 1..line.rfind('}').unwrap()];
    body.split(',').map(|s| s.trim().trim_matches('"').to_string()).collect()
}

/// C4: the rows `| N | `name` | ... |` under the heading of section 5 of docs/spec/STATS_JSON.md.
fn names_of_the_doc() -> Vec<(usize, String)> {
    let d = fs::read_to_string(root().join("docs/spec/STATS_JSON.md")).expect("read docs/spec/STATS_JSON.md");
    let sec = d.split("\n## 5. Reading a counter from a program").nth(1).expect("section 5 of STATS_JSON.md");
    let sec = sec.split("\n## ").next().unwrap();
    sec.lines()
        .filter_map(|l| {
            let cells: Vec<&str> = l.split('|').map(str::trim).collect();
            let n: usize = cells.get(1)?.parse().ok()?;
            Some((n, cells.get(2)?.trim_matches('`').to_string()))
        })
        .collect()
}

#[test]
fn c4_the_index_table_of_the_doc_equals_rt_stats_names() {
    let names = names_of_the_runtime();
    assert_eq!(names.len(), 34, "{names:?}");
    let doc = names_of_the_doc();
    let want: Vec<(usize, String)> = names.into_iter().enumerate().collect();
    assert_eq!(doc, want, "the index table of STATS_JSON.md section 5 against rt_stats_names");
}
