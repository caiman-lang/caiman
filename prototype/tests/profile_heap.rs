//! Heap profile (lane 024, CAIMAN_PROF=heap; docs/spec/PROFILING.md sections 4 and 8).
//!
//! (a) A recursion of depth 40 (`tests/profile/heap_recurse.cm`) allocates 3000 texts at the bottom: the heap samples of
//!     those allocations have a logical stack of 40 frames of spin, `maxdepth_seen` is 40, and the estimated objects are
//!     close to the true 3000 (Go's unbiased scaling at rate 16).
//! (b) A loop that leaks one channel per dispatch (`tests/profile/heap_leak.cm`, function `leak`; root-task
//!     channels live until exit, B-473) and a loop that makes an arena buffer per dispatch and frees it (function `scratch`): the growth
//!     series rises strictly during the leak phase, the inuse of the leaking stack is non-zero at the end, and the inuse of the arena entries is 0.
//! (c) The same program with `--alloc-profile` too: the samples carry the lane 020 site ids, and the arena entries name
//!     their arena's site.
//! (d) tools/prof.py reads the profile: `top --heap --inuse_space`, `top --heap --by package`, `top --heap --by arena`
//!     and `export --pprof` run and show the expected names.
//!
//! Builds and profiles go to `scratch/prof_tests/` at the repository root (git-ignored), as in profile_cpu.rs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    let dir = root().join("scratch/prof_tests");
    fs::create_dir_all(&dir).expect("create scratch/prof_tests");
    dir
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profile").join(format!("{}.cm", name))
}

/// `caiman-proto --emit-c <extra> <src> -o <out>`: returns the C text, with the profiler variables removed.
fn emit_text(src: &Path, extra: &[&str], out: &str) -> String {
    let c = scratch().join(out);
    let r = Command::new(BIN)
        .arg("--emit-c")
        .args(extra)
        .arg(src)
        .arg("-o")
        .arg(&c)
        .env_remove("CAIMAN_PROFILE")
        .env_remove("CAIMAN_ALLOC")
        .output()
        .expect("run --emit-c");
    assert!(r.status.success(), "--emit-c {:?} failed: {}", extra, String::from_utf8_lossy(&r.stderr));
    fs::read_to_string(&c).expect("read the emitted C")
}

/// Compiles emitted C with the profile flags and returns the binary.
fn compile(c_text: &str, name: &str) -> PathBuf {
    let c = scratch().join(format!("{}.c", name));
    fs::write(&c, c_text).expect("write C");
    let bin = scratch().join(name);
    let cc = Command::new("gcc")
        .args(["-O2", "-g", "-fno-omit-frame-pointer", "-Wall", "-Werror", "-pthread"])
        .args(["-Wno-unused-function", "-Wno-unused-variable"])
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Runs the program with the heap profile at `rate` bytes; the profile goes to `out`.
fn run_heap(bin: &Path, rate: &str, out: &Path) {
    let _ = fs::remove_file(out);
    let r = Command::new(bin)
        .current_dir(scratch())
        .env("CAIMAN_TRACE", "off")
        .env("CAIMAN_PROF", "heap")
        .env("CAIMAN_PROF_HEAP_RATE", rate)
        .env("CAIMAN_PROF_OUT", out)
        .env("CAIMAN_ALLOC_REPORT", scratch().join(format!("{}.alloc.json", bin.file_name().unwrap().to_string_lossy())))
        .output()
        .expect("run the program");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(out.exists(), "no profile written");
}

/// Runs a python3 check (standard library, isolated mode) on a profile; returns its stdout.
fn check(script: &str, profile: &Path) -> String {
    let r = Command::new("python3")
        .args(["-I", "-c", script])
        .arg(profile)
        .output()
        .expect("run python3");
    assert!(
        r.status.success(),
        "profile check failed: {}\n{}",
        String::from_utf8_lossy(&r.stderr),
        String::from_utf8_lossy(&r.stdout)
    );
    String::from_utf8_lossy(&r.stdout).to_string()
}

const RECURSE_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
fn = {f["id"]: f for f in d["functions"]}
spin = [i for i, f in fn.items() if f["name"].endswith(".spin")]
assert len(spin) == 1, [f["name"] for f in d["functions"]]
s = spin[0]
assert fn[s]["maxdepth_run"] == 40, fn[s]
assert fn[s]["maxdepth_seen"] == 40, fn[s]
assert d["heap"]["rate"] == 16 and d["run"]["modes"] == ["heap"], (d["heap"]["rate"], d["run"])
deep = [x for x in d["heap"]["samples"] if x["s"].count(s) >= 40]
assert deep, "no heap sample with 40 frames of spin"
objs = sum(x["alloc_objects"] for x in deep)
assert 2000 <= objs <= 4000, ("estimated objects of the deepest allocations", objs, "true 3000")
print("ok deep=%d objects=%d" % (len(deep), objs))
"#;

const LEAK_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
names = {f["id"]: f["name"] for f in d["functions"]}
g = [(p["dispatch"], p["inuse_space"]) for p in d["heap"]["growth"]]
peak = max(range(len(g)), key=lambda i: g[i][1])
lead = g[: peak + 1]
rises = sum(1 for a, b in zip(lead, lead[1:]) if b[1] > a[1])
assert len(lead) >= 20 and rises == len(lead) - 1, ("the leak phase does not rise strictly", rises, len(lead))
leak_in_use = sum(x["inuse_space"] for x in d["heap"]["samples"] if any(names[i].endswith(".leak") for i in x["s"]))
scratch_in_use = sum(x["inuse_space"] for x in d["heap"]["samples"] if any(names[i].endswith(".scratch") for i in x["s"]))
assert leak_in_use > 1000, ("leaking stack in use", leak_in_use, "measured 50944: 400 channels of 128 bytes less a few freed early")
assert scratch_in_use < 1.0, ("arena stack in use after its frees", scratch_in_use)
arena = [x for x in d["heap"]["samples"] if x["arena"]]
assert arena and all(x["arena"] == "(arena)" for x in arena), [x["arena"] for x in arena][:3]  # no --alloc-profile: no site name
print("ok growth_points=%d peak=%d leak_in_use=%d scratch_in_use=%.1f" % (len(g), g[peak][1], leak_in_use, scratch_in_use))
"#;

/// The 40-deep recursion: the heap samples show the depth, and the scaled object count is close to the truth.
#[test]
fn a_recursion_of_depth_40_shows_in_the_heap_samples() {
    let c = emit_text(&fixture("heap_recurse"), &["--profile"], "heap_recurse.c");
    let bin = compile(&c, "heap_recurse");
    let out = scratch().join("heap_recurse.prof.json");
    run_heap(&bin, "16", &out);
    let got = check(RECURSE_CHECK, &out);
    assert!(got.starts_with("ok"), "{}", got);
}

/// The leak and the freeing loop: the growth rises in the leak phase; the leaking stack is in use at the end, the arena
/// stack is not.
#[test]
fn a_leak_grows_and_a_freeing_loop_ends_at_zero() {
    let c = emit_text(&fixture("heap_leak"), &["--profile"], "heap_leak.c");
    let bin = compile(&c, "heap_leak");
    let out = scratch().join("heap_leak.prof.json");
    run_heap(&bin, "1", &out);
    let got = check(LEAK_CHECK, &out);
    assert!(got.starts_with("ok"), "{}", got);
}

/// With --alloc-profile too: the samples carry the lane 020 site ids, and the arena entries name the arena's site.
#[test]
fn the_heap_samples_carry_the_allocation_sites() {
    let c = emit_text(&fixture("heap_leak"), &["--profile", "--alloc-profile"], "heap_leak_sites.c");
    let bin = compile(&c, "heap_leak_sites");
    let out = scratch().join("heap_leak_sites.prof.json");
    run_heap(&bin, "1", &out);
    let got = check(
        r#"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["build"]["alloc_sites"] is True, d["build"]
sites = [x for x in d["heap"]["samples"] if x["site"] != 0]
assert sites, "no heap sample with a site id"
arena = [x for x in d["heap"]["samples"] if x["arena"]]
assert arena and "scratch" in arena[0]["arena"] and ":" in arena[0]["arena"], arena[:1]
print("ok sites=%d arena=%s" % (len(sites), arena[0]["arena"]))
"#,
        &out,
    );
    assert!(got.starts_with("ok"), "{}", got);
}

/// tools/prof.py reads the heap profile: the views and the pprof export run, and show the names.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "prof.py symbolizes ELF64 binaries only; a macOS binary is Mach-O (BACKLOG B-2121)")]
fn prof_py_reads_the_heap_profile() {
    let c = emit_text(&fixture("heap_leak"), &["--profile", "--alloc-profile"], "heap_leak_prof_py.c");
    let bin = compile(&c, "heap_leak_prof_py");
    let out = scratch().join("heap_leak_prof_py.prof.json");
    run_heap(&bin, "1", &out);
    let prof_py = root().join("tools/prof.py");
    let run = |args: &[&str]| -> String {
        let r = Command::new("python3")
            .args(["-I"])
            .arg(&prof_py)
            .args(args)
            .arg(&out)
            .output()
            .expect("run prof.py");
        assert!(r.status.success(), "prof.py {:?}: {}", args, String::from_utf8_lossy(&r.stderr));
        String::from_utf8_lossy(&r.stdout).to_string()
    };
    let top = run(&["top", "--heap", "--inuse_space"]);
    assert!(top.contains("heap:inuse_space") && top.contains("heap_leak.leak"), "{}", top);
    let pkg = run(&["top", "--heap", "--inuse_space", "--by", "package"]);
    assert!(pkg.contains("prototype") || pkg.contains("runtime"), "{}", pkg);
    let arena = run(&["top", "--heap", "--inuse_space", "--by", "arena"]);
    assert!(arena.contains("scratch"), "{}", arena);
    let pb = scratch().join("heap_leak_prof_py.pb.gz");
    let _ = fs::remove_file(&pb);
    let r = Command::new("python3")
        .args(["-I"])
        .arg(&prof_py)
        .args(["export", "--pprof", "--heap", "--inuse_space", "-o"])
        .arg(&pb)
        .arg(&out)
        .output()
        .expect("run prof.py export");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(pb.exists() && fs::metadata(&pb).map(|m| m.len() > 0).unwrap_or(false));
}
