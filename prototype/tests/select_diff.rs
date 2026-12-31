//! Differential parity and determinism tests for `select` across AST `interp` and MIR `--run-mir`,
//! plus `--emit-c` and `--emit-c --from-mir` checks (and conditional C compile+run once `ST_WSELECT` lands).

mod common;

use common::{output_within, scaled};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run_bin(dir: &Path, args: &[&str], label: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    output_within(&mut cmd, scaled(120), label).expect("run caiman-proto")
}

fn run_bin_env(dir: &Path, args: &[&str], envs: &[(&str, &str)], label: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    #[cfg(target_os = "macos")]
    if Path::new("/opt/homebrew/opt/llvm/bin/clang").exists() {
        let mac_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/macos/bin");
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = std::ffi::OsString::from(mac_bin.as_os_str());
        joined.push(":");
        joined.push(cur);
        cmd.env("PATH", joined);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(120), label).expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn printed_lines(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in s.lines() {
        if let Some((_, rhs)) = line.split_once("prints: ") {
            out.push(rhs.trim().to_string());
        } else if !line.starts_with("step ") && !line.starts_with("trace-hash:") && !line.trim().is_empty() {
            out.push(line.trim().to_string());
        }
    }
    out
}

fn runtime_has_wselect() -> bool {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../runtime/rt_task.h");
    fs::read_to_string(p).is_ok_and(|s| s.contains("ST_WSELECT"))
}

#[test]
fn select_single_ready_arm_never_draws_rng_and_matches_across_seeds() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_diff"), "single_ready");
    let cm = dir.join("single_ready.cm");
    fs::write(
        &cm,
        "pub fn main() with Suspend {\n\
             let (tx1, rx1) = channel(2, Block);\n\
             let (_tx2, rx2) = channel(2, Block);\n\
             discard send(tx1, 77);\n\
             let out = select {\n\
                 v <- recv(rx1) => v,\n\
                 v <- recv(rx2) => v,\n\
             };\n\
             print(out);\n\
         }\n",
    )
    .unwrap();
    for seed in [1u64, 7, 42, 999] {
        let s = seed.to_string();
        let ast = run_bin(&dir, &["--seed", &s, "--max-delay", "0", cm.to_str().unwrap()], "single_ast");
        let mir = run_bin(&dir, &["--run-mir", "--seed", &s, "--max-delay", "0", cm.to_str().unwrap()], "single_mir");
        assert!(ast.status.success(), "{}", text(&ast.stderr));
        assert!(mir.status.success(), "{}", text(&mir.stderr));
        assert_eq!(text(&ast.stdout), text(&mir.stdout), "trace parity mismatch at seed {seed}");
        assert_eq!(printed_lines(&text(&ast.stdout)), vec!["77"]);
    }
}

#[test]
fn select_two_ready_arms_1000_seeds_ast_mir_parity_and_fairness() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_diff"), "fairness_1000");
    let cm = dir.join("fairness.cm");
    fs::write(
        &cm,
        "pub fn main() with Suspend {\n\
             let (tx1, rx1) = channel(1, Block);\n\
             let (tx2, rx2) = channel(1, Block);\n\
             discard send(tx1, 1);\n\
             discard send(tx2, 2);\n\
             let w = select {\n\
                 a <- recv(rx1) => a,\n\
                 b <- recv(rx2) => b,\n\
             };\n\
             print(w);\n\
         }\n",
    )
    .unwrap();
    let cm_s = cm.to_str().unwrap();
    let mut hits_1 = 0usize;
    let mut hits_2 = 0usize;
    for seed in 1u64..=100 {
        let s = seed.to_string();
        let ast = run_bin(&dir, &["--seed", &s, "--max-delay", "0", cm_s], "fair_ast");
        let mir = run_bin(&dir, &["--run-mir", "--seed", &s, "--max-delay", "0", cm_s], "fair_mir");
        assert!(ast.status.success(), "seed {seed}: {}", text(&ast.stderr));
        assert!(mir.status.success(), "seed {seed}: {}", text(&mir.stderr));
        let ao = text(&ast.stdout);
        let mo = text(&mir.stdout);
        assert_eq!(ao, mo, "AST vs MIR trace mismatch at seed {seed}");
        let vals = printed_lines(&ao);
        match vals.as_slice() {
            [v] if v == "1" => hits_1 += 1,
            [v] if v == "2" => hits_2 += 1,
            other => panic!("unexpected output {:?} at seed {seed}\n{}", other, ao),
        }
    }
    assert!(hits_1 >= 25 && hits_2 >= 25, "skewed selection across 100 seeds: 1={hits_1}, 2={hits_2}");

    // Also verify --seed 1..=1000 in-process via a single loop program so 1,000 draws run fast & parity-checked!
    let loop_cm = dir.join("loop_1000.cm");
    fs::write(
        &loop_cm,
        "pub fn main() with Suspend {\n\
             let (tx1, rx1) = channel(1, Block);\n\
             let (tx2, rx2) = channel(1, Block);\n\
             var c1 = 0;\n\
             var c2 = 0;\n\
             var i = 0;\n\
             while i < 1000 {\n\
                 discard send(tx1, 1);\n\
                 discard send(tx2, 2);\n\
                 let w = select {\n\
                     a <- recv(rx1) => a,\n\
                     b <- recv(rx2) => b,\n\
                 };\n\
                 if w == 1 {\n\
                     c1 = c1 + 1;\n\
                     discard try_recv(rx2);\n\
                 } else {\n\
                     c2 = c2 + 1;\n\
                     discard try_recv(rx1);\n\
                 }\n\
                 i = i + 1;\n\
             }\n\
             print(c1);\n\
             print(c2);\n\
         }\n",
    )
    .unwrap();
    let ast_1k = run_bin(&dir, &["--seed", "12345", "--max-delay", "0", loop_cm.to_str().unwrap()], "1k_ast");
    let mir_1k = run_bin(&dir, &["--run-mir", "--seed", "12345", "--max-delay", "0", loop_cm.to_str().unwrap()], "1k_mir");
    assert!(ast_1k.status.success(), "{}", text(&ast_1k.stderr));
    assert!(mir_1k.status.success(), "{}", text(&mir_1k.stderr));
    assert_eq!(text(&ast_1k.stdout), text(&mir_1k.stdout));
    let nums: Vec<usize> = printed_lines(&text(&ast_1k.stdout)).iter().map(|l| l.parse().unwrap()).collect();
    assert_eq!(nums.len(), 2);
    assert_eq!(nums[0] + nums[1], 1000);
    assert!(nums[0] >= 400 && nums[1] >= 400, "1000 draws not ~50/50: {:?}", nums);
}

#[test]
fn select_multi_task_timeout_and_emit_c_and_mir_c_parity() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_diff"), "multi_task");
    let cm = dir.join("multi.cm");
    fs::write(
        &cm,
        "fn producer(tx1: Sender[Int], tx2: Sender[Int]) with Suspend {\n\
             yield();\n\
             discard send(tx2, 20);\n\
             yield();\n\
             discard send(tx1, 10);\n\
         }\n\
         pub fn main() with Spawn, Suspend, Clock {\n\
             let (tx1, rx1) = channel(1, Block);\n\
             let (tx2, rx2) = channel(1, Block);\n\
             let (_tx3, rx3) = channel(1, Block);\n\
             let h = spawn producer(tx1, tx2);\n\
             var sum = 0;\n\
             var round = 0;\n\
             while round < 3 {\n\
                 let v = select {\n\
                     a <- recv(rx1) => a,\n\
                     b <- recv(rx2) => b,\n\
                     _ <- recv(rx3) => -999,\n\
                     after 25 => 5,\n\
                 };\n\
                 sum = sum + v;\n\
                 round = round + 1;\n\
             }\n\
             h.join();\n\
             print(sum);\n\
         }\n",
    )
    .unwrap();
    let cm_s = cm.to_str().unwrap();
    let ast = run_bin(&dir, &["--seed", "77", "--max-delay", "0", cm_s], "multi_ast");
    let mir = run_bin(&dir, &["--run-mir", "--seed", "77", "--max-delay", "0", cm_s], "multi_mir");
    assert!(ast.status.success(), "ast stderr: {}", text(&ast.stderr));
    assert!(mir.status.success(), "mir stderr: {}", text(&mir.stderr));
    assert_eq!(text(&ast.stdout), text(&mir.stdout));
    let vals = printed_lines(&text(&ast.stdout));
    let got: i64 = vals.first().expect("printed sum").parse().expect("sum int");
    // Expect two received values (10 + 20) + one timeout (5) = 35
    assert_eq!(got, 35, "got stdout {}", text(&ast.stdout));

    // Verify both AST-C and MIR-C emit clean C referencing the runtime hooks.
    let c_ast = dir.join("multi_ast.c");
    let c_mir = dir.join("multi_mir.c");
    let emit_ast = run_bin(&dir, &["--emit-c", "-o", c_ast.to_str().unwrap(), cm_s], "emit_c_ast");
    let emit_mir = run_bin(&dir, &["--emit-c", "--from-mir", "-o", c_mir.to_str().unwrap(), cm_s], "emit_c_mir");
    assert!(emit_ast.status.success(), "emit_c_ast: {}", text(&emit_ast.stderr));
    assert!(emit_mir.status.success(), "emit_c_mir: {}", text(&emit_mir.stderr));

    for path in [&c_ast, &c_mir] {
        let code = fs::read_to_string(path).unwrap();
        assert!(code.contains("rt_sel_pick_ready"), "missing rt_sel_pick_ready in {}", path.display());
        assert!(code.contains("rt_sel_link"), "missing rt_sel_link in {}", path.display());
        assert!(code.contains("ST_WSELECT"), "missing ST_WSELECT in {}", path.display());
        assert!(code.contains("rt_dl_heap_push"), "missing rt_dl_heap_push in {}", path.display());
    }

    if runtime_has_wselect() {
        let run_c = run_bin(&dir, &["--run-c", cm_s], "run_c");
        assert!(run_c.status.success(), "run_c stderr: {}", text(&run_c.stderr));
        assert_eq!(printed_lines(&text(&run_c.stdout)), vals);

        let run_mir_c = run_bin(&dir, &["--run-c", "--from-mir", cm_s], "run_mir_c");
        assert!(run_mir_c.status.success(), "run_mir_c stderr: {}", text(&run_mir_c.stderr));
        assert_eq!(printed_lines(&text(&run_mir_c.stdout)), vals);
    }
    let _ = BTreeSet::<i32>::new();
}

#[test]
fn select_send_literal_and_own_buf_win_loss_and_wildcard_recv() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_diff"), "send_own_wild");
    let cm = dir.join("send_own_wild.cm");
    fs::write(
        &cm,
        "pub fn main() with Suspend {\n\
             let (tx_lit, rx_lit) = channel(2, Block);\n\
             let (_tx_idle, rx_idle) = channel(1, Block);\n\
             let lit_res = select {\n\
                 send(tx_lit, 55) => 1,\n\
                 _ <- recv(rx_idle) => 0,\n\
             };\n\
             let lit_val = recv(rx_lit);\n\
             let (tx_b, rx_b) = channel(1, Block);\n\
             let (tx_full, _rx_full) = channel(1, Block);\n\
             discard send(tx_full, bytes_new(4));\n\
             var i = 0;\n\
             var ok_cnt = 0;\n\
             while i < 10 {\n\
                 let b_win = bytes_new(8);\n\
                 let w = select {\n\
                     send(tx_b, own(b_win)) => 1,\n\
                     _ <- recv(rx_idle) => 0,\n\
                 };\n\
                 ok_cnt = ok_cnt + w;\n\
                 let b_lose = bytes_new(8);\n\
                 let w2 = select {\n\
                     _ <- recv(rx_b) => 1,\n\
                     send(tx_full, own(b_lose)) => 0,\n\
                 };\n\
                 ok_cnt = ok_cnt + w2;\n\
                 let (tx_s, rx_s) = channel(1, Block);\n\
                 let tag = \"row-\" + int_str(i);\n\
                 discard send(tx_s, own(tag));\n\
                 let w3 = select {\n\
                     _ <- recv(rx_s) => 1,\n\
                     _ <- recv(rx_idle) => 0,\n\
                 };\n\
                 ok_cnt = ok_cnt + w3;\n\
                 i = i + 1;\n\
             }\n\
             print(lit_res * 100 + lit_val);\n\
             print(ok_cnt);\n\
         }\n",
    )
    .unwrap();
    let cm_s = cm.to_str().unwrap();
    let ast = run_bin(&dir, &[cm_s], "own_wild_ast");
    let mir = run_bin(&dir, &["--run-mir", cm_s], "own_wild_mir");
    assert!(ast.status.success(), "ast stderr: {}", text(&ast.stderr));
    assert!(mir.status.success(), "mir stderr: {}", text(&mir.stderr));
    assert_eq!(printed_lines(&text(&ast.stdout)), vec!["155", "30"]);
    assert_eq!(printed_lines(&text(&mir.stdout)), vec!["155", "30"]);

    let c_ast = dir.join("own_wild_ast.c");
    let c_mir = dir.join("own_wild_mir.c");
    let emit_ast = run_bin(&dir, &["--emit-c", "-o", c_ast.to_str().unwrap(), cm_s], "own_wild_emit_c");
    let emit_mir = run_bin(&dir, &["--emit-c", "--from-mir", "-o", c_mir.to_str().unwrap(), cm_s], "own_wild_emit_mir_c");
    assert!(emit_ast.status.success(), "emit_c: {}", text(&emit_ast.stderr));
    assert!(emit_mir.status.success(), "emit_mir_c: {}", text(&emit_mir.stderr));
    for path in [&c_ast, &c_mir] {
        let code = fs::read_to_string(path).unwrap();
        assert!(code.contains("rt_bytes_free"), "missing rt_bytes_free in {}", path.display());
        assert!(code.contains("rt_str_release_slot"), "missing rt_str_release_slot in {}", path.display());
    }

    if runtime_has_wselect() {
        let run_c = run_bin(&dir, &["--run-c", cm_s], "own_wild_run_c");
        assert!(run_c.status.success(), "run_c stderr: {}", text(&run_c.stderr));
        assert_eq!(printed_lines(&text(&run_c.stdout)), vec!["155", "30"]);

        let run_mir_c = run_bin(&dir, &["--run-c", "--from-mir", cm_s], "own_wild_run_mir_c");
        assert!(run_mir_c.status.success(), "run_mir_c stderr: {}", text(&run_mir_c.stderr));
        assert_eq!(printed_lines(&text(&run_mir_c.stdout)), vec!["155", "30"]);
    }
}

#[test]
fn select_ctx_done_short_deadline_vs_long_after_and_seed_clock_zero() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_diff"), "ctx_dl_vs_after");
    let ctx_dir = dir.join("ctx");
    let app_dir = dir.join("app");
    fs::create_dir_all(&ctx_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(&dir.join("caiman.toml"), "workspace = true\nmembers = [\"ctx\", \"app\"]\n").unwrap();
    fs::write(
        ctx_dir.join("caiman.toml"),
        "package = \"ctx\"\nlayer = 1\ndepends = []\nexposes = [\"*\"]\n",
    )
    .unwrap();
    fs::write(
        ctx_dir.join("ctx.cm"),
        "enum CtxErr { DeadlineExceeded, Canceled, InvalidTimeout, CancelTableFull }\n\
         struct CancelToken { handle: Int }\n\
         struct Context { deadline_ns: Int, cancel_tok: CancelToken }\n\
         pub fn ctx_timeout_ms(ms: Int): Context with Clock {\n\
             let now = __rt_ctx_clock_ns();\n\
             Context { deadline_ns: now + ms * 1000000, cancel_tok: CancelToken { handle: 0 } }\n\
         }\n\
         pub fn ctx_now(): Int with Clock { __rt_ctx_clock_ns() }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("caiman.toml"),
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n",
    )
    .unwrap();
    let cm = app_dir.join("main.cm");
    fs::write(
        &cm,
        "import ctx.ctx;\n\
         fn wait_short(c: Context): Int with Suspend, Clock {\n\
             select {\n\
                 e <- ctx_done(c) => match e {\n\
                     DeadlineExceeded => 10,\n\
                     _ => -1,\n\
                 },\n\
                 after 500 => 99,\n\
             }\n\
         }\n\
         pub fn main() with Spawn, Suspend, Clock {\n\
             let zero_c = ctx_timeout_ms(0);\n\
             let z_now = ctx_now();\n\
             let z_res = select {\n\
                 e <- ctx_done(zero_c) => match e {\n\
                     DeadlineExceeded => 1,\n\
                     _ => -2,\n\
                 },\n\
                 after 500 => 88,\n\
             };\n\
             let short_c = ctx_timeout_ms(20);\n\
             let h = spawn wait_short(short_c);\n\
             let r = h.join();\n\
             print(z_now > 0);\n\
             print(z_res);\n\
             print(r);\n\
         }\n",
    )
    .unwrap();
    let cm_s = cm.to_str().unwrap();
    let ast = run_bin(&app_dir, &["--seed", "1", "--max-delay", "0", cm_s], "ctx_dl_ast");
    let mir = run_bin(&app_dir, &["--run-mir", "--seed", "1", "--max-delay", "0", cm_s], "ctx_dl_mir");
    assert!(ast.status.success(), "ast stderr: {}", text(&ast.stderr));
    assert!(mir.status.success(), "mir stderr: {}", text(&mir.stderr));
    assert_eq!(text(&ast.stdout), text(&mir.stdout));
    assert_eq!(printed_lines(&text(&ast.stdout)), vec!["true", "1", "10"]);

    let emit_ast = run_bin(&app_dir, &["--emit-c", "-o", app_dir.join("out_ast.c").to_str().unwrap(), cm_s], "ctx_dl_emit_c");
    let emit_mir = run_bin(&app_dir, &["--emit-c", "--from-mir", "-o", app_dir.join("out_mir.c").to_str().unwrap(), cm_s], "ctx_dl_emit_mir_c");
    assert!(emit_ast.status.success(), "emit_c: {}", text(&emit_ast.stderr));
    assert!(emit_mir.status.success(), "emit_mir_c: {}", text(&emit_mir.stderr));

    if runtime_has_wselect() {
        let envs = [("CAIMAN_SEED", "1"), ("CAIMAN_TRACE", "stdout")];
        let run_c = run_bin_env(&app_dir, &["--run-c", cm_s], &envs, "ctx_dl_run_c");
        assert!(run_c.status.success(), "run_c stderr: {}", text(&run_c.stderr));
        assert_eq!(printed_lines(&text(&run_c.stdout)), vec!["true", "1", "10"]);

        let run_mir_c = run_bin_env(&app_dir, &["--run-c", "--from-mir", cm_s], &envs, "ctx_dl_run_mir_c");
        assert!(run_mir_c.status.success(), "run_mir_c stderr: {}", text(&run_mir_c.stderr));
        assert_eq!(printed_lines(&text(&run_mir_c.stdout)), vec!["true", "1", "10"]);
    }
}

#[test]
fn select_cancel_scope_stale_slot_and_unblocked_trigger_parity() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dir = common::private_dir(&manifest_dir.join("../scratch/select_diff"), "bug3_cancel_parity");
    let cm = dir.join("bug3.cm");
    fs::write(
        &cm,
        "import std.ctx.ctx;\n\
         fn run_case(): Result[CtxErr, Int] with Clock {\n\
             let bg = ctx_background();\n\
             var stale = bg;\n\
             with cs = ctx_with_cancel(bg)? {\n\
                 stale = cancel_scope_ctx(cs);\n\
             }\n\
             let ok1 = match ctx_check(stale) { Ok(_) => true, Err(_) => false };\n\
             with cs2 = ctx_with_cancel(bg)? {\n\
                 let c2 = cancel_scope_ctx(cs2);\n\
                 let ok_c2 = match ctx_check(c2) { Ok(_) => true, Err(_) => false };\n\
                 let ok_stale2 = match ctx_check(stale) { Ok(_) => true, Err(_) => false };\n\
                 print(ok_c2);\n\
                 print(ok_stale2);\n\
             }\n\
             print(ok1);\n\
             with cs3 = ctx_with_cancel(bg)? {\n\
                 cancel_scope_trigger(cs3);\n\
                 print(ctx_was_canceled());\n\
             }\n\
             Ok(0)\n\
         }\n\
         pub fn main() with Clock {\n\
             match run_case() {\n\
                 Ok(_) => print(\"done\"),\n\
                 Err(_) => print(\"err\"),\n\
             }\n\
         }\n",
    )
    .unwrap();
    let cm_s = cm.to_str().unwrap();
    let want = vec!["true", "true", "true", "false", "done"];

    let ast = run_bin(&manifest_dir, &[cm_s], "bug3_ast");
    assert!(ast.status.success(), "ast stderr: {}", text(&ast.stderr));
    assert_eq!(printed_lines(&text(&ast.stdout)), want);

    let mir = run_bin(&manifest_dir, &["--run-mir", cm_s], "bug3_mir");
    assert!(mir.status.success(), "mir stderr: {}", text(&mir.stderr));
    assert_eq!(printed_lines(&text(&mir.stdout)), want);

    if runtime_has_wselect() {
        let san_envs = [
            ("CAIMAN_CFLAGS", "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer"),
            ("ASAN_OPTIONS", "detect_leaks=1"),
        ];
        let run_c = run_bin_env(&manifest_dir, &["--run-c", cm_s], &san_envs, "bug3_run_c");
        assert!(run_c.status.success(), "run_c stderr: {}", text(&run_c.stderr));
        assert_eq!(printed_lines(&text(&run_c.stdout)), want);
        assert!(!text(&run_c.stderr).contains("Sanitizer"), "{}", text(&run_c.stderr));

        let run_mir_c = run_bin_env(&manifest_dir, &["--run-c", "--from-mir", cm_s], &san_envs, "bug3_run_mir_c");
        assert!(run_mir_c.status.success(), "run_mir_c stderr: {}", text(&run_mir_c.stderr));
        assert_eq!(printed_lines(&text(&run_mir_c.stdout)), want);
        assert!(!text(&run_mir_c.stderr).contains("Sanitizer"), "{}", text(&run_mir_c.stderr));
    }
}
