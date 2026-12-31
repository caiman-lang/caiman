//! B-2386 (`std/apm/`): nanosecond CLOCK_MONOTONIC & CPU-time spans, `runtime_stat(0..6)` alloc/byte/leak deltas,
//! W3C `traceparent`, OTLP-JSON line export, compact binary export/import, and sub-microsecond `std/obs.cm` histograms.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the repository root")
        .to_path_buf()
}

fn run(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    #[cfg(target_os = "macos")]
    if Path::new("/opt/homebrew/opt/llvm/bin/clang").exists() {
        let mac_bin = repo().join("tools/macos/bin");
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = std::ffi::OsString::from(mac_bin.as_os_str());
        joined.push(":");
        joined.push(cur);
        cmd.env("PATH", joined);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "sanitized run reports `{marker}`\n{}",
            report(out)
        );
    }
}

fn passed_count(summary: &str) -> usize {
    let head = summary.split(" passed;").next().expect("summary line");
    head.rsplit(' ')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no pass count in: {summary}"))
}

#[test]
fn t1_compile_fail_classified_cannot_enter_span_sink_or_tags() {
    let out = run(
        &["test", "--kind", "compile_fail", "tests/apm_pkg/compile"],
        &[],
        scaled(120),
    );
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let summary = so
        .lines()
        .find(|l| l.starts_with("test result:"))
        .unwrap_or_else(|| panic!("no summary\n{}", report(&out)));
    assert!(summary.starts_with("test result: ok."), "{}", report(&out));
    assert!(passed_count(summary) >= 4, "{}", report(&out));
    assert!(summary.contains("0 failed; 0 todo; 0 errors"), "{}", report(&out));

    // Also pin direct compiler diagnostics for E0406 and E1401.
    let e0406 = run(
        &["tests/apm_pkg/compile/classified_span_sink_e0406.cm"],
        &[],
        scaled(60),
    );
    assert!(!e0406.status.success(), "{}", report(&e0406));
    assert!(text(&e0406.stderr).contains("E0406"), "{}", report(&e0406));

    let e1401_tag = run(
        &["tests/apm_pkg/compile/classified_span_tag_e1401.cm"],
        &[],
        scaled(60),
    );
    assert!(!e1401_tag.status.success(), "{}", report(&e1401_tag));
    assert!(text(&e1401_tag.stderr).contains("E1401"), "{}", report(&e1401_tag));

    let e1401_name = run(
        &["tests/apm_pkg/compile/classified_span_name_e1401.cm"],
        &[],
        scaled(60),
    );
    assert!(!e1401_name.status.success(), "{}", report(&e1401_name));
    assert!(text(&e1401_name.stderr).contains("E1401"), "{}", report(&e1401_name));
}

#[test]
fn t2_c_engine_span_detects_live_alloc_and_bytes_new_deltas() {
    for env in [
        &[][..],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")][..],
    ] {
        let out = run(
            &["--run-c", "tests/apm_pkg/app/live_alloc.cm"],
            env,
            scaled(240),
        );
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        let so = text(&out.stdout);
        assert!(so.contains("LIVE_ALLOC_OK"), "{}", report(&out));
        no_findings(&out);
    }
}

#[test]
fn t3_nested_parent_child_spans_and_w3c_traceparent_roundtrip() {
    // Runs cleanly on interpreter stand-in and on C (plain + ASan/UBSan/LSan).
    for (args, env) in [
        (&["tests/apm_pkg/app/nested_traceparent.cm"][..], &[][..]),
        (&["--run-c", "tests/apm_pkg/app/nested_traceparent.cm"][..], &[][..]),
        (
            &["--run-c", "tests/apm_pkg/app/nested_traceparent.cm"][..],
            &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")][..],
        ),
    ] {
        let out = run(args, env, scaled(240));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        assert_eq!(
            text(&out.stdout).trim(),
            "NESTED_TRACEPARENT_OK",
            "{}",
            report(&out)
        );
        no_findings(&out);
    }
}

#[test]
fn t4_otlp_json_binary_roundtrip_and_obs_ns_histogram() {
    let mut json_outputs = Vec::new();
    for (args, env) in [
        (&["tests/apm_pkg/app/export_obs.cm"][..], &[][..]),
        (&["--run-c", "tests/apm_pkg/app/export_obs.cm"][..], &[][..]),
        (
            &["--run-c", "tests/apm_pkg/app/export_obs.cm"][..],
            &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")][..],
        ),
    ] {
        let out = run(args, env, scaled(240));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        no_findings(&out);
        let so = text(&out.stdout);
        let mut lines = so.lines();
        let json_line = lines.next().expect("OTLP JSON line");
        let py = Command::new("python3")
            .arg("-c")
            .arg(
                "import json, sys; d = json.loads(sys.argv[1]); \
                 spans = d['resourceSpans'][0]['scopeSpans'][0]['spans']; \
                 assert len(spans) == 2; \
                 assert len(spans[0]['traceId']) == 32; \
                 assert len(spans[0]['spanId']) == 16; \
                 assert spans[1]['parentSpanId'] == spans[0]['spanId']; \
                 assert any(a['key'] == 'rpc.method' and a['value']['stringValue'] == '/pkg.Svc/Call' for a in spans[0]['attributes']); \
                 assert any(a['key'] == 'apm.duration_ns' for a in spans[0]['attributes']); \
                 assert any(a['key'] == 'apm.live_delta' and a['value']['intValue'] == '0' for a in spans[0]['attributes']); \
                 assert any(a['key'] == 'apm.allocs_delta' and a['value']['intValue'] == '0' for a in spans[1]['attributes']); \
                 assert any(a['key'] == 'apm.live_delta' and a['value']['intValue'] == '0' for a in spans[1]['attributes']);",
            )
            .arg(json_line)
            .output()
            .expect("python3 json check");
        assert!(py.status.success(), "{}\njson={json_line}", report(&py));
        assert!(
            so.contains("# TYPE apm_span_duration_ns histogram")
                && so.contains("apm_span_duration_ns_bucket{le=\"100\"}")
                && so.contains("apm_span_duration_ns_count 2"),
            "{}",
            report(&out)
        );
        json_outputs.push(json_line.to_string());
    }
    // Verify deterministic structural equality (traceId, spanId, parentSpanId, names, alloc deltas) across plain C and sanitized C.
    let py_cmp = Command::new("python3")
        .arg("-c")
        .arg(
            "import json, sys; \
             a = json.loads(sys.argv[1])['resourceSpans'][0]['scopeSpans'][0]['spans']; \
             b = json.loads(sys.argv[2])['resourceSpans'][0]['scopeSpans'][0]['spans']; \
             assert [(s['traceId'], s['spanId'], s.get('parentSpanId'), s['name']) for s in a] == [(s['traceId'], s['spanId'], s.get('parentSpanId'), s['name']) for s in b]",
        )
        .arg(&json_outputs[1])
        .arg(&json_outputs[2])
        .output()
        .expect("python3 structural compare");
    assert!(py_cmp.status.success(), "{}", report(&py_cmp));
}

#[test]
fn t5_zero_steady_state_heap_allocations_on_hot_path() {
    for env in [
        &[][..],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")][..],
    ] {
        let out = run(&["--run-c", "tests/apm_pkg/app/zero_alloc.cm"], env, scaled(240));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        let so = text(&out.stdout);
        assert!(
            so.contains("steady_allocs_delta 0")
                && so.contains("steady_bytes_new_delta 0")
                && so.contains("ZERO_ALLOC_OK"),
            "{}",
            report(&out)
        );
        no_findings(&out);
    }
}

#[test]
fn t6_std_apm_unit_tests_and_manifest_contract() {
    let manifest = std::fs::read_to_string(repo().join("std/apm/caiman.toml")).expect("caiman.toml");
    assert!(manifest.contains("package = \"apm\""));
    assert!(manifest.contains("header = \"time.h\""));
    assert!(manifest.contains("c_sources = [\"cm_apm_clock.c\"]"));
    assert!(!manifest.contains("link"), "std/apm/caiman.toml must omit `link`");

    let apm_src = std::fs::read_to_string(repo().join("std/apm/apm.cm")).expect("apm.cm");
    assert!(!apm_src.contains("// core:"), "std/apm/apm.cm must omit `// core:` comments");

    // Unit tests on C engine (JSON), C engine sanitized with LSan, and interpreter stand-ins.
    let c_json = run(
        &["test", "--engine", "c", "--json", "../std/apm/apm.cm"],
        &[],
        scaled(300),
    );
    assert_eq!(c_json.status.code(), Some(0), "{}", report(&c_json));
    assert!(text(&c_json.stdout).contains("\"verdict\":\"pass\""), "{}", report(&c_json));
    assert!(!text(&c_json.stdout).contains("\"verdict\":\"fail\""), "{}", report(&c_json));

    let c_san = run(
        &["test", "--engine", "c", "--sanitize", "../std/apm/apm.cm"],
        &[("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(c_san.status.code(), Some(0), "{}", report(&c_san));
    assert!(
        text(&c_san.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&c_san)
    );
    no_findings(&c_san);

    let interp = run(
        &["test", "--engine", "interp", "../std/apm/apm.cm"],
        &[],
        scaled(300),
    );
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert!(
        text(&interp.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&interp)
    );

    // Foreign audit lists the 3 clock functions with stand-in=yes.
    let audit = run(&["--foreign-audit", "../std/apm/apm.cm"], &[], scaled(60));
    assert_eq!(audit.status.code(), Some(0), "{}", report(&audit));
    let audit_s = text(&audit.stdout);
    let decls: Vec<&str> = audit_s
        .lines()
        .filter(|l| l.contains(" lib=ApmClock "))
        .collect();
    assert_eq!(decls.len(), 3, "{}", report(&audit));
    for d in &decls {
        assert!(d.contains("stand-in=yes"), "{d}");
    }

    // C shim compiles cleanly with -Wall -Wextra -Werror -fsanitize=address,undefined.
    let dir = repo().join("scratch").join("apm_pkg_shim_check");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let obj = dir.join("cm_apm_clock.o");
    let cc = Command::new("cc")
        .args([
            "-Wall",
            "-Wextra",
            "-Werror",
            "-O1",
            "-g",
            "-fsanitize=address,undefined",
            "-c",
        ])
        .arg(repo().join("std/apm/cm_apm_clock.c"))
        .arg("-o")
        .arg(&obj)
        .output()
        .expect("cc");
    assert!(cc.status.success(), "{}", report(&cc));
}
