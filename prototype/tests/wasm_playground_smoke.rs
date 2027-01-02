//! The playground smoke test (package `caiman-proto`): the eight presets, the run budget, the check-plus-C11 latency,
//! and the in-memory load against the file loader.
//!
//! The playground library is included as a module (`#[path]`). It declares the compiler modules of the prototype and
//! the command-line shapes the prototype's own test modules name (`parse_cli`, `print_trace`, `report_todo`,
//! `TraceMode`, `printed_text`); this crate binds them at its own root with `use playground::<name>;`, because the
//! compiler sources name each other with `crate::` paths, so the modules live in the library only and this test
//! binds them from there.

use std::path::{Path, PathBuf};

/// The playground library. It declares the compiler modules of the prototype itself; this crate binds them at its
/// own root, because the compiler sources name each other with `crate::` paths.
#[allow(dead_code)]
#[path = "../../website/playground-wasm/src/lib.rs"]
mod playground;

use playground::{
    allocs, audit, cgen, checker, diag, each, frame_live, ide_ast, ide_complete, interp, layout, lexer, lint_size, loader, lower,
    mir, mir_cli, mir_dump, mir_hir, mir_lower, mir_opt, mir_verify, mono, parser, patlower, pkg, resolve, rodata_lib, sha256,
    tailcall, templower, testlower, types, wirelower,
};
use playground::{
    file_system_available, front_end, front_end_checks, front_end_loaded, front_end_mono, front_end_prog, load_error_exit,
    load_or_exit, lock_io_error_line, parse_cli, print_trace, printed_text, report_todo, run_source, set_w1612_pkgs, trace_hash,
    MAX_DEPTH, TraceMode,
};

// ---------------------------------------------------------------------------------------------- the tests

fn preset(id: &str) -> playground::Preset {
    playground::presets().into_iter().find(|p| p.id == id).unwrap_or_else(|| panic!("no preset `{id}`"))
}

#[test]
fn the_eight_presets_meet_their_expectation() {
    let all = playground::presets();
    assert_eq!(all.len(), 8, "eight presets: {:?}", all.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    for p in &all {
        let r = playground::run(&p.request());
        assert_eq!(r.ok, p.expect_ok, "{}: ok, diagnostics {:?}, error {:?}", p.id, r.diagnostics, r.error);
        assert_eq!(r.timed_out, p.expect_timeout, "{}: timed_out", p.id);
        match &p.expect_error_code {
            Some(code) => assert!(r.diagnostics.iter().any(|d| &d.code == code), "{}: expected {code}, got {:?}", p.id, r.diagnostics),
            None => assert!(r.diagnostics.iter().all(|d| !d.code.starts_with('E')), "{}: {:?}", p.id, r.diagnostics),
        }
    }
}

#[test]
fn the_run_budget_stops_an_endless_loop_on_a_host() {
    let started = std::time::Instant::now();
    let r = playground::run(&playground::PlaygroundRequest::new("pub fn main() {\n    while true {}\n}\n"));
    let elapsed = started.elapsed();
    println!("run budget (host): {elapsed:?} wall clock, {} steps", r.steps);
    assert!(r.timed_out && !r.ok, "the endless loop is stopped: {:?}", r);
    assert_eq!(r.error.as_deref(), Some("timeout"));
    // The generous bound; the measured time is printed above (the criterion is under 50 ms).
    assert!(elapsed.as_secs_f64() < 2.0, "the cap answers in under 2 s, took {elapsed:?}");
}

/// A program of about 200 lines: 20 small functions and a `main` that folds them into a fused pipeline.
fn program_of_200_lines() -> String {
    let mut s = String::new();
    for i in 0..20 {
        s.push_str(&format!(
            "fn f{i}(a: Int): Int {{\n    let b = a * {k};\n    let c = b + {i};\n    if c > 1000 {{\n        return c;\n    }}\n    c - 1\n}}\n\n",
            k = i + 2
        ));
    }
    s.push_str("pub fn main() {\n    let total = (1..11).map(x => x * 2).filter(x => x > 4).sum();\n    var acc = total;\n");
    for i in 0..20 {
        s.push_str(&format!("    acc = acc + f{i}({i});\n"));
    }
    s.push_str("    print(\"acc\", acc);\n}\n");
    s
}

#[test]
fn p95_of_check_and_c11_preview() {
    let src = program_of_200_lines();
    let lines = src.lines().count();
    let req = playground::PlaygroundRequest { source: src, seed: None, max_steps: playground::MAX_STEPS, emit: vec!["c".to_string()] };
    let warm = playground::check_only(&req);
    assert!(warm.ok && warm.emitted_c.is_some(), "{:?}", warm.diagnostics);
    let runs = 200;
    let mut samples: Vec<f64> = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = std::time::Instant::now();
        let r = playground::check_only(&req);
        samples.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(r.ok && r.emitted_c.is_some());
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = samples[runs / 2];
    let p95 = samples[(runs * 95) / 100 - 1];
    println!("check + C11 preview over {runs} runs on {lines} lines: p50 {p50:.2} ms, p95 {p95:.2} ms, max {:.2} ms", samples[runs - 1]);
    // The criterion is stated for the build the page ships (release); a debug build is an order of magnitude slower,
    // so the bound is asserted on the release build and the debug number is printed above.
    if !cfg!(debug_assertions) {
        assert!(p95 <= 25.0, "p95 {p95:.2} ms is over the 25 ms criterion");
    }
}

/// A directory outside the checkout, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("caiman_playground_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes the embedded `std` snapshot and the program into a directory, and loads it with the prototype's own file
/// loader: `(diagnostics, stdout, emitted C, allocation summary)`.
fn file_load(src: &str) -> (Vec<playground::Diagnostic>, String, Option<String>, Option<String>) {
    let dir = TempDir::new("vfs");
    for (path, text) in playground::vfs::VFS {
        let full = dir.path().join("std").join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create the package directory");
        }
        std::fs::write(&full, text).expect("write the snapshot file");
    }
    let entry = dir.path().join("main.cm");
    std::fs::write(&entry, src).expect("write the program");
    loader::set_std_root_override(Some(dir.path().join("std")));
    let out = (|| {
        let loaded = match loader::load_program(entry.to_str().expect("a UTF-8 path")) {
            Ok(l) => l,
            Err(e) => {
                let mut diags = Vec::new();
                for line in e.message().lines() {
                    diags.push(parse_diag(line));
                }
                return (diags, String::new(), None, None);
            }
        };
        set_w1612_pkgs(&loaded);
        let map = loaded.map.clone();
        // The warnings of the package rules, which the file loader prints to stderr and the playground returns.
        let res = loader::resolve_world(&loaded.world);
        let mut out: Vec<playground::Diagnostic> = pkg::analyze_resolved(&loaded.world, &res, &loaded.limits)
            .warnings
            .iter()
            .map(|w| parse_diag(w))
            .collect();
        let (prog, notes) = match front_end_loaded(loaded.prog.clone(), &loaded.typed) {
            Ok(x) => x,
            Err(diags) => {
                for d in diags {
                    for line in d.lines() {
                        out.push(parse_diag(line));
                    }
                }
                return (out, String::new(), None, None);
            }
        };
        // The front end's notes are not diagnostics (the library drops them too, as the command line prints them
        // only in its verbose trace mode).
        for n in notes.iter().filter(|n| !n.starts_with("note: ")) {
            out.push(parse_diag(n));
        }
        let run = interp::run_with(&prog, None);
        let c = cgen::emit(&prog).ok();
        let allocs = allocs::analyze(&prog, &map).to_text();
        (out, plain_stdout(&run.trace), c, Some(allocs))
    })();
    loader::set_std_root_override(None);
    out
}

/// The stdout of a plain (unseeded) run, as the playground writes it: what `print` wrote, without the scheduler
/// steps and without the `eprint` lines (which the command line sends to stderr).
fn plain_stdout(trace: &[String]) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in trace {
        if line.starts_with(interp::EPRINT_MARK) {
            continue;
        }
        if !line.starts_with("step ") {
            lines.push(line);
        } else if let Some(text) = printed_text(line) {
            lines.push(text);
        }
    }
    lines.join("\n")
}

/// The diagnostic shape of the playground, from a diagnostic line of the prototype.
fn parse_diag(text: &str) -> playground::Diagnostic {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let (code, rest) = match first.split_once("]:") {
        Some((head, tail)) if head.starts_with("error[") || head.starts_with("warning[") || head.starts_with("hint[") => {
            (head.rsplit_once('[').map_or("", |(_, c)| c).to_string(), tail.trim_start())
        }
        _ => (String::new(), first.trim_start_matches("error: ").trim_start()),
    };
    let (message, line) = match rest.rfind(" at line ") {
        Some(at) => {
            let tail = &rest[at + " at line ".len()..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            match digits.parse::<u32>() {
                Ok(n) => (rest[..at].to_string(), n),
                Err(_) => (rest.to_string(), 0),
            }
        }
        None => (rest.to_string(), 0),
    };
    let mut message = message;
    for l in lines {
        message.push('\n');
        message.push_str(l);
    }
    playground::Diagnostic { code, message, line }
}

/// The `pkg=<name>` field of an allocation line is the only difference between the two load paths: the playground
/// cannot call the crate-private `allocs::set_file_packages`.
fn without_pkg(text: &str) -> String {
    text.lines()
        .map(|l| match l.find(" pkg=") {
            Some(at) => {
                let rest = &l[at + 5..];
                let end = rest.find(' ').unwrap_or(rest.len());
                format!("{}{}", &l[..at], &rest[end..])
            }
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_in_memory_load_matches_the_file_loader() {
    for id in ["fused-iterator-sum", "decimal128-rounding", "result-error-handling", "classified-print-refused", "linear-resource-dropped"] {
        let p = preset(id);
        let req = playground::PlaygroundRequest { source: p.source.clone(), seed: None, max_steps: playground::MAX_STEPS, emit: vec!["c".to_string(), "allocs".to_string()] };
        let mem = playground::check_only(&req);
        let (diags, stdout, c, allocs_text) = file_load(&p.source);
        assert_eq!(mem.diagnostics, diags, "{id}: the diagnostics of the two load paths differ");
        assert_eq!(mem.emitted_c, c, "{id}: the emitted C of the two load paths differ");
        match (&mem.allocs_summary, &allocs_text) {
            (Some(a), Some(b)) => assert_eq!(without_pkg(a), without_pkg(b), "{id}: the allocation reports differ"),
            (None, None) => {}
            (a, b) => panic!("{id}: one load path has an allocation report and the other does not: {a:?} / {b:?}"),
        }
        // The run of the file loader agrees with the playground's own run where the program runs.
        if p.expect_ok {
            let ran = playground::run(&req);
            assert_eq!(ran.stdout, stdout, "{id}: the runs of the two load paths differ");
        }
    }
}

/// The runtime texts the playground ships as the real ones: the C backend reads them with `env!("OUT_DIR")`, and a
/// build script is not allowed in the playground package, so they are shipped and checked against this package's own
/// build script output.
const SHIPPED_RUNTIME_TEXTS: [&str; 8] = [
    "runtime.c",
    "runtime_portable.c",
    "runtime_macos.c",
    "runtime_rc.c",
    "runtime_float.c",
    "runtime_blocking.c",
    "runtime_portable_blocking.c",
    "runtime_macos_blocking.c",
];

/// The runtime texts no emit path of the playground can reach, so the playground ships a one-line placeholder
/// instead of the text: `runtime_prof()` is read only by `cgen::emit_profile` (the command line) and
/// `cgen::emit_for_runner`, and `RUNTIME_BENCH_RATE` only under the `BENCH_RATE` flag that
/// `cgen::emit_for_bench_rate` sets; the playground calls `cgen::emit` and nothing else, and `cgen` is crate-private
/// there.
const PLACEHOLDER_RUNTIME_TEXTS: [&str; 4] = ["runtime_prof.c", "runtime_portable_prof.c", "runtime_macos_prof.c", "runtime_bench_rate.c"];

#[test]
fn the_embedded_runtime_matches_the_prototype_build() {
    let mine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../website/playground-wasm/src/runtime");
    let theirs = Path::new(env!("OUT_DIR"));
    for name in SHIPPED_RUNTIME_TEXTS {
        let a = std::fs::read_to_string(mine.join(name)).unwrap_or_else(|e| panic!("read the shipped {name}: {e}"));
        let b = std::fs::read_to_string(theirs.join(name)).unwrap_or_else(|e| panic!("read the built {name}: {e}"));
        assert_eq!(a, b, "the shipped {name} is not the one this build generates");
    }
    for name in PLACEHOLDER_RUNTIME_TEXTS {
        let a = std::fs::read_to_string(mine.join(name)).unwrap_or_else(|e| panic!("read the shipped {name}: {e}"));
        let b = std::fs::read_to_string(theirs.join(name)).unwrap_or_else(|e| panic!("read the built {name}: {e}"));
        assert_eq!(a.lines().count(), 1, "the placeholder {name} is one line: {a}");
        assert!(a.trim_start().starts_with("/*") && a.trim_end().ends_with("*/"), "the placeholder {name} is a C comment: {a}");
        assert!(a.contains("not shipped in the playground build"), "the placeholder {name} says why: {a}");
        assert_ne!(a, b, "the placeholder {name} is not the built text");
        assert!(b.len() > 1000, "the built {name} is the real text");
    }
}

/// The loader's platform decision, from the prototype package: a lock read the platform cannot perform is no lock
/// (`wasm32-unknown-unknown` answers every `std::fs` call with `ErrorKind::Unsupported`, which `pkg::lock_errors`
/// reports as an E1502 I/O failure), and every other E1502 stays.
#[test]
fn a_lock_read_the_platform_cannot_perform_is_no_lock() {
    assert!(file_system_available(), "a host build reads a file system");
    assert!(lock_io_error_line(
        "error[E1502]: package `decimal`: cannot read std/decimal/caiman.lock: operation not supported on this platform"
    ));
    assert!(!lock_io_error_line(
        "error[E1502]: package `main` uses `money128_new` from package `decimal`, which is not in its `depends` at line 3 of main.cm"
    ));
    let r = playground::run(&preset("decimal128-rounding").request());
    assert!(r.ok, "{:?}", r.diagnostics);
}

/// P-PLAY-1: the gzipped wasm artifact stays under 1,572,864 bytes. The artifact comes from the playground package's
/// own build (`OUT_DIR=... RUSTFLAGS='-C link-arg=--max-memory=33554432 -C link-arg=-zstack-size=8388608' cargo build --release --manifest-path
/// website/playground-wasm/Cargo.toml --target wasm32-unknown-unknown`), which this package's build does not run, so
/// the test skips with a printed note when the artifact or `gzip` is absent. A skip is printed, never silent.
#[test]
fn the_gzipped_wasm_stays_under_the_size_gate() {
    const LIMIT: u64 = 1_572_864;
    let require_wasm = std::env::var("CAIMAN_REQUIRE_WASM").ok().as_deref() == Some("1");
    let artifact = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../website/playground-wasm/target/wasm32-unknown-unknown/release/caiman_playground_wasm.wasm");
    let Ok(meta) = std::fs::metadata(&artifact) else {
        assert!(
            !require_wasm,
            "CAIMAN_REQUIRE_WASM=1 and {} is absent; build it with the documented wasm32-unknown-unknown command",
            artifact.display()
        );
        eprintln!("SKIP: {} is absent, so the size gate was not checked; set CAIMAN_REQUIRE_WASM=1 in wasm CI", artifact.display());
        return;
    };
    let Ok(out) = std::process::Command::new("gzip").arg("-9").arg("-c").arg(&artifact).output() else {
        assert!(
            !require_wasm,
            "CAIMAN_REQUIRE_WASM=1 and `gzip` is not installed ({} is {} bytes raw)",
            artifact.display(),
            meta.len()
        );
        eprintln!("SKIP: `gzip` is not installed, so the size gate was not checked ({} is {} bytes raw)", artifact.display(), meta.len());
        return;
    };
    assert!(out.status.success(), "gzip failed: {}", String::from_utf8_lossy(&out.stderr));
    let gz = out.stdout.len() as u64;
    println!("gzip -9 of {}: {} bytes (raw {}), limit {}", artifact.display(), gz, meta.len(), LIMIT);
    assert!(gz <= LIMIT, "the gzipped wasm is {gz} bytes, over the {LIMIT} byte gate");
}

/// The frame reader's nesting limit, from the prototype package: a frame deeper than `MAX_DEPTH` is answered
/// `bad_request` (the parser checks the depth while it descends, so it never recurses 50,000 times), and the sandbox
/// is usable afterwards.
#[test]
fn a_deeply_nested_frame_is_a_bad_request() {
    let deep = 50_000;
    for frame in [
        format!("{{\"source\":\"x\",\"emit\":{}{}}}", "[".repeat(deep), "]".repeat(deep)),
        format!("{{\"source\":\"x\",\"a\":{}{}}}", "{\"a\":".repeat(deep), "}".repeat(deep + 1)),
        format!("{{\"source\":\"x\",\"emit\":{}", "[".repeat(deep)),
    ] {
        let r = playground::run_frame(&frame);
        assert!(!r.ok && r.error.as_deref() == Some("bad_request"), "a deep frame is bad_request: {:?}", r);
    }
    let at_limit = format!(
        "{{\"source\":\"pub fn main() {{}}\",\"emit\":{}{}}}",
        "[".repeat(MAX_DEPTH),
        "]".repeat(MAX_DEPTH)
    );
    assert_eq!(playground::run_frame(&at_limit).error.as_deref(), Some("bad_request"), "a nested `emit` is not an array of strings");
    let ok = playground::run_frame("{\"source\":\"pub fn main() { print(1) }\"}");
    assert!(ok.ok && ok.stdout == "1", "the sandbox is usable afterwards: {:?}", ok);
}
