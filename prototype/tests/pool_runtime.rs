//! The C runtime's size-class free list (cgen.rs rt_blk_get and rt_blk_release, DECISIONS 82.3 (e)) is off under
//! AddressSanitizer, so the sanitizer tests never reach it. This test builds without sanitizers, so the pool is on.
//!
//! A program allocates and frees Bytes buffers of many sizes in a loop, so that blocks of each class are reused. Every
//! reused buffer must read as zero (a Bytes is zero when new), and the live-block count at exit must equal the count
//! of a program that allocates nothing (no pooled block is lost or left behind).
//!
//! Generated files go to `scratch/pool_runtime/` (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/pool_runtime");
    fs::create_dir_all(&dir).expect("create scratch/pool_runtime");
    dir
}

/// Emits `body` as C, builds it with gcc -O2 (no sanitizer, so the pool is on), runs it with CAIMAN_STATS=1.
/// Returns (stdout, live blocks at exit).
fn run(name: &str, body: &str) -> (String, u64) {
    let dir = scratch();
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, body).expect("write the program");
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

#[test]
fn reused_pooled_buffers_are_zero_and_leave_no_block_behind() {
    let looped = "pub fn main() {\n\
        var total = 0;\n\
        var dirty = 0;\n\
        var i = 0;\n\
        while i < 3000 {\n\
            let n = i - (i / 700) * 700;\n\
            var b = bytes_new(n);\n\
            var k = 0;\n\
            while k < bytes_len(b) {\n\
                if bytes_get(b, k) != 0 {\n\
                    dirty = dirty + 1;\n\
                }\n\
                k = k + 1;\n\
            }\n\
            if n > 0 {\n\
                bytes_put_be(b, 0, 1, 255);\n\
            }\n\
            total = total + bytes_len(b);\n\
            i = i + 1;\n\
        }\n\
        print(total);\n\
        print(dirty);\n\
    }\n";
    let (out, live) = run("pool_loop", looped);
    // The total is the sum of i mod 700 for i below 3000, computed here directly.
    let expected: u64 = (0..3000u64).map(|i| i % 700).sum();
    // Each print is a trace line: "step N: riverflow 0 prints: V".
    let prints: Vec<&str> = out.lines().filter_map(|l| l.split("prints: ").nth(1)).collect();
    assert_eq!(prints.len(), 2, "expected two print lines in:\n{}", out);
    assert_eq!(prints[0], expected.to_string(), "wrong total in:\n{}", out);
    assert_eq!(prints[1], "0", "a reused buffer was not zero:\n{}", out);

    let (_, base) = run("pool_base", "pub fn main() {\n    print(1);\n}\n");
    assert_eq!(live, base, "the pooled run leaves {} live blocks, the baseline {}", live, base);
}
