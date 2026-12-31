//! Lane 307 (C4): the streaming JSON reader of std/jsonstream.cm holds memory by its window, not by the document.
//!
//! Two programs are generated here, emitted as C (`--emit-c`), built with `gcc -O0 -fsanitize=undefined,address` and run
//! with `ASAN_OPTIONS=detect_leaks=1` and `CAIMAN_STATS_JSON=PATH` (docs/spec/STATS_JSON.md, `peak_live_bytes`).
//!   1. records: N newline-delimited records are built one after another into ONE reused 4,096-byte buffer and fed to a
//!      reader with a 4,096-byte window and a 1,024-byte token limit (multi mode). N = 10,000 and N = 100,000. The program
//!      prints the record count and two checksums; the test compares them with closed forms and asserts that
//!      `peak_live_bytes` of the two runs differs by at most 4,096.
//!   2. long: one JSON array of 1,400,000 eight-digit numbers (12.6 MB, more than 10 MiB) built by a loop through a
//!      1,024-byte buffer and read with a window of 64 bytes and a token limit of 32; no error, the count and the sum are
//!      the closed forms.
//! Generated files go to `scratch/json_stream_307/` (git-ignored). No timing is claimed.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/json_stream_307");
    fs::create_dir_all(&dir).expect("create scratch/json_stream_307");
    dir
}

const RECORDS: &str = r#"
import std.io;
import std.jsonstream;

// {"id":i,"v":[i%10,i%7],"s":"x<i%100>"} and a newline
fn record(w: var Bytes, i: Int) {
    io_w_text(w, "{\"id\":");
    io_w_int(w, i);
    io_w_text(w, ",\"v\":[");
    io_w_int(w, i % 10);
    io_w_text(w, ",");
    io_w_int(w, i % 7);
    io_w_text(w, "],\"s\":\"x");
    io_w_int(w, i % 100);
    io_w_text(w, "\"}\n");
}

pub fn main() {
    let n = 10000;
    var s = jsr_new(4096, 1024, true);
    var buf = bytes_with_cap(4096);
    var gen = 0;
    var cpos = 0;
    var key = 0;
    var records = 0;
    var id_sum = 0;
    var v_sum = 0;
    var s_bytes = 0;
    var err = 0;
    var fin = false;
    while !fin {
        let ev = jsr_next(s);
        if ev == 0 {
            if cpos < bytes_len(buf) {
                cpos = cpos + jsr_feed(s, buf, cpos, bytes_len(buf) - cpos);
            } else if gen < n {
                bytes_clear(buf);
                while gen < n && bytes_len(buf) < 3000 {
                    record(buf, gen);
                    gen = gen + 1;
                }
                cpos = 0;
            } else {
                jsr_end(s);
            }
        } else if ev == 5 {
            var k = bytes_with_cap(8);
            discard jsr_str_into(s, k);
            key = 0;
            if k == bytes_from_str("id") {
                key = 1;
            }
        } else if ev == 6 {
            var t = bytes_with_cap(8);
            discard jsr_str_into(s, t);
            s_bytes = s_bytes + bytes_len(t);
        } else if ev == 7 {
            let v = match jsr_int(s) { Some(x) => x, None => 0 };
            if key == 1 {
                id_sum = id_sum + v;
                key = 0;
            } else {
                v_sum = v_sum + v;
            }
        } else if ev == 12 {
            records = records + 1;
        } else if ev == 11 {
            fin = true;
        } else if ev == -1 {
            err = jsr_err(s);
            fin = true;
        }
    }
    print("records", records, "id_sum", id_sum, "v_sum", v_sum, "s_bytes", s_bytes, "err", err);
}
"#;

const LONG: &str = r#"
import std.io;
import std.jsonstream;

pub fn main() {
    let m = 1400000;
    var s = jsr_new(64, 32, false);
    var buf = bytes_with_cap(1024);
    var gen = 0;
    var started = false;
    var closed = false;
    var cpos = 0;
    var count = 0;
    var sum = 0;
    var err = 0;
    var total = 0;
    var fin = false;
    while !fin {
        let ev = jsr_next(s);
        if ev == 0 {
            if cpos < bytes_len(buf) {
                cpos = cpos + jsr_feed(s, buf, cpos, bytes_len(buf) - cpos);
            } else if !closed {
                bytes_clear(buf);
                if !started {
                    io_w_text(buf, "[");
                    started = true;
                }
                while gen < m && bytes_len(buf) < 1000 {
                    if gen > 0 {
                        io_w_text(buf, ",");
                    }
                    io_w_int(buf, 10000000 + gen);
                    gen = gen + 1;
                }
                if gen >= m {
                    io_w_text(buf, "]");
                    closed = true;
                }
                total = total + bytes_len(buf);
                cpos = 0;
            } else {
                jsr_end(s);
            }
        } else if ev == 7 {
            count = count + 1;
            sum = sum + match jsr_int(s) { Some(x) => x, None => 0 };
        } else if ev == 11 {
            fin = true;
        } else if ev == -1 {
            err = jsr_err(s);
            fin = true;
        }
    }
    print("count", count, "sum", sum, "err", err, "bytes", total);
}
"#;

struct Run {
    stdout: String,
    peak_live_bytes: u64,
}

/// Emits `src` as C, builds it with sanitizers and runs it; asserts a clean exit and no sanitizer report.
fn build_and_run(name: &str, src: &str) -> Run {
    let dir = scratch();
    let cm = dir.join(format!("{name}.cm"));
    fs::write(&cm, src).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "{name}: --emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "{name}: gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let stats = dir.join(format!("{name}.stats.json"));
    let _ = fs::remove_file(&stats);
    let out = Command::new("timeout")
        .arg("600")
        .arg(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS_JSON", &stats)
        .output()
        .expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("LeakSanitizer") && !stderr.contains("runtime error:"), "{name}: sanitizer report: {stderr}");
    assert_eq!(out.status.code(), Some(0), "{name}: exit status; stderr: {stderr}");
    let json = fs::read_to_string(&stats).expect("the stats record");
    let peak = json
        .split("\"peak_live_bytes\":")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|d| d.parse::<u64>().ok())
        .expect("peak_live_bytes in the stats record");
    Run { stdout: String::from_utf8_lossy(&out.stdout).to_string(), peak_live_bytes: peak }
}

/// Sum of i % m for i in 0..n.
fn mod_sum(n: u64, m: u64) -> u64 {
    let r = n % m;
    (n / m) * (m * (m - 1) / 2) + r * (r.saturating_sub(1)) / 2
}

fn records_run(n: u64) -> Run {
    let src = RECORDS.replace("let n = 10000;", &format!("let n = {n};"));
    let run = build_and_run(&format!("records_{n}"), &src);
    let (id, v) = (n * (n - 1) / 2, mod_sum(n, 10) + mod_sum(n, 7));
    // the "s" strings are x0 .. x99: 2 bytes for i % 100 < 10, 3 bytes otherwise
    let s_bytes = (n / 100) * (10 * 2 + 90 * 3) + {
        let r = n % 100;
        (0..r).map(|k| if k < 10 { 2 } else { 3 }).sum::<u64>()
    };
    let want = format!("records {n} id_sum {id} v_sum {v} s_bytes {s_bytes} err 0");
    assert!(run.stdout.contains(&want), "records_{n}: want `{want}`, got `{}`", run.stdout.trim());
    run
}

#[test]
fn json_stream_307_peak_live_bytes_does_not_grow_with_the_document() {
    let small = records_run(10_000);
    let large = records_run(100_000);
    eprintln!(
        "json_stream_307 records: N=10000 peak_live_bytes={} ; N=100000 peak_live_bytes={} (gcc -O0 + ASan/UBSan, window 4096, max_token 1024)",
        small.peak_live_bytes, large.peak_live_bytes
    );
    let diff = small.peak_live_bytes.abs_diff(large.peak_live_bytes);
    assert!(diff <= 4096, "peak_live_bytes grew with the document: {} vs {}", small.peak_live_bytes, large.peak_live_bytes);
}

#[test]
fn json_stream_307_a_document_of_more_than_10_mib_passes_through_a_64_byte_window() {
    let run = build_and_run("long_12mb", LONG);
    let m: u64 = 1_400_000;
    let sum = m * 10_000_000 + m * (m - 1) / 2;
    // 8 digits per number, a comma between numbers, and the two brackets
    let bytes = m * 8 + (m - 1) + 2;
    assert!(bytes > 10 * 1024 * 1024);
    let want = format!("count {m} sum {sum} err 0 bytes {bytes}");
    assert!(run.stdout.contains(&want), "want `{want}`, got `{}`", run.stdout.trim());
    eprintln!("json_stream_307 long: {bytes} bytes, window 64, peak_live_bytes={}", run.peak_live_bytes);
    assert!(run.peak_live_bytes < 64 * 1024, "the 64-byte window run held {} bytes", run.peak_live_bytes);
}
