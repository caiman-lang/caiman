//! Split emission (`--emit-c-split`, cgen.rs `emit_split`) against the single-file emission (`--emit-c`).
//!
//! For three examples, the program is emitted both ways. The single file is compiled as one unit; the split
//! build is compiled one file at a time (`rt.h`, `m*.c`, `main.c`) and linked. The split build uses one
//! function per chunk, the finest split. Both binaries must print the same stdout and exit with the same
//! status. Files go to `scratch/split_c/` at the repository root (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const EXAMPLES: [&str; 3] = ["producer_consumer.cm", "result_try.cm", "disk_write.cm"];

mod common;

fn scratch_dir(name: &str) -> PathBuf {
    let root = common::private_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("split_c"), "run").join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create scratch directory");
    root
}

/// Compile every `.c` file in `dir` with `-O0 -Wall -Werror`, link them into `out`, and run it.
fn build_and_run(sources: &[PathBuf], dir: &Path, out: &Path) -> (String, Option<i32>) {
    let mut objs = Vec::new();
    for src in sources {
        let obj = dir.join(format!("{}.o", src.file_stem().expect("stem").to_string_lossy()));
        let cc = Command::new("gcc")
            .args(["-O0", "-Wall", "-Werror", "-c", "-o"])
            .arg(&obj)
            .arg(src)
            .output()
            .expect("run gcc");
        assert!(cc.status.success(), "gcc failed on {}: {}", src.display(), String::from_utf8_lossy(&cc.stderr));
        objs.push(obj);
    }
    let link = Command::new("gcc").arg("-o").arg(out).args(&objs).arg("-lm").output().expect("run gcc");
    assert!(link.status.success(), "link failed: {}", String::from_utf8_lossy(&link.stderr));
    let run = Command::new(out).env("CAIMAN_TRACE", "on").output().expect("run the binary");
    (String::from_utf8_lossy(&run.stdout).to_string(), run.status.code())
}

#[test]
fn split_build_matches_single_file_on_examples() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    for name in EXAMPLES {
        let src = examples.join(name);
        let dir = scratch_dir(name.trim_end_matches(".cm"));

        let single_c = dir.join("single.c");
        let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&single_c).output().expect("run emit");
        assert!(emit.status.success(), "{}: --emit-c failed: {}", name, String::from_utf8_lossy(&emit.stderr));

        let split_dir = dir.join("split");
        let split = Command::new(BIN).env("CAIMAN_TRACE", "on")
            .arg("--emit-c-split")
            .arg(&src)
            .arg("--out-dir")
            .arg(&split_dir)
            .args(["--chunk-fns", "1"])
            .output()
            .expect("run split emit");
        assert!(split.status.success(), "{}: --emit-c-split failed: {}", name, String::from_utf8_lossy(&split.stderr));

        let mut split_sources: Vec<PathBuf> = fs::read_dir(&split_dir)
            .expect("split directory")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map_or(false, |x| x == "c"))
            .collect();
        split_sources.sort();
        assert!(split_sources.len() >= 2, "{}: expected chunk files and main.c, found {:?}", name, split_sources);

        let (single_out, single_code) = build_and_run(&[single_c], &dir, &dir.join("single"));
        let (split_out, split_code) = build_and_run(&split_sources, &split_dir, &dir.join("split_bin"));
        assert_eq!(split_out, single_out, "{}: split stdout differs from single-file stdout", name);
        assert_eq!(split_code, single_code, "{}: split exit status differs", name);
    }
}

// Lane 388 (B-511): the channel-locality macros (`RT_CHLOC_<n>_`) are program-wide, so they must not sit in `rt.h`; each unit
// defines only the ones its own text uses. The pair differs in one body: `pick` in B receives on the channel type that main creates
// (a receive in a spawned entry that is not the creator turns the flag from local to not local, `chan_local`).
const CHAN_A: &str = "fn pick(c: Channel[Int]): Int with Suspend {\n    0\n}\n\nfn helper(k: Int): Int {\n    k + 1\n}\n\npub fn main() with Spawn, Suspend {\n    let c = channel(4, Block);\n    discard send(c, helper(4));\n    let h = spawn pick(c);\n    print(h.join())\n}\n";
const CHAN_B: &str = "fn pick(c: Channel[Int]): Int with Suspend {\n    recv(c)\n}\n\nfn helper(k: Int): Int {\n    k + 1\n}\n\npub fn main() with Spawn, Suspend {\n    let c = channel(4, Block);\n    discard send(c, helper(4));\n    let h = spawn pick(c);\n    print(h.join())\n}\n";

/// Emit `source` with `--emit-c-split --chunk-fns 1` into `dir/split`; returns (file name, text) sorted by name, plus the `--emit-c` text.
/// The source is always written to `dir/prog.cm`, so the pair differs only in the edited body (C names and `#line` paths come from the path).
fn emit_both(dir: &Path, name: &str, source: &str) -> (Vec<(String, String)>, String) {
    let src = dir.join("prog.cm");
    fs::write(&src, source).expect("write source");
    let single = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(dir.join(format!("{}_single.c", name))).output().expect("run emit");
    assert!(single.status.success(), "{}: --emit-c failed: {}", name, String::from_utf8_lossy(&single.stderr));
    let split_dir = dir.join(format!("{}_split", name));
    let split = Command::new(BIN).arg("--emit-c-split").arg(&src).arg("--out-dir").arg(&split_dir).args(["--chunk-fns", "1"]).output().expect("run split emit");
    assert!(split.status.success(), "{}: --emit-c-split failed: {}", name, String::from_utf8_lossy(&split.stderr));
    let mut files: Vec<(String, String)> = fs::read_dir(&split_dir)
        .expect("split directory")
        .filter_map(|e| e.ok())
        .map(|e| (e.file_name().to_string_lossy().to_string(), fs::read_to_string(e.path()).expect("read emitted file")))
        .collect();
    files.sort();
    (files, fs::read_to_string(dir.join(format!("{}_single.c", name))).expect("single file"))
}

/// The text of a unit without its leading `#define RT_CHLOC_<n>_ <flag>` lines.
fn without_chloc_defines(text: &str) -> String {
    text.lines().filter(|l| !l.starts_with("#define RT_CHLOC_")).collect::<Vec<_>>().join("\n")
}

fn is_pick_step_chunk(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("int ") && t.contains("pick") && t.contains("_step(rt_fhdr*") && t.ends_with('{')
    })
}

fn chloc_defines(text: &str) -> Vec<String> {
    text.lines().filter(|l| l.starts_with("#define RT_CHLOC_")).map(|l| l.to_string()).collect()
}

#[test]
fn split_header_holds_no_channel_flag_and_units_define_their_own() {
    let dir = scratch_dir("chan_flags");
    let (a, a_single) = emit_both(&dir, "chan_a", CHAN_A);
    let (b, b_single) = emit_both(&dir, "chan_b", CHAN_B);
    // the single file still carries the macros, and the pair really differs in the flag
    let flag_of = |single: &str| single.lines().find(|l| l.starts_with("#define RT_CHLOC_0_ ")).expect("single file defines RT_CHLOC_0_").to_string();
    assert_ne!(flag_of(&a_single), flag_of(&b_single), "the pair must flip the flag of the channel type");

    let names: Vec<&String> = a.iter().map(|f| &f.0).collect();
    assert_eq!(names, b.iter().map(|f| &f.0).collect::<Vec<_>>(), "same file set");
    let (mut with_site, mut edited) = (0, 0);
    for ((name, ta), (_, tb)) in a.iter().zip(b.iter()) {
        if name == "rt.h" {
            assert_eq!(ta, tb, "rt.h of the pair must be byte-identical");
            assert!(!ta.contains("RT_CHLOC"), "rt.h must hold no RT_CHLOC line");
            continue;
        }
        // a unit defines exactly the macros it uses, in increasing order, right after its include
        for text in [ta, tb] {
            let used: Vec<String> = text.lines().filter(|l| !l.starts_with("#define RT_CHLOC_")).flat_map(|l| l.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| w.starts_with("RT_CHLOC_")).map(|w| w.to_string()).collect::<Vec<_>>()).collect();
            let defined: Vec<String> = chloc_defines(text).iter().map(|l| l.split_whitespace().nth(1).unwrap().to_string()).collect();
            let mut want = used.clone();
            want.sort_by_key(|w| w.trim_start_matches("RT_CHLOC_").trim_end_matches('_').parse::<usize>().unwrap());
            want.dedup();
            assert_eq!(defined, want, "{}: defines must be the used macros, increasing", name);
        }
        if chloc_defines(ta).is_empty() {
            // the only unit with a different body is the one that holds `pick`
            if ta != tb {
                assert!(is_pick_step_chunk(ta), "{}: only the chunk of the edited body may differ", name);
                edited += 1;
            }
        } else {
            with_site += 1;
            assert_ne!(chloc_defines(ta), chloc_defines(tb), "{}: the flag line differs", name);
            assert_eq!(without_chloc_defines(ta), without_chloc_defines(tb), "{}: only the define lines differ", name);
        }
    }
    assert_eq!(with_site, 1, "exactly one unit holds the creation site");
    assert_eq!(edited, 1, "exactly the chunk of the edited body differs otherwise");

    // each file builds with -Wall -Werror and the linked pair prints what the single file prints
    for (name, files, single) in [("chan_a", &a, &a_single), ("chan_b", &b, &b_single)] {
        let split_dir = dir.join(format!("{}_split", name));
        let sources: Vec<PathBuf> = files.iter().filter(|f| f.0.ends_with(".c")).map(|f| split_dir.join(&f.0)).collect();
        let (split_out, split_code) = build_and_run(&sources, &split_dir, &dir.join(format!("{}_bin", name)));
        let single_path = dir.join(format!("{}_single.c", name));
        assert!(single_path.exists() && !single.is_empty());
        let (single_out, single_code) = build_and_run(&[single_path], &dir, &dir.join(format!("{}_single_bin", name)));
        assert_eq!(split_out, single_out, "{}: split stdout differs", name);
        assert_eq!(split_code, single_code, "{}: split exit status differs", name);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn b1879_is_pick_step_chunk_handles_interned_long_path_names() {
    assert!(is_pick_step_chunk("int prog__pick_step(rt_fhdr* hh) {\n    return 0;\n}\n"));
    assert!(is_pick_step_chunk("int _scratch_528x_base_prototype_prog__pick__i9c996_step(rt_fhdr* hh) {\n    return 0;\n}\n"));
    assert!(!is_pick_step_chunk("int prog__pick_step(rt_fhdr* hh);\nvoid main_step(void) {\n}\n"));
    assert!(!is_pick_step_chunk("int prog__helper_fn(int x) {\n    return x;\n}\n"));
}

fn read_dir_sorted(dir: &Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = fs::read_dir(dir)
        .expect("read split dir")
        .filter_map(|e| e.ok())
        .map(|e| (e.file_name().to_string_lossy().to_string(), fs::read_to_string(e.path()).expect("read split file")))
        .collect();
    files.sort();
    files
}

/// B-1374: ambient `CAIMAN_TEST_CLOCK=1` allows `--emit-c-split` (both AST and `--from-mir`) on non-clock programs,
/// produces output byte-identical to `CAIMAN_TEST_CLOCK` unset with zero `rt_tc_` symbols, and builds/runs cleanly.
#[test]
fn b1374_ambient_test_clock_allows_non_clock_split_builds_and_matches_unset() {
    let dir = scratch_dir("b1374_non_clock");
    let src = dir.join("prog.cm");
    fs::write(&src, "fn add1(x: Int): Int { x + 1 }\npub fn main() { print(add1(41)); }\n").expect("write prog");

    for (tag, extra_flags) in [("ast", &[][..]), ("mir", &["--from-mir"][..])] {
        let single_c = dir.join(format!("{tag}_single.c"));
        let single = Command::new(BIN)
            .arg("--emit-c")
            .args(extra_flags)
            .arg(&src)
            .arg("-o")
            .arg(&single_c)
            .env_remove("CAIMAN_TEST_CLOCK")
            .output()
            .expect("run --emit-c");
        assert!(single.status.success(), "{tag} --emit-c failed: {}", String::from_utf8_lossy(&single.stderr));

        let unset_dir = dir.join(format!("{tag}_unset"));
        let split_unset = Command::new(BIN)
            .arg("--emit-c-split")
            .args(extra_flags)
            .arg(&src)
            .arg("--out-dir")
            .arg(&unset_dir)
            .args(["--chunk-fns", "1"])
            .env_remove("CAIMAN_TEST_CLOCK")
            .output()
            .expect("run --emit-c-split unset");
        assert!(split_unset.status.success(), "{tag} unset split failed: {}", String::from_utf8_lossy(&split_unset.stderr));

        let tc_dir = dir.join(format!("{tag}_tc"));
        let split_tc = Command::new(BIN)
            .arg("--emit-c-split")
            .args(extra_flags)
            .arg(&src)
            .arg("--out-dir")
            .arg(&tc_dir)
            .args(["--chunk-fns", "1"])
            .env("CAIMAN_TEST_CLOCK", "1")
            .output()
            .expect("run --emit-c-split CAIMAN_TEST_CLOCK=1");
        assert!(
            split_tc.status.success(),
            "{tag} CAIMAN_TEST_CLOCK=1 split failed: {}",
            String::from_utf8_lossy(&split_tc.stderr)
        );

        let unset_files = read_dir_sorted(&unset_dir);
        let tc_files = read_dir_sorted(&tc_dir);
        assert_eq!(tc_files, unset_files, "{tag}: CAIMAN_TEST_CLOCK=1 split output must match unset byte-for-byte");
        for (fname, content) in &tc_files {
            assert!(!content.contains("rt_tc_"), "{tag}/{fname}: unexpected rt_tc_ symbol in non-clock split build");
        }

        let split_sources: Vec<PathBuf> = tc_files
            .iter()
            .filter(|(n, _)| n.ends_with(".c"))
            .map(|(n, _)| tc_dir.join(n))
            .collect();
        let (single_out, single_code) = build_and_run(&[single_c], &dir, &dir.join(format!("{tag}_single_bin")));
        let (split_out, split_code) = build_and_run(&split_sources, &tc_dir, &dir.join(format!("{tag}_split_bin")));
        assert_eq!(split_out, single_out, "{tag}: split stdout differs from --emit-c");
        assert_eq!(split_code, single_code, "{tag}: split exit status differs from --emit-c");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// B-1374: `CAIMAN_TEST_CLOCK=1` still refuses `--emit-c-split` on programs calling any clock/test-clock-affected builtin,
/// explicit `--test-clock` still refuses on non-clock programs, and a shadowed user `fn wall_clock_ms` is NOT refused.
#[test]
fn b1374_clock_builtins_and_explicit_flag_refuse_while_shadowing_allows() {
    let dir = scratch_dir("b1374_clock_cases");

    // 1. All four clock/test-clock-affected builtins still refuse under CAIMAN_TEST_CLOCK=1.
    let clock_cases = [
        ("wall_clock_ms", "pub fn main() with Clock { print(wall_clock_ms()); }\n"),
        ("monotonic_ms", "pub fn main() with Clock { print(monotonic_ms()); }\n"),
        ("test_clock_advance", "pub fn main() with Clock { test_clock_advance(10); print(1); }\n"),
        ("net_deadline", "pub fn main() with Net { net_deadline(10); print(1); }\n"),
    ];
    for (name, body) in clock_cases {
        let src = dir.join(format!("{name}.cm"));
        fs::write(&src, body).expect("write clock case");
        let out_dir = dir.join(format!("{name}_out"));
        let res = Command::new(BIN)
            .arg("--emit-c-split")
            .arg(&src)
            .arg("--out-dir")
            .arg(&out_dir)
            .args(["--chunk-fns", "1"])
            .env("CAIMAN_TEST_CLOCK", "1")
            .output()
            .expect("run --emit-c-split clock case");
        assert!(!res.status.success(), "{name}: expected refusal under CAIMAN_TEST_CLOCK=1");
        let err = String::from_utf8_lossy(&res.stderr);
        assert!(err.contains("cgen: unsupported: the test clock"), "{name}: unexpected stderr: {err}");
    }

    // 2. Explicit `--test-clock` still refuses even on a non-clock program.
    let non_clock = dir.join("non_clock.cm");
    fs::write(&non_clock, "pub fn main() { print(7); }\n").expect("write non_clock");
    let res_explicit = Command::new(BIN)
        .args(["--emit-c-split", "--test-clock"])
        .arg(&non_clock)
        .arg("--out-dir")
        .arg(dir.join("explicit_out"))
        .args(["--chunk-fns", "1"])
        .env_remove("CAIMAN_TEST_CLOCK")
        .output()
        .expect("run --emit-c-split --test-clock");
    assert!(!res_explicit.status.success(), "explicit --test-clock must still refuse");
    assert!(
        String::from_utf8_lossy(&res_explicit.stderr).contains("cgen: unsupported: the test clock"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&res_explicit.stderr)
    );

    // 3. Shadowed user `fn wall_clock_ms` does NOT trigger refusal under CAIMAN_TEST_CLOCK=1.
    let shadowed = dir.join("shadowed.cm");
    fs::write(&shadowed, "fn wall_clock_ms(): Int { 1 }\npub fn main() { print(wall_clock_ms()); }\n").expect("write shadowed");
    let sh_unset = dir.join("shadow_unset");
    let sh_tc = dir.join("shadow_tc");
    let res_sh_unset = Command::new(BIN)
        .arg("--emit-c-split")
        .arg(&shadowed)
        .arg("--out-dir")
        .arg(&sh_unset)
        .args(["--chunk-fns", "1"])
        .env_remove("CAIMAN_TEST_CLOCK")
        .output()
        .expect("run shadowed unset");
    assert!(res_sh_unset.status.success(), "shadowed unset failed: {}", String::from_utf8_lossy(&res_sh_unset.stderr));

    let res_sh_tc = Command::new(BIN)
        .arg("--emit-c-split")
        .arg(&shadowed)
        .arg("--out-dir")
        .arg(&sh_tc)
        .args(["--chunk-fns", "1"])
        .env("CAIMAN_TEST_CLOCK", "1")
        .output()
        .expect("run shadowed CAIMAN_TEST_CLOCK=1");
    assert!(res_sh_tc.status.success(), "shadowed CAIMAN_TEST_CLOCK=1 failed: {}", String::from_utf8_lossy(&res_sh_tc.stderr));
    assert_eq!(read_dir_sorted(&sh_tc), read_dir_sorted(&sh_unset));

    let sources: Vec<PathBuf> = read_dir_sorted(&sh_tc)
        .into_iter()
        .filter(|(n, _)| n.ends_with(".c"))
        .map(|(n, _)| sh_tc.join(n))
        .collect();
    let (stdout, code) = build_and_run(&sources, &sh_tc, &dir.join("shadow_bin"));
    assert!(stdout.contains("riverflow 0 prints: 1"), "unexpected stdout: {stdout}");
    assert_eq!(code, Some(0));
    let _ = fs::remove_dir_all(&dir);
}
