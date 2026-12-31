//! B-2478..B-2481 (`std/workflow/`): pure FIPS 180-4 SHA-256, compile-time effect honesty (`E0301`),
//! idempotence (`E0408`), opaque boundaries (`E0706`), classified PII isolation (`E0406`),
//! exhaustive match (`E1407`), WFJ1 52-byte journal & CMSNAP01 `0600` snapshots, schema `v1->v2->v3`
//! rolling upcast, and 30-day `--test-clock` hierarchical timer wheel simulation.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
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
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn parse_live(out: &Output, label: &str) -> u64 {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    line.split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"))
}

fn assert_live_six(out: &Output, label: &str) {
    let live = parse_live(out, label);
    assert_eq!(live, 6, "{label}: leaked user blocks beyond 6 init blocks\n{}", report(out));
}

fn run_bin(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let root = repo_root();
    let std_root = root.join("std");
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(&root)
        .env("CAIMAN_STD_ROOT", &std_root);
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_c_binary(
    src: &Path,
    dir: &Path,
    tag: &str,
    cflags: &str,
    emit_env: &[(&str, &str)],
) -> PathBuf {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit = run_bin(
        &["--emit-c", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()],
        emit_env,
        scaled(120),
    );
    assert!(emit.status.success(), "{tag}: --emit-c failed\n{}", report(&emit));

    let mut cc = Command::new("gcc");
    cc.args(cflags.split_whitespace())
        .args(["-Wall", "-Werror", "-Wno-array-bounds", "-Wno-unused-variable", "-o"])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), &format!("gcc {tag}")).unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{tag}: gcc failed\n{}", report(&cc_out));
    bin_path
}

fn run_c_binary(bin_path: &Path, tag: &str, extra_env: &[(&str, &str)]) -> (Output, Duration) {
    let mut run = Command::new(bin_path);
    run.current_dir(repo_root()).env("CAIMAN_STATS", "1");
    for (k, v) in extra_env {
        run.env(k, v);
    }
    let t0 = Instant::now();
    let out = output_within(&mut run, scaled(180), &format!("run {tag}")).unwrap_or_else(|e| panic!("{e}"));
    (out, t0.elapsed())
}

fn facts_lines(out: &Output) -> Vec<String> {
    text(&out.stdout)
        .lines()
        .filter_map(|l| {
            let clean = match l.split("prints: ").nth(1) {
                Some(v) => v,
                None => l,
            };
            clean.strip_prefix("WF ").map(str::to_string)
        })
        .collect()
}

#[test]
fn t1_manifest_lint_and_core_doc_hygiene() {
    let root = repo_root();
    let manifest = fs::read_to_string(root.join("std/workflow/caiman.toml")).expect("caiman.toml");
    for expected in [
        "package = \"workflow\"",
        "layer = 4",
        "exposes = [\"*\"]",
        "opaque = [\"IdempotencyKey\", \"IdempotentWitness\", \"WfJournalHandle\"]",
        "max_exposed = 320",
        "max_fn_lines = 60",
        "max_nesting = 4",
        "max_params = 6",
        "max_file_lines = 500",
    ] {
        assert!(manifest.contains(expected), "missing `{expected}` in std/workflow/caiman.toml");
    }

    let modules = ["sha256_pure.cm", "core.cm", "journal.cm", "schema.cm", "timer_wheel.cm"];
    for f in modules {
        let content = fs::read_to_string(root.join("std/workflow").join(f)).expect(f);
        let lines: Vec<&str> = content.lines().collect();
        assert!(lines.len() <= 450, "std/workflow/{f} has {} lines (ceiling 450)", lines.len());
        assert!(!content.contains("test_clock_advance"), "std/workflow/{f} must omit test_clock_advance");
        let host_prefix = concat!("/", "home/");
        assert!(!content.contains(host_prefix), "std/workflow/{f} must omit host paths");
        if f == "timer_wheel.cm" {
            assert!(!content.contains("net_deadline"), "timer_wheel.cm must omit net_deadline");
        }
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            assert!(
                !trimmed.starts_with("// core:"),
                "std/workflow/{f}:{} uses two-slash `// core:` instead of `/// core:`",
                idx + 1
            );
            if trimmed.starts_with("pub fn ") || trimmed.starts_with("idempotent pub fn ") {
                let prev = if idx > 0 { lines[idx - 1].trim_start() } else { "" };
                assert!(
                    prev.starts_with("/// core: id=std.workflow."),
                    "std/workflow/{f}:{} missing `/// core:` doc comment above `{trimmed}`",
                    idx + 1
                );
            }
        }
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/workflow/sha256_pure.cm",
            "std/workflow/core.cm",
            "std/workflow/journal.cm",
            "std/workflow/schema.cm",
            "std/workflow/timer_wheel.cm",
        ],
        &[],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
    let out_s = text(&lint.stdout);
    let wf_section = out_s
        .split("package workflow:")
        .nth(1)
        .unwrap_or_else(|| panic!("missing workflow lint section\n{out_s}"));
    for rule in ["too_long", "too_deep", "too_many_params", "too_complex", "file_too_long"] {
        assert!(
            wf_section.lines().any(|l| l.contains(rule) && l.contains("0 over the limit")),
            "workflow lint rule `{rule}` exceeded\n{wf_section}"
        );
    }
}

#[test]
fn t2_dual_engine_sanitized_units_pass_zero_leak() {
    for (rel, floor_units) in [
        ("std/workflow/sha256_pure.cm", 2usize),
        ("std/workflow/core.cm", 2usize),
        ("std/workflow/journal.cm", 3usize),
        ("std/workflow/schema.cm", 2usize),
        ("std/workflow/timer_wheel.cm", 2usize),
    ] {
        let out = run_bin(
            &["test", "--engine", "both", "--sanitize", "--json", rel],
            &[("CAIMAN_LINT", "deny"), ("ASAN_OPTIONS", "detect_leaks=1")],
            scaled(300),
        );
        no_findings(&out);
        assert!(out.status.success(), "{rel}: sanitized test failed\n{}", report(&out));
        let stdout = text(&out.stdout);
        let mut interp_pass = 0usize;
        let mut c_pass = 0usize;
        for line in stdout.lines().filter(|l| l.starts_with('{')) {
            assert!(
                line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
                "{rel}: unit failed or engines disagreed:\n{line}"
            );
            if line.contains("\"engine\":\"interp\"") {
                interp_pass += 1;
            } else if line.contains("\"engine\":\"c\"") {
                assert!(line.contains("\"live\":0"), "{rel}: C unit leaked:\n{line}");
                c_pass += 1;
            }
        }
        assert!(
            interp_pass >= floor_units && c_pass >= floor_units && interp_pass == c_pass,
            "{rel}: expected >= {floor_units} passing units, got interp={interp_pass} c={c_pass}"
        );
    }
}

#[test]
fn t3_compile_fail_effect_honesty_all_six_effects_e0301() {
    let dir = private_dir(&repo_root().join("scratch/workflow_pkg"), "effects");
    let cases = [
        ("clock_wall", "let _ = wall_clock_ms();"),
        ("rand_draw", "let _ = _wf_rand_src();"),
        ("net_connect", "discard tcp_connect(\"127.0.0.1\", 5432);"),
        ("disk_open", "discard file_open(\"scratch/workflow_pkg/never_created.dat\");"),
        ("spawn_bg", "let h = spawn _wf_bg(); let _ = h.join();"),
        ("suspend_yield", "yield();"),
    ];
    for (tag, bad_stmt) in cases {
        let src = format!(
            "import std.workflow.core;\n\
             fn _wf_bg(): Int {{ 1 }}\n\
             pub fn _wf_rand_src(): Int with Rand {{ 42 }}\n\
             pub fn decide_step(state: borrow WfState, ev: WfEvent): WfDecision {{\n\
                 {bad_stmt}\n\
                 let _ = state;\n\
                 let _ = ev;\n\
                 WfDecision::FailPermanent(WfErr::MalformedEvent)\n\
             }}\n\
             pub fn main() {{}}\n"
        );
        let p = dir.join(format!("e0301_{tag}.cm"));
        fs::write(&p, src).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], scaled(60));
        assert!(!out.status.success(), "{tag}: expected E0301 rejection\n{}", report(&out));
        assert!(text(&out.stderr).contains("E0301"), "{tag}: expected E0301\n{}", report(&out));
    }
}

#[test]
fn t4_compile_fail_idempotent_opaque_classified_exhaustive() {
    let dir = private_dir(&repo_root().join("scratch/workflow_pkg"), "guards");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"wf_guard_probe\"\nlayer = 5\ndepends = [\"std\", \"workflow\"]\n",
    )
    .unwrap();

    // E0408: idempotent fn calling wall_clock_ms or spawn
    let idem_cases = [
        (
            "idem_clock",
            "import std.workflow.core;\nidempotent pub fn bad_idem(): Int with Clock { wall_clock_ms() }\npub fn main() {}\n",
        ),
        (
            "idem_spawn",
            "import std.workflow.core;\nfn _bg(): Int { 1 }\nidempotent pub fn bad_idem(): Int with Spawn, Suspend { let h = spawn _bg(); h.join() }\npub fn main() {}\n",
        ),
    ];
    for (tag, body) in idem_cases {
        let p = dir.join(format!("{tag}.cm"));
        fs::write(&p, body).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], scaled(60));
        assert!(!out.status.success(), "{tag}: expected E0408");
        assert!(text(&out.stderr).contains("E0408"), "{tag}: {}", report(&out));
    }

    // E0706: forging or inspecting opaque IdempotencyKey, IdempotentWitness, WfJournalHandle outside std/workflow
    let opaque_cases = [
        (
            "forge_key",
            "import std.workflow.core;\npub fn main() { let k = IdempotencyKey { digest: bytes_new(32) }; let _ = k; }\n",
        ),
        (
            "read_key",
            "import std.workflow.core;\npub fn main() { match wf_derive_idem_key(wf_id_make(1, 2), 1) { Ok(k) => { print(bytes_len(k.digest)); }, Err(_) => {} } }\n",
        ),
        (
            "forge_witness",
            "import std.workflow.core;\npub fn main() { let w = IdempotentWitness { step_seq: 1 }; print(w.step_seq); }\n",
        ),
        (
            "read_witness",
            "import std.workflow.core;\npub fn main() { match wf_derive_idem_key(wf_id_make(1, 2), 1) { Ok(k) => { let w = wf_mint_witness(k, 1); print(w.step_seq); }, Err(_) => {} } }\n",
        ),
        (
            "forge_journal",
            "import std.workflow.journal;\npub fn main() { let j = WfJournalHandle { slot_id: 1, lease_epoch: 1, base_seq: 0, stream: bytes_new(0) }; let _ = j; }\n",
        ),
        (
            "read_journal",
            "import std.workflow.journal;\npub fn main() { let j = wf_journal_new(1, 2); print(j.slot_id); }\n",
        ),
    ];
    for (tag, body) in opaque_cases {
        let p = dir.join(format!("{tag}.cm"));
        fs::write(&p, body).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], scaled(60));
        assert!(!out.status.success(), "{tag}: expected E0706");
        assert!(text(&out.stderr).contains("E0706"), "{tag}: {}", report(&out));
    }

    // E0406: Classified[Str] workflow PII passed to print or log
    for (tag, sink) in [("pii_print", "print(st.pii_tag);"), ("pii_log", "log(st.pii_tag);")] {
        let src = format!(
            "import std.workflow.core;\n\
             pub fn main() {{\n\
                 let st = wf_state_new(1, 1, wf_id_make(1, 2), classify(\"secret@buyer.io\"));\n\
                 {sink}\n\
             }}\n"
        );
        let p = dir.join(format!("{tag}.cm"));
        fs::write(&p, src).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], scaled(60));
        assert!(!out.status.success(), "{tag}: expected E0406");
        assert!(text(&out.stderr).contains("E0406"), "{tag}: {}", report(&out));
    }

    // E1407: non-exhaustive match over WfDecision
    let non_exh = dir.join("non_exhaustive.cm");
    fs::write(
        &non_exh,
        "import std.workflow.core;\n\
         pub fn main() {\n\
             let st = wf_state_new(1, 1, wf_id_make(1, 2), classify(\"u@e.io\"));\n\
             let d = decide_step(st, WfEvent::Started(10, bytes_new(0)));\n\
             match d {\n\
                 WfDecision::RunActivity(_) => print(1),\n\
                 WfDecision::ArmTimer(_) => print(2),\n\
                 WfDecision::SpawnChild(_) => print(3),\n\
                 WfDecision::AwaitSignal(_) => print(4),\n\
                 WfDecision::Compensate(_) => print(5),\n\
                 WfDecision::Complete(_) => print(6),\n\
             }\n\
         }\n",
    )
    .unwrap();
    let out_ne = run_bin(&[non_exh.to_str().unwrap()], &[], scaled(60));
    assert!(!out_ne.status.success(), "expected E1407 for non-exhaustive match");
    assert!(text(&out_ne.stderr).contains("E1407"), "{}", report(&out_ne));
}

#[test]
fn t5_wfj1_and_cmsnap01_boundaries_0600_and_live_six() {
    let dir = private_dir(&repo_root().join("scratch/workflow_pkg"), "journal_snap");
    let snap_file = dir.join("wf_slot0.snap");
    let rel_dir = dir
        .strip_prefix(repo_root())
        .expect("relative snap dir")
        .to_str()
        .unwrap()
        .replace('\\', "/");
    let rel_snap = snap_file
        .strip_prefix(repo_root())
        .expect("relative snap path")
        .to_str()
        .unwrap()
        .replace('\\', "/");

    let prog = format!(
        r#"import std.workflow.core;
import std.workflow.journal;

fn _copy_buf(src: borrow Bytes): Bytes {{
    let n = bytes_len(src);
    var out = bytes_with_cap(n);
    if n > 0 {{ bytes_push_copy(out, src, 0, n); }}
    out
}}

pub fn main() with Disk {{
    discard dir_create("scratch");
    discard dir_create("scratch/workflow_pkg");
    discard dir_create("{rel_dir}");
    let wfid = wf_id_make(101, 202);
    // 0 B, 1 B, 1 MiB exact boundary, and 1 MiB + 1 refusal
    let r0 = Wfj1Record {{ record_kind: WFJ_START, schema_ver: 1, flags: 0, workflow_id: wf_id_make(101, 202), seq_no: 1, logical_ts_ms: 0, payload: bytes_new(0) }};
    let r1 = Wfj1Record {{ record_kind: WFJ_ACTIVITY_SCHEDULED, schema_ver: 1, flags: 0, workflow_id: wf_id_make(101, 202), seq_no: 2, logical_ts_ms: 5, payload: bytes_from_str("a") }};
    var big = bytes_new(WFJ1_MAX_PAYLOAD);
    bytes_put_be(big, 0, 1, 77);
    bytes_put_be(big, WFJ1_MAX_PAYLOAD - 1, 1, 88);
    let r_1m = Wfj1Record {{ record_kind: WFJ_ACTIVITY_COMPLETED, schema_ver: 1, flags: 0, workflow_id: wf_id_make(101, 202), seq_no: 3, logical_ts_ms: 9, payload: big }};
    let r_over = Wfj1Record {{ record_kind: WFJ_COMPLETED, schema_ver: 1, flags: 0, workflow_id: wf_id_make(101, 202), seq_no: 4, logical_ts_ms: 10, payload: bytes_new(WFJ1_MAX_PAYLOAD + 1) }};

    var stream = bytes_with_cap(WFJ1_MAX_PAYLOAD + 512);
    let ok0 = wfj1_encode_into(stream, r0) is Ok(_);
    let ok1 = (wfj1_encode_into(stream, r1) is Ok(_)) && bytes_eq_str(slice(stream, 0, 4), "WFJ1");
    let ok_1m = wfj1_encode_into(stream, r_1m) is Ok(_);
    let ref_over = wfj1_encode(r_over) is Err(MalformedEvent);
    let tail_seq = match wfj1_verify_tail(stream, wfid, 0) {{ Ok(s) => s, Err(_) => -1 }};

    // Corruptions: truncated, bad CRC, bad magic, seq 0, duplicate seq, gap
    let enc1 = match wfj1_encode(r1) {{ Ok(b) => b, Err(_) => bytes_new(0) }};
    let trunc_err = wfj1_decode_at(slice(enc1, 0, 51), 0) is Err(Corrupt);
    var bad_crc = _copy_buf(enc1);
    bytes_put_be(bad_crc, 52, 1, widen(bytes_get(bad_crc, 52)) ^ 1);
    let crc_err = wfj1_decode_at(bad_crc, 0) is Err(Corrupt);
    var bad_mag = _copy_buf(enc1);
    bytes_put_be(bad_mag, 0, 4, 999);
    let mag_err = wfj1_decode_at(bad_mag, 0) is Err(Corrupt);
    let seq0_err = wfj1_encode(Wfj1Record {{ record_kind: WFJ_START, schema_ver: 1, flags: 0, workflow_id: wf_id_make(101, 202), seq_no: 0, logical_ts_ms: 0, payload: bytes_new(0) }}) is Err(MalformedEvent);

    var dup_stream = bytes_with_cap(128);
    discard wfj1_encode_into(dup_stream, r0);
    discard wfj1_encode_into(dup_stream, r0);
    let dup_err = wfj1_verify_tail(dup_stream, wfid, 0) is Err(MalformedEvent);
    let gap_err = wfj1_verify_tail(enc1, wfid, 0) is Err(MalformedEvent);

    // CMSNAP01 write_0600 + read_0600 + bounds tampering check
    let kind_id = 77;
    let meta = WfSnapMeta {{
        gen: 4, partition: 2, resume_seq: 3, input_chk: widen(crc32c(wfid, 0, 16)),
        cfg_digest: wf_kind_cfg_digest(kind_id), rule_digest: 11, nrec: 1,
        schema_ver: 1, flags: 0, wal_resume_offset: 900,
    }};
    let frame = match wf_snap_encode(meta, bytes_from_str("state1"), bytes_from_str("comp1"), bytes_from_str("tm1"), bytes_from_str("dedup1"), bytes_from_str("ch1")) {{
        Ok(f) => f,
        Err(_) => bytes_new(0),
    }};
    let wr_ok = wf_snap_write_0600("{rel_snap}", frame) is Ok(_);
    let rd_ok = match wf_snap_read_0600("{rel_snap}", kind_id) {{
        Ok(p) => p.meta.gen == 4 && p.meta.resume_seq == 3 && bytes_eq_str(p.wf_state_bytes, "state1") && bytes_eq_str(p.child_bytes, "ch1"),
        Err(_) => false,
    }};
    // Tamper state_len field in CMSNAP01 header ([80..88)) to exceed buffer bounds
    var bad_snap = _copy_buf(frame);
    bytes_put_be(bad_snap, 80, 8, 999999);
    let snap_bounds_err = wf_snap_decode(bad_snap, kind_id) is Err(Corrupt);

    print("WF", ok0, ok1, ok_1m, ref_over, tail_seq, trunc_err, crc_err, mag_err, seq0_err, dup_err, gap_err, wr_ok, rd_ok, snap_bounds_err);
}}
"#
    );
    let src = dir.join("wfj1_snap.cm");
    fs::write(&src, prog).unwrap();

    let interp = run_bin(&[src.to_str().unwrap()], &[], scaled(120));
    assert!(interp.status.success(), "interp failed\n{}", report(&interp));

    let bin_o2 = compile_c_binary(&src, &dir, "wfj1_snap_o2", O2_FLAGS, &[]);
    let (out_o2, _) = run_c_binary(&bin_o2, "wfj1_snap_o2", &[]);
    assert!(out_o2.status.success(), "C -O2 failed\n{}", report(&out_o2));
    assert_live_six(&out_o2, "wfj1_snap_o2");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&snap_file).expect("snap metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "CMSNAP01 file mode must be 0600, got {:o}", mode);
    }

    let bin_san = compile_c_binary(&src, &dir, "wfj1_snap_san", SAN_FLAGS, &[]);
    let (out_san, _) = run_c_binary(&bin_san, "wfj1_snap_san", &[("ASAN_OPTIONS", "detect_leaks=1")]);
    no_findings(&out_san);
    assert!(out_san.status.success(), "sanitized C failed\n{}", report(&out_san));
    assert_live_six(&out_san, "wfj1_snap_san");

    let want = vec!["true true true true 3 true true true true true true true true true".to_string()];
    assert_eq!(facts_lines(&interp), want, "interp mismatch\n{}", report(&interp));
    assert_eq!(facts_lines(&out_o2), want, "C -O2 mismatch\n{}", report(&out_o2));
    assert_eq!(facts_lines(&out_san), want, "sanitized C mismatch\n{}", report(&out_san));
}

#[test]
fn t6_schema_v1_v2_v3_rolling_upgrade_and_gap_fail_closed() {
    let dir = private_dir(&repo_root().join("scratch/workflow_pkg"), "schema");
    let prog = r#"import std.workflow.core;
import std.workflow.journal;
import std.workflow.schema;

pub fn main() {
    let wfid = wf_id_make(501, 502);
    let kind_id = 33;
    let v1_bytes = encode_state_v1(StateV1 { order_id: 9001, amount_cents: 12500 });
    let meta = WfSnapMeta {
        gen: 2, partition: 1, resume_seq: 10, input_chk: widen(crc32c(wfid, 0, 16)),
        cfg_digest: wf_kind_cfg_digest(kind_id), rule_digest: 3, nrec: 0,
        schema_ver: 1, flags: 0, wal_resume_offset: 100,
    };
    let snap = match wf_snap_encode(meta, v1_bytes, bytes_new(0), bytes_new(0), bytes_new(0), bytes_new(0)) {
        Ok(f) => f,
        Err(_) => bytes_new(0),
    };
    var tail = bytes_with_cap(512);
    discard wfj1_encode_into(tail, Wfj1Record {
        record_kind: WFJ_ACTIVITY_COMPLETED, schema_ver: 1, flags: 0,
        workflow_id: wf_id_make(501, 502), seq_no: 11, logical_ts_ms: 1000,
        payload: encode_state_v1(StateV1 { order_id: 9001, amount_cents: 15000 }),
    });
    discard wfj1_encode_into(tail, Wfj1Record {
        record_kind: WFJ_ACTIVITY_COMPLETED, schema_ver: 2, flags: 0,
        workflow_id: wf_id_make(501, 502), seq_no: 12, logical_ts_ms: 2000,
        payload: encode_state_v2(StateV2 { order_id: 9001, currency_code: 978, amount_cents: 19900 }),
    });

    let ok_v2 = match decode_versioned_state(v1_bytes, 1, 2) {
        Ok(b2) => match decode_state_v2(b2) { Ok(s) => s.order_id == 9001 && s.currency_code == 840 && s.amount_cents == 12500, Err(_) => false },
        Err(_) => false,
    };
    let ok_v3 = match wf_upcast_snapshot_and_tail(snap, tail, wfid, kind_id, 3) {
        Ok(b3) => match decode_state_v3(b3) { Ok(s) => s.order_id == 9001 && s.currency_code == 978 && s.amount_cents == 19900 && s.compliance_tier == 1, Err(_) => false },
        Err(_) => false,
    };
    let gap_v4 = wf_upcast_snapshot_and_tail(snap, tail, wfid, kind_id, 4) is Err(SchemaGap);
    let wrong_kind = wf_upcast_snapshot_and_tail(snap, tail, wfid, 99, 3) is Err(Corrupt);
    let future_ver = decode_versioned_state(v1_bytes, 5, 3) is Err(SchemaGap);
    let bad_len = decode_versioned_state(bytes_new(5), 1, 3) is Err(MalformedEvent);
    print("WF", ok_v2, ok_v3, gap_v4, wrong_kind, future_ver, bad_len);
}
"#;
    let src = dir.join("schema_upgrade.cm");
    fs::write(&src, prog).unwrap();

    let interp = run_bin(&[src.to_str().unwrap()], &[], scaled(120));
    assert!(interp.status.success(), "interp failed\n{}", report(&interp));

    let bin_o2 = compile_c_binary(&src, &dir, "schema_o2", O2_FLAGS, &[]);
    let (out_o2, _) = run_c_binary(&bin_o2, "schema_o2", &[]);
    assert!(out_o2.status.success(), "C -O2 failed\n{}", report(&out_o2));
    assert_live_six(&out_o2, "schema_o2");

    let bin_san = compile_c_binary(&src, &dir, "schema_san", SAN_FLAGS, &[]);
    let (out_san, _) = run_c_binary(&bin_san, "schema_san", &[("ASAN_OPTIONS", "detect_leaks=1")]);
    no_findings(&out_san);
    assert!(out_san.status.success(), "sanitized C failed\n{}", report(&out_san));
    assert_live_six(&out_san, "schema_san");

    let want = vec!["true true true true true true".to_string()];
    assert_eq!(facts_lines(&interp), want, "interp\n{}", report(&interp));
    assert_eq!(facts_lines(&out_o2), want, "C -O2\n{}", report(&out_o2));
    assert_eq!(facts_lines(&out_san), want, "sanitized C\n{}", report(&out_san));
}

#[test]
fn t7_thirty_day_test_clock_simulation_fast_and_zero_idle_wakeups() {
    let dir = private_dir(&repo_root().join("scratch/workflow_pkg"), "timer_30d");
    let prog = r#"import std.workflow.core;
import std.workflow.journal;
import std.workflow.timer_wheel;

pub fn main() with Clock {
    let wfid = wf_id_make(30, 30);
    let m0 = monotonic_ms();
    let w0 = wall_clock_ms();
    var st = wf_state_new(7, 1, wfid, classify("member@service.io"));
    let d0 = decide_step(st, WfEvent::Started(m0, bytes_from_str("sub-30d")));
    let started_ok = d0 is RunActivity(_);
    st.phase = WF_PHASE_RESERVED;

    var tw = match tw_new(64, m0) { Ok(t) => t, Err(_) => { print("WF", "init_err"); return {}; } };
    var jbuf = bytes_with_cap(512);
    var fired = bytes_with_cap(64);
    let thirty_days = 2592000000;
    let arm_res = tw_journal_and_arm(tw, jbuf, wfid, TwArmReq {
        timer_id: 7, seq_no: 1, delay_ms: thirty_days, now_mono_ms: m0, wall_now_ms: w0, schema_ver: 1,
    });
    let arm_ok = arm_res == Ok(m0 + thirty_days);

    // 29 empty days: zero fires and zero idle wakeups
    var day = 1;
    var early_fires = 0;
    while day <= 29 {
        test_clock_advance(86400000);
        let now_m = monotonic_ms();
        match tw_advance_and_journal(tw, jbuf, wfid, 2, now_m, fired) {
            Ok(n) => { early_fires = early_fires + n; },
            Err(_) => { early_fires = early_fires + 100; },
        }
        day = day + 1;
    }
    let idle_29 = tw_idle_wakeups(tw);

    // Day 30 expiration
    test_clock_advance(86400000);
    let m30 = monotonic_ms();
    let fired_30 = match tw_advance_and_journal(tw, jbuf, wfid, 2, m30, fired) { Ok(n) => n, Err(_) => -1 };
    let idle_30 = tw_idle_wakeups(tw);
    let tail_seq = match wfj1_verify_tail(jbuf, wfid, 0) { Ok(s) => s, Err(_) => -1 };
    let tid_out = bytes_get_be(fired, 0, 8);
    let fms_out = bytes_get_be(fired, 8, 8);
    let d_fire = decide_step(st, WfEvent::TimerFired(tid_out, fms_out));
    let fire_step_ok = d_fire is RunActivity(_);

    // NTP -6h and +12h jump clamp + 2^52 ms overflow rejection
    let ntp_back = tw_recover_remaining_ms(w0 + thirty_days, w0 - 21600000, thirty_days) == thirty_days;
    let ntp_fwd = tw_recover_remaining_ms(w0 + thirty_days, w0 + 43200000, thirty_days) == thirty_days - 43200000;
    let ovf_ref = tw_journal_and_arm(tw, jbuf, wfid, TwArmReq {
        timer_id: 9, seq_no: 3, delay_ms: 10, now_mono_ms: 4503599627370490, wall_now_ms: w0, schema_ver: 1,
    }) is Err(InvalidTimerDuration);
    let elapsed_virtual = m30 - m0;

    print("WF", started_ok, arm_ok, early_fires, idle_29, fired_30, idle_30, tail_seq, fire_step_ok, ntp_back, ntp_fwd, ovf_ref, elapsed_virtual);
}
"#;
    let src = dir.join("sim_30d.cm");
    fs::write(&src, prog).unwrap();

    let interp = run_bin(
        &["--test-clock", "--seed", "42", src.to_str().unwrap()],
        &[],
        scaled(120),
    );
    assert!(interp.status.success(), "interp 30d failed\n{}", report(&interp));

    let bin_o2 = compile_c_binary(
        &src,
        &dir,
        "sim_30d_o2",
        O2_FLAGS,
        &[("CAIMAN_TEST_CLOCK", "1")],
    );
    // Warm up page cache once via output_within, then measure blocking waitpid wall-clock execution
    let (warm_o2, _) = run_c_binary(&bin_o2, "sim_30d_o2_warm", &[("CAIMAN_SEED", "42")]);
    assert!(warm_o2.status.success(), "C -O2 warm failed\n{}", report(&warm_o2));
    let mut timed_cmd = Command::new(&bin_o2);
    timed_cmd
        .current_dir(repo_root())
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_SEED", "42");
    let t0 = Instant::now();
    let out_o2 = timed_cmd.output().expect("run sim_30d_o2");
    let elapsed_o2 = t0.elapsed();
    assert!(out_o2.status.success(), "C -O2 failed\n{}", report(&out_o2));
    assert_live_six(&out_o2, "sim_30d_o2");
    eprintln!("30-day compiled C -O2 saga wall elapsed: {:?}", elapsed_o2);
    assert!(
        elapsed_o2 < Duration::from_millis(5),
        "30-day C -O2 saga took {:?} (budget < 5ms)",
        elapsed_o2
    );

    let bin_san = compile_c_binary(
        &src,
        &dir,
        "sim_30d_san",
        SAN_FLAGS,
        &[("CAIMAN_TEST_CLOCK", "1")],
    );
    let (out_san, _) = run_c_binary(
        &bin_san,
        "sim_30d_san",
        &[("CAIMAN_SEED", "42"), ("ASAN_OPTIONS", "detect_leaks=1")],
    );
    no_findings(&out_san);
    assert!(out_san.status.success(), "sanitized C 30d failed\n{}", report(&out_san));
    assert_live_six(&out_san, "sim_30d_san");

    let want = vec!["true true 0 0 1 0 2 true true true true 2592000000".to_string()];
    assert_eq!(facts_lines(&interp), want, "interp\n{}", report(&interp));
    assert_eq!(facts_lines(&out_o2), want, "C -O2\n{}", report(&out_o2));
    assert_eq!(facts_lines(&out_san), want, "sanitized C\n{}", report(&out_san));
}

fn pg_push_frame(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
    out.push(tag);
    let total = (body.len() + 4) as u32;
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(body);
}

fn pg_push_row_desc(out: &mut Vec<u8>, col_name: &str) {
    let mut b = Vec::new();
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(col_name.as_bytes());
    b.push(0);
    b.extend_from_slice(&0u32.to_be_bytes());
    b.extend_from_slice(&0u16.to_be_bytes());
    b.extend_from_slice(&25u32.to_be_bytes());
    b.extend_from_slice(&(-1i16).to_be_bytes());
    b.extend_from_slice(&(-1i32).to_be_bytes());
    b.extend_from_slice(&0u16.to_be_bytes());
    pg_push_frame(out, b'T', &b);
}

fn pg_push_data_row(out: &mut Vec<u8>, cell: &[u8]) {
    let mut b = Vec::new();
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&(cell.len() as i32).to_be_bytes());
    b.extend_from_slice(cell);
    pg_push_frame(out, b'D', &b);
}

fn pg_push_cmd_complete(out: &mut Vec<u8>, tag_str: &str) {
    let mut b = tag_str.as_bytes().to_vec();
    b.push(0);
    pg_push_frame(out, b'C', &b);
}

fn pg_extract_bind_params(body: &[u8]) -> Vec<Vec<u8>> {
    let mut p = 0usize;
    while p < body.len() && body[p] != 0 { p += 1; }
    p += 1;
    while p < body.len() && body[p] != 0 { p += 1; }
    p += 1;
    if p + 2 > body.len() { return Vec::new(); }
    let nfmt = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
    p += 2 + nfmt * 2;
    if p + 2 > body.len() { return Vec::new(); }
    let nparams = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
    p += 2;
    let mut vals = Vec::with_capacity(nparams);
    for _ in 0..nparams {
        if p + 4 > body.len() { break; }
        let plen = i32::from_be_bytes([body[p], body[p + 1], body[p + 2], body[p + 3]]);
        p += 4;
        if plen < 0 {
            vals.push(Vec::new());
        } else {
            let ulen = plen as usize;
            if p + ulen > body.len() { break; }
            vals.push(body[p..p + ulen].to_vec());
            p += ulen;
        }
    }
    vals
}

fn spawn_mock_pg_fenced_server() -> (u16, std::thread::JoinHandle<usize>) {
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let ln = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock pg");
    let port = ln.local_addr().expect("local addr").port();
    let handle = std::thread::spawn(move || {
        let (mut sock, _) = ln.accept().expect("accept client");
        let _ = sock.set_read_timeout(Some(Duration::from_secs(15)));
        let mut fence_epoch: i64 = 1;
        let mut idem_store: HashMap<String, Vec<u8>> = HashMap::new();
        let mut exec_count: usize = 0;
        let mut cur_sql = String::new();
        let mut cur_params: Vec<Vec<u8>> = Vec::new();
        let mut in_tx = false;

        loop {
            let mut hdr = [0u8; 5];
            if sock.read_exact(&mut hdr).is_err() {
                break;
            }
            let tag = hdr[0];
            let flen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if flen < 4 {
                break;
            }
            let mut body = vec![0u8; flen - 4];
            if !body.is_empty() && sock.read_exact(&mut body).is_err() {
                break;
            }
            if tag == b'X' {
                break;
            } else if tag == b'P' {
                let mut i = 0usize;
                while i < body.len() && body[i] != 0 { i += 1; }
                i += 1;
                let s0 = i;
                while i < body.len() && body[i] != 0 { i += 1; }
                cur_sql = String::from_utf8_lossy(&body[s0..i]).into_owned();
            } else if tag == b'B' {
                cur_params = pg_extract_bind_params(&body);
            } else if tag == b'S' {
                let mut resp = Vec::new();
                pg_push_frame(&mut resp, b'1', &[]);
                pg_push_frame(&mut resp, b'2', &[]);
                if cur_sql == "BEGIN" {
                    in_tx = true;
                    pg_push_cmd_complete(&mut resp, "BEGIN");
                } else if cur_sql == "COMMIT" {
                    in_tx = false;
                    pg_push_cmd_complete(&mut resp, "COMMIT");
                } else if cur_sql == "ROLLBACK" {
                    in_tx = false;
                    pg_push_cmd_complete(&mut resp, "ROLLBACK");
                } else if cur_sql.starts_with("UPDATE caiman_fence") {
                    let ep = match cur_params
                        .get(1)
                        .and_then(|v| std::str::from_utf8(v).ok())
                        .and_then(|s| s.parse::<i64>().ok())
                    {
                        Some(v) => v,
                        None => 0,
                    };
                    if ep >= fence_epoch {
                        fence_epoch = ep;
                        pg_push_cmd_complete(&mut resp, "UPDATE 1");
                    } else {
                        pg_push_cmd_complete(&mut resp, "UPDATE 0");
                    }
                } else if cur_sql.starts_with("SELECT result FROM caiman_idem") {
                    let key = cur_params
                        .first()
                        .map(|v| String::from_utf8_lossy(v).into_owned())
                        .unwrap_or_default();
                    pg_push_row_desc(&mut resp, "result");
                    if let Some(prev) = idem_store.get(&key) {
                        pg_push_data_row(&mut resp, prev);
                        pg_push_cmd_complete(&mut resp, "SELECT 1");
                    } else {
                        pg_push_cmd_complete(&mut resp, "SELECT 0");
                    }
                } else if cur_sql.starts_with("INSERT INTO caiman_idem") {
                    let key = cur_params
                        .first()
                        .map(|v| String::from_utf8_lossy(v).into_owned())
                        .unwrap_or_default();
                    let val = cur_params.get(1).cloned().unwrap_or_default();
                    let stored = if val.starts_with(b"\\x") {
                        val
                    } else {
                        let mut hx = Vec::with_capacity(2 + val.len() * 2);
                        hx.extend_from_slice(b"\\x");
                        for byte in val {
                            hx.extend_from_slice(format!("{byte:02x}").as_bytes());
                        }
                        hx
                    };
                    idem_store.entry(key).or_insert(stored);
                    pg_push_cmd_complete(&mut resp, "INSERT 0 1");
                } else {
                    exec_count += 1;
                    pg_push_row_desc(&mut resp, "result");
                    pg_push_data_row(&mut resp, b"charged-50");
                    pg_push_cmd_complete(&mut resp, "SELECT 1");
                }
                let ready = if in_tx { b'T' } else { b'I' };
                pg_push_frame(&mut resp, b'Z', &[ready]);
                if sock.write_all(&resp).is_err() {
                    break;
                }
            }
        }
        exec_count
    });
    (port, handle)
}

#[test]
fn t8_pg_bridge_tcp_fenced_tx_epoch_fence_and_idem_dedup() {
    let dir = private_dir(&repo_root().join("scratch/workflow_pkg"), "pg_bridge_tcp");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"wf_pg_bridge_app\"\nlayer = 5\ndepends = [\"std\", \"crypto\", \"tls\", \"postgres\", \"workflow\"]\n",
    )
    .unwrap();

    for (tag, cflags, is_san) in [
        ("pg_bridge_o2", O2_FLAGS, false),
        ("pg_bridge_san", SAN_FLAGS, true),
    ] {
        let mut live_pair = [0u64; 2];
        for (idx, reps) in [1usize, 5usize].iter().enumerate() {
            let run_tag = format!("{tag}_r{reps}");
            let (port, srv) = spawn_mock_pg_fenced_server();
            let src = dir.join(format!("{run_tag}.cm"));
            let prog = format!(
                r#"import std.postgres.wire_v3;
import std.postgres.postgres;
import std.workflow.core;
import std.workflow.pg_bridge;

pub fn main() with Net, Suspend, Clock {{
    let pg = match pg_open_tcp("127.0.0.1", {port}, 5000) {{
        Ok(c) => c,
        Err(_) => {{ print("WF", "open_err"); return {{}}; }},
    }};
    let wfid = wf_id_make(88, 99);
    let k2 = match wf_derive_idem_key(wfid, 2) {{
        Ok(k) => k,
        Err(_) => {{ discard pg_close(pg); print("WF", "key_err"); return {{}}; }},
    }};
    let w2 = wf_mint_witness(k2, 2);
    let r1 = wf_pg_fenced_exec(
        pg,
        WfPgReq {{ fence_key: "slot/12", lease_epoch: 5, sql: "UPDATE ledger SET bal = bal - 50 RETURNING result", deadline_ms: 5000 }},
        k2,
        w2,
        pg_params_new()
    );
    let ok1 = match r1 {{ Ok(b) => bytes_eq_str(b, "charged-50"), Err(_) => false }};

    // Retry same step at newer epochs -> hits caiman_idem without re-executing user SQL
    var ok2 = true;
    var iter = 0;
    while iter < {reps} {{
        let r2 = wf_pg_fenced_exec(
            pg,
            WfPgReq {{ fence_key: "slot/12", lease_epoch: 6 + iter, sql: "UPDATE ledger SET bal = bal - 50 RETURNING result", deadline_ms: 5000 }},
            k2,
            w2,
            pg_params_new()
        );
        let one_ok = match r2 {{ Ok(b) => bytes_eq_str(b, "charged-50"), Err(_) => false }};
        if !one_ok {{ ok2 = false; }}
        iter = iter + 1;
    }}

    // Stale zombie epoch 5 -> rejected as ActivityErr::Fenced
    let k3 = match wf_derive_idem_key(wfid, 3) {{
        Ok(k) => k,
        Err(_) => {{ discard pg_close(pg); print("WF", "key3_err"); return {{}}; }},
    }};
    let w3 = wf_mint_witness(k3, 3);
    let r3 = wf_pg_fenced_exec(
        pg,
        WfPgReq {{ fence_key: "slot/12", lease_epoch: 5, sql: "UPDATE ledger SET bal = bal - 50 RETURNING result", deadline_ms: 5000 }},
        k3,
        w3,
        pg_params_new()
    );
    let fenced3 = r3 == Err(ActivityErr::Fenced);
    discard pg_close(pg);
    print("WF", ok1, ok2, fenced3);
}}
"#
            );
            fs::write(&src, prog).unwrap();
            let mut cmd = Command::new(BIN);
            cmd.args(["--run-c", src.to_str().unwrap()])
                .current_dir(&dir)
                .env("CAIMAN_STD_ROOT", repo_root().join("std"))
                .env("CAIMAN_CFLAGS", cflags)
                .env("CAIMAN_STATS", "1");
            if is_san {
                cmd.env("ASAN_OPTIONS", "detect_leaks=1");
            }
            let out = output_within(&mut cmd, scaled(180), &format!("--run-c {run_tag}"))
                .unwrap_or_else(|e| panic!("{e}"));
            if is_san {
                no_findings(&out);
            }
            assert!(out.status.success(), "{run_tag} failed\n{}", report(&out));
            assert_eq!(facts_lines(&out), vec!["true true true".to_string()], "{run_tag}\n{}", report(&out));
            live_pair[idx] = parse_live(&out, &run_tag);
            let exec_cnt = srv.join().expect("mock pg server thread");
            assert_eq!(exec_cnt, 1, "{run_tag}: user SQL must execute exactly once across retry + fenced zombie");
        }
        assert!(live_pair[0] <= 7, "{tag}: unexpected baseline live blocks {}", live_pair[0]);
        assert_eq!(
            live_pair[0], live_pair[1],
            "{tag}: live blocks grew from reps=1 ({}) to reps=5 ({})",
            live_pair[0], live_pair[1]
        );
    }
}
