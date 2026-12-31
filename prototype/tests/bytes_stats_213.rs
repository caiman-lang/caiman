//! Lane 213 C1 replays of B-535 and B-038 through whole programs: each is emitted as C, built with gcc -O2 and run with
//! `CAIMAN_STATS=1`, and the stats line is compared with a program that differs only in the call under test.
//! B-535: 100 `bytes_with_cap(0)` make no block, like 100 `bytes_new(0)` (base e5351a1c: allocs 106 against 6).
//! B-038: 1000 one-byte pushes from `bytes_with_cap(1)` grow the buffer to capacity 1024, and the growth copies
//! (1 + 2 + ... + 512 = 1023 bytes) are counted in bytes_copied and bytes_copied_user (base: 0); growth asks for unzeroed
//! blocks, so bytes_zeroed does not move (the stale half of B-038).
//!
//! Generated files go to `scratch/bytes_stats_213/` (git-ignored).

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 300;

/// The stats line of `body` run as C via gcc -O2, by key, and its stdout.
fn stats(name: &str, body: &str) -> (HashMap<String, u64>, String) {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/bytes_stats_213"), "run");
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, body).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let within = |cmd: &mut Command, what: &str| common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"));
    let emit = within(Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c), "--emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = within(Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm"), "gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = within(Command::new(&bin).env("CAIMAN_STATS", "1"), "the program");
    assert!(out.status.success(), "{name} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let map = line
        .trim_start_matches("stats: ")
        .split(' ')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.parse().expect("a count"))))
        .collect();
    (map, String::from_utf8_lossy(&out.stdout).to_string())
}

fn loop_of(make: &str) -> String {
    format!(
        "pub fn main() {{\n    var i = 0;\n    var total = 0;\n    while i < 100 {{\n        var b = {make};\n        total = total + bytes_len(b) + bytes_cap(b);\n        i = i + 1;\n    }}\n    print(total);\n}}\n"
    )
}

#[test]
fn bytes_with_cap_zero_makes_no_block() {
    let (cap0, out_cap0) = stats("with_cap_0", &loop_of("bytes_with_cap(0)"));
    let (new0, out_new0) = stats("new_0", &loop_of("bytes_new(0)"));
    eprintln!("100 x bytes_with_cap(0): allocs={} live={}; 100 x bytes_new(0): allocs={} live={}", cap0["allocs"], cap0["live"], new0["allocs"], new0["live"]);
    assert_eq!(out_cap0, "0\n");
    assert_eq!(out_new0, "0\n");
    assert_eq!(cap0["allocs"], new0["allocs"], "bytes_with_cap(0) allocated a block");
    assert_eq!(cap0["alloc_bytescap"], 0, "bytes_with_cap(0) was counted as an allocation");
    assert_eq!(cap0["live"], new0["live"]);
}

#[test]
fn growth_copies_are_counted_and_nothing_is_zeroed() {
    let pushes = "pub fn main() {\n    var b = bytes_with_cap(1);\n    var i = 0;\n    while i < 1000 {\n        bytes_push_be(b, 1, i % 256);\n        i = i + 1;\n    }\n    print(bytes_len(b), bytes_cap(b));\n}\n";
    let none = "pub fn main() {\n    var b = bytes_with_cap(1);\n    var i = 0;\n    while i < 1000 {\n        i = i + 1;\n    }\n    print(bytes_len(b), bytes_cap(b));\n}\n";
    let (grown, out_grown) = stats("pushes_1000", pushes);
    let (flat, out_flat) = stats("pushes_0", none);
    let delta = |k: &str| grown[k] - flat[k];
    eprintln!(
        "1000 one-byte pushes from cap 1: bytes_copied +{}, bytes_copied_user +{}, bytes_zeroed +{}, alloc_grow {}",
        delta("bytes_copied"),
        delta("bytes_copied_user"),
        grown["bytes_zeroed"] as i64 - flat["bytes_zeroed"] as i64,
        grown["alloc_grow"]
    );
    assert_eq!(out_grown, "1000 1024\n");
    assert_eq!(out_flat, "0 1\n");
    assert_eq!(grown["alloc_grow"], 10, "cap 1 doubles ten times to 1024");
    assert_eq!(delta("bytes_copied"), 1023, "growth copies are not counted in bytes_copied (B-038)");
    assert_eq!(delta("bytes_copied_user"), 1023, "growth copies are not counted in bytes_copied_user (B-038)");
    assert_eq!(grown["bytes_zeroed"], flat["bytes_zeroed"], "growth zeroed bytes");
}

#[test]
fn big_inplace_growth_counts_logical_copies() {
    // B-1785: a plain buffer >= 1 MiB (`RT_BYTES_INPLACE_MIN`) grows in place via `rt_bytes_grow_big`,
    // which must call `rt_bytes_grow_count((uint64_t)b->n)` so `bytes_copied` and `bytes_copied_user` reflect the 1 MiB logical copy.
    let fill = "\
        let chunk = bytes_new(1024);\n\
        var b = bytes_with_cap(1048576);\n\
        var i = 0;\n\
        while i < 1024 {\n\
            bytes_push_copy(b, chunk, 0, 1024);\n\
            i = i + 1;\n\
        }\n";
    let grown_prog = format!("pub fn main() {{\n{fill}    bytes_push_be(b, 1, 7);\n    print(bytes_len(b), bytes_cap(b));\n}}\n");
    let flat_prog = format!("pub fn main() {{\n{fill}    print(bytes_len(b), bytes_cap(b));\n}}\n");
    let (grown, out_grown) = stats("big_grow_1mib", &grown_prog);
    let (flat, out_flat) = stats("big_flat_1mib", &flat_prog);
    let delta = |k: &str| grown[k] - flat[k];
    eprintln!(
        "1 MiB in-place grow: alloc_grow +{}, bytes_copied +{}, bytes_copied_user +{}",
        delta("alloc_grow"),
        delta("bytes_copied"),
        delta("bytes_copied_user"),
    );
    assert_eq!(out_grown, "1048577 2097152\n");
    assert_eq!(out_flat, "1048576 1048576\n");
    assert_eq!(delta("alloc_grow"), 1, "pushing past 1 MiB cap triggers one in-place big grow");
    assert_eq!(delta("bytes_copied"), 1_048_576, "rt_bytes_grow_big must call rt_bytes_grow_count (B-1785)");
    assert_eq!(delta("bytes_copied_user"), 1_048_576, "rt_bytes_grow_big must call rt_bytes_grow_count (B-1785)");
}
