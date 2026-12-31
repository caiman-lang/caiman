//! Lane 308 (B-963) check C4, C engine only (the interpreter has no counters): the CSV reader of std/csv.cm holds the same
//! memory however many records it reads, because it never holds the file.
//!
//! The program generates N records on the fly (`i,"a,b""c<i mod 10>",z`), puts them in a chunk of about 4,000 bytes, feeds
//! the chunk to a reader with a window of 4,096 bytes and a `max_field` of 1,024, and drains the events; it prints the record
//! count, the field count, the sum of the first field, the summed length of the quoted field, and the error code. The
//! test builds it with `--emit-c` and `gcc -O0 -fsanitize=undefined,address -Wall -Werror`, runs it with `CAIMAN_STATS_JSON` set and
//! `ASAN_OPTIONS=detect_leaks=1` (no sanitizer report allowed), for N = 10,000 and N = 100,000, and asserts that
//!  - each run prints the closed-form numbers: N records, 3 N fields, N (N - 1) / 2, 6 N, no error;
//!  - `peak_live_bytes` of the two runs differs by at most 4,096;
//!  - `peak_live_bytes` is at most 65,536 (the larger input is about 2.4 MB of text).
//! No time is measured. Generated files go to `scratch/csv_308/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/csv_308");
    fs::create_dir_all(&dir).expect("create scratch/csv_308");
    dir
}

fn program(n: u64) -> String {
    format!(
        r#"import std.io;
import std.data;
import std.csv;

pub fn main() {{
    let n = {n};
    var s = csv_new(44, 4096, 1024, 8, 0);
    var chunk = bytes_with_cap(8192);
    var fld = bytes_with_cap(64);
    var i = 0;
    var recs = 0;
    var fields = 0;
    var sum = 0;
    var qlen = 0;
    var err = 0;
    var more = true;
    while more {{
        bytes_clear(chunk);
        while i < n && bytes_len(chunk) < 4000 {{
            io_w_int(chunk, i);
            io_w_text(chunk, ",\"a,b\"\"c");
            io_w_int(chunk, i % 10);
            io_w_text(chunk, "\",z\n");
            i = i + 1;
        }}
        if bytes_len(chunk) > 0 {{
            discard csv_feed(s, chunk, 0, bytes_len(chunk));
        }} else {{
            csv_end(s);
            more = false;
        }}
        var e = csv_next(s);
        while e != 0 && e != 3 && e != -1 {{
            if e == 1 {{
                fields = fields + 1;
                if csv_col(s) == 0 {{
                    discard csv_field_into(s, fld);
                    sum = sum + opt_or(csv_int(fld), 0);
                }} else if csv_col(s) == 1 {{
                    qlen = qlen + csv_field_len(s);
                }}
            }} else if e == 2 {{
                recs = recs + 1;
            }}
            e = csv_next(s);
        }}
        if e == -1 {{
            err = csv_err(s);
            more = false;
        }}
    }}
    print(recs);
    print(fields);
    print(sum);
    print(qlen);
    print(err);
}}
"#
    )
}

struct Run {
    nums: Vec<u64>,
    peak: u64,
}

fn run(n: u64) -> Run {
    let name = format!("csv_{n}");
    let dir = scratch();
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, program(n)).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(&name);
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
        .arg("600")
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
    assert_eq!(nums.len(), 5, "{name}: five printed numbers expected, got {nums:?}");
    Run { nums, peak: peak_of(&json) }
}

fn peak_of(json: &Path) -> u64 {
    let text = fs::read_to_string(json).expect("the stats record");
    let rest = text.split("\"peak_live_bytes\":").nth(1).expect("peak_live_bytes in the record");
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().expect("a number")
}

fn expect(n: u64, r: &Run) {
    assert_eq!(r.nums, vec![n, 3 * n, n * (n - 1) / 2, 6 * n, 0], "N = {n}: records, fields, sum, quoted length, error");
}

#[test]
fn the_reader_holds_the_same_memory_for_10k_and_100k_records() {
    let a = run(10_000);
    let b = run(100_000);
    expect(10_000, &a);
    expect(100_000, &b);
    eprintln!("csv_308: N=10000 peak_live_bytes={} ; N=100000 peak_live_bytes={}", a.peak, b.peak);
    let diff = if a.peak > b.peak { a.peak - b.peak } else { b.peak - a.peak };
    assert!(diff <= 4_096, "peak_live_bytes differs by {diff} (> 4096): {} versus {}", a.peak, b.peak);
    assert!(a.peak <= 65_536 && b.peak <= 65_536, "peak_live_bytes above 65536: {} and {}", a.peak, b.peak);
}
