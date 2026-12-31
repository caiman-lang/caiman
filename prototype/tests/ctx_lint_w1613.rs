//! B-2493 (`W1613` `ctx_dropped`, `ctx_detach`, `E1606`, `E1401`, `--lint-deny`, `strict`, `deny_ctx_dropped`,
//! and `--audit` / `--audit --diff --fail-on-widening` `kind=ctx-detach`).

mod common;

use common::{output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run_in(dir: &Path, args: &[&str], label: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    output_within(&mut cmd, scaled(120), label).expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn setup_ctx_pkg(root: &Path, app_toml: &str, app_cm: &str) -> PathBuf {
    let ctx_dir = root.join("ctx");
    let app_dir = root.join("app");
    fs::create_dir_all(&ctx_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        ctx_dir.join("caiman.toml"),
        "package = \"ctx\"\nlayer = 1\ndepends = []\nexposes = [\"*\"]\n",
    )
    .unwrap();
    fs::write(
        ctx_dir.join("ctx.cm"),
        "enum CtxErr { DeadlineExceeded, Canceled, InvalidTimeout, CancelTableFull }\n\
         impl Error for CtxErr { code: \"CTX\", retryable: false, personal: false }\n\
         struct Context { deadline_ns: Int, cancel_handle: Int }\n\
         resource type DeadlineScope closes CtxErr {\n\
             child_ctx: Context,\n\
             stack_serial: Int,\n\
             owned_cancel_handle: Int,\n\
             on_unwind(self) { __rt_ctx_scope_exit(self.stack_serial, self.owned_cancel_handle); discard self.close(); }\n\
         }\n\
         pub fn ctx_background(): Context { Context { deadline_ns: 0, cancel_handle: 0 } }\n\
         pub fn ctx_timeout(parent: borrow Context, ms: Int): Result[CtxErr, DeadlineScope] with Clock {\n\
             let dl = __rt_ctx_clock_ns() + ms * 1000000;\n\
             let c = Context { deadline_ns: dl, cancel_handle: parent.cancel_handle };\n\
             let ss = __rt_ctx_scope_enter(dl, 0);\n\
             Ok(DeadlineScope { child_ctx: c, stack_serial: ss, owned_cancel_handle: 0 })\n\
         }\n\
         pub fn ctx_detach(ctx: borrow Context, reason: Str) { discard ctx; discard reason; }\n",
    )
    .unwrap();
    fs::write(app_dir.join("caiman.toml"), app_toml).unwrap();
    let app_path = app_dir.join("main.cm");
    fs::write(&app_path, app_cm).unwrap();
    app_path
}

#[test]
fn w1613_pass_through_and_ctx_done_emit_no_warning() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "pass_through");
    let main_cm = setup_ctx_pkg(
        &dir,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n[limits]\nstrict = true\n",
        "import ctx.ctx;\n\
         fn leaf_ctx(c: borrow Context): Int with Suspend, Clock {\n\
             let (tx, rx) = channel(1, Block);\n\
             discard send(tx, 5);\n\
             select {\n\
                 v <- recv(rx) => v,\n\
                 _e <- ctx_done(c) => -1,\n\
             }\n\
         }\n\
         fn mid_ctx(c: borrow Context): Int with Suspend, Clock { leaf_ctx(c) }\n\
         pub fn main() with Suspend, Clock {\n\
             let root = ctx_background();\n\
             print(mid_ctx(root));\n\
         }\n",
    );
    let out = run_in(&dir, &[main_cm.to_str().unwrap()], "pass_through");
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert!(!text(&out.stderr).contains("W1613"), "unexpected W1613:\n{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "5");
}

#[test]
fn w1613_triggers_1_2_3_and_lint_deny_and_manifest_flags() {
    // Trigger 1: ctx_background() inside function already taking Context.
    let d1 = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "trig1");
    let cm1 = setup_ctx_pkg(
        &d1,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n",
        "import ctx.ctx;\n\
         fn child(c: borrow Context): Int { discard c; 1 }\n\
         fn handler(ctx: borrow Context): Int { discard ctx; child(ctx_background()) }\n\
         pub fn main() { print(handler(ctx_background())); }\n",
    );
    let warn_out = run_in(&d1, &[cm1.to_str().unwrap()], "trig1_warn");
    assert!(warn_out.status.success(), "stderr: {}", text(&warn_out.stderr));
    assert!(text(&warn_out.stderr).contains("warning[W1613]"), "missing W1613 warning:\n{}", text(&warn_out.stderr));

    // --run-mir --lint-deny promotes warning[W1613] to error[W1613] with exit code 1.
    let deny_out = run_in(&d1, &["--run-mir", "--lint-deny", cm1.to_str().unwrap()], "trig1_deny");
    assert!(!deny_out.status.success());
    assert!(text(&deny_out.stderr).contains("error[W1613]"), "missing error[W1613]:\n{}", text(&deny_out.stderr));

    // --lint-report --lint-deny also exits 1 on W1613.
    let rep_deny = run_in(&d1, &["--lint-report", "--lint-deny", cm1.to_str().unwrap()], "trig1_rep_deny");
    assert_eq!(rep_deny.status.code(), Some(1), "stderr: {}", text(&rep_deny.stderr));
    assert!(text(&rep_deny.stderr).contains("error[W1613]"), "{}", text(&rep_deny.stderr));

    // Trigger 2: unused ctx across blocking/I/O boundary + `[limits] deny_ctx_dropped = true`.
    let d2 = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "trig2");
    let cm2 = setup_ctx_pkg(
        &d2,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n[limits]\ndeny_ctx_dropped = true\n",
        "import ctx.ctx;\n\
         fn fetch(ctx: borrow Context): Int with Suspend {\n\
             discard ctx;\n\
             yield();\n\
             1\n\
         }\n\
         pub fn main() with Suspend { print(fetch(ctx_background())); }\n",
    );
    let out2 = run_in(&d2, &[cm2.to_str().unwrap()], "trig2_deny_cfg");
    assert!(!out2.status.success());
    assert!(text(&out2.stderr).contains("error[W1613]"), "{}", text(&out2.stderr));

    // Trigger 3: calling non-_ctx peer inside function holding Context when *_ctx peer exists + `[limits] strict = true`.
    let d3 = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "trig3");
    let cm3 = setup_ctx_pkg(
        &d3,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n[limits]\nstrict = true\n",
        "import ctx.ctx;\n\
         fn store(): Int { 1 }\n\
         fn store_ctx(ctx: borrow Context): Int { discard ctx; 1 }\n\
         fn serve(ctx: borrow Context): Int { let _ = store_ctx(ctx); store() }\n\
         pub fn main() { print(serve(ctx_background())); }\n",
    );
    let out3 = run_in(&d3, &[cm3.to_str().unwrap()], "trig3_strict");
    assert!(!out3.status.success());
    assert!(text(&out3.stderr).contains("error[W1613]"), "{}", text(&out3.stderr));
}

#[test]
fn w1613_allow_comment_rejected_with_e1606_and_ctx_detach_reason_checked() {
    // // allow: ctx_dropped -> E1606
    let d_allow = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "allow_e1606");
    let cm_allow = setup_ctx_pkg(
        &d_allow,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n",
        "import ctx.ctx;\n\
         // allow: ctx_dropped reason=\"nope\"\n\
         pub fn main() { print(1); }\n",
    );
    let out_allow = run_in(&d_allow, &[cm_allow.to_str().unwrap()], "e1606_compile");
    assert!(!out_allow.status.success());
    assert!(text(&out_allow.stderr).contains("error[E1606]"), "{}", text(&out_allow.stderr));
    let out_rep = run_in(&d_allow, &["--lint-report", "--all", cm_allow.to_str().unwrap()], "e1606_report");
    assert!(text(&out_rep.stdout).contains("error[E1606]"), "{}", text(&out_rep.stdout));

    // ctx_detach(ctx, "") or dynamic reason -> E1401
    let d_dyn = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "dyn_reason");
    let cm_dyn = setup_ctx_pkg(
        &d_dyn,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n",
        "import ctx.ctx;\n\
         fn detach_it(c: borrow Context, r: Str) { ctx_detach(c, r); }\n\
         pub fn main() { detach_it(ctx_background(), \"x\"); }\n",
    );
    let out_dyn = run_in(&d_dyn, &[cm_dyn.to_str().unwrap()], "dyn_e1401");
    assert!(!out_dyn.status.success());
    assert!(text(&out_dyn.stderr).contains("error[E1401]"), "{}", text(&out_dyn.stderr));
}

#[test]
fn w1613_ctx_detach_suppresses_warning_and_appears_in_audit_diff_fail_on_widening() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "detach_audit");
    let cm_clean = setup_ctx_pkg(
        &dir,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n[limits]\nstrict = true\n",
        "import ctx.ctx;\n\
         pub fn main() { print(1); }\n",
    );
    let base_out = run_in(&dir, &["--audit", cm_clean.to_str().unwrap()], "audit_base");
    assert!(base_out.status.success(), "{}", text(&base_out.stderr));
    let baseline = dir.join("base.audit");
    fs::write(&baseline, &base_out.stdout).unwrap();

    // Now write a program with ctx_detach(ctx, "outbox") and ctx_background() inside it:
    // strict = true must pass (ctx_detach suppresses W1613), AND --audit must list kind=ctx-detach reason="outbox"!
    let cm_detach = dir.join("app/detach.cm");
    fs::write(
        &cm_detach,
        "import ctx.ctx;\n\
         fn child(c: borrow Context): Int { discard c; 7 }\n\
         fn enqueue_outbox(ctx: borrow Context): Int {\n\
             ctx_detach(ctx, \"outbox\");\n\
             child(ctx_background())\n\
         }\n\
         pub fn main() { print(enqueue_outbox(ctx_background())); }\n",
    )
    .unwrap();
    let run_detach = run_in(&dir, &[cm_detach.to_str().unwrap()], "detach_strict_pass");
    assert!(run_detach.status.success(), "stderr: {}", text(&run_detach.stderr));
    assert!(!text(&run_detach.stderr).contains("W1613"), "{}", text(&run_detach.stderr));

    let aud = run_in(&dir, &["--audit", cm_detach.to_str().unwrap()], "audit_detach");
    assert!(aud.status.success(), "{}", text(&aud.stderr));
    let aud_txt = text(&aud.stdout);
    assert!(aud_txt.contains("kind=ctx-detach reason=\"outbox\""), "audit output:\n{}", aud_txt);

    let diff = run_in(
        &dir,
        &["--audit", "--diff", baseline.to_str().unwrap(), "--fail-on-widening", cm_detach.to_str().unwrap()],
        "audit_diff_widen",
    );
    assert!(!diff.status.success(), "expected widening failure, got stdout:\n{}", text(&diff.stdout));
}

#[test]
fn w1613_lint_report_with_nested_or_patterns_and_context_does_not_panic() {
    let dir = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/ctx_lint_w1613"), "lint_report_pat");
    let cm = setup_ctx_pkg(
        &dir,
        "package = \"app\"\nlayer = 2\ndepends = [\"ctx\"]\nshared = [\"ctx\"]\nexposes = [\"*\"]\n",
        "import ctx.ctx;\n\
         enum Boxed { B(Option[Int]) }\n\
         fn check_pat(x: Boxed, c: borrow Context): Int {\n\
             discard c;\n\
             match x {\n\
                 Boxed::B(Some(1)) | Boxed::B(Some(2)) => 10,\n\
                 _ => 0,\n\
             }\n\
         }\n\
         pub fn main() { print(check_pat(Boxed::B(Some(2)), ctx_background())); }\n",
    );
    let rep = run_in(&dir, &["--lint-report", "--all", cm.to_str().unwrap()], "lint_report_nested_or");
    assert!(rep.status.success(), "stderr: {}", text(&rep.stderr));
    assert!(!text(&rep.stderr).contains("W1613"), "stderr: {}", text(&rep.stderr));
}
