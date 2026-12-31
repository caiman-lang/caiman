//! Lane 381 (B-1088, check C3): the key of the keyed table hash of std/stream.cm comes from the std/crypto primitives. The
//! application package `tests/stream_381/app` (caiman.toml with `depends = ["std", "crypto"]`) draws 24 bytes with
//! `random_bytes` and derives 24 bytes with `hmac_sha256`, makes keys with `se_key_from_bytes`, wipes the random buffers and
//! runs keyed states; it prints `main.expected` under `--run-c`, plain and under ASan and UBSan with leak detection (the crypto
//! functions have no interpreter stand-in). std/stream.cm itself stays free of Foreign effects: the key arrives as bytes.
//! The two `--run-c` runs share the stem `main`, so they happen in one test. Without cargo set CAIMAN_PROTO_BIN.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn bin() -> String {
    match option_env!("CARGO_BIN_EXE_caiman-proto") {
        Some(b) => b.to_string(),
        None => std::env::var("CAIMAN_PROTO_BIN").expect("set CAIMAN_PROTO_BIN to the caiman-proto binary"),
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn run(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(bin());
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// C3: the application prints `main.expected` under `--run-c`, plain and under ASan and UBSan with leak detection: the two random
/// keys differ and are valid, the random buffers are all zero after `wipe`, the two hmac keys of one label are equal (another
/// label differs), two states from the hmac key fed the same 2,000 events have equal bytes, crc32c and alerts, a keyed state passes
/// `se_state_check`, and the keyed alerts equal the unkeyed ones.
#[test]
fn c3_keys_from_random_bytes_and_hmac_run_in_c_plain_and_sanitized() {
    let expected = read("prototype/tests/stream_381/app/main.expected");
    let plain = run(&["--run-c", "tests/stream_381/app/main.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), expected, "{}", report(&plain));
    assert!(!expected.contains("false"), "every printed claim must be true:\n{expected}");
    let san = run(&["--run-c", "tests/stream_381/app/main.cm"], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), expected, "{}", report(&san));
    let err = text(&san.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(&san));
    }
}

/// C3: std/stream.cm and the package `std` gain no foreign section and no crypto import: the engine reads no random source.
#[test]
fn c3_the_engine_stays_free_of_foreign_effects() {
    assert!(!read("std/caiman.toml").contains("foreign"), "std/caiman.toml must stay free of foreign sections");
    let src = read("std/stream.cm");
    assert!(!src.contains("import std.crypto") && !src.contains("Foreign["), "std/stream.cm must not use the crypto package");
    assert!(read("prototype/tests/stream_381/app/caiman.toml").contains("depends = [\"std\", \"crypto\"]"));
}
