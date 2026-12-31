//! Lane 452 checks (B-888, DECISIONS 117.452): a `Vec[Str]` is accepted, a Str stored in it is pinned, and the Vec's own buffer is
//! freed once. Programs `tests/programs/vecstr452_*.cm`.
//!
//! `agree_*` (C2): each program prints the same stdout and exits with the same status in the interpreter and in C built with
//! `-fsanitize=address,undefined` at -O0 and -O2, run with leak detection on, and no sanitizer report appears.
//! `live_*` (C3): the `L*` programs are loops (`let n = 200;`) that make and drop a `Vec[Str]` holding one heap Str per round. A
//! pinned Str is one live block at exit (D3), so the push loop leaves n blocks above its literal control, the `Vec[Int]` control
//! and the literal control leave the same count at both sizes, and the unique-type, channel and cancel loops grow by the same
//! blocks per round as the push loop and no more.
//!
//! Generated files go to `scratch/leak_452/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

/// Lane 503 (D2, B-1631): every call writes files of its own. The stem of each file carries `_<pid>_<counter>`, so no two calls, on
/// any threads, share a path: one test's gcc never has open for writing the binary another test runs (ETXTBSY), and two tests never
/// overwrite each other's `.c`. A call removes its own files once it has read the result.
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_stem(program: &str, n: u32) -> String {
    format!("{program}_{n}_{}_{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/leak_452");
    fs::create_dir_all(&dir).expect("create scratch/leak_452");
    dir
}

/// Lane 503 (D2, B-1631): the test that first wrote each path, by the name of its thread (libtest names a test thread after the
/// test). A second test writing a path another one wrote shares a file with it: one test's gcc has the binary open for writing
/// while the other's `run` execs it (ETXTBSY), and the two overwrite each other's `.c`. `claim` panics naming both tests.
static WRITTEN: std::sync::Mutex<std::collections::BTreeMap<String, String>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Records `path` for the test `me`; the error names the first test when another one wrote the path already.
fn check_claim(map: &mut std::collections::BTreeMap<String, String>, path: &Path, me: &str) -> Result<(), String> {
    match map.get(&path.display().to_string()) {
        Some(first) if first != me => Err(format!("path written by two tests: {} was written by `{first}` and is now written by `{me}`", path.display())),
        Some(_) => Ok(()),
        None => {
            map.insert(path.display().to_string(), me.to_string());
            Ok(())
        }
    }
}

fn claim(path: &Path) {
    let me = match std::thread::current().name() {
        Some(n) => n.to_string(),
        None => "<unnamed>".to_string(),
    };
    let verdict = check_claim(&mut WRITTEN.lock().unwrap_or_else(|e| e.into_inner()), path, &me);
    if let Err(msg) = verdict {
        panic!("{msg}");
    }
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Writes the program with its count set to `n` (when it has a count line) and emits its C; returns the .cm and .c paths.
fn emit(program: &str, n: u32) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(src(program)).expect("read the program");
    let dir = scratch();
    let stem = unique_stem(program, n);
    let prog = dir.join(format!("{stem}.cm"));
    claim(&prog);
    let text = if text.contains(COUNT_LINE) { text.replace(COUNT_LINE, &format!("let n = {};", n)) } else { text };
    fs::write(&prog, text).expect("write the program");
    let c = dir.join(format!("{stem}.c"));
    claim(&c);
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "{program}: --emit-c failed: {}{}", String::from_utf8_lossy(&e.stdout), String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn build(c: &Path, tag: &str, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension(tag);
    claim(&bin);
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Live blocks at exit (gcc -O2, `CAIMAN_STATS=1`).
fn live(program: &str, n: u32) -> u64 {
    let (prog, c) = emit(program, n);
    let bin = build(&c, "o2", &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    for f in [&prog, &c, &bin] {
        let _ = fs::remove_file(f);
    }
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    v.parse().expect("number")
}

/// C2: the interpreter and C (-O0 and -O2, ASan and UBSan, leak detection on) print the same stdout and exit the same way.
fn agree(program: &str) {
    let (prog, c) = emit(program, 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(
        interp.status.success(),
        "{program}: the interpreter does not run it: {}{}",
        String::from_utf8_lossy(&interp.stdout),
        String::from_utf8_lossy(&interp.stderr)
    );
    let mut made: Vec<PathBuf> = vec![prog.clone(), c.clone()];
    for (tag, opt) in [("o0", "-O0"), ("o2", "-O2")] {
        let bin = build(&c, &format!("asan_{tag}"), &[opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        made.push(bin.clone());
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(out.status.code(), interp.status.code(), "{program} {opt}: exit status differs from the interpreter: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
    for f in &made {
        let _ = fs::remove_file(f);
    }
}

macro_rules! agree_tests {
    ($($name:ident => $program:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                agree($program);
            }
        )*
    };
}

agree_tests! {
    agree_push_index => "vecstr452_1_push_index",
    agree_pop_to_end => "vecstr452_2_pop_to_end",
    agree_literal => "vecstr452_3_literal",
    agree_fill => "vecstr452_4_fill",
    agree_swap => "vecstr452_5_swap",
    agree_clear_push => "vecstr452_6_clear_push",
    agree_index_write => "vecstr452_7_index_write",
    agree_var_param => "vecstr452_8_var_param",
    agree_returned => "vecstr452_9_returned",
    agree_unique_holds => "vecstr452_10_unique_holds",
    agree_channel => "vecstr452_11_channel",
    agree_spawn => "vecstr452_12_spawn",
    agree_cancel => "vecstr452_13_cancel",
    agree_loop_push => "vecstr452_L1_push_loop",
    agree_loop_int_control => "vecstr452_L2_int_control",
    agree_loop_literal_control => "vecstr452_L3_literal_control",
    agree_loop_unique => "vecstr452_L4_unique_loop",
    agree_loop_channel => "vecstr452_L5_channel_loop",
    agree_loop_cancel => "vecstr452_L6_cancel_loop",
    agree_loop_overwrite_pop_clear => "vecstr452_L7_overwrite_pop_clear_loop",
}

/// The live blocks of a loop program at n=200 and n=400.
fn two_sizes(program: &str) -> (u64, u64) {
    let (a, b) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={a}; n=400 live={b}");
    (a, b)
}

#[test]
fn live_push_loop_leaves_one_pinned_block_per_round_above_the_literal_control() {
    let (p200, p400) = two_sizes("vecstr452_L1_push_loop");
    let (c200, c400) = two_sizes("vecstr452_L3_literal_control");
    assert_eq!((p200, p400), (c200, c400), "the push loop must match the literal control (({p200}, {p400}) vs ({c200}, {c400}))");
}

#[test]
fn live_controls_do_not_grow() {
    let (i200, i400) = two_sizes("vecstr452_L2_int_control");
    assert_eq!(i200, i400, "the Vec[Int] control grew ({i200} vs {i400})");
    let (l200, l400) = two_sizes("vecstr452_L3_literal_control");
    assert_eq!(l200, l400, "the literal-Str control grew ({l200} vs {l400})");
}

fn grows_like_the_push_loop(program: &str) {
    let (a, b) = two_sizes(program);
    assert_eq!(a, b, "{program}: live blocks must stay flat (n=200: {a}, n=400: {b})");
}

#[test]
fn live_unique_type_holding_a_vec_str_grows_like_the_push_loop() {
    grows_like_the_push_loop("vecstr452_L4_unique_loop");
}

#[test]
fn live_vec_str_sent_over_a_channel_grows_like_the_push_loop() {
    grows_like_the_push_loop("vecstr452_L5_channel_loop");
}

#[test]
fn live_cancelled_riverflow_owning_a_vec_str_grows_like_the_push_loop() {
    grows_like_the_push_loop("vecstr452_L6_cancel_loop");
}

/// B-1614: fixed-length `Vec[Str]` overwrite (`v[0] = int_str(i)`), `vec_pop`, and `vec_clear` inside a loop.
/// Passes flat at (6, 6) matching the literal control after the stage-2 `Vec[Str]` fix (B-2094 / B-2236),
/// rather than pinning the former one-block-per-round growth.
#[test]
fn live_overwrite_pop_clear_loop() {
    let (a, b) = two_sizes("vecstr452_L7_overwrite_pop_clear_loop");
    let (c200, c400) = two_sizes("vecstr452_L3_literal_control");
    assert_eq!((c200, c400), (6, 6), "literal control must stay at (6, 6)");
    assert_eq!((a, b), (c200, c400), "overwrite/pop/clear loop must pass flat at (6, 6) matching the literal control (({a}, {b}) vs ({c200}, {c400}))");
}

/// B-2094 / B-2236: `Vec[Str]` owns its elements instead of pinning them on store: no `rt_str_pin` precedes a store into `.data[]`,
/// and both `v` and `w` and `l` drop their `Str` elements before freeing `.data`.
#[test]
fn pin_precedes_every_vec_store() {
    let dir = scratch();
    let prog = dir.join("pin_stores.cm");
    fs::write(
        &prog,
        "pub fn main() {\n    var v: Vec[Str] = vec_new();\n    vec_push(v, int_str(7));\n    var w: Vec[Str] = vec_fill(2, int_str(5));\n    let l: Vec[Str] = [int_str(1), \"b\"];\n    v[0] = int_str(3);\n    print(v[0], vec_len(w), vec_len(l));\n}\n",
    )
    .expect("write the program");
    let c = dir.join("pin_stores.c");
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    let text = fs::read_to_string(&c).expect("read the C");
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| l.starts_with("#line") && l.contains("pin_stores.cm")).expect("the program's first #line");
    let mut stores = 0;
    let mut drops = 0;
    for i in start..lines.len() {
        let l = lines[i].trim_end();
        if l.contains("rt_str_release_slot") && l.contains(".data[") {
            drops += 1;
        }
        if !l.contains(".data[") || !l.ends_with(';') {
            continue;
        }
        let Some((_, val)) = l.trim_end_matches(';').rsplit_once("] = ") else { continue };
        let val = val.trim_end_matches(" }").trim();
        if !val.starts_with('t') || !val[1..].chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        stores += 1;
        let bad_pin = format!("rt_str_pin({});", val);
        let from = i.saturating_sub(40);
        assert!(!lines[from..i].iter().any(|p| p.trim() == bad_pin), "the store `{}` unexpectedly pinned `{}`", l, bad_pin);
    }
    assert!(stores >= 4, "expected at least 4 Vec[Str] stores (push, literal elements, index write), found {}", stores);
    assert!(drops >= 4, "expected element release loops/statements (index overwrite + 3 Vec drops), found {}", drops);
}

/// Lane 503 (D2): the path guard names both tests when a second one writes a path.
#[test]
fn the_path_guard_names_both_tests_when_a_second_test_writes_a_path() {
    let mut map = std::collections::BTreeMap::new();
    let p = Path::new("scratch/leak_452/guard_probe_200.c");
    assert_eq!(check_claim(&mut map, p, "test_a"), Ok(()));
    assert_eq!(check_claim(&mut map, p, "test_a"), Ok(()), "the same test may write its own path again");
    let err = check_claim(&mut map, p, "test_b").expect_err("a second test on the same path");
    assert!(err.contains("test_a") && err.contains("test_b") && err.contains("guard_probe_200.c"), "{err}");
    assert_eq!(check_claim(&mut map, Path::new("scratch/leak_452/other.c"), "test_b"), Ok(()));
}
