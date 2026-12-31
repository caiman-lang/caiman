//! Lane 192 (A5, B-096): the C emitter emits a function of an imported file only when the program reaches it.
//! K1's `kernel_std.cm` imports std/io.cm and std/data.cm; `CAIMAN_TREE_SHAKE=0` is the base's output (175 distinct std
//! names), the default keeps 20 or fewer. A program with no import, and one whose imports are all reached, emit the same
//! C with the switch on and off. Run from `prototype/`; paths are relative to the repository root.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("repository root").to_path_buf()
}

fn emit(src: &str, shake: bool) -> String {
    let mut c = Command::new(BIN);
    c.current_dir(root()).arg("--emit-c").arg(src);
    c.env("CAIMAN_TREE_SHAKE", if shake { "1" } else { "0" });
    let out = c.output().expect("run caiman-proto");
    assert!(out.status.success(), "{src}: emit-c failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The distinct `std_io__*` and `std_data__*` function names in the C text, with the `_frame/_new/_step/_poll/_drop`
/// suffixes stripped (the count of lanes/queue/192-*.md, F1).
fn std_names(c: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let b = c.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let rest = &c[i..];
        let word_start = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if word_start && (rest.starts_with("std_io__") || rest.starts_with("std_data__")) {
            let n = rest.find(|ch: char| !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')).unwrap_or(rest.len());
            let mut name = rest[..n].to_string();
            for suf in ["_frame", "_new", "_step", "_poll", "_drop"] {
                if let Some(s) = name.strip_suffix(suf) {
                    name = s.to_string();
                    break;
                }
            }
            set.insert(name);
            i += n.max(1);
        } else {
            i += 1;
        }
    }
    set
}

#[test]
fn k1_kernel_std_emits_a_few_std_functions() {
    let on = emit("bench/kernels/k1/kernel_std.cm", true);
    let off = emit("bench/kernels/k1/kernel_std.cm", false);
    let (a, b) = (std_names(&on), std_names(&off));
    assert!(a.len() <= 20, "tree shaking left {} std names: {:?}", a.len(), a);
    assert!(b.len() >= 150, "the switch off must keep the base's {} names, got {}", 175, b.len());
    assert!(on.lines().count() * 3 < off.lines().count(), "the shaken C must be much shorter");
}

#[test]
fn no_import_and_all_reached_emit_the_same_c() {
    for src in ["prototype/tests/programs/trt_6_run_registry.cm", "prototype/tests/std/std192_shake_09_ok_reaches_all.cm"] {
        assert_eq!(emit(src, true), emit(src, false), "{src}: the switch must not change this C");
    }
}

#[test]
fn nothing_reached_drops_the_imports() {
    let src = "prototype/tests/std/std192_shake_08_ok_reaches_nothing.cm";
    let (on, off) = (emit(src, true), emit(src, false));
    assert!(std_names(&on).is_empty(), "nothing reached, yet {:?} emitted", std_names(&on));
    assert!(std_names(&off).len() >= 100, "the switch off emits the imports");
}
