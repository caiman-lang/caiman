//! Lane 413 (B-1167; DECISIONS 117.413): `http_reset` of std/http.cm no longer moves the unread tail of the window at every
//! message end. The program tests/host/http_413_burst.cm feeds a burst of N pipelined requests into a 65,536-byte window with one
//! `http_feed` and resets after each message. C1 (a) the interpreter's `ops:` count (CAIMAN_OPS=1, DECISIONS 17.5; an operation
//! count, not a time) grows at most 4.5 times from N = 200 to N = 800 (a linear cost gives about 4; the copy of the tail at every
//! reset made it 10.4 on the base); (b) the message count equals N; (c) the interpreter and `--run-c` print the same bytes.
//! Generated files go to `scratch/` (git-ignored); the program is not copied.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/http_burst_413"), "run"))
        .clone()
}

fn compact_program() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let p = scratch().join("http_413_compact_1024.cm");
        let src = r#"import std.http;
import std.data;
import std.io;

fn want(): Int {
    match parse_int(arg(0)) {
        Ok(n) => { n },
        Err(_) => { 200 },
    }
}

fn main() {
    let n = want();
    var burst = bytes_with_cap(40 * n + 8);
    var i = 0;
    while i < n {
        io_w_text(burst, "GET /m");
        io_w_int(burst, i);
        io_w_text(burst, " HTTP/1.1\r\nHost: h\r\n\r\n");
        i = i + 1;
    }
    let total = bytes_len(burst);
    var s = http_new(0, 1024, 512, 64, 100000, 0);
    var pos = 0;
    var fed = 0;
    var seen = 0;
    var sum = 0;
    var t = bytes_with_cap(32);
    var guard = 0;
    while guard < 30 * n + 200 {
        guard = guard + 1;
        if pos < total {
            let rem = total - pos;
            let step = if rem > 256 { 256 } else { rem };
            let got = http_feed(s, burst, pos, step);
            if got > 0 {
                pos = pos + got;
                fed = fed + got;
            }
        }
        let ev = http_next(s);
        if ev == 5 {
            bytes_clear(t);
            http_target_into(s, t);
            var k = 0;
            while k < bytes_len(t) {
                sum = (sum * 31 + widen(bytes_get(t, k))) % 1000000007;
                k = k + 1;
            }
            seen = seen + 1;
            http_reset(s);
        } else if ev < 0 {
            break;
        } else if ev == 0 && pos >= total {
            break;
        }
    }
    print("N", n, "fed", fed - total, "messages", seen, "checksum", sum);
}
"#;
        fs::write(&p, src).expect("write compact burst program");
        p
    })
    .clone()
}

fn program() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/host/http_413_burst.cm")
}

fn run_prog(prog: PathBuf, args: &[&str], n: u32, ops: bool) -> Output {
    let mut c = Command::new(BIN);
    c.args(args).arg(prog).arg(n.to_string()).env_remove("CAIMAN_TRACE").env_remove("CAIMAN_OPS");
    if ops {
        c.env("CAIMAN_OPS", "1");
    }
    let o = common::output_within(&mut c, common::scaled(300), "caiman-proto").unwrap_or_else(|m| panic!("{m}"));
    assert!(o.status.success(), "{args:?} N={n}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    o
}

fn run(args: &[&str], n: u32, ops: bool) -> Output {
    run_prog(program(), args, n, ops)
}

fn ops_of(o: &Output) -> u64 {
    let err = String::from_utf8_lossy(&o.stderr);
    let line = err.lines().find(|l| l.starts_with("ops: ")).unwrap_or_else(|| panic!("no ops line in {err}"));
    line["ops: ".len()..].trim().parse().expect("the ops count")
}

fn out_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim_end().to_string()
}

/// C1: the cost of a burst is linear in the number of messages.
#[test]
fn c1_the_ops_of_a_burst_grow_linearly() {
    let small = ops_of(&run(&[], 200, true));
    let large = ops_of(&run(&[], 800, true));
    let ratio = large as f64 / small as f64;
    println!("ops(200) = {small}, ops(800) = {large}, ratio {ratio:.2}");
    assert!(ratio <= 4.5, "ops(800) / ops(200) = {ratio:.2} (> 4.5): http_reset costs more than O(1) a message");
}

/// C1: every message is seen, and the interpreter and the C engine print the same bytes.
#[test]
fn c1_the_count_is_n_and_the_engines_agree() {
    for n in [200u32, 800] {
        let interp = out_of(&run(&[], n, false));
        let c = out_of(&run(&["--run-c"], n, false));
        assert_eq!(interp, c, "N={n}: interpreter against --run-c");
        let words: Vec<&str> = interp.split_whitespace().collect();
        assert_eq!(&words[..6], ["N", &n.to_string(), "fed", "0", "messages", &n.to_string()], "N={n}: {interp}");
        assert_eq!(words[6], "checksum", "N={n}: {interp}");
    }
}

/// B-1585: second burst row at a 1024-byte window (~27 KiB total across 800 requests) that repeatedly triggers `_http_compact`
/// and checks both linear ops growth (matching ~4.07x probe) and interpreter vs `--run-c` agreement.
#[test]
fn c2_compacting_window_ops_grow_linearly() {
    let small = ops_of(&run_prog(compact_program(), &[], 200, true));
    let large = ops_of(&run_prog(compact_program(), &[], 800, true));
    let ratio = large as f64 / small as f64;
    println!("compact_1024: ops(200) = {small}, ops(800) = {large}, ratio {ratio:.2}");
    assert!(ratio <= 4.5, "compact_1024 ops(800) / ops(200) = {ratio:.2} (> 4.5): compaction cost grew superlinearly");
}

#[test]
fn c2_compacting_window_count_and_engines_agree() {
    for n in [200u32, 800] {
        let interp = out_of(&run_prog(compact_program(), &[], n, false));
        let c = out_of(&run_prog(compact_program(), &["--run-c"], n, false));
        assert_eq!(interp, c, "compact_1024 N={n}: interpreter against --run-c");
        let words: Vec<&str> = interp.split_whitespace().collect();
        assert_eq!(&words[..6], ["N", &n.to_string(), "fed", "0", "messages", &n.to_string()], "compact_1024 N={n}: {interp}");
        assert_eq!(words[6], "checksum", "compact_1024 N={n}: {interp}");
    }
}
