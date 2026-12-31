//! B-2397: Hermetic C symbol mangling, CAIMAN_STD_ROOT/cwd invariance, and hidden symbol visibility.

mod common;

use common::{output_within, scaled};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .canonicalize()
        .expect("canonical repo root")
}

fn copy_std_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir std dst");
    for entry in fs::read_dir(src).expect("read std src") {
        let entry = entry.expect("dir entry");
        let p = entry.path();
        let name = entry.file_name();
        let out = dst.join(&name);
        if p.is_dir() {
            copy_std_tree(&p, &out);
        } else if p.is_file() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext == "cm" || ext == "toml" {
                fs::copy(&p, &out).expect("copy std file");
            }
        }
    }
}

fn run_cmd(cmd: &mut Command, what: &str) -> Output {
    output_within(cmd, scaled(120), what).unwrap_or_else(|e| panic!("{e}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn assert_ok(out: &Output, what: &str) {
    assert!(
        out.status.success(),
        "{what} failed (code {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    );
}

fn default_external_symbols(path: &Path) -> BTreeSet<String> {
    let out = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("nm");
        cmd.args(["-gU"]).arg(path);
        run_cmd(&mut cmd, "nm -gU")
    } else {
        let mut cmd = Command::new("nm");
        cmd.args(["-D", "--defined-only"]).arg(path);
        run_cmd(&mut cmd, "nm -D --defined-only")
    };
    assert_ok(&out, "nm");
    let mut syms = BTreeSet::new();
    for line in text(&out.stdout).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let Some(&sym) = parts.last() {
            let norm = if cfg!(target_os = "macos") {
                sym.strip_prefix('_').unwrap_or(sym)
            } else {
                sym
            };
            if !norm.is_empty() && norm != "_mh_execute_header" {
                syms.insert(norm.to_string());
            }
        }
    }
    syms
}

fn check_no_host_strings(path: &Path, forbidden: &[String], label: &str) {
    let mut cmd = Command::new("strings");
    cmd.arg(path);
    let out = run_cmd(&mut cmd, &format!("strings {label}"));
    assert_ok(&out, &format!("strings {label}"));
    let s = text(&out.stdout);
    for needle in forbidden {
        assert!(
            !s.contains(needle),
            "{label} ({}) leaked build-host substring `{needle}`",
            path.display()
        );
    }
}

#[test]
fn hermetic_emit_audit_and_hidden_visibility_across_std_root_and_cwd() {
    let tmp = std::env::temp_dir().join(format!("caiman_b2397_hermetic_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);

    let std_a = tmp.join("std_a_parent").join("std");
    let std_b = tmp.join("std_b_parent").join("custom_std_dir");
    let repo_std = repo_root().join("std");
    copy_std_tree(&repo_std, &std_a);
    copy_std_tree(&repo_std, &std_b);

    let cwd_a = tmp.join("cwd_alpha");
    let cwd_b = tmp.join("cwd_beta");
    let pkg_dir = tmp.join("out_of_repo_pkg");
    let ext_dir = tmp.join("shared_ext");
    fs::create_dir_all(&cwd_a).unwrap();
    fs::create_dir_all(&cwd_b).unwrap();
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::create_dir_all(&ext_dir).unwrap();

    fs::write(
        pkg_dir.join("caiman.toml"),
        "package = \"hermetic_app\"\nlayer = 3\ndepends = [\"std\", \"shared_ext\"]\nexposes = [\"*\"]\n",
    )
    .unwrap();
    fs::write(
        ext_dir.join("caiman.toml"),
        "package = \"shared_ext\"\nlayer = 2\ndepends = [\"std\"]\nexposes = [\"*\"]\n",
    )
    .unwrap();
    fs::write(
        ext_dir.join("ext_util.cm"),
        "pub fn ext_hash(s: borrow Str): Int {\n    str_hash64(s)\n}\n",
    )
    .unwrap();
    fs::write(
        pkg_dir.join("app.cm"),
        r#"import std.data;
import std.mlscore;
import shared_ext.ext_util;

@export(symbol: "hermetic_hash_and_score")
pub fn hash_and_score(s: borrow Str, x: Float): Int {
    let h = ext_hash(s);
    let m = ml_parse(bytes_from_str("caiman-model 1\nkind linear\nfeatures 1\noutputs 1\nlink identity\nweights\nw 0 2.0\nbias 1.0\nend\n"));
    match m {
        Ok(model) => {
            var v: Vec[Float] = [];
            vec_push(v, x);
            let y = ml_score1(model, v);
            wrapping_add(h, to_int(y))
        }
        Err(_) => h,
    }
}

pub fn main() {
    print(hash_and_score("Hamburg", 3.0));
}
"#,
    )
    .unwrap();

    let app_path = pkg_dir.join("app.cm");
    let app_str = app_path.to_str().unwrap();

    let mut forbidden = vec![
        "std_a_parent".to_string(),
        "std_b_parent".to_string(),
        "custom_std_dir".to_string(),
        "cwd_alpha".to_string(),
        "cwd_beta".to_string(),
        tmp.to_string_lossy().into_owned(),
    ];
    if let Ok(canon_tmp) = fs::canonicalize(&tmp) {
        let s = canon_tmp.to_string_lossy().into_owned();
        if !forbidden.contains(&s) {
            forbidden.push(s);
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(|v| v.to_string_lossy().into_owned()) {
        if !home.is_empty() && home != "/" {
            forbidden.push(home);
        }
    }

    let run_pair = |std_root: &Path, cwd: &Path, tag: &str| {
        let out_dir = tmp.join(format!("out_{tag}"));
        fs::create_dir_all(&out_dir).unwrap();

        // 1. --emit-c (AST)
        let mut cmd = Command::new(BIN);
        cmd.env("CAIMAN_STD_ROOT", std_root)
            .env("CAIMAN_TRACE", "on")
            .current_dir(cwd)
            .args(["--emit-c", app_str]);
        let emit_ast = run_cmd(&mut cmd, &format!("emit-c {tag}"));
        assert_ok(&emit_ast, &format!("emit-c {tag}"));

        // 2. --emit-c --from-mir
        let mut cmd = Command::new(BIN);
        cmd.env("CAIMAN_STD_ROOT", std_root)
            .env("CAIMAN_TRACE", "on")
            .current_dir(cwd)
            .args(["--emit-c", "--from-mir", app_str]);
        let emit_mir = run_cmd(&mut cmd, &format!("emit-c mir {tag}"));
        assert_ok(&emit_mir, &format!("emit-c mir {tag}"));

        // 3. --emit-c-lib
        let clib_dir = out_dir.join("clib");
        let mut cmd = Command::new(BIN);
        cmd.env("CAIMAN_STD_ROOT", std_root)
            .current_dir(cwd)
            .args(["--emit-c-lib", clib_dir.to_str().unwrap(), app_str]);
        let clib = run_cmd(&mut cmd, &format!("emit-c-lib {tag}"));
        assert_ok(&clib, &format!("emit-c-lib {tag}"));
        let clib_c = fs::read(clib_dir.join("app.c")).unwrap();
        let clib_h = fs::read(clib_dir.join("app.h")).unwrap();

        // 4. --audit
        let mut cmd = Command::new(BIN);
        cmd.env("CAIMAN_STD_ROOT", std_root)
            .current_dir(cwd)
            .args(["--audit", app_str]);
        let audit = run_cmd(&mut cmd, &format!("audit {tag}"));
        assert_ok(&audit, &format!("audit {tag}"));
        let audit_s = text(&audit.stdout);
        assert!(audit_s.contains("claim-std=0"), "audit claim-std nonzero:\n{audit_s}");
        for needle in &forbidden {
            assert!(!audit_s.contains(needle), "audit {tag} leaked `{needle}`:\n{audit_s}");
        }

        for (label, bytes) in [
            ("emit-c", emit_ast.stdout.as_slice()),
            ("emit-c-mir", emit_mir.stdout.as_slice()),
            ("clib.c", clib_c.as_slice()),
        ] {
            let s = text(bytes);
            for needle in &forbidden {
                assert!(!s.contains(needle), "{label} {tag} leaked `{needle}`");
            }
        }

        (emit_ast.stdout, emit_mir.stdout, clib_c, clib_h, audit.stdout, clib_dir, out_dir)
    };

    let (ast_a, mir_a, clib_c_a, clib_h_a, audit_a, clib_dir_a, out_dir_a) =
        run_pair(&std_a, &cwd_a, "A");
    let (ast_b, mir_b, clib_c_b, clib_h_b, audit_b, _clib_dir_b, _out_dir_b) =
        run_pair(&std_b, &cwd_b, "B");

    assert_eq!(ast_a, ast_b, "--emit-c differs across (CAIMAN_STD_ROOT, cwd)");
    assert_eq!(mir_a, mir_b, "--emit-c --from-mir differs across (CAIMAN_STD_ROOT, cwd)");
    assert_eq!(clib_c_a, clib_c_b, "--emit-c-lib .c differs across (CAIMAN_STD_ROOT, cwd)");
    assert_eq!(clib_h_a, clib_h_b, "--emit-c-lib .h differs across (CAIMAN_STD_ROOT, cwd)");
    assert_eq!(audit_a, audit_b, "--audit differs across (CAIMAN_STD_ROOT, cwd)");

    // 5. Executable via cc -fvisibility=hidden (and --run-c)
    let exe_c = out_dir_a.join("app_exe.c");
    let exe_bin = out_dir_a.join("app_exe");
    fs::write(&exe_c, &ast_a).unwrap();
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-O2", "-ffp-contract=off", "-fvisibility=hidden", "-o"])
        .arg(&exe_bin)
        .arg(&exe_c)
        .arg("-lm");
    let cc_exe = run_cmd(&mut cmd, "cc exe");
    assert_ok(&cc_exe, "cc exe");
    let exe_syms = default_external_symbols(&exe_bin);
    assert!(exe_syms.contains("main"), "exe missing main: {exe_syms:?}");
    let unexpected_exe: Vec<_> = exe_syms.iter().filter(|s| *s != "main").collect();
    assert!(unexpected_exe.is_empty(), "exe leaked external symbols: {unexpected_exe:?}");
    check_no_host_strings(&exe_bin, &forbidden, "executable");

    let mut run_exe = Command::new(&exe_bin);
    let exe_out = run_cmd(&mut run_exe, "run exe");
    assert_ok(&exe_out, "run exe");
    let mut run_c = Command::new(BIN);
    run_c.env("CAIMAN_STD_ROOT", &std_b)
        .current_dir(&cwd_b)
        .args(["--run-c", app_str]);
    let run_c_out = run_cmd(&mut run_c, "--run-c");
    assert_ok(&run_c_out, "--run-c");
    assert_eq!(exe_out.stdout, run_c_out.stdout);

    // 6. Shared library (.so) via --emit-lib
    let lib_dir = out_dir_a.join("shared_lib");
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_STD_ROOT", &std_b)
        .current_dir(&cwd_b)
        .args(["--emit-lib", app_str, "--out-dir", lib_dir.to_str().unwrap()]);
    let emit_lib = run_cmd(&mut cmd, "--emit-lib");
    assert_ok(&emit_lib, "--emit-lib");
    let so_path = lib_dir.join("libapp.so");
    let so_syms = default_external_symbols(&so_path);
    let want_lib_syms: BTreeSet<String> = [
        "cm_runtime_init".to_string(),
        "cm_runtime_shutdown".to_string(),
        "hermetic_hash_and_score".to_string(),
    ]
    .into_iter()
    .collect();
    assert_eq!(so_syms, want_lib_syms, ".so external symbols mismatch: {so_syms:?}");
    check_no_host_strings(&so_path, &forbidden, ".so");

    // 7. Static archive (.a) via ar rcs from --emit-c-lib
    let obj_path = out_dir_a.join("app_lib.o");
    let a_path = out_dir_a.join("libapp.a");
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-O2", "-ffp-contract=off", "-fvisibility=hidden", "-c"])
        .arg(clib_dir_a.join("app.c"))
        .args(["-o", obj_path.to_str().unwrap()]);
    let cc_obj = run_cmd(&mut cmd, "cc -c .o");
    assert_ok(&cc_obj, "cc -c .o");
    let mut cmd = Command::new("ar");
    cmd.args(["rcs", a_path.to_str().unwrap(), obj_path.to_str().unwrap()]);
    let ar_out = run_cmd(&mut cmd, "ar rcs");
    assert_ok(&ar_out, "ar rcs");
    check_no_host_strings(&a_path, &forbidden, ".a");

    // Inspect .a symbol visibility: only @export + cm_runtime_init/shutdown are non-hidden external.
    let mut cmd = Command::new("nm");
    if cfg!(target_os = "macos") {
        cmd.arg("-m");
    }
    cmd.arg(&a_path);
    let nm_a = run_cmd(&mut cmd, "nm .a");
    assert_ok(&nm_a, "nm .a");
    for line in text(&nm_a.stdout).lines() {
        if cfg!(target_os = "macos") {
            if line.contains(") external ")
                && !line.contains("(undefined)")
                && !line.contains("private external")
            {
                let sym = line.split_whitespace().last().unwrap_or("");
                let norm = sym.strip_prefix('_').unwrap_or(sym);
                assert!(
                    want_lib_syms.contains(norm),
                    ".a exposed non-export external symbol: {line}"
                );
            }
        }
    }

    let _ = fs::remove_dir_all(&tmp);
}
