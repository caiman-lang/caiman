//! Builds the embedded C runtime text. `../runtime/rt.h` lists the area headers in order; this script
//! concatenates them (dropping whole-line `//` comments, which hold area notes and `core:` metadata) into
//! `$OUT_DIR/runtime.c`, which cgen.rs includes as `RUNTIME`. One `cargo build` is all it takes.
//! The platform layer (lane 025): the two selector lines `rt_os_features.h` and `rt_os.h` of rt.h are replaced by the
//! files of `runtime/os/<platform>/` (features.h, then the list in index.h), once for each platform, so there are
//! two texts each: `runtime.c` and `runtime_prof.c` for linux, `runtime_portable.c` and `runtime_portable_prof.c` for
//! portable, and `runtime_macos.c` and `runtime_macos_prof.c` for macos (three texts per profile setting in all).
//! cgen.rs picks one when it emits (env `RT_OS`, default by the host).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn embed_compiler_commit(manifest_dir: &Path) {
    let root = manifest_dir.join("..");
    let git_out = |args: &[&str]| -> Option<String> {
        let out = Command::new("git").arg("-C").arg(&root).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let mut commit = git_out(&["rev-parse", "--short=8", "HEAD"]).filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".to_string());
    if commit != "unknown" && git_out(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty()) {
        commit.push_str("-dirty");
    }
    println!("cargo:rustc-env=CAIMAN_COMPILER_COMMIT={}", commit);
    for args in [vec!["rev-parse", "--git-path", "HEAD"], vec!["rev-parse", "--git-path", "index"]] {
        if let Some(p) = git_out(&args) {
            let resolved = if Path::new(&p).is_absolute() { PathBuf::from(&p) } else { root.join(&p) };
            if resolved.exists() {
                println!("cargo:rerun-if-changed={}", resolved.display());
            }
        }
    }
    if let Some(sym) = git_out(&["symbolic-ref", "-q", "HEAD"]).filter(|s| !s.is_empty()) {
        if let Some(p) = git_out(&["rev-parse", "--git-path", &sym]) {
            let resolved = if Path::new(&p).is_absolute() { PathBuf::from(&p) } else { root.join(&p) };
            if resolved.exists() {
                println!("cargo:rerun-if-changed={}", resolved.display());
            }
        }
    }
}

fn includes(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    text.lines()
        .filter_map(|l| l.strip_prefix("#include \"").and_then(|r| r.strip_suffix('"')).map(str::to_string))
        .collect()
}

/// The files of one platform's runtime, in order, as paths.
fn files_for(dir: &Path, platform: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for name in includes(&dir.join("rt.h")) {
        match name.as_str() {
            "rt_os_features.h" => files.push(dir.join("os").join(platform).join("features.h")),
            "rt_os.h" => {
                let pdir = dir.join("os").join(platform);
                for n in includes(&pdir.join("index.h")) {
                    files.push(pdir.join(n));
                }
            }
            _ => files.push(dir.join(name)),
        }
    }
    files
}

/// One open conditional of a runtime file. `dropped` is true while the current branch exists only in the profile
/// text (`#ifdef RT_ALLOC_PROFILE`, `#ifdef RT_PROFILER` or `#ifdef RT_DEBUG_HEAP` then-branch, or the else-branch of an `#ifndef`).
struct Cond {
    profile_macro: bool,
    dropped: bool,
}

const PROFILE_MACROS: [&str; 3] = ["RT_ALLOC_PROFILE", "RT_PROFILER", "RT_DEBUG_HEAP"];

/// The default text is the profile text without the lines of profile-only branches. Conditionals nest (a profiler
/// block may hold an allocation-profile block); every other conditional is kept as it is.
fn render(files: &[PathBuf]) -> (String, String) {
    let mut out = String::new();
    let mut prof = String::new();
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let mut stack: Vec<Cond> = Vec::new();
        for l in text.lines() {
            let t = l.trim();
            let dropped_here = stack.iter().any(|c| c.dropped);
            // Directive lines of a profile macro exist only in the profile text; a neutral directive follows the branch.
            let mut profile_directive = false;
            if let Some(m) = t.strip_prefix("#ifdef ").or_else(|| t.strip_prefix("#ifndef ")) {
                let negated = t.starts_with("#ifndef ");
                let profile_macro = PROFILE_MACROS.contains(&m.trim());
                // `#ifdef P`: the then-branch is profile-only. `#ifndef P`: the else-branch is profile-only.
                let dropped = profile_macro && !negated;
                stack.push(Cond { profile_macro, dropped });
                profile_directive = profile_macro;
            } else if t.starts_with("#if ") || t.starts_with("#if(") {
                stack.push(Cond { profile_macro: false, dropped: false });
            } else if t == "#else" {
                if let Some(c) = stack.last_mut() {
                    if c.profile_macro {
                        c.dropped = !c.dropped;
                        profile_directive = true;
                    }
                }
            } else if t == "#endif" {
                if let Some(c) = stack.pop() {
                    profile_directive = c.profile_macro;
                }
            }
            if !t.starts_with("//") {
                prof.push_str(l);
                prof.push('\n');
                if !dropped_here && !profile_directive {
                    out.push_str(l);
                    out.push('\n');
                }
            }
        }
        assert!(stack.is_empty(), "unbalanced conditionals in {}", path.display());
    }
    (out, prof)
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    embed_compiler_commit(&manifest_dir);
    let dir = manifest_dir.join("../runtime");
    println!("cargo:rerun-if-changed=../runtime");
    println!("cargo:rerun-if-changed={}", dir.join("rt.h").display());
    println!("cargo:rerun-if-changed={}", dir.join("os").display());
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    for (platform, plain, prof_name) in
        [("linux", "runtime.c", "runtime_prof.c"), ("portable", "runtime_portable.c", "runtime_portable_prof.c"), ("macos", "runtime_macos.c", "runtime_macos_prof.c")]
    {
        let (out, prof) = render(&files_for(&dir, platform));
        fs::write(out_dir.join(plain), out).expect("write runtime text");
        fs::write(out_dir.join(prof_name), prof).expect("write runtime prof text");
    }
    // The counted-node runtime (lane 120) is not in rt.h: cgen adds it only to a program with a recursive type group.
    fs::write(out_dir.join("runtime_rc.c"), render(&[dir.join("rt_rc.h")]).0).expect("write rc runtime text");
    // The text-to-Float code (lane 161) is not in rt.h: cgen adds it only to a program that calls parse_float or bytes_parse_float.
    fs::write(out_dir.join("runtime_float.c"), render(&[dir.join("rt_float.h")]).0).expect("write float runtime text");
    // The open-loop rate code (lane 050) is not in rt.h: cgen adds it only to a --rate bench build.
    fs::write(out_dir.join("runtime_bench_rate.c"), render(&[dir.join("rt_bench_rate.h")]).0).expect("write bench rate runtime text");
    // The F3 blocking pool runtime (B-974) is not in rt.h: cgen adds it only to a program with a blocking @foreign call.
    fs::write(out_dir.join("runtime_blocking.c"), render(&[dir.join("os/linux/blocking.h"), dir.join("rt_blocking.h")]).0).expect("write blocking runtime text");
    fs::write(out_dir.join("runtime_portable_blocking.c"), render(&[dir.join("os/portable/blocking.h"), dir.join("rt_blocking.h")]).0).expect("write portable blocking runtime text");
    fs::write(out_dir.join("runtime_macos_blocking.c"), render(&[dir.join("os/macos/blocking.h"), dir.join("rt_blocking.h")]).0).expect("write macos blocking runtime text");
}
