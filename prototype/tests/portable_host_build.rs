//! Lane 812 (B-2109): the portable OS layer (`runtime/os/portable/`) compiles and runs on the host it is built on.
//! The test sets `RT_OS=portable` for the compiler itself, so it keeps pinning this layer after item V1 changes the
//! default layer on macOS. It emits bench/kernels/k3/kernel.cm, compiles the C with `cc -O0 ... -lm`, and runs the binary.
//! On macOS arm64 before the fix the compile failed (strict `_POSIX_C_SOURCE` hid `flock`, `LOCK_EX`, `LOCK_NB` and
//! `INADDR_LOOPBACK`, and `struct stat` has `st_mtimespec`, not `st_mtim`). Generated files go to `scratch/812/` at the
//! repository root (git-ignored).

mod common;

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

#[test]
fn portable_layer_builds_and_runs_on_host() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let dir = common::private_dir(&root.join("scratch/812"), "portable_host_build");
    let cm = root.join("bench/kernels/k3/kernel.cm");
    let c = dir.join("k3.c");
    let exe = dir.join("k3");

    let emit = common::output_within(
        Command::new(BIN).env("RT_OS", "portable").arg("--emit-c").arg(&cm).arg("-o").arg(&c),
        common::scaled(120),
        "caiman-proto --emit-c",
    )
    .unwrap();
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));

    let cc = common::output_within(
        Command::new("cc").arg("-O0").arg("-o").arg(&exe).arg(&c).arg("-lm"),
        common::scaled(300),
        "cc -O0",
    )
    .unwrap();
    assert!(
        cc.status.success(),
        "cc failed to compile the portable-layer C ({}): status {:?}\n{}",
        c.display(),
        cc.status.code(),
        String::from_utf8_lossy(&cc.stderr)
    );

    let run = common::output_within(&mut Command::new(&exe), common::scaled(120), "k3 binary").unwrap();
    assert!(
        run.status.success(),
        "the k3 binary exited with {:?}\nstderr: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
