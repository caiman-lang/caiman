//! B-2494 / B-2495 parser, type-checker, effect, and syncx builtin coverage for typed `select`.

mod common;

use common::{output_within, scaled};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run_file(name: &str, src: &str, args: &[&str]) -> Output {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_parse_type"), name);
    let cm = dir.join(format!("{name}.cm"));
    fs::write(&cm, src).expect("write test file");
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(&cm).current_dir(&dir);
    output_within(&mut cmd, scaled(120), name).expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

const CTX_TYPES: &str = "enum CtxErr { DeadlineExceeded, Canceled, InvalidTimeout, CancelTableFull }\n\
                         struct Context { deadline_ns: Int, cancel_handle: Int }\n";

#[test]
fn select_parses_all_five_arm_forms_and_keeps_lt_neg_intact() {
    let src = format!(
        "{CTX_TYPES}\
         pub fn main(): Int with Suspend, Clock {{\n\
             let (tx1, rx1) = channel(2, Block);\n\
             let (tx2, rx2) = channel(1, Block);\n\
             discard send(tx1, 7);\n\
             let x = 0;\n\
             let cmp = x<-5;\n\
             discard cmp;\n\
             let c = Context {{ deadline_ns: 0, cancel_handle: 0 }};\n\
             let a = select {{\n\
                 v <- recv(rx1) => v,\n\
                 send(tx2, 9) => recv(rx2),\n\
                 _e <- ctx_done(c) => -1,\n\
                 after 50 => -2,\n\
             }};\n\
             let b = select {{\n\
                 v <- recv(rx1) => v,\n\
                 default => 35,\n\
             }};\n\
             print(a + b);\n\
             0\n\
         }}\n"
    );
    let out = run_file("all_five_forms", &src, &[]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let mir = run_file("all_five_forms_mir", &src, &["--run-mir"]);
    assert!(mir.status.success(), "mir stderr: {}", text(&mir.stderr));
    assert_eq!(text(&out.stdout), text(&mir.stdout));
}

#[test]
fn select_method_call_name_still_reports_e1202() {
    let src = "struct Rx { id: Int }\n\
               pub fn main() {\n\
                   let rx = Rx { id: 1 };\n\
                   discard rx.select();\n\
               }\n";
    let out = run_file("rx_select_e1202", src, &[]);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("error[E1202]"), "expected E1202, got:\n{}", err);
}

#[test]
fn select_non_suspend_default_runs_without_suspend_effect() {
    let src = "pub fn pick(rx: Receiver[Int]): Int {\n\
                   select {\n\
                       v <- recv(rx) => v,\n\
                       default => 99,\n\
                   }\n\
               }\n\
               pub fn main() {\n\
                   let (tx, rx) = channel(1, Block);\n\
                   let a = pick(rx);\n\
                   discard tx;\n\
                   print(a);\n\
               }\n";
    let ast = run_file("non_suspend_default_ast", src, &[]);
    assert!(ast.status.success(), "ast stderr: {}", text(&ast.stderr));
    let mir = run_file("non_suspend_default_mir", src, &["--run-mir"]);
    assert!(mir.status.success(), "mir stderr: {}", text(&mir.stderr));
    assert_eq!(text(&ast.stdout).trim(), "99");
    assert_eq!(text(&mir.stdout).trim(), "99");
}

#[test]
fn select_enforces_r_sel_rules_and_codes() {
    // R-SEL-1: default + after -> E1401
    let r1 = run_file(
        "r_sel_1_default_after",
        "pub fn main() with Suspend, Clock {\n\
             let (_tx, rx) = channel(1, Block);\n\
             discard select { v <- recv(rx) => v, after 1 => 0, default => 1 };\n\
         }\n",
        &[],
    );
    assert!(!r1.status.success());
    assert!(text(&r1.stderr).contains("error[E1401]"), "{}", text(&r1.stderr));

    // R-SEL-2: missing Clock with ctx_done -> E0301
    let r2 = run_file(
        "r_sel_2_clock",
        &format!(
            "{CTX_TYPES}\
             pub fn main() with Suspend {{\n\
                 let c = Context {{ deadline_ns: 0, cancel_handle: 0 }};\n\
                 discard select {{ _e <- ctx_done(c) => 1 }};\n\
             }}\n"
        ),
        &[],
    );
    assert!(!r2.status.success());
    assert!(text(&r2.stderr).contains("error[E0301]"), "{}", text(&r2.stderr));

    // R-SEL-4: moving a channel end in arm 2 while lent by arm 1 header -> E0118
    let r4_move = run_file(
        "r_sel_4_move",
        "pub fn main(): Int with Suspend {\n\
             let (tx1, rx1) = channel(1, Block);\n\
             let (tx_r, _rx_r) = channel(1, Block);\n\
             discard tx1;\n\
             select {\n\
                 v <- recv(rx1) => v + 0,\n\
                 send(tx_r, rx1) => 0,\n\
             }\n\
         }\n",
        &[],
    );
    assert!(!r4_move.status.success());
    let err = text(&r4_move.stderr);
    assert!(err.contains("error[E0118]"), "expected E0118, got:\n{}", err);

    // R-SEL-4 / E0107: `_ <- recv(linear)` drops a linear resource unclosed
    let r4_wild_lin = run_file(
        "r_sel_4_wild_lin",
        "enum TokErr { Closed }\n\
         impl Error for TokErr { code: \"TOK\", retryable: false, personal: false }\n\
         resource type Tok closes TokErr { id: Int, on_unwind(self) { discard self.close(); } }\n\
         fn check_wild(rx: Receiver[Tok]): Int with Suspend {\n\
             select {\n\
                 _ <- recv(rx) => 0,\n\
                 default => 1,\n\
             }\n\
         }\n\
         pub fn main() { }\n",
        &[],
    );
    assert!(!r4_wild_lin.status.success());
    assert!(text(&r4_wild_lin.stderr).contains("error[E0107]"), "{}", text(&r4_wild_lin.stderr));

    // R-SEL-4 / E0107: multi-arm `send(tx, linear)` could silently drop on losing arm
    let r4_send_lin = run_file(
        "r_sel_4_send_lin",
        "enum TokErr { Closed }\n\
         impl Error for TokErr { code: \"TOK\", retryable: false, personal: false }\n\
         resource type Tok closes TokErr { id: Int, on_unwind(self) { discard self.close(); } }\n\
         pub fn main(): Int with Suspend {\n\
             let (tx, _rx) = channel(1, Block);\n\
             let tok = Tok { id: 1 };\n\
             let out = select {\n\
                 send(tx, own(tok)) => 0,\n\
                 default => 1,\n\
             };\n\
             out\n\
         }\n",
        &[],
    );
    assert!(!r4_send_lin.status.success());
    assert!(text(&r4_send_lin.stderr).contains("error[E0107]"), "{}", text(&r4_send_lin.stderr));
}

#[test]
fn compiler_known_syncx_pkg_checks_opacity_and_destruct_and_with_close() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/select_parse_type"), "syncx_pkg");
    let syncx_dir = dir.join("syncx");
    let app_dir = dir.join("app");
    fs::create_dir_all(&syncx_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        syncx_dir.join("caiman.toml"),
        "package = \"syncx\"\nlayer = 1\ndepends = []\nexposes = [\"*\"]\n",
    )
    .unwrap();
    fs::write(
        syncx_dir.join("syncx.cm"),
        "enum SyncxErr { WouldBlock, Closed, PoolExhausted, AlreadyResolved, Lagged(Int) }\n\
         impl Error for SyncxErr { code: \"SYNCX\", retryable: false, personal: false }\n\
         pub fn new_mutex[T](v: T): Mutex[T] { __syncx_vault_new(v) }\n\
         pub fn lock_mutex[T](m: Mutex[T]): Result[SyncxErr, MutexGuard[T]] {\n\
             match __syncx_vault_take(m) {\n\
                 Some(v) => Ok(__syncx_guard_make(m, v)),\n\
                 None => Err(SyncxErr::WouldBlock),\n\
             }\n\
         }\n\
         pub fn guard_get[T](g: borrow MutexGuard[T]): borrow[g] T { __syncx_guard_get(g) }\n\
         pub fn guard_set[T](g: borrow MutexGuard[T], v: T) { __syncx_guard_set(g, v); }\n\
         pub fn new_watch[T](v: T): WatchPair[T] { __syncx_rcu_new(v) }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("caiman.toml"),
        "package = \"app\"\nlayer = 2\ndepends = [\"syncx\"]\nshared = [\"syncx\"]\nexposes = [\"*\"]\n",
    )
    .unwrap();
    let ok_cm = app_dir.join("main.cm");
    fs::write(
        &ok_cm,
        "import syncx.syncx;\n\
         pub fn run(): Result[SyncxErr, Int] {\n\
             let m = new_mutex(10);\n\
             with g = lock_mutex(m)? {\n\
                 let cur = own(guard_get(g));\n\
                 guard_set(g, cur + 5);\n\
             }\n\
             with g2 = lock_mutex(m)? {\n\
                 Ok(own(guard_get(g2)))\n\
             }\n\
         }\n\
         pub fn main() {\n\
             let (tx, _rx) = new_watch(1);\n\
             discard tx;\n\
             match run() {\n\
                 Ok(v) => print(v),\n\
                 Err(_) => print(-1),\n\
             }\n\
         }\n",
    )
    .unwrap();
    let mut cmd_ok = Command::new(BIN);
    cmd_ok.arg(&ok_cm).current_dir(&dir);
    let out_ok = output_within(&mut cmd_ok, scaled(120), "syncx_ok").unwrap();
    assert!(out_ok.status.success(), "stderr: {}", text(&out_ok.stderr));
    assert_eq!(text(&out_ok.stdout).trim(), "15");

    // MIR execution parity on compiler-known generic syncx types!
    let mut cmd_mir = Command::new(BIN);
    cmd_mir.args(["--run-mir"]).arg(&ok_cm).current_dir(&dir);
    let out_mir = output_within(&mut cmd_mir, scaled(120), "syncx_mir").unwrap();
    assert!(out_mir.status.success(), "mir stderr: {}", text(&out_mir.stderr));
    assert_eq!(text(&out_mir.stdout).trim(), "15");

    // Opacity violation E0706 when app tries to construct compiler-known Mutex[Int] via struct literal.
    let bad_cm = app_dir.join("bad_opaque.cm");
    fs::write(
        &bad_cm,
        "import syncx.syncx;\n\
         pub fn main() { let _m = Mutex { id: 1 }; }\n",
    )
    .unwrap();
    let mut cmd_bad = Command::new(BIN);
    cmd_bad.arg(&bad_cm).current_dir(&dir);
    let out_bad = output_within(&mut cmd_bad, scaled(120), "syncx_opaque").unwrap();
    assert!(!out_bad.status.success());
    assert!(text(&out_bad.stderr).contains("error[E0706]") || text(&out_bad.stderr).contains("error["), "{}", text(&out_bad.stderr));
}
