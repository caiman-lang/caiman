//! Lane 076 C1: `crc32c_update(crc: UInt32, b: borrow Bytes, off: Int, n: Int): UInt32` continues a CRC-32C over the next chunk
//! (docs/spec/STD_BUILTINS.md R-BYT-2). `tests/crc_running_076/splits.cm` checks two known vectors and 1,000 splits of one
//! 8,192-byte buffer (bytes from a generator seeded 76) against `crc32c` of the whole buffer, and counts the chunk lengths 0, 1,
//! 255, 256, 257, 4095, 4096 and 4097 (the thresholds of the three-chain and the table paths). It runs in the interpreter, in the
//! C backend, and in the C backend with the table path forced (`CAIMAN_CRC=table`).
//!
//! Generated files go to `scratch/crc_running_076/` (git-ignored).

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn program() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/crc_running_076/splits.cm")
}

fn run(engine: &str, crc_env: Option<&str>) -> String {
    let mut c = Command::new(BIN);
    if engine == "c" {
        c.arg("--run-c");
    }
    c.arg(program()).env_remove("CAIMAN_TRACE").env_remove("CAIMAN_CRC");
    if let Some(m) = crc_env {
        c.env("CAIMAN_CRC", m);
    }
    let o = c.output().expect("run caiman-proto");
    assert!(o.status.success(), "{} {:?}: {}", engine, crc_env, String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn check(label: &str, engine: &str, crc_env: Option<&str>) {
    let out = run(engine, crc_env);
    assert_eq!(out, "vectors 2 splits 1000 boundary 8\n", "{}", label);
    println!("crc running {}: vectors 2 of 2, splits 1000 equal 1000, boundary chunk lengths 8 of 8", label);
}

#[test]
fn crc_running_value_interpreter() {
    check("interp", "interp", None);
}

#[test]
fn crc_running_value_c() {
    check("c", "c", None);
}

#[test]
fn crc_running_value_c_table() {
    check("c table", "c", Some("table"));
}
