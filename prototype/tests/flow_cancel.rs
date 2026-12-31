//! Lane 027: a Bytes value held across a suspension in one expression is E0119 (it would be a frame temporary the
//! cancel unwind cannot free); the bound form is an owned place and does not leak on cancel. Lane 292 adds the same
//! check for a unique record holding a Bytes and the unwind of a bound resource.
//!
//! Generated files go to `scratch/flow_cancel/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Lane 503 (D2, B-1263): the test that first wrote each path, by the name of its thread (libtest names a test thread after the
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

/// Lane 503 (D2, B-1263): every call of `live_blocks_env` writes files of its own. The stem carries `_<pid>_<counter>`, so no two
/// calls, on any threads, share a path (one test's gcc never has open for writing the binary another test runs: ETXTBSY), and a
/// call removes its own files once it has read the result.
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_stem(base: &str) -> String {
    format!("{base}_{}_{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

fn live_blocks(src: &PathBuf, name: &str, n: u32) -> u64 {
    live_blocks_env(src, name, n, &[])
}

fn live_blocks_env(src: &PathBuf, name: &str, n: u32, env: &[(&str, &str)]) -> u64 {
    let dir = root().join("../scratch/flow_cancel");
    fs::create_dir_all(&dir).unwrap();
    let text = fs::read_to_string(src).unwrap().replace("let n = 200;", &format!("let n = {};", n));
    let stem = unique_stem(&format!("{name}_{n}"));
    let prog = dir.join(format!("{stem}.cm"));
    claim(&prog);
    fs::write(&prog, text).unwrap();
    let c = dir.join(format!("{stem}.c"));
    claim(&c);
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().unwrap();
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(&stem);
    claim(&bin);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").envs(env.iter().copied()).output().unwrap();
    assert!(out.status.success());
    for f in [&prog, &c, &bin] {
        let _ = fs::remove_file(f);
    }
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).unwrap();
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).unwrap().parse().unwrap()
}

#[test]
fn a_bound_buffer_is_freed_when_the_riverflow_is_cancelled() {
    let dir = root().join("tests/programs");
    for n in [200, 2000] {
        let with = live_blocks(&dir.join("flow027_x01_ok_cancel_bytes_bound_before_suspension.cm"), "x01", n);
        let base = live_blocks(&dir.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), "base", n);
        assert_eq!(with, base, "n={n}: a cancelled riverflow leaked a Bytes buffer");
    }
}

#[test]
fn a_bound_unique_record_is_freed_when_the_riverflow_is_cancelled() {
    let repros = root().join("tests/repros_292");
    let programs = root().join("tests/programs");
    for n in [200, 2000] {
        let with = live_blocks(&repros.join("f5_ok.cm"), "f5_ok", n);
        let base = live_blocks(&programs.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), "base292", n);
        assert_eq!(with, base, "n={n}: a cancelled riverflow leaked the buffer of a unique record");
    }
}

fn run_in_every_engine(file: &Path, tag: &str, want: &str) {
    let run = |cmd: &mut Command, what: &str| {
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}: {}", what, String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{}", what);
    };
    run(Command::new(BIN).arg(file), "interpreter");
    run(Command::new(BIN).arg("--run-mir").arg(file), "MIR executor");
    let dir = root().join("../scratch/flow_cancel");
    fs::create_dir_all(&dir).unwrap();
    let stem = unique_stem(tag);
    let c = dir.join(format!("{stem}.c"));
    claim(&c);
    let bin = dir.join(&stem);
    claim(&bin);
    let emit = Command::new(BIN).arg("--emit-c").arg(file).arg("-o").arg(&c).output().unwrap();
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).output().unwrap();
    for f in [&c, &bin] {
        let _ = fs::remove_file(f);
    }
    assert!(out.status.success(), "C: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "C");
}

#[test]
fn a_bound_resource_is_unwound_on_cancel_in_every_engine() {
    let file = root().join("tests/repros_292/r1_ok.cm");
    run_in_every_engine(&file, "r1_ok", "unwound 5\nmain done\n");
}

/// Lane 256 (B-515): a riverflow cancelled while it is suspended (in `yield` or in `recv`) runs no statement after it
/// resumes, in the interpreter, the MIR executor and C (checkpoints as built: the start of each task step).
#[test]
fn a_riverflow_cancelled_while_suspended_runs_no_statement_after_it_resumes() {
    let file = root().join("tests/repros_256/cancel_checkpoint.cm");
    run_in_every_engine(&file, "cancel_checkpoint", "a1\nb1\nmain done 2\n");
}

// Lane 320 (DECISIONS 117.320): the cancel drop of a frame frees the value of a blocked `send` (B-863) and an owning `Result`
// whose payload is a unique record holding Bytes (B-887), on the normal path too. Live blocks at exit, never resident size.

const CTRL_INT: &str = "cancel_bytes_0_ok_baseline_no_bytes.cm";

fn prog(name: &str) -> PathBuf {
    root().join("tests/programs").join(name)
}

/// The program's live blocks at n=200 and n=400 equal the control's at the same n.
fn equals_control(file: &str, control: &str) {
    let fstem = file.trim_end_matches(".cm");
    let cstem = control.trim_end_matches(".cm");
    for n in [200, 400] {
        let with = live_blocks(&prog(file), fstem, n);
        let base = live_blocks(&prog(control), &format!("ctl_{fstem}_{cstem}"), n);
        assert_eq!(with, base, "{file} at n={n}: live blocks differ from the control {control}");
    }
}

/// The program's live blocks do not grow with the loop count.
fn flat(file: &str) {
    let small = live_blocks(&prog(file), file.trim_end_matches(".cm"), 200);
    let large = live_blocks(&prog(file), file.trim_end_matches(".cm"), 400);
    assert_eq!(small, large, "{file}: live blocks grew with the count (n=200: {small}, n=400: {large})");
}

#[test]
fn a_riverflow_cancelled_in_a_blocked_send_frees_the_value_it_was_sending() {
    equals_control("cancel320_b863_blocked_send.cm", "cancel320_b863_control_send_empty.cm");
}

#[test]
fn a_bound_value_sent_by_a_cancelled_riverflow_is_freed() {
    equals_control("cancel320_b863_bound_value.cm", "cancel320_b863_control_send_empty.cm");
}

#[test]
fn a_send_that_completed_before_the_cancel_is_not_freed_twice() {
    // A send leaves one runtime-owned channel-buffer block per round with or without a cancel (rt_chan.h, not this lane), so the
    // twins are judged against the same loop whose worker sends an empty buffer.
    equals_control("cancel320_b863_send_done_then_cancel.cm", "cancel320_b863_control_send_done_then_cancel.cm");
    equals_control("cancel320_b863_send_completes.cm", "cancel320_b863_control_send_completes.cm");
}

#[test]
fn an_owning_err_result_held_across_a_cancelled_suspension_is_freed() {
    equals_control("cancel320_b887_cancel_let_bound_result.cm", CTRL_INT);
    equals_control("cancel320_b887_cancel_match_arm.cm", CTRL_INT);
    equals_control("cancel320_b887_discarded_before_cancel.cm", CTRL_INT);
}

#[test]
fn an_ok_bytes_result_held_across_a_cancelled_suspension_stays_at_the_control() {
    equals_control("cancel320_b887_ok_let_bound.cm", CTRL_INT);
    equals_control("cancel320_b887_ok_match_arm.cm", CTRL_INT);
}

#[test]
fn a_result_whose_payload_is_a_unique_record_with_bytes_is_freed_on_the_normal_path() {
    for f in [
        "cancel320_b887_normal_discard.cm",
        "cancel320_b887_normal_match.cm",
        "cancel320_b887_normal_is.cm",
        "cancel320_b887_normal_ok_rec.cm",
        "cancel320_b887_moved_on.cm",
    ] {
        flat(f);
    }
    // The control is an empty loop: the same runtime blocks.
    flat("cancel320_b887_normal_control.cm");
}

#[test]
fn a_result_dropped_by_a_failed_with_close_is_freed() {
    // Under the close-failure hook the odd rounds drop the block's `Result` (an `Ok(Bytes)` or an `Err` enum holding Bytes) and
    // keep one runtime-owned block each (base: 106 and 206); the dropped `Result` must add nothing to that.
    let p = prog("cancel320_b887_with_close_dropped.cm");
    let small = live_blocks_env(&p, "wc200", 200, &[("CAIMAN_CLOSE_FAIL", "Doc")]);
    let large = live_blocks_env(&p, "wc400", 400, &[("CAIMAN_CLOSE_FAIL", "Doc")]);
    assert!(large - small <= 100, "the dropped Result leaked: n=200 live {small}, n=400 live {large}");
}

// Lane 441 (DECISIONS 117.441): the bound twin of each shape that E0119 now rejects is flat on cancel, as the control is. The loop
// is the F5 shape of lane 292 with a `let n = 200;` line; the shape itself is rejected, so only the twin has a run.

#[test]
fn the_bound_twins_of_the_lane_441_shapes_leave_the_live_blocks_of_the_control() {
    // The control is built under a name of its own: the lane 320 tests build the same file in parallel under another one.
    for n in [200, 400] {
        let base = live_blocks(&prog(CTRL_INT), "ctl441", n);
        for file in [
            "e0119_441_binary.cm",
            "e0119_441_index.cm",
            "e0119_441_if.cm",
            "e0119_441_while.cm",
            "e0119_441_result_cell.cm",
            "e0119_441_trait_struct.cm",
            "e0119_441_trait_dyn.cm",
            "e0119_441_lent_bytes.cm",
            "e0119_441_lent_record.cm",
        ] {
            let with = live_blocks(&prog(file), file.trim_end_matches(".cm"), n);
            assert_eq!(with, base, "{file} at n={n}: live blocks differ from the control {CTRL_INT}");
        }
    }
}

/// B-861: the bound twin of a resource temporary before a suspending trait method is unwound on cancel in every engine.
#[test]
fn a_resource_bound_before_a_suspending_trait_method_is_unwound_in_every_engine() {
    let file = root().join("tests/repros_292/p20_ok.cm");
    run_in_every_engine(&file, "p20_ok", "unwound 5\nmain done\n");
}

// Lane 350 (B-700, B-928): a counted Str binding (heap and literal) held across a suspension at which its riverflow is cancelled,
// and one at which it fails (lane 284), leaves the live blocks of the same loop without the Str (the control), at both sizes.

#[test]
fn counted_str_bindings_held_across_a_cancelled_suspension_are_freed() {
    equals_control("str350_cancel_held.cm", CTRL_INT);
}

#[test]
fn counted_str_bindings_held_across_a_failing_suspension_are_freed() {
    equals_control("str350_fail_held.cm", "str350_fail_control.cm");
}

/// Lane 503 (D2): the path guard names both tests when a second one writes a path.
#[test]
fn the_path_guard_names_both_tests_when_a_second_test_writes_a_path() {
    let mut map = std::collections::BTreeMap::new();
    let p = Path::new("scratch/flow_cancel/guard_probe_200.c");
    assert_eq!(check_claim(&mut map, p, "test_a"), Ok(()));
    assert_eq!(check_claim(&mut map, p, "test_a"), Ok(()), "the same test may write its own path again");
    let err = check_claim(&mut map, p, "test_b").expect_err("a second test on the same path");
    assert!(err.contains("test_a") && err.contains("test_b") && err.contains("guard_probe_200.c"), "{err}");
    assert_eq!(check_claim(&mut map, Path::new("scratch/flow_cancel/other.c"), "test_b"), Ok(()));
    let s1 = unique_stem("ctl_cancel320_b863_control_send_empty");
    let s2 = unique_stem("ctl_cancel320_b863_control_send_empty");
    assert_ne!(s1, s2, "unique_stem must never repeat across calls");
}

#[test]
fn b1293_option_rec_match_arm_cancel_and_counted_tree_channel_are_flat() {
    let opt_src = r#"
unique type Rec { b: Bytes }
fn mko(k: Int): Option[Rec] { if k % 2 == 0 { Some(Rec { b: bytes_new(8) }) } else { None } }
fn w_named(c: Channel[Int], k: Int) with Suspend {
    let o = mko(k);
    match o {
        Some(r) => { discard recv(c); print(bytes_len(r.b)) },
        None => { discard recv(c); print(0) },
    }
}
fn w_temp(c: Channel[Int], k: Int) with Suspend {
    match mko(k) {
        Some(r) => { discard recv(c); print(bytes_len(r.b)) },
        None => { discard recv(c); print(0) },
    }
}
unique type RecS { b: Bytes, s: Str }
fn w_recs(c: Channel[Int], k: Int) with Suspend {
    let o: Option[RecS] = if k % 2 == 0 { Some(RecS { b: bytes_new(8), s: "rs" + int_str(k) }) } else { None };
    match o {
        Some(r) => { discard recv(c); print(len(r.s) + bytes_len(r.b)) },
        None => { discard recv(c); print(0) },
    }
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let c1 = channel(1, Block);
        let h1 = spawn w_named(c1, i);
        yield();
        cancel(h1);
        yield();
        let c2 = channel(1, Block);
        let h2 = spawn w_temp(c2, i);
        yield();
        cancel(h2);
        yield();
        let c3 = channel(1, Block);
        let h3 = spawn w_recs(c3, i);
        yield();
        cancel(h3);
        yield();
        i = i + 1;
    }
    print("done", i);
}
"#;
    let ctl_opt_src = r#"
fn w_ctl(c: Channel[Int], k: Int) with Suspend {
    discard recv(c);
    print(k);
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    while i < n {
        let c1 = channel(1, Block);
        let h1 = spawn w_ctl(c1, i);
        yield();
        cancel(h1);
        yield();
        let c2 = channel(1, Block);
        let h2 = spawn w_ctl(c2, i);
        yield();
        cancel(h2);
        yield();
        let c3 = channel(1, Block);
        let h3 = spawn w_ctl(c3, i);
        yield();
        cancel(h3);
        yield();
        i = i + 1;
    }
    print("done", i);
}
"#;
    let tree_src = r#"
struct CTree { v: Int, s: Str, l: Option[CTree], r: Option[CTree] }
fn mkct(d: Int, v: Int): CTree {
    if d <= 0 {
        CTree { v: v, s: "ct" + int_str(v), l: None, r: None }
    } else {
        CTree { v: v, s: "ct" + int_str(v), l: Some(mkct(d - 1, v + 1)), r: Some(mkct(d - 1, v + 2)) }
    }
}
unique type Tree { v: Int, b: Bytes, s: Str, l: Option[Tree], r: Option[Tree] }
fn mkt(d: Int, v: Int): Tree {
    if d <= 0 {
        Tree { v: v, b: bytes_new(8), s: "t" + int_str(v), l: None, r: None }
    } else {
        Tree { v: v, b: bytes_new(8), s: "t" + int_str(v), l: Some(mkt(d - 1, v + 1)), r: Some(mkt(d - 1, v + 2)) }
    }
}
fn sender(c: Channel[Tree], d: Int, i: Int) with Suspend {
    discard send(c, mkt(d, i));
}
fn blocked_sender(c: Channel[Tree], d: Int, i: Int) with Suspend {
    discard send(c, mkt(d, i));
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    let c = channel(2, Block);
    let c_old = channel(1, DropOldest);
    let c_new = channel(1, DropNewest);
    let c_blk = channel(1, Block);
    discard send(c_blk, mkt(1, 0));
    let c_ct = channel(1, DropOldest);
    var i = 0;
    var total = 0;
    while i < n {
        let h = spawn sender(c.clone(), 2, i);
        let got = recv(c);
        total = total + got.v + len(got.s);
        discard h.join();
        let sh = mkt(2, i);
        total = total + sh.v;
        discard send(c_old, sh);
        let csh = mkct(2, i);
        discard send(c_ct, csh);
        total = total + csh.v;
        discard send(c_new, mkt(2, i));
        let hb = spawn blocked_sender(c_blk.clone(), 2, i);
        yield();
        cancel(hb);
        yield();
        i = i + 1;
    }
    discard recv(c_old);
    discard recv(c_ct);
    discard recv(c_new);
    discard recv(c_blk);
    print(total);
}
"#;
    let dir = root().join("../scratch/flow_cancel");
    fs::create_dir_all(&dir).unwrap();
    let measure = |tag: &str, body: &str, n: u32| -> (PathBuf, u64) {
        let stem = unique_stem(&format!("{tag}_{n}"));
        let p = dir.join(format!("{stem}.cm"));
        claim(&p);
        fs::write(&p, body.replace("let n = 200;", &format!("let n = {n};"))).unwrap();
        let lv = live_blocks(&p, &format!("{tag}_{n}"), n);
        (p, lv)
    };
    let (opt200, a200) = measure("b1293_opt", opt_src, 200);
    let (ctl200, b200) = measure("b1293_opt_ctl", ctl_opt_src, 200);
    let _ = fs::remove_file(&ctl200);
    eprintln!("b1293_opt n=200: got={a200}, ctl={b200}");
    assert_eq!(a200, b200, "b1293_opt n=200: leaked vs control ({a200} vs {b200})");
    let (opt400, a400) = measure("b1293_opt", opt_src, 400);
    let (ctl400, b400) = measure("b1293_opt_ctl", ctl_opt_src, 400);
    let _ = fs::remove_file(&opt400);
    let _ = fs::remove_file(&ctl400);
    eprintln!("b1293_opt n=400: got={a400}, ctl={b400}");
    assert_eq!(a400, b400, "b1293_opt n=400: leaked vs control ({a400} vs {b400})");

    let (tree200, t200) = measure("b1293_tree", tree_src, 200);
    let (tree400, t400) = measure("b1293_tree", tree_src, 400);
    let _ = fs::remove_file(&tree400);
    eprintln!("b1293_tree: n=200 live={t200}; n=400 live={t400}");
    assert_eq!((t200, t400), (6, 6), "b1293_tree: expected flat 6/6 live, got ({t200}, {t400})");

    for (tag, p) in [("b1293_opt", opt200), ("b1293_tree", tree200)] {
        let want = String::from_utf8_lossy(&Command::new(BIN).arg(&p).output().unwrap().stdout).to_string();
        let c = dir.join(format!("{}.c", unique_stem(&format!("{tag}_san"))));
        claim(&c);
        let emit = Command::new(BIN).arg("--emit-c").arg(&p).arg("-o").arg(&c).output().unwrap();
        assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
        for opt in ["-O0", "-O2"] {
            let bin = dir.join(unique_stem(&format!("{tag}_san_{opt}")));
            claim(&bin);
            let cc = Command::new("gcc").args([opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().unwrap();
            assert!(cc.status.success(), "gcc {opt}: {}", String::from_utf8_lossy(&cc.stderr));
            let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_dir_all(format!("{}.dSYM", bin.display()));
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{tag} {opt}: {err}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), want);
        }
        let _ = fs::remove_file(&c);
        let _ = fs::remove_file(&p);
    }
}
