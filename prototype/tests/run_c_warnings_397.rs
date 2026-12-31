//! Lane 397 (B-1065): `--run-c examples/acl_payments.cm` compiles the emitted C with gcc -O2 and must print no
//! `-Wstringop-overflow` warning on stderr. `rt_bytes_push_be` inlined into `std_acl__acl_tab_add` used to print
//! "writing 1 byte into a region of size 0": gcc could not see that `rt_bytes_push_room` leaves `off + w <= cap`.
//! The program output is also checked against `examples/acl_payments.expected`.

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

#[test]
fn acl_payments_run_c_has_no_stringop_warning() {
    let src = root().join("examples/acl_payments.cm");
    let out = Command::new(BIN).arg("--run-c").arg(&src).env_remove("CAIMAN_TRACE").output().expect("run caiman-proto --run-c");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "--run-c failed: {}", stderr);
    assert!(!stderr.contains("stringop"), "gcc -O2 printed a stringop warning on stderr:\n{}", stderr);
    let expected = std::fs::read_to_string(root().join("examples/acl_payments.expected")).expect("read expected");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), expected.trim_end(), "program output differs from examples/acl_payments.expected");
}
