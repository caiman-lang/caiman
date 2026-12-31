//! Lane 363 (B-255): the dynamic half of the restrict-violation guard. Every ok control of
//! tests/testing/compile/restrict (`restrict_NN_ok_*.cm`) is emitted to C with and without `--no-restrict`, built at -O2 with
//! ASan and UBSan, and run. The two runs must print the same (a restrict-sensitive miscompile would show only as that
//! difference), stderr must be empty, and the qualifier must be there in the default build of a file with a `var` parameter
//! and nowhere in the other. The checker half is the compile-fail files of the same directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn emit(cm: &Path, flags: &[&str], c: &Path) -> String {
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").args(flags).arg(cm).arg("-o").arg(c).output().unwrap();
    assert!(out.status.success(), "{}: {}", cm.display(), String::from_utf8_lossy(&out.stderr));
    fs::read_to_string(c).unwrap()
}

fn build_and_run(c: &Path, bin: &Path) -> String {
    let cc = Command::new("gcc").args(["-O2", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(bin).arg(c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "{}: {}", c.display(), String::from_utf8_lossy(&cc.stderr));
    let r = Command::new(bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
    assert!(r.status.success(), "{}: {}", bin.display(), String::from_utf8_lossy(&r.stderr));
    // Lane 256 (D2): under CAIMAN_TRACE=on the program writes one `trace: stack N MiB (path)` line to stderr; drop it, nothing else.
    let err: String = String::from_utf8_lossy(&r.stderr).lines().filter(|l| !l.starts_with("trace: stack ")).collect();
    assert!(err.is_empty(), "{}: {}", bin.display(), err);
    String::from_utf8_lossy(&r.stdout).to_string()
}

/// One control, both builds. Returns whether the source has a `var` parameter.
fn one(orig: &Path, dir: &Path) -> bool {
    // The corpus file names contain the word `restrict`, which would land in the C text (identifier prefix, `#line`): run a copy
    // under a neutral name so that the absence check below sees the qualifier alone.
    let stem = orig.file_stem().unwrap().to_string_lossy().replacen("restrict_", "ctl", 1);
    let cm = dir.join(format!("{stem}.cm"));
    let src = fs::read_to_string(orig).unwrap();
    fs::write(&cm, &src).unwrap();
    let cm = cm.as_path();
    let has_var_param = src.lines().any(|l| l.starts_with("fn ") && l.contains(": var "));
    let on_c = dir.join(format!("{stem}_on.c"));
    let off_c = dir.join(format!("{stem}_off.c"));
    let on = emit(cm, &[], &on_c);
    let off = emit(cm, &["--no-restrict"], &off_c);
    assert!(!off.contains("restrict"), "{stem}: --no-restrict must leave no restrict qualifier");
    if has_var_param {
        assert!(on.contains(" restrict"), "{stem}: a var parameter must be restrict by default");
    }
    assert_eq!(on.replace(" restrict", ""), off, "{stem}: the switch must change nothing but the qualifier");
    let a = build_and_run(&on_c, &dir.join(format!("{stem}_on")));
    let b = build_and_run(&off_c, &dir.join(format!("{stem}_off")));
    assert_eq!(a, b, "{stem}: the build with restrict and the build without it print differently");
    assert!(!a.trim().is_empty(), "{stem}: a control prints one line");
    has_var_param
}

#[test]
fn every_ok_control_prints_the_same_with_and_without_restrict_under_asan_and_ubsan() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src_dir = root.join("tests/testing/compile/restrict");
    let dir = root.join("../scratch/ctl_corpus");
    fs::create_dir_all(&dir).unwrap();
    let mut files: Vec<PathBuf> = fs::read_dir(&src_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.starts_with("restrict_") && n.contains("_ok_") && n.ends_with(".cm")
        })
        .collect();
    files.sort();
    assert!(files.len() >= 8, "the corpus needs at least 8 ok controls, found {}", files.len());
    // A few builds at a time: each gcc with the sanitizers holds several hundred MB.
    let queue = Mutex::new(files.clone());
    let with_var = Mutex::new(0usize);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| loop {
                let next = queue.lock().unwrap().pop();
                match next {
                    Some(cm) => {
                        if one(&cm, &dir) {
                            *with_var.lock().unwrap() += 1;
                        }
                    }
                    None => break,
                }
            });
        }
    });
    let with_var = *with_var.lock().unwrap();
    assert!(with_var >= 8, "at least 8 controls must have a var parameter, found {with_var}");
    println!("restrict_corpus: ran {} ok controls twice (with and without --no-restrict, gcc -O2, ASan+UBSan), {} with a var parameter", files.len(), with_var);
    let _ = fs::remove_dir_all(&dir);
}
