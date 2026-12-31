//! Lane 332 (B-977) check C3, C engine only (the interpreter has no counters): the rows mode of std/jsondecode.cm holds
//! the memory of its input window and one slots buffer, however many rows it decodes.
//!
//! The program generates N rows of a JSON array on the fly (`{"id":I,"amt":A,"country":"ES"}`; every row with I mod 7 = 3
//! has the string "x" for the amount and is rejected), feeds them in chunks of about 4,000 bytes to a rows reader whose
//! window is exactly the body size (`jd_rows_new`, `jd_rows_feed`, `jd_rows_end`), decodes them through `jd_rows_next`
//! into one reused slots buffer, and prints the row count, the good rows, the sum of the amounts of good rows, the sum
//! of their ids, and the rejected rows. The test builds it with `--emit-c` and `gcc -O0 -fsanitize=undefined,address
//! -Wall -Werror`, runs it with `CAIMAN_STATS_JSON` set and `ASAN_OPTIONS=detect_leaks=1` (no sanitizer report allowed),
//! for N = 1,000 and N = 10,000 (both bodies under the 1,048,576-byte window), and asserts that
//!  - each run prints the closed-form numbers computed here by a plain loop;
//!  - `peak_live_bytes` of the larger run exceeds that of the smaller by at most the extra body bytes plus 4,096.
//! The body sizes and the peaks are printed; no time is measured. Generated files go to `scratch/jsondecode_332/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/jsondecode_332");
    fs::create_dir_all(&dir).expect("create scratch/jsondecode_332");
    dir
}

fn row(i: u64) -> String {
    let amt = if i % 7 == 3 { "\"x\"".to_string() } else { (i % 100).to_string() };
    let country = if i % 2 == 0 { "ES" } else { "FR" };
    format!("{{\"id\":{i},\"amt\":{amt},\"country\":\"{country}\"}}")
}

/// The exact length of the body the program generates for n rows.
fn body_len(n: u64) -> u64 {
    let rows: u64 = (0..n).map(|i| row(i).len() as u64).sum();
    2 + (n - 1) + rows
}

fn program(n: u64) -> String {
    let window = body_len(n);
    format!(
        r#"import std.io;
import std.data;
import std.jsondecode;

pub fn main() {{
    let n = {n};
    var sc = jd_schema(4);
    discard jd_add_int(sc, -1, "id", 0);
    discard jd_add_int(sc, -1, "amt", 0);
    discard jd_add_str(sc, -1, "country", 0, 4);
    discard jd_add_str(sc, -1, "note", 1, 8);
    var r = jd_rows_new({window}, false);
    var chunk = bytes_with_cap(8192);
    var i = 0;
    var fed = 0;
    while i < n || fed == 0 {{
        bytes_clear(chunk);
        if i == 0 {{
            io_w_text(chunk, "[");
        }}
        while i < n && bytes_len(chunk) < 4000 {{
            if i > 0 {{
                io_w_text(chunk, ",");
            }}
            io_w_text(chunk, "{{\"id\":");
            io_w_int(chunk, i);
            io_w_text(chunk, ",\"amt\":");
            if i % 7 == 3 {{
                io_w_text(chunk, "\"x\"");
            }} else {{
                io_w_int(chunk, i % 100);
            }}
            io_w_text(chunk, ",\"country\":\"");
            io_w_text(chunk, if i % 2 == 0 {{ "ES" }} else {{ "FR" }});
            io_w_text(chunk, "\"}}");
            i = i + 1;
        }}
        if i == n {{
            io_w_text(chunk, "]");
        }}
        fed = fed + jd_rows_feed(r, chunk, 0, bytes_len(chunk));
    }}
    jd_rows_end(r);
    var o = bytes_new(0);
    var rows = 0;
    var good = 0;
    var sum_amt = 0;
    var sum_id = 0;
    var rej = 0;
    var c = jd_rows_next(r, sc, o, 0);
    while c > 0 {{
        rows = rows + 1;
        if c == 1 {{
            good = good + 1;
            sum_amt = sum_amt + jd_get_int(o, 1);
            sum_id = sum_id + jd_get_int(o, 0);
        }} else {{
            rej = rej + 1;
        }}
        c = jd_rows_next(r, sc, o, 0);
    }}
    print(rows);
    print(good);
    print(sum_amt);
    print(sum_id);
    print(rej);
    print(c);
    print(fed);
}}
"#
    )
}

struct Run {
    nums: Vec<i64>,
    peak: u64,
}

fn run(n: u64) -> Run {
    let name = format!("rows_{n}");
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
    let nums: Vec<i64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("step ").and_then(|r| r.split(" prints: ").nth(1)).map(|v| v.trim().to_string()))
        .map(|v| v.parse().expect("a printed number"))
        .collect();
    assert_eq!(nums.len(), 7, "{name}: seven printed numbers expected, got {nums:?}");
    Run { nums, peak: peak_of(&json) }
}

fn peak_of(json: &Path) -> u64 {
    let text = fs::read_to_string(json).expect("the stats record");
    let rest = text.split("\"peak_live_bytes\":").nth(1).expect("peak_live_bytes in the record");
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().expect("a number")
}

/// rows, good rows, sum of the amounts of good rows, sum of the ids of good rows, rejected rows, the last answer (0),
/// the bytes fed (the body length).
fn closed_form(n: u64) -> Vec<i64> {
    let (mut good, mut sum_amt, mut sum_id, mut rej) = (0i64, 0i64, 0i64, 0i64);
    for i in 0..n {
        if i % 7 == 3 {
            rej += 1;
        } else {
            good += 1;
            sum_amt += (i % 100) as i64;
            sum_id += i as i64;
        }
    }
    vec![n as i64, good, sum_amt, sum_id, rej, 0, body_len(n) as i64]
}

#[test]
fn the_rows_reader_holds_the_window_and_one_slots_buffer_for_1k_and_10k_rows() {
    let (small, large) = (1_000u64, 10_000u64);
    let (la, lb) = (body_len(small), body_len(large));
    assert!(lb < 1_048_576, "the larger body must fit the window: {lb}");
    let a = run(small);
    let b = run(large);
    assert_eq!(a.nums, closed_form(small), "N = {small}");
    assert_eq!(b.nums, closed_form(large), "N = {large}");
    eprintln!("jsondecode_332: N={small} body={la} bytes peak_live_bytes={} ; N={large} body={lb} bytes peak_live_bytes={}", a.peak, b.peak);
    let grew = b.peak as i64 - a.peak as i64;
    let allowed = (lb - la) as i64 + 4_096;
    assert!(grew <= allowed, "peak_live_bytes grew by {grew} (> {allowed}): {} versus {}", a.peak, b.peak);
}

// ---------- lane 481 (B-1596): the ceiling of 16 MiB on the slots of an array of objects ----------

/// The name helper and the imports of the lane 481 and 488 programs.
const CAP_HEAD: &str = r#"import std.io;
import std.data;
import std.jsondecode;

fn nm(i: Int): Str {
    var w = io_w_new(8);
    io_w_text(w, "f");
    io_w_int(w, i);
    match str_from_bytes(w) {
        Ok(s) => s,
        Err(_) => "?",
    }
}
"#;

/// The decode and the six numbers both programs print: the error code, the field, the offset, the slots length, the
/// number of elements the array holds (0 when the decode failed) and the capacity of the slots buffer.
const CAP_TAIL: &str = r#"    let o = jd_decode(sc, w, 0);
    print(jd_err(o));
    print(jd_err_field(o));
    print(jd_err_offset(o));
    print(bytes_len(o));
    print(jd_arr_len(o, a));
    print(bytes_cap(o));
}
"#;

/// The program of lane 481: a schema of one kind 10 field (`a`, max_count 1,048,576) with 1,023 optional Int element
/// fields, a body of 2,000 `{}` elements.
fn cap_program() -> String {
    let body = r#"
pub fn main() {
    var sc = jd_schema(1024);
    let a = jd_add_objs(sc, -1, "a", 0, 1048576);
    var i = 0;
    while i < 1023 {
        discard jd_add_int(sc, a, nm(i), 1);
        i = i + 1;
    }
    var w = io_w_new(64);
    io_w_text(w, "{\"a\":[");
    i = 0;
    while i < 2000 {
        if i > 0 {
            io_w_text(w, ",");
        }
        io_w_text(w, "{}");
        i = i + 1;
    }
    io_w_text(w, "]}");
"#;
    format!("{CAP_HEAD}{body}{CAP_TAIL}")
}

#[test]
fn the_slots_of_an_array_of_objects_stop_at_16_mib_and_the_peak_stays_near_it() {
    let (nums, peak) = run_cap("cap_481", &cap_program());
    // Limit (7) on the array (field 0) at the start of the 683rd element ({"a":[ is 6 bytes, an element and its comma 3)
    assert_eq!(&nums[..3], &[7, 0, 6 + 3 * 682], "the decode must answer Limit at the 683rd element");
    assert_eq!(nums[4], 0, "a failed decode keeps no array");
    assert!(nums[3] <= 16_777_216, "the slots buffer passed 16 MiB: {}", nums[3]);
    assert_eq!((nums[3], nums[5]), (16_774_528, 16_777_216), "the kept length and the capacity of lane 481");
    // Lane 488 (ruling 118.16 P2, D4 (a)): a buffer of 1 MiB or more grows in place (runtime/rt_bytes.h rt_bytes_grow_big),
    // so the last growth from 8 MiB to 16 MiB no longer holds both blocks: the peak is the capacity plus the body and the
    // reader windows. The bound is the clause of lane 481 C1, 16 MiB plus 4 MiB; the copy path measured 25,336,424.
    assert!(peak <= 16_777_216 + 4_194_304, "peak_live_bytes {peak} passed the ceiling plus 4 MiB (20,971,520)");
}

/// The probe of lane 481 validator 481a (FINDING 2), lane 488 check C2 (b): 1,023 optional element fields, f0 a Str of at
/// most 8,192 bytes and f1 to f1022 Int, a body of 681 `{}` elements and then one element whose f0 is 3,000 bytes of `x`
/// (5,060 bytes in all). The decode is Ok, and the long text moves the slots length just past 2^24.
fn long_text_program() -> String {
    let body = r#"
pub fn main() {
    var sc = jd_schema(1024);
    let a = jd_add_objs(sc, -1, "a", 0, 1048576);
    discard jd_add_str(sc, a, "f0", 1, 8192);
    var i = 1;
    while i < 1023 {
        discard jd_add_int(sc, a, nm(i), 1);
        i = i + 1;
    }
    var w = io_w_new(64);
    io_w_text(w, "{\"a\":[");
    i = 0;
    while i < 681 {
        io_w_text(w, "{},");
        i = i + 1;
    }
    io_w_text(w, "{\"f0\":\"");
    i = 0;
    while i < 3000 {
        io_w_text(w, "x");
        i = i + 1;
    }
    io_w_text(w, "\"}]}");
"#;
    format!("{CAP_HEAD}{body}{CAP_TAIL}")
}

/// Builds `program` with `--emit-c` and gcc -O0 under AddressSanitizer and UndefinedBehaviorSanitizer, runs it with
/// `CAIMAN_STATS_JSON` (no sanitizer report allowed) and returns its six printed numbers and `peak_live_bytes`.
fn run_cap(name: &str, program: &str) -> (Vec<i64>, u64) {
    let dir = scratch();
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, program).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc").args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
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
    let nums: Vec<i64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("step ").and_then(|r| r.split(" prints: ").nth(1)).map(|v| v.trim().to_string()))
        .map(|v| v.parse().expect("a printed number"))
        .collect();
    assert_eq!(nums.len(), 6, "{name}: six printed numbers expected, got {nums:?}");
    let peak = peak_of(&json);
    eprintln!(
        "{name}: err={} field={} offset={} slots_len={} elements={} slots_cap={} peak_live_bytes={peak}",
        nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]
    );
    (nums, peak)
}

/// Lane 488 check C2 (b), D4 (b): a decode whose last element carries a long text ends just past 2^24, so the slots buffer
/// doubles to 32 MiB; its peak is that capacity plus 4 MiB (the copy path measured 50,504,367, the old 16 MiB block, the
/// new 32 MiB one and the rest).
#[test]
fn a_long_text_in_the_last_element_peaks_at_the_slots_capacity_plus_4_mib() {
    let (nums, peak) = run_cap("long_text_488", &long_text_program());
    assert_eq!(nums[0], 0, "the decode must be Ok");
    assert_eq!(nums[4], 682, "the array keeps 682 elements");
    assert_eq!((nums[3], nums[5]), (16_777_528, 33_554_432), "the kept length and the capacity of validator 481a");
    assert!(peak <= 33_554_432 + 4_194_304, "peak_live_bytes {peak} passed the slots capacity plus 4 MiB (37,748,736)");
}
