//! Lane 021: `restrict` on `var` parameters is emitted by default and left out by `--no-restrict`, and a program
//! that passes `var` parameters through several calls prints the same under both at `-O2` with ASan and UBSan.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const SRC: &str = "fn fill(p: var Bytes, v: Int) {\n    var i = 0;\n    while i < bytes_len(p) {\n        bytes_put_be(p, i, 1, v + i);\n        i = i + 1;\n    }\n}\nfn sum(b: borrow Bytes): Int {\n    var t = 0;\n    var i = 0;\n    while i < bytes_len(b) {\n        t = t + widen(bytes_get(b, i));\n        i = i + 1;\n    }\n    t\n}\nfn both(p: var Bytes, q: var Bytes) {\n    fill(p, 1);\n    fill(q, 2);\n}\npub fn main() {\n    var x = bytes_new(8);\n    var y = bytes_new(8);\n    both(x, y);\n    print(sum(x), sum(y));\n}\n";

fn emit(flags: &[&str], dir: &PathBuf, tag: &str) -> String {
    let cm = dir.join("qualifier_switch.cm");
    fs::write(&cm, SRC).unwrap();
    let c = dir.join(format!("{tag}.c"));
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").args(flags).arg(&cm).arg("-o").arg(&c).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    fs::read_to_string(&c).unwrap()
}

fn run(c: &str, dir: &PathBuf, tag: &str) -> String {
    let bin = dir.join(tag);
    let cc = Command::new("gcc")
        .args(["-O2", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(dir.join(format!("{tag}.c")))
        .arg("-lm")
        .output()
        .unwrap();
    assert!(cc.status.success(), "{} {}", c.len(), String::from_utf8_lossy(&cc.stderr));
    let r = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    // Lane 256 (D2): under CAIMAN_TRACE=on the program writes one `trace: stack N MiB (path)` line to stderr; drop it, nothing else.
    let err: String = String::from_utf8_lossy(&r.stderr).lines().filter(|l| !l.starts_with("trace: stack ")).collect();
    assert!(err.is_empty(), "{}", err);
    String::from_utf8_lossy(&r.stdout).to_string()
}

#[test]
fn no_restrict_switch_removes_the_qualifier_and_changes_nothing_else() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/qualifier_switch");
    fs::create_dir_all(&dir).unwrap();
    let on = emit(&[], &dir, "on");
    let off = emit(&["--no-restrict"], &dir, "off");
    assert!(on.contains("rt_bytes* restrict v1"), "a var parameter must be restrict by default");
    assert!(!off.contains("restrict"), "--no-restrict must leave no restrict qualifier");
    assert_eq!(on.replace(" restrict", ""), off, "the switch must change nothing but the qualifier");
    let a = run(&on, &dir, "on");
    let b = run(&off, &dir, "off");
    assert_eq!(a, b);
    assert!(a.contains("prints: 36 44"), "{}", a);
}
