//! `B-2531` Integration & Corpus Verification Suite:
//! Standalone `caiman` SDK CLI, 4-tier exe-relative `../share/caiman/{std,runtime}` discovery,
//! native `caiman build` (`--release`, `--lib`, `--c-lib`, `caiman.lock` `E1502`, `.caiman-cache/obj/`),
//! `--target <triple>` `zig cc` cross-compilation + `cross-built` stamping,
//! line- and comment-preserving `caiman fmt [--check]` across all tracked `.cm` files,
//! performance & binary size ratchets (`RN-D5-4`, `RN-D5-5`), and `caiman-proto` parity.

mod common;

use caiman_driver::fmt::format_source_line_preserving;
use caiman_driver::lexer::{self, Tok};
use caiman_driver::loader;
use caiman_driver::sdk_build::{build_native, ArtifactMode, BuildOptions};
use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const CAIMAN_BIN: &str = env!("CARGO_BIN_EXE_caiman");
const PROTO_BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

static COUNTER: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "caiman_b2531_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&p, content).expect("write test file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap_or_else(|e| panic!("mkdir {}: {}", dst.display(), e));
    for entry in std::fs::read_dir(src).unwrap_or_else(|e| panic!("readdir {}: {}", src.display(), e)) {
        let entry = entry.expect("dir entry");
        let ft = entry.file_type().expect("file type");
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ft.is_file() {
            std::fs::copy(entry.path(), &target)
                .unwrap_or_else(|e| panic!("copy {}: {}", target.display(), e));
        }
    }
}

fn copy_executable(src: &Path, dst: &Path) {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).expect("create bin parent");
    }
    std::fs::copy(src, dst).unwrap_or_else(|e| panic!("copy bin {}: {}", dst.display(), e));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dst).expect("bin metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(dst, perms).expect("chmod +x");
    }
}

/// Stages a complete relocatable SDK prefix (`bin/caiman`, `share/caiman/std`, `share/caiman/runtime`)
/// inside `/tmp/...` completely outside any Git/Cargo tree.
fn stage_relocated_sdk(tag: &str) -> (TempDir, PathBuf) {
    let sdk = TempDir::new(tag);
    let bin_name = if cfg!(windows) { "caiman.exe" } else { "caiman" };
    let staged_bin = sdk.path().join("bin").join(bin_name);
    copy_executable(Path::new(CAIMAN_BIN), &staged_bin);
    copy_dir_recursive(
        &repo_root().join("std"),
        &sdk.path().join("share").join("caiman").join("std"),
    );
    copy_dir_recursive(
        &repo_root().join("runtime"),
        &sdk.path().join("share").join("caiman").join("runtime"),
    );
    (sdk, staged_bin)
}

/// Runs `bin` with `.env_clear()`, forwarding ONLY `PATH`, `HOME`, and `TMPDIR` (zero `CAIMAN_*` vars).
fn run_hermetic(bin: &Path, args: &[&str], cwd: &Path, extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    cmd.env("TMPDIR", std::env::temp_dir());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.args(args).current_dir(cwd);
    output_within(&mut cmd, scaled(180), &format!("{} {:?}", bin.display(), args))
        .unwrap_or_else(|e| panic!("{}", e))
}

fn stdout_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn dump_out(out: &Output) -> String {
    format!(
        "status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        stdout_text(out),
        stderr_text(out)
    )
}

// ================================================================================================
// 1. Staged Relocatable SDK Prefix (`env_clear()`): All Subcommands, Foreign Lock & C Libraries
// ================================================================================================

#[test]
fn staged_relocatable_sdk_end_to_end_subcommands_under_env_clear() {
    let (_sdk, caiman) = stage_relocated_sdk("relocated_e2e");
    let ws = TempDir::new("relocated_ws");

    // Workspace with `app/main.cm` importing `std.data` (proving `../share/caiman/std` discovery with zero env!).
    ws.write(
        "app/caiman.toml",
        "package = \"demo_app\"\nlayer = 3\ndepends = [\"std\"]\nshared = [\"std\"]\nexposes = [\"compute\", \"main\"]\n",
    );
    ws.write(
        "app/main.cm",
        "import std.data;\n\n\
         //! Computes `opt_or(Some(x), 0) + bias`.\n\
         pub fn compute(x: Int, bias: Int): Int {\n\
             opt_or(Some(x), 0) + bias\n\
         }\n\n\
         examples compute {\n\
             (10, 5) => 15;\n\
             (0, 7) => 7;\n\
         }\n\n\
         test \"compute adds value and bias\" {\n\
             check compute(20, 22) == 42;\n\
         }\n\n\
         pub fn main() {\n\
             print(\"computed\", compute(40, 2), arg(0), arg(1));\n\
         }\n",
    );

    // 1. `caiman check` (default `app/main.cm`, explicit path, `--diagnostics=json`, `--advise`, `--lint-deny`)
    let chk_default = run_hermetic(&caiman, &["check"], ws.path(), &[]);
    assert_eq!(chk_default.status.code(), Some(0), "{}", dump_out(&chk_default));

    let chk_advise = run_hermetic(&caiman, &["check", "--lint-deny", "--advise", "app/main.cm"], ws.path(), &[]);
    assert_eq!(chk_advise.status.code(), Some(0), "{}", dump_out(&chk_advise));
    assert!(stdout_text(&chk_advise).contains("advise:"), "{}", dump_out(&chk_advise));

    // Reject `--no-check` and `--no-checks` bypass flags
    for bad_flag in ["--no-check", "--no-checks", "--no-bounds-checks", "--no-overflow-checks"] {
        let bad = run_hermetic(&caiman, &[bad_flag, "check", "app/main.cm"], ws.path(), &[]);
        assert_eq!(bad.status.code(), Some(2), "flag {}: {}", bad_flag, dump_out(&bad));
    }

    // `caiman check --diagnostics=json` on a broken file returns exit 1 with JSON schema
    ws.write("broken.cm", "pub fn main() {\n    let x: Int = \"wrong\";\n}\n");
    let chk_bad = run_hermetic(&caiman, &["check", "--diagnostics=json", "broken.cm"], ws.path(), &[]);
    assert_eq!(chk_bad.status.code(), Some(1), "{}", dump_out(&chk_bad));
    assert!(stderr_text(&chk_bad).contains("E1401"), "{}", dump_out(&chk_bad));
    let _ = std::fs::remove_file(ws.path().join("broken.cm"));

    // 2. `caiman fmt --check` & `caiman fmt`
    ws.write(
        "messy.cm",
        "import std.data;   \npub fn   add(a:Int,b:Int):Int{   \n// keep this comment verbatim!\nreturn   a+b;   \n}  \n",
    );
    let fmt_chk1 = run_hermetic(&caiman, &["fmt", "--check", "messy.cm"], ws.path(), &[]);
    assert_eq!(fmt_chk1.status.code(), Some(1), "{}", dump_out(&fmt_chk1));
    assert!(stderr_text(&fmt_chk1).contains("messy.cm"), "{}", dump_out(&fmt_chk1));

    let fmt_apply = run_hermetic(&caiman, &["fmt", "messy.cm"], ws.path(), &[]);
    assert_eq!(fmt_apply.status.code(), Some(0), "{}", dump_out(&fmt_apply));

    let fmt_chk2 = run_hermetic(&caiman, &["fmt", "--check", "messy.cm"], ws.path(), &[]);
    assert_eq!(fmt_chk2.status.code(), Some(0), "{}", dump_out(&fmt_chk2));
    let formatted_messy = std::fs::read_to_string(ws.path().join("messy.cm")).unwrap();
    assert!(formatted_messy.contains("    // keep this comment verbatim!\n"), "{}", formatted_messy);
    assert!(formatted_messy.contains("    return a + b;\n"), "{}", formatted_messy);
    let _ = std::fs::remove_file(ws.path().join("messy.cm"));

    // 3. `caiman test`
    let tst = run_hermetic(&caiman, &["test", "app/main.cm"], ws.path(), &[]);
    assert_eq!(tst.status.code(), Some(0), "{}", dump_out(&tst));

    // 4. `caiman run` (interpreter) and `caiman run --c` (native C binary forwarding args)
    let run_interp = run_hermetic(&caiman, &["run", "app/main.cm", "--", "alpha", "beta"], ws.path(), &[]);
    assert_eq!(run_interp.status.code(), Some(0), "{}", dump_out(&run_interp));
    assert_eq!(stdout_text(&run_interp).trim(), "computed 42 alpha beta");

    let run_native = run_hermetic(&caiman, &["run", "--c", "app/main.cm", "--", "alpha", "beta"], ws.path(), &[]);
    assert_eq!(run_native.status.code(), Some(0), "{}", dump_out(&run_native));
    assert_eq!(stdout_text(&run_native).trim(), "computed 42 alpha beta");

    // 5. `caiman build` (default entry `app/main.cm`, explicit `-o`, `#pragma STDC FP_CONTRACT OFF` in `.caiman-cache/gen`)
    let out_bin = ws.path().join("out").join("demo_service");
    let bld = run_hermetic(
        &caiman,
        &["build", "--release", "-o", out_bin.to_str().unwrap()],
        ws.path(),
        &[],
    );
    assert_eq!(bld.status.code(), Some(0), "{}", dump_out(&bld));
    assert!(out_bin.is_file(), "expected native binary at {}", out_bin.display());

    let gen_dir = ws.path().join("out").join(".caiman-cache").join("gen");
    let gen_files: Vec<PathBuf> = std::fs::read_dir(&gen_dir)
        .expect("gen dir exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    assert!(!gen_files.is_empty(), "expected generated C11 file in .caiman-cache/gen");
    let c_body = std::fs::read_to_string(&gen_files[0]).unwrap();
    assert!(
        c_body.starts_with("#pragma STDC FP_CONTRACT OFF\n"),
        "expected FP_CONTRACT OFF pragma at head of generated C"
    );

    let exec_out = run_hermetic(&out_bin, &["one", "two"], ws.path(), &[]);
    assert_eq!(exec_out.status.code(), Some(0), "{}", dump_out(&exec_out));
    assert_eq!(stdout_text(&exec_out).trim(), "computed 42 one two");

    // 6. `caiman sim --seed 11`
    ws.write(
        "sim_prog.cm",
        "fn worker(ch: Channel[Int]) with Suspend {\n    discard send(ch, 99);\n}\n\
         pub fn main() with Spawn, Suspend {\n    let ch = channel(1, Block);\n    spawn worker(ch);\n    print(\"got\", recv(ch));\n}\n",
    );
    let sim1 = run_hermetic(&caiman, &["sim", "--seed", "11", "sim_prog.cm"], ws.path(), &[]);
    let sim2 = run_hermetic(&caiman, &["sim", "--seed", "11", "sim_prog.cm"], ws.path(), &[]);
    assert_eq!(sim1.status.code(), Some(0), "{}", dump_out(&sim1));
    assert_eq!(stdout_text(&sim1), stdout_text(&sim2));
    assert!(stdout_text(&sim1).contains("trace-hash: "), "{}", dump_out(&sim1));

    // 7. `caiman doc`, `caiman audit`, and `caiman report <audit|foreign-audit|allocs|contexts|mono>`
    let doc_out = run_hermetic(&caiman, &["doc", "app/main.cm"], ws.path(), &[]);
    assert_eq!(doc_out.status.code(), Some(0), "{}", dump_out(&doc_out));
    assert!(stdout_text(&doc_out).contains("compute"), "{}", dump_out(&doc_out));

    let aud_out = run_hermetic(&caiman, &["audit", "app/main.cm"], ws.path(), &[]);
    assert_eq!(aud_out.status.code(), Some(0), "{}", dump_out(&aud_out));

    for kind in ["audit", "foreign-audit", "allocs", "contexts", "mono"] {
        let rep = run_hermetic(&caiman, &["report", kind, "app/main.cm"], ws.path(), &[]);
        assert_eq!(rep.status.code(), Some(0), "report {}: {}", kind, dump_out(&rep));
    }

    // 8. `caiman bind` and `caiman proto`
    ws.write("sample.h", "#include <stdint.h>\nint64_t demo_c_fn(int64_t a, int64_t b);\n");
    let bind_out = run_hermetic(
        &caiman,
        &["bind", "inspect", "sample.h", "--lib", "DemoC"],
        ws.path(),
        &[],
    );
    assert_eq!(bind_out.status.code(), Some(0), "{}", dump_out(&bind_out));
    assert!(stdout_text(&bind_out).contains("demo_c_fn"), "{}", dump_out(&bind_out));

    ws.write(
        "ping.proto",
        "syntax = \"proto3\";\npackage demo.v1;\nmessage Ping { int64 id = 1; string msg = 2; }\n",
    );
    let proto_out = run_hermetic(&caiman, &["proto", "check", "ping.proto", "-I", "."], ws.path(), &[]);
    assert_eq!(proto_out.status.code(), Some(0), "{}", dump_out(&proto_out));
}

#[test]
fn caiman_build_foreign_lock_verification_e1502_and_object_cache() {
    let (_sdk, caiman) = stage_relocated_sdk("foreign_lock_sdk");
    let ws = TempDir::new("foreign_lock_ws");

    ws.write(
        "mathffi/caiman.toml",
        "package = \"mathffi\"\nlayer = 2\nexposes = [\"ffi_calc\"]\n\n\
         [foreign.MathShim]\n\
         header = \"stdint.h\"\n\
         c_sources = [\"shim.c\", \"vendor/helper.c\"]\n",
    );
    ws.write(
        "mathffi/vendor/helper.h",
        "#ifndef HELPER_H\n#define HELPER_H\n#include <stdint.h>\nint64_t cm_vendor_mul(int64_t a, int64_t b);\n#endif\n",
    );
    ws.write(
        "mathffi/vendor/helper.c",
        "#include \"vendor/helper.h\"\nint64_t cm_vendor_mul(int64_t a, int64_t b) { return a * b; }\n",
    );
    ws.write(
        "mathffi/shim.c",
        "#include \"vendor/helper.h\"\nint64_t cm_shim_calc(int64_t a, int64_t b) { return cm_vendor_mul(a, b) + 7; }\n",
    );
    ws.write(
        "mathffi/mathffi.cm",
        "@foreign(lib: MathShim, symbol: \"cm_shim_calc\", reason: \"pure integer arithmetic shim\")\n\
         fn raw_calc(a: Int, b: Int): Int with Foreign[MathShim];\n\n\
         pub fn ffi_calc(a: Int, b: Int): Int with Foreign[MathShim] {\n\
             raw_calc(a, b)\n\
         }\n",
    );
    ws.write(
        "app/caiman.toml",
        "package = \"app\"\nlayer = 3\ndepends = [\"mathffi\"]\nexposes = [\"main\"]\n",
    );
    ws.write(
        "app/main.cm",
        "import mathffi.mathffi;\npub fn main() with Foreign[MathShim] {\n    print(ffi_calc(6, 5));\n}\n",
    );

    // Without `caiman.lock` (when `vendor/` is present), `caiman build` MUST fail with `E1502`!
    let out_bin = ws.path().join("bin").join("app_bin");
    let missing_lock = run_hermetic(
        &caiman,
        &["build", "-o", out_bin.to_str().unwrap(), "app/main.cm"],
        ws.path(),
        &[],
    );
    assert_ne!(missing_lock.status.code(), Some(0), "{}", dump_out(&missing_lock));
    assert!(stderr_text(&missing_lock).contains("error[E1502]"), "{}", dump_out(&missing_lock));

    // Write `caiman.lock` and verify `caiman build` succeeds and caches `.o` objects in `.caiman-cache/obj/`.
    let lw = run_hermetic(&caiman, &["lock-write", "mathffi"], ws.path(), &[]);
    assert_eq!(lw.status.code(), Some(0), "{}", dump_out(&lw));
    assert!(ws.path().join("mathffi/caiman.lock").is_file());

    let ok_build = run_hermetic(
        &caiman,
        &["build", "--release", "-o", out_bin.to_str().unwrap(), "app/main.cm"],
        ws.path(),
        &[],
    );
    assert_eq!(ok_build.status.code(), Some(0), "{}", dump_out(&ok_build));
    assert!(out_bin.is_file());

    let obj_dir = ws.path().join("bin").join(".caiman-cache").join("obj");
    let objs: Vec<PathBuf> = std::fs::read_dir(&obj_dir)
        .expect("obj cache dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("o"))
        .collect();
    assert_eq!(objs.len(), 2, "expected 2 cached foreign .o files, got {:?}", objs);

    let run_out = run_hermetic(&out_bin, &[], ws.path(), &[]);
    assert_eq!(run_out.status.code(), Some(0), "{}", dump_out(&run_out));
    assert_eq!(stdout_text(&run_out).trim(), "37");

    // Tamper with `mathffi/shim.c` without updating `caiman.lock` -> `caiman build` and `build_native` MUST fail with `E1502`!
    ws.write(
        "mathffi/shim.c",
        "#include \"vendor/helper.h\"\nint64_t cm_shim_calc(int64_t a, int64_t b) { return cm_vendor_mul(a, b) + 999; }\n",
    );
    let tampered = run_hermetic(
        &caiman,
        &["build", "-o", out_bin.to_str().unwrap(), "app/main.cm"],
        ws.path(),
        &[],
    );
    assert_ne!(tampered.status.code(), Some(0), "{}", dump_out(&tampered));
    assert!(
        stderr_text(&tampered).contains("error[E1502]"),
        "expected E1502 on tampered c_sources: {}",
        dump_out(&tampered)
    );

    let lib_err = build_native(&BuildOptions {
        entry: ws.path().join("app/main.cm"),
        out: ws.path().join("bin/from_api"),
        release: false,
        mode: ArtifactMode::Executable,
        target: None,
    })
    .expect_err("build_native must reject tampered caiman.lock");
    assert!(lib_err.contains("error[E1502]"), "{}", lib_err);
}

#[test]
fn caiman_build_lib_and_c_lib_link_and_run_in_host_c11_program() {
    let (_sdk, caiman) = stage_relocated_sdk("clib_sdk");
    let ws = TempDir::new("clib_ws");

    ws.write(
        "calc.cm",
        "@export(symbol: \"cm_dot2\")\n\
         pub fn dot2(x1: Int, y1: Int, x2: Int, y2: Int): Int {\n\
             x1 * x2 + y1 * y2\n\
         }\n",
    );

    for (flag, subdir) in [("--lib", "out_lib"), ("--c-lib", "out_clib")] {
        let out_dir = ws.path().join(subdir);
        std::fs::create_dir_all(&out_dir).unwrap();
        let archive_path = out_dir.join("libcalc.a");
        let header_path = out_dir.join("calc.h");

        let bld = run_hermetic(
            &caiman,
            &[
                "build",
                "--release",
                flag,
                "-o",
                archive_path.to_str().unwrap(),
                ws.path().join("calc.cm").to_str().unwrap(),
            ],
            ws.path(),
            &[],
        );
        assert_eq!(bld.status.code(), Some(0), "flag {}: {}", flag, dump_out(&bld));
        assert!(archive_path.is_file(), "missing archive {}", archive_path.display());
        assert!(header_path.is_file(), "missing header {}", header_path.display());

        let h_text = std::fs::read_to_string(&header_path).unwrap();
        assert!(h_text.contains("cm_dot2"), "header missing exported symbol:\n{}", h_text);

        let host_c = out_dir.join("host.c");
        std::fs::write(
            &host_c,
            "#include <stdio.h>\n\
             #include \"calc.h\"\n\
             int main(void) {\n\
                 cm_runtime_init();\n\
                 int64_t r = cm_dot2(3, 4, 5, 6);\n\
                 cm_runtime_shutdown();\n\
                 printf(\"%lld\\n\", (long long)r);\n\
                 return r == 39 ? 0 : 1;\n\
             }\n",
        )
        .unwrap();

        let host_bin = out_dir.join("host_bin");
        let cc_status = Command::new("cc")
            .args(["-std=c11", "-O2", "-I"])
            .arg(&out_dir)
            .arg(&host_c)
            .arg(&archive_path)
            .args(["-lm", "-o"])
            .arg(&host_bin)
            .status()
            .expect("invoke host cc");
        assert!(cc_status.success(), "host cc link failed for {}", flag);

        let host_out = run_hermetic(&host_bin, &[], &out_dir, &[]);
        assert_eq!(host_out.status.code(), Some(0), "{}", dump_out(&host_out));
        assert_eq!(stdout_text(&host_out).trim(), "39");
    }
}

// ================================================================================================
// 2. Anti-Tether, 4-Tier Override Precedence, and Anti-Shadowing (`E1501`)
// ================================================================================================

#[test]
fn standalone_binary_without_share_std_has_zero_compile_time_tether() {
    let bare = TempDir::new("no_share_sdk");
    let bin_name = if cfg!(windows) { "caiman.exe" } else { "caiman" };
    let bare_bin = bare.path().join("bin").join(bin_name);
    copy_executable(Path::new(CAIMAN_BIN), &bare_bin);

    let ws = TempDir::new("no_share_ws");
    ws.write(
        "main.cm",
        "import std.data;\npub fn main() { print(opt_or(Some(7), 0)); }\n",
    );

    // Run WITHOUT `../share/caiman/std` and with `env_clear()`: MUST NOT secretly load the build checkout's `std`!
    let out = run_hermetic(&bare_bin, &["check", "main.cm"], ws.path(), &[]);
    assert_ne!(
        out.status.code(),
        Some(0),
        "copied caiman without ../share/caiman/std must not secretly find build checkout std!\n{}",
        dump_out(&out)
    );
    assert!(
        stderr_text(&out).contains("std directory is missing"),
        "expected missing std diagnostic:\n{}",
        dump_out(&out)
    );
}

#[test]
fn four_tier_std_and_runtime_precedence_and_e1501_anti_shadowing() {
    let (sdk, caiman) = stage_relocated_sdk("precedence_sdk");
    let ws = TempDir::new("precedence_ws");

    // Add `tier_id.cm` inside Tier 3 (`../share/caiman/std`), Tier 2 (`CAIMAN_STD_ROOT`), and Tier 1 (`--std-root`).
    // Use separate parent roots for `env_std` and `cli_std` so lane 351's sibling-manifest scan never sees
    // an inactive sibling directory claiming `package = "std"`.
    let share_std = sdk.path().join("share").join("caiman").join("std");
    std::fs::write(share_std.join("tier_id.cm"), "pub fn which_tier(): Int { 3 }\n").unwrap();

    let env_std_holder = TempDir::new("precedence_env_root");
    let env_std = env_std_holder.path().join("std");
    std::fs::create_dir_all(&env_std).unwrap();
    std::fs::write(env_std.join("caiman.toml"), "package = \"std\"\nlayer = 1\nexposes = [\"*\"]\n").unwrap();
    std::fs::write(env_std.join("tier_id.cm"), "pub fn which_tier(): Int { 2 }\n").unwrap();

    let cli_std_holder = TempDir::new("precedence_cli_root");
    let cli_std = cli_std_holder.path().join("std");
    std::fs::create_dir_all(&cli_std).unwrap();
    std::fs::write(cli_std.join("caiman.toml"), "package = \"std\"\nlayer = 1\nexposes = [\"*\"]\n").unwrap();
    std::fs::write(cli_std.join("tier_id.cm"), "pub fn which_tier(): Int { 1 }\n").unwrap();

    ws.write(
        "probe.cm",
        "import std.tier_id;\npub fn main() { print(which_tier()); }\n",
    );

    // Tier 3: `../share/caiman/std` with zero env vars and zero CLI flags -> prints `3`
    let r3 = run_hermetic(&caiman, &["run", "probe.cm"], ws.path(), &[]);
    assert_eq!(r3.status.code(), Some(0), "{}", dump_out(&r3));
    assert_eq!(stdout_text(&r3).trim(), "3");

    // Tier 2: `CAIMAN_STD_ROOT` overrides `../share/caiman/std` -> prints `2`
    let r2 = run_hermetic(
        &caiman,
        &["run", "probe.cm"],
        ws.path(),
        &[("CAIMAN_STD_ROOT", env_std.to_str().unwrap())],
    );
    assert_eq!(r2.status.code(), Some(0), "{}", dump_out(&r2));
    assert_eq!(stdout_text(&r2).trim(), "2");

    // Tier 1 (before subcommand): `--std-root` overrides `CAIMAN_STD_ROOT` AND `../share/caiman/std` -> prints `1`
    let r1_before = run_hermetic(
        &caiman,
        &["--std-root", cli_std.to_str().unwrap(), "run", "probe.cm"],
        ws.path(),
        &[("CAIMAN_STD_ROOT", env_std.to_str().unwrap())],
    );
    assert_eq!(r1_before.status.code(), Some(0), "{}", dump_out(&r1_before));
    assert_eq!(stdout_text(&r1_before).trim(), "1");

    // Tier 1 (after subcommand): `caiman run --std-root <dir> probe.cm` -> prints `1`
    let r1_after = run_hermetic(
        &caiman,
        &["run", "--std-root", cli_std.to_str().unwrap(), "probe.cm"],
        ws.path(),
        &[("CAIMAN_STD_ROOT", env_std.to_str().unwrap())],
    );
    assert_eq!(r1_after.status.code(), Some(0), "{}", dump_out(&r1_after));
    assert_eq!(stdout_text(&r1_after).trim(), "1");

    // Invalid explicit `--std-root` and `--runtime-root` fail cleanly with exit 2
    let bad_std = run_hermetic(
        &caiman,
        &["--std-root", ws.path().join("missing_std").to_str().unwrap(), "check", "probe.cm"],
        ws.path(),
        &[],
    );
    assert_eq!(bad_std.status.code(), Some(2), "{}", dump_out(&bad_std));

    let bad_rt = run_hermetic(
        &caiman,
        &["--runtime-root", ws.path().join("missing_rt").to_str().unwrap(), "check", "probe.cm"],
        ws.path(),
        &[],
    );
    assert_eq!(bad_rt.status.code(), Some(2), "{}", dump_out(&bad_rt));

    // Direct Rust API check on `resolve_std_root` and `resolve_runtime_root`
    let resolved_std = loader::resolve_std_root(Some(&cli_std)).expect("resolve explicit std");
    assert_eq!(resolved_std, std::fs::canonicalize(&cli_std).unwrap());
    let resolved_rt = loader::resolve_runtime_root(None).expect("resolve checkout runtime");
    assert!(resolved_rt.join("rt.h").is_file() || resolved_rt.join("rt_main.h").is_file());

    // Anti-shadowing (`E1501`): fake `std/caiman.toml` (`package = "std"`) in user workspace is rejected!
    let shadow_ws = TempDir::new("shadow_e1501");
    shadow_ws.write("std/caiman.toml", "package = \"std\"\nlayer = 1\nexposes = [\"*\"]\n");
    shadow_ws.write("std/data.cm", "pub fn hijacked(): Int { 999 }\n");
    shadow_ws.write(
        "app/caiman.toml",
        "package = \"app\"\nlayer = 3\ndepends = [\"std\"]\nexposes = [\"main\"]\n",
    );
    shadow_ws.write(
        "app/main.cm",
        "import std.data;\npub fn main() { print(1); }\n",
    );
    for sub in ["check", "run", "build"] {
        let sh_out = run_hermetic(&caiman, &[sub, "app/main.cm"], shadow_ws.path(), &[]);
        assert_ne!(sh_out.status.code(), Some(0), "{}: {}", sub, dump_out(&sh_out));
        assert!(
            stderr_text(&sh_out).contains("error[E1501]"),
            "{}: expected E1501 anti-shadowing error:\n{}",
            sub,
            dump_out(&sh_out)
        );
    }
}

// ================================================================================================
// 3. Performance (`RN-D5-5` < 1.5 s cold build) & Binary Size (`RN-D5-4` <= 1.15x) Ratchets
// ================================================================================================

#[test]
fn performance_cold_hello_world_build_and_binary_size_ratchet() {
    // RN-D5-4: `caiman` binary size <= 1.15x `caiman-proto`
    let caiman_bytes = std::fs::metadata(CAIMAN_BIN).expect("caiman bin metadata").len();
    let proto_bytes = std::fs::metadata(PROTO_BIN).expect("caiman-proto bin metadata").len();
    let ratio = (caiman_bytes as f64) / (proto_bytes as f64);
    eprintln!(
        "RN-D5-4 binary size: caiman={} B, caiman-proto={} B, ratio={:.4}x (cap 1.15x)",
        caiman_bytes, proto_bytes, ratio
    );
    assert!(
        ratio <= 1.15,
        "RN-D5-4 violated: caiman ({} B) is {:.4}x of caiman-proto ({} B), limit is 1.15x",
        caiman_bytes,
        ratio,
        proto_bytes
    );

    // RN-D5-5: cold hello-world `caiman build` finishes in < 1.5 s
    let ws = TempDir::new("cold_hello");
    ws.write("hello.cm", "pub fn main() {\n    print(\"hello world\");\n}\n");
    let out_bin = ws.path().join("hello_bin");

    let t0 = Instant::now();
    let bld = run_hermetic(
        Path::new(CAIMAN_BIN),
        &["build", "-o", out_bin.to_str().unwrap(), "hello.cm"],
        ws.path(),
        &[],
    );
    let elapsed = t0.elapsed();
    assert_eq!(bld.status.code(), Some(0), "{}", dump_out(&bld));
    eprintln!("RN-D5-5 cold hello-world `caiman build`: {:?}", elapsed);
    assert!(
        elapsed.as_secs_f64() < 1.5,
        "RN-D5-5 violated: cold hello-world build took {:?} (limit 1.5s)",
        elapsed
    );

    let run = run_hermetic(&out_bin, &[], ws.path(), &[]);
    assert_eq!(run.status.code(), Some(0), "{}", dump_out(&run));
    assert_eq!(stdout_text(&run).trim(), "hello world");
}

// ================================================================================================
// 4. Cross-Compilation Hook (`--target <triple>`, `zig cc`, and `cross-built` Metadata Stamping)
// ================================================================================================

#[cfg(unix)]
#[test]
fn cross_compilation_zig_cc_routing_metadata_stamp_and_missing_zig_diagnostic() {
    use std::os::unix::fs::PermissionsExt;

    let ws = TempDir::new("cross_zig");
    let mock_bin_dir = ws.path().join("mock_bin");
    std::fs::create_dir_all(&mock_bin_dir).unwrap();
    let log_file = ws.path().join("zig_invocations.log");

    // Mock `zig` script recording `cc -target <triple> ...` and `ar rcs ...`, delegating to host `cc` / `ar`.
    let mock_zig = mock_bin_dir.join("zig");
    std::fs::write(
        &mock_zig,
        "#!/bin/sh\n\
         printf '%s\\n' \"$*\" >> \"$MOCK_ZIG_LOG\"\n\
         sub=\"$1\"\n\
         shift\n\
         if [ \"$sub\" = \"cc\" ]; then\n\
             if [ \"$1\" = \"-target\" ]; then\n\
                 shift 2\n\
             fi\n\
             exec cc \"$@\"\n\
         elif [ \"$sub\" = \"ar\" ]; then\n\
             exec ar \"$@\"\n\
         fi\n\
         exit 1\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&mock_zig).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_zig, perms).unwrap();

    ws.write("service.cm", "pub fn main() {\n    print(\"cross ok\");\n}\n");
    ws.write(
        "cmod.cm",
        "@export(symbol: \"cm_cross_inc\")\npub fn cross_inc(x: Int): Int { x + 1 }\n",
    );

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let mock_path = format!("{}:{}", mock_bin_dir.display(), orig_path);

    // 1. Cross executable for `x86_64-linux-gnu`
    let cross_exe = ws.path().join("out_linux").join("service");
    let b1 = run_hermetic(
        Path::new(CAIMAN_BIN),
        &[
            "build",
            "--release",
            "--target",
            "x86_64-linux-gnu",
            "-o",
            cross_exe.to_str().unwrap(),
            "service.cm",
        ],
        ws.path(),
        &[("PATH", &mock_path), ("MOCK_ZIG_LOG", log_file.to_str().unwrap())],
    );
    assert_eq!(b1.status.code(), Some(0), "{}", dump_out(&b1));
    assert!(cross_exe.is_file());
    let meta1 = ws.path().join("out_linux").join("service.meta.json");
    assert!(meta1.is_file(), "expected cross-built metadata at {}", meta1.display());
    let meta1_text = std::fs::read_to_string(&meta1).unwrap();
    assert!(meta1_text.contains("\"stamp\": \"cross-built\""), "{}", meta1_text);
    assert!(meta1_text.contains("\"target\": \"x86_64-linux-gnu\""), "{}", meta1_text);

    // 2. Default `-o` for Windows target (`x86_64-windows-gnu`) produces `<stem>.exe` and `<stem>.exe.meta.json`
    let b2 = run_hermetic(
        Path::new(CAIMAN_BIN),
        &["build", "--target", "x86_64-windows-gnu", "service.cm"],
        ws.path(),
        &[("PATH", &mock_path), ("MOCK_ZIG_LOG", log_file.to_str().unwrap())],
    );
    assert_eq!(b2.status.code(), Some(0), "{}", dump_out(&b2));
    assert!(ws.path().join("service.exe").is_file());
    let meta2_text = std::fs::read_to_string(ws.path().join("service.exe.meta.json")).unwrap();
    assert!(meta2_text.contains("\"stamp\": \"cross-built\""), "{}", meta2_text);
    assert!(meta2_text.contains("\"target\": \"x86_64-windows-gnu\""), "{}", meta2_text);

    // 3. Cross `--c-lib` invokes `zig cc -target aarch64-linux-gnu` and `zig ar rcs`
    let cross_lib = ws.path().join("out_lib").join("libcmod.a");
    let b3 = run_hermetic(
        Path::new(CAIMAN_BIN),
        &[
            "build",
            "--c-lib",
            "--target",
            "aarch64-linux-gnu",
            "-o",
            cross_lib.to_str().unwrap(),
            "cmod.cm",
        ],
        ws.path(),
        &[("PATH", &mock_path), ("MOCK_ZIG_LOG", log_file.to_str().unwrap())],
    );
    assert_eq!(b3.status.code(), Some(0), "{}", dump_out(&b3));
    assert!(cross_lib.is_file());
    assert!(ws.path().join("out_lib").join("cmod.h").is_file());
    assert!(ws.path().join("out_lib").join("libcmod.a.meta.json").is_file());

    let log_text = std::fs::read_to_string(&log_file).unwrap();
    assert!(log_text.contains("cc -target x86_64-linux-gnu"), "{}", log_text);
    assert!(log_text.contains("cc -target x86_64-windows-gnu"), "{}", log_text);
    assert!(log_text.contains("cc -target aarch64-linux-gnu"), "{}", log_text);
    assert!(log_text.contains("ar rcs"), "{}", log_text);

    // 4. Actionable diagnostic when `zig` is absent from `PATH`
    let empty_bin_dir = ws.path().join("no_zig_path");
    std::fs::create_dir_all(&empty_bin_dir).unwrap();
    let missing_zig = run_hermetic(
        Path::new(CAIMAN_BIN),
        &["build", "--target", "x86_64-linux-gnu", "service.cm"],
        ws.path(),
        &[("PATH", empty_bin_dir.to_str().unwrap())],
    );
    assert_eq!(missing_zig.status.code(), Some(2), "{}", dump_out(&missing_zig));
    let err = stderr_text(&missing_zig);
    assert!(
        err.contains("zig cc") && err.contains("x86_64-linux-gnu"),
        "expected diagnostic naming `zig cc` and target triple, got:\n{}",
        err
    );
}

// ================================================================================================
// 5. Formatter Corpus (`git ls-files '*.cm'`) & Adversarial Torture Tests
// ================================================================================================

fn extract_line_comment(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return Some(line[i..].trim_end_matches(|c| c == ' ' || c == '\t' || c == '\r'));
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    None
}

fn non_eof_toks(src: &str) -> Vec<(Tok, usize)> {
    lexer::lex(src)
        .expect("valid lex")
        .into_iter()
        .filter(|t| t.tok != Tok::Eof)
        .map(|t| (t.tok, t.line))
        .collect()
}

#[test]
fn formatter_passes_token_equality_idempotence_and_comment_preservation_on_entire_tracked_corpus() {
    let root = repo_root();
    let ls = Command::new("git")
        .args(["ls-files", "*.cm"])
        .current_dir(&root)
        .output()
        .expect("git ls-files *.cm");
    assert!(ls.status.success(), "git ls-files failed");
    let files: Vec<String> = String::from_utf8_lossy(&ls.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    assert!(files.len() > 7000, "expected >7000 tracked .cm files, found {}", files.len());

    for rel in &files {
        let full = root.join(rel);
        let orig = std::fs::read_to_string(&full)
            .unwrap_or_else(|e| panic!("cannot read {}: {}", rel, e));

        let fmt1 = format_source_line_preserving(&orig)
            .unwrap_or_else(|e| panic!("format failed on {}: {}", rel, e));
        let fmt2 = format_source_line_preserving(&fmt1)
            .unwrap_or_else(|e| panic!("second format failed on {}: {}", rel, e));

        // 1. 100% idempotence: `fmt(fmt(s)) == fmt(s)`
        assert_eq!(fmt1, fmt2, "idempotence failure on {}", rel);

        // 2. 100% line-count preservation
        assert_eq!(
            orig.lines().count(),
            fmt1.lines().count(),
            "line count drifted on {}",
            rel
        );

        // 3. 100% `(Tok, line)` token-stream equality
        assert_eq!(
            non_eof_toks(&orig),
            non_eof_toks(&fmt1),
            "token stream drifted on {}",
            rel
        );

        // 4. 100% `//` and `//!` comment preservation on every single line
        for (ln, (a, b)) in orig.lines().zip(fmt1.lines()).enumerate() {
            assert_eq!(
                extract_line_comment(a),
                extract_line_comment(b),
                "comment drifted on {} line {}",
                rel,
                ln + 1
            );
        }
    }
    eprintln!(
        "formatter corpus check passed: {} tracked .cm files verified (token-stream equality, idempotence, line count, comments)",
        files.len()
    );
}

#[test]
fn formatter_adversarial_strings_comments_operators_and_directory_skip_rules() {
    let tricky = concat!(
        "  import std.data;   \r\n",
        "//! Module doc comment { [ ( ) ] }   \r\n",
        "// allow: file_too_long reason=\"tricky { } // string\"\r\n",
        "// core: id=demo.tricky cost=O1 alloc=no syscalls=0 hot=none tune=none\r\n",
        "@foreign(lib:   Demo,   symbol:   \"c_fn\")\r\n",
        "fn raw_fn(x:Int):Int;\r\n",
        "struct Holder { kid:   Cell[Leaf]@,   v:   Vec[Int]@a }\r\n",
        "pub fn torture(a:Int,b:Int):Int{\r\n",
        "let s1 = \"// not a comment { } [ ] ( )\";   // trailing // comment { }\r\n",
        "let s2 = \"a \\\" // { b \\\\ } c\";\r\n",
        "let s3 = \"multi-line {   \r\n",
        "   indented // line inside string   \r\n",
        "} closed\"; let s4 = \"second   \r\n",
        "line\";\r\n",
        "if a==b && a!=0 || a<=b && b>=0 {\r\n",
        "var acc = -1;\r\n",
        "for i in 0..10 {\r\n",
        "acc = (acc - -1) + (a << 1) - (b >> 1);\r\n",
        "}\r\n",
        "return acc;\r\n",
        "}\r\n",
        "match Option::Some(a) {\r\n",
        "Option::Some(v) => v - 1,\r\n",
        "Option::None => -42,\r\n",
        "}\r\n",
        "}\r\n",
    );

    let fmt1 = format_source_line_preserving(tricky).expect("format tricky source");
    let fmt2 = format_source_line_preserving(&fmt1).expect("format tricky idempotent");
    assert_eq!(fmt1, fmt2);
    assert!(!fmt1.contains('\r'));
    assert_eq!(tricky.replace("\r\n", "\n").lines().count(), fmt1.lines().count());
    assert_eq!(non_eof_toks(&tricky.replace("\r\n", "\n")), non_eof_toks(&fmt1));

    // Verify indentation & verbatim preservation of directives, comments, multi-char operators, and strings
    assert!(fmt1.starts_with("import std.data;\n"));
    assert!(fmt1.contains("//! Module doc comment { [ ( ) ] }\n"));
    assert!(fmt1.contains("// allow: file_too_long reason=\"tricky { } // string\"\n"));
    assert!(fmt1.contains("// core: id=demo.tricky cost=O1 alloc=no syscalls=0 hot=none tune=none\n"));
    assert!(fmt1.contains("@foreign(lib: Demo, symbol: \"c_fn\")\n"));
    assert!(fmt1.contains("struct Holder { kid: Cell[Leaf]@, v: Vec[Int]@a }\n"));
    assert!(fmt1.contains("    let s1 = \"// not a comment { } [ ] ( )\"; // trailing // comment { }\n"));
    assert!(fmt1.contains("    let s2 = \"a \\\" // { b \\\\ } c\";\n"));
    assert!(fmt1.contains("   indented // line inside string   \n"));
    assert!(fmt1.contains("    if a == b && a != 0 || a <= b && b >= 0 {\n"));
    assert!(fmt1.contains("        var acc = -1;\n"));
    assert!(fmt1.contains("        for i in 0..10 {\n"));
    assert!(fmt1.contains("            acc = (acc - -1) + (a << 1) - (b >> 1);\n"));
    assert!(fmt1.contains("        Option::Some(v) => v - 1,\n"));
    assert!(fmt1.contains("        Option::None => -42,\n"));

    // Lex errors return `Err` without corrupting files on disk
    assert!(format_source_line_preserving("pub fn main() { let s = \"unterminated; }").is_err());
    assert!(format_source_line_preserving("pub fn main() { let s = \"\\q\"; }").is_err());

    // Directory walk skips `.git`, `target`, `scratch`, `.caiman-cache`
    let ws = TempDir::new("fmt_walk");
    ws.write("src/ok.cm", "pub fn main(){print(1+2);}\n");
    let skipped_content = "pub fn skipped(){print(  1+2  );}\n";
    for skip in [".git", "target", "scratch", ".caiman-cache"] {
        ws.write(&format!("{}/ignored.cm", skip), skipped_content);
    }

    let chk_before = run_hermetic(Path::new(CAIMAN_BIN), &["fmt", "--check"], ws.path(), &[]);
    assert_eq!(chk_before.status.code(), Some(1), "{}", dump_out(&chk_before));

    let apply = run_hermetic(Path::new(CAIMAN_BIN), &["fmt"], ws.path(), &[]);
    assert_eq!(apply.status.code(), Some(0), "{}", dump_out(&apply));

    let chk_after = run_hermetic(Path::new(CAIMAN_BIN), &["fmt", "--check"], ws.path(), &[]);
    assert_eq!(chk_after.status.code(), Some(0), "{}", dump_out(&chk_after));

    assert_eq!(
        std::fs::read_to_string(ws.path().join("src/ok.cm")).unwrap(),
        "pub fn main() { print(1 + 2); }\n"
    );
    for skip in [".git", "target", "scratch", ".caiman-cache"] {
        assert_eq!(
            std::fs::read_to_string(ws.path().join(skip).join("ignored.cm")).unwrap(),
            skipped_content,
            "directory `{}` must be skipped by recursive `caiman fmt`",
            skip
        );
    }
}

// ================================================================================================
// 6. `caiman-proto` Backwards Compatibility & Output Parity with `caiman`
// ================================================================================================

#[test]
fn caiman_proto_backwards_compatibility_and_parity_with_caiman() {
    let ws = TempDir::new("proto_compat");

    ws.write(
        "prog.cm",
        "import std.data;\n\
         pub fn main() {\n\
             print(\"val\", opt_or(Some(19), 0));\n\
         }\n\
         test \"nineteen\" {\n\
             check opt_or(Some(19), 0) == 19;\n\
         }\n",
    );

    // Interpreter parity
    let p_run = run_hermetic(Path::new(PROTO_BIN), &["prog.cm"], ws.path(), &[]);
    let c_run = run_hermetic(Path::new(CAIMAN_BIN), &["run", "prog.cm"], ws.path(), &[]);
    assert_eq!(p_run.status.code(), Some(0), "{}", dump_out(&p_run));
    assert_eq!(p_run.status.code(), c_run.status.code());
    assert_eq!(stdout_text(&p_run), stdout_text(&c_run));

    // `--run-c` vs `caiman run --c` parity
    let p_runc = run_hermetic(Path::new(PROTO_BIN), &["--run-c", "prog.cm"], ws.path(), &[]);
    let c_runc = run_hermetic(Path::new(CAIMAN_BIN), &["run", "--c", "prog.cm"], ws.path(), &[]);
    assert_eq!(p_runc.status.code(), Some(0), "{}", dump_out(&p_runc));
    assert_eq!(stdout_text(&p_runc), stdout_text(&c_runc));

    // `--seed` vs `caiman sim --seed` parity
    let p_sim = run_hermetic(Path::new(PROTO_BIN), &["--seed", "7", "prog.cm"], ws.path(), &[]);
    let c_sim = run_hermetic(Path::new(CAIMAN_BIN), &["sim", "--seed", "7", "prog.cm"], ws.path(), &[]);
    assert_eq!(p_sim.status.code(), Some(0), "{}", dump_out(&p_sim));
    assert_eq!(stdout_text(&p_sim), stdout_text(&c_sim));

    // `test` parity
    let p_test = run_hermetic(Path::new(PROTO_BIN), &["test", "prog.cm"], ws.path(), &[]);
    let c_test = run_hermetic(Path::new(CAIMAN_BIN), &["test", "prog.cm"], ws.path(), &[]);
    assert_eq!(p_test.status.code(), Some(0), "{}", dump_out(&p_test));
    assert_eq!(c_test.status.code(), Some(0), "{}", dump_out(&c_test));

    // `--emit-c-lib` on `caiman-proto`
    ws.write(
        "elib.cm",
        "@export(symbol: \"cm_sq\")\npub fn sq(n: Int): Int { n * n }\n",
    );
    let elib_out = ws.path().join("elib_out");
    let p_clib = run_hermetic(
        Path::new(PROTO_BIN),
        &["--from-mir", "--emit-c-lib", elib_out.to_str().unwrap(), "elib.cm"],
        ws.path(),
        &[],
    );
    assert_eq!(p_clib.status.code(), Some(0), "{}", dump_out(&p_clib));
    assert!(elib_out.join("elib.c").is_file());
    assert!(elib_out.join("elib.h").is_file());

    // `--lock-write` & `--lock-check` on `caiman-proto`
    ws.write(
        "lpkg/caiman.toml",
        "package = \"lpkg\"\nlayer = 1\n[foreign.LP]\nheader = \"stdint.h\"\nc_sources = [\"lp.c\"]\n",
    );
    ws.write("lpkg/lp.c", "#include <stdint.h>\nint64_t lp_id(int64_t x) { return x; }\n");
    let lw = run_hermetic(Path::new(PROTO_BIN), &["--lock-write", "lpkg"], ws.path(), &[]);
    assert_eq!(lw.status.code(), Some(0), "{}", dump_out(&lw));
    let lc = run_hermetic(Path::new(PROTO_BIN), &["--lock-check", "lpkg"], ws.path(), &[]);
    assert_eq!(lc.status.code(), Some(0), "{}", dump_out(&lc));
    assert!(stdout_text(&lc).contains("lock: ok 1 files"), "{}", dump_out(&lc));
}
