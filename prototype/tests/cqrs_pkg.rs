//! Issue #107 (W2): B-2448 (`std/postgres/numeric.cm`), B-2450 (`std/cqrs/{core,projector}.cm`),
//! B-2451 (`std/cqrs/snapshot.cm`), and B-2452 (`std/cqrs/{saga,sim}.cm`).
//! Verifies manifest layering & lints, zero `// core:` comments, dual-engine core/projector/upcaster/batch,
//! 136-byte `CMSNAP01` Castagnoli CRC-32C vector + corruption/undersized/tail-replay,
//! compile-time `idempotent fn` Saga + 10,000-seed deterministic simulator with interp/MIR/C parity,
//! negative compile-fail pins (`E0706`, `E0111`, `E1504`, `E1502`, `E0408`), and PostgreSQL OID 1700 `NUMERIC`
//! (all 21 Section 7.10 hex vectors, non-canonical rejections, canonical JSON with 0 `Float`, and 1,500-vector
//! Python `decimal.Decimal(prec=80)` independent verification under `-O2` and ASan+UBSan+LSan).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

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

fn assert_zero_live(out: &Output, label: &str) {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    let live: u64 = line
        .split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
    // Process-init runtime tables allocate 6 fixed blocks (also true for `fn main() { print(1); }`).
    assert_eq!(
        live,
        6,
        "{label}: leaked user blocks beyond 6 process-init blocks: {line}\n{}",
        report(out)
    );
}

fn run_bin(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(repo_root());
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_and_run_c(src: &Path, dir: &Path, tag: &str, cflags: &str, extra_env: &[(&str, &str)]) -> Output {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit = run_bin(&["--emit-c", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()], &[], scaled(120));
    assert!(emit.status.success(), "{tag}: --emit-c failed\n{}", report(&emit));

    let mut cc = Command::new("gcc");
    cc.args(cflags.split_whitespace())
        .args(["-Wall", "-Werror", "-o"])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), &format!("gcc {tag}")).unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{tag}: gcc failed\n{}", report(&cc_out));

    let mut run = Command::new(&bin_path);
    run.env("CAIMAN_STATS", "1");
    for (k, v) in extra_env {
        run.env(k, v);
    }
    output_within(&mut run, scaled(180), &format!("run {tag}")).unwrap_or_else(|e| panic!("{e}"))
}

fn assert_dual_engine_unit(rel: &str, min_units: usize) {
    let out = run_bin(&["test", "--engine", "both", "--json", rel], &[], scaled(300));
    assert!(out.status.success(), "{rel}: test failed\n{}", report(&out));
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
        interp_pass >= min_units && c_pass >= min_units && interp_pass == c_pass,
        "{rel}: expected >= {min_units} passing units, got interp={interp_pass} c={c_pass}"
    );
}

#[test]
fn t1_manifest_lint_and_zero_core_comments() {
    let root = repo_root();
    let cqrs_manifest = fs::read_to_string(root.join("std/cqrs/caiman.toml")).expect("std/cqrs/caiman.toml");
    for expected in [
        "package = \"cqrs\"",
        "layer = 2",
        "depends = [\"std\"]",
        "shared = [\"std\"]",
        "exposes = [\"*\"]",
        "opaque = [\"StreamVersion\"]",
        "max_exposed = 200",
    ] {
        assert!(cqrs_manifest.contains(expected), "missing `{expected}` in std/cqrs/caiman.toml");
    }
    assert!(!cqrs_manifest.contains("[foreign"), "std/cqrs must declare 0 foreign libs");

    let pg_manifest = fs::read_to_string(root.join("std/postgres/caiman.toml")).expect("std/postgres/caiman.toml");
    for expected in [
        "package = \"postgres\"",
        "layer = 3",
        "depends = [\"std\", \"ctx\", \"crypto\", \"tls\", \"decimal\"]",
        "shared = [\"std\", \"ctx\", \"tls\", \"decimal\"]",
        "exposes = [\"*\"]",
        "opaque = [\"PgConn\", \"PgTx\", \"PgRows\"]",
        "max_exposed = 200",
    ] {
        assert!(pg_manifest.contains(expected), "missing `{expected}` in std/postgres/caiman.toml");
    }

    let cqrs_files = [
        "std/cqrs/core.cm",
        "std/cqrs/projector.cm",
        "std/cqrs/snapshot.cm",
        "std/cqrs/saga.cm",
        "std/cqrs/sim.cm",
    ];
    for rel in cqrs_files {
        let s = fs::read_to_string(root.join(rel)).expect(rel);
        assert!(!s.contains("// core:"), "{rel} must omit `// core:` comments");
    }
    let num_src = fs::read_to_string(root.join("std/postgres/numeric.cm")).expect("std/postgres/numeric.cm");
    assert!(!num_src.contains("// core:"), "std/postgres/numeric.cm must omit `// core:` comments");
    assert!(!num_src.contains("Float"), "std/postgres/numeric.cm must not use Float");

    let mut lint_args = vec![
        "--lint-report",
        "--lint-deny",
        "std/cqrs/core.cm",
        "std/cqrs/projector.cm",
        "std/cqrs/snapshot.cm",
        "std/cqrs/saga.cm",
        "std/cqrs/sim.cm",
    ];
    if root.join("std/decimal/caiman.toml").exists() {
        lint_args.push("std/postgres/numeric.cm");
    }
    let lint = run_bin(&lint_args, &[], scaled(120));
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
    let lout = text(&lint.stdout);
    let cqrs_section = lout
        .split("package cqrs:")
        .nth(1)
        .and_then(|s| s.split("package ").next())
        .unwrap_or("");
    assert!(
        cqrs_section.contains("too_complex          0 over the limit"),
        "expected 0 too_complex in package cqrs:\n{lout}"
    );
}

#[test]
fn t2_core_registry_projectors_upcasters_and_batch_both_engines() {
    for rel in [
        "std/cqrs/core.cm",
        "std/cqrs/projector.cm",
        "std/cqrs/snapshot.cm",
        "std/cqrs/saga.cm",
        "std/cqrs/sim.cm",
    ] {
        assert_dual_engine_unit(rel, 1);
    }

    let dir = private_dir(&repo_root().join("scratch/cqrs_pkg"), "core_reg");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"cqrs_t2\"\nlayer = 3\ndepends = [\"std\", \"cqrs\"]\n",
    )
    .unwrap();
    let src = dir.join("main.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.cqrs.core;
import std.cqrs.projector;

fn check_upcast_all(): Bool {
    let e1 = EventEnvelope { stream_id: "acct/1", version: 1, event_type: 1, schema_ver: 1, fencing_epoch: 0, arg0: 7, arg1: 840, arg2: 0, arg3: 0 };
    let e2 = EventEnvelope { stream_id: "acct/1", version: 2, event_type: 2, schema_ver: 1, fencing_epoch: 0, arg0: 1000, arg1: 2, arg2: 11, arg3: 0 };
    let e3 = EventEnvelope { stream_id: "acct/1", version: 3, event_type: 3, schema_ver: 1, fencing_epoch: 0, arg0: 5, arg1: 300, arg2: 2, arg3: 12 };
    let e4 = EventEnvelope { stream_id: "acct/1", version: 4, event_type: 4, schema_ver: 1, fencing_epoch: 0, arg0: 5, arg1: 200, arg2: 3, arg3: 13 };
    let e5 = EventEnvelope { stream_id: "acct/1", version: 5, event_type: 5, schema_ver: 1, fencing_epoch: 0, arg0: 5, arg1: 100, arg2: 3, arg3: 14 };
    let e6 = EventEnvelope { stream_id: "acct/1", version: 6, event_type: 6, schema_ver: 1, fencing_epoch: 0, arg0: 99, arg1: 150, arg2: 4, arg3: 15 };
    let u1 = match cqrs_upcast_to(e1, 2) { Ok(x) => x, Err(_) => { return false; } };
    let u2 = match cqrs_upcast_to(e2, 2) { Ok(x) => x, Err(_) => { return false; } };
    let u3 = match cqrs_upcast_to(e3, 2) { Ok(x) => x, Err(_) => { return false; } };
    let u4 = match cqrs_upcast_to(e4, 2) { Ok(x) => x, Err(_) => { return false; } };
    let u5 = match cqrs_upcast_to(e5, 2) { Ok(x) => x, Err(_) => { return false; } };
    let u6 = match cqrs_upcast_to(e6, 2) { Ok(x) => x, Err(_) => { return false; } };
    if u1.schema_ver != 2 || u2.fencing_epoch != 2 || u3.fencing_epoch != 2 || u4.fencing_epoch != 3 || u5.fencing_epoch != 3 || u6.fencing_epoch != 4 {
        return false;
    }
    let bad_v3 = match cqrs_upcast_to(e1, 3) { Err(UpcastErr::UnsupportedVersion) => true, _ => false };
    let bad_neg = EventEnvelope { stream_id: "acct/1", version: 2, event_type: 2, schema_ver: 1, fencing_epoch: -1, arg0: 10, arg1: 1, arg2: 1, arg3: 0 };
    let bad_corrupt = match cqrs_upcast_to(bad_neg, 2) { Err(UpcastErr::CorruptEvent) => true, _ => false };
    bad_v3 && bad_corrupt
}

pub fn main() {
    let v0 = match stream_version_new(0) { Ok(v) => v, Err(_) => { print("BAD_VER"); return {}; } };
    if stream_version_get(stream_version_next(v0)) != 1 { print("BAD_NEXT"); return {}; }

    var acct = ledger_account_init();
    var batch = bytes_with_cap(512);
    var evs: Vec[PodEventRec] = [];

    let c1 = LedgerCmd::OpenAccount(101, 840);
    if !(ledger_decide_into(acct, c1, batch) is Ok(1)) { print("BAD_B1"); return {}; }
    let d1 = match ledger_decide(acct, c1) { Ok(v) => v, Err(_) => { print("BAD_D1"); return {}; } };
    vec_push(evs, ledger_event_to_pod(d1[0], 1));
    ledger_evolve(acct, d1[0]);

    let c2 = LedgerCmd::Deposit(1000, 5, 10);
    if !(ledger_decide_into(acct, c2, batch) is Ok(1)) { print("BAD_B2"); return {}; }
    let d2 = match ledger_decide(acct, c2) { Ok(v) => v, Err(_) => { print("BAD_D2"); return {}; } };
    vec_push(evs, ledger_event_to_pod(d2[0], 2));
    ledger_evolve(acct, d2[0]);

    let stale = match ledger_decide(acct, LedgerCmd::Deposit(10, 4, 11)) { Err(CqrsErr::StaleEpoch) => true, _ => false };
    if !stale { print("BAD_STALE"); return {}; }

    let c3 = LedgerCmd::PlaceHold(7, 400, 840, 5, 12);
    if !(ledger_decide_into(acct, c3, batch) is Ok(1)) { print("BAD_B3"); return {}; }
    let d3 = match ledger_decide(acct, c3) { Ok(v) => v, Err(_) => { print("BAD_D3"); return {}; } };
    vec_push(evs, ledger_event_to_pod(d3[0], 3));
    ledger_evolve(acct, d3[0]);

    let c4 = LedgerCmd::CaptureHold(7, 250, 6, 13);
    if !(ledger_decide_into(acct, c4, batch) is Ok(1)) { print("BAD_B4"); return {}; }
    let d4 = match ledger_decide(acct, c4) { Ok(v) => v, Err(_) => { print("BAD_D4"); return {}; } };
    vec_push(evs, ledger_event_to_pod(d4[0], 4));
    ledger_evolve(acct, d4[0]);

    let c5 = LedgerCmd::ReleaseHold(7, 150, 6, 14);
    if !(ledger_decide_into(acct, c5, batch) is Ok(1)) { print("BAD_B5"); return {}; }
    let d5 = match ledger_decide(acct, c5) { Ok(v) => v, Err(_) => { print("BAD_D5"); return {}; } };
    vec_push(evs, ledger_event_to_pod(d5[0], 5));
    ledger_evolve(acct, d5[0]);

    let c6 = LedgerCmd::TransferOut(202, 200, 7, 15);
    if !(ledger_decide_into(acct, c6, batch) is Ok(1)) { print("BAD_B6"); return {}; }
    let d6 = match ledger_decide(acct, c6) { Ok(v) => v, Err(_) => { print("BAD_D6"); return {}; } };
    vec_push(evs, ledger_event_to_pod(d6[0], 6));
    ledger_evolve(acct, d6[0]);

    if cqrs_batch_count(batch) != 6 { print("BAD_BCNT"); return {}; }
    let r5 = match cqrs_batch_read_at(batch, 5) { Ok(r) => r, Err(_) => { print("BAD_BR"); return {}; } };
    if r5.event_type != 6 || r5.arg0 != 202 || r5.arg1 != 200 || r5.fencing_epoch != 7 { print("BAD_R5"); return {}; }

    let rm = match cqrs_project_vec(read_model_init(), "acct/101", evs) { Ok(x) => x, Err(_) => { print("BAD_RM"); return {}; } };
    if rm.account_count != 1 || rm.total_posted_minor != 550 || rm.total_held_minor != 0 || rm.last_offset != 6 {
        print("BAD_RM_VAL"); return {};
    }
    if acct.posted_minor != 550 || acct.held_minor != 0 || acct.version != 6 || acct.active_epoch != 7 {
        print("BAD_ACCT"); return {};
    }
    if !check_upcast_all() { print("BAD_UPCAST"); return {}; }
    print("T2_OK");
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(120));
    assert!(interp_out.status.success(), "t2 interp failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "T2_OK");

    let o2_out = compile_and_run_c(&src, &dir, "t2_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "t2 O2 failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "T2_OK");
    assert_zero_live(&o2_out, "t2_o2");

    let san_out = compile_and_run_c(&src, &dir, "t2_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "t2 ASan failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "T2_OK");
    assert_zero_live(&san_out, "t2_san");
    no_findings(&san_out);
}

#[test]
fn t3_cmsnap01_vector_corruption_undersized_and_tail_replay() {
    let dir = private_dir(&repo_root().join("scratch/cqrs_pkg"), "snap");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"cqrs_t3\"\nlayer = 3\ndepends = [\"std\", \"cqrs\"]\n",
    )
    .unwrap();
    let src = dir.join("main.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.streamstore;
import std.cqrs.core;
import std.cqrs.snapshot;

fn hex_nibble(c: Int): Int {
    if c >= 48 && c <= 57 { c - 48 } else if c >= 97 && c <= 102 { c - 87 } else { -1 }
}

fn hex_to_bytes(h: borrow Str): Bytes {
    let raw = bytes_from_str(h);
    let n = bytes_len(raw) / 2;
    var out = bytes_new(n);
    var i = 0;
    while i < n {
        let hi = hex_nibble(widen(bytes_get(raw, i * 2)));
        let lo = hex_nibble(widen(bytes_get(raw, i * 2 + 1)));
        bytes_put_be(out, i, 1, hi * 16 + lo);
        i = i + 1;
    }
    out
}

fn test_136b_vector(): Bool {
    let expected = hex_to_bytes(
        "0000008059de25b6434d534e41503031000000000000000100000000000000030000000000000000000000000000002a000000002c878b531a2b3c4d5e6f70810f1e2d3c4b5a6978000000000000002a00000000000000300000000000000004000000000000002b00000000000186a000000000000061a8000000000000c35000000000000249f0"
    );
    var st = bytes_with_cap(48);
    bytes_push_be(st, 8, 4);
    bytes_push_be(st, 8, 43);
    bytes_push_be(st, 8, 100000);
    bytes_push_be(st, 8, 25000);
    bytes_push_be(st, 8, 50000);
    bytes_push_be(st, 8, 150000);
    var frame = bytes_with_cap(160);
    let cfg = 1885667171979194497;
    let rule = 1089357896855742840;
    cqrs_snap_encode(frame, st, 0, 3, 42, cfg, rule);
    if bytes_len(frame) != 136 || !bytes_eq(frame, 0, expected, 0, 136) { return false; }
    if bytes_get_be(frame, 4, 4) != 1507730870 || bytes_get_be(frame, 48, 8) != 747080531 { return false; }

    var tiny = bytes_with_cap(16);
    let bad_cap = match cqrs_snap_load_into(frame, cfg, rule, tiny) { Err(CqrsErr::BadFrame) => true, _ => false };
    if !bad_cap { return false; }

    var dst = bytes_with_cap(64);
    let bad_cfg = match cqrs_snap_load_into(frame, cfg + 1, rule, dst) { Err(CqrsErr::ConfigMismatch) => true, _ => false };
    let bad_rule = match cqrs_snap_load_into(frame, cfg, rule + 1, dst) { Err(CqrsErr::ConfigMismatch) => true, _ => false };
    if !bad_cfg || !bad_rule || cqrs_snap_load_or_cold(frame, cfg + 1, rule, dst) != 0 { return false; }

    let empty = bytes_new(0);
    if cqrs_snap_load_or_cold(empty, cfg, rule, dst) != 0 { return false; }

    let meta = match cqrs_snap_load_into(frame, cfg, rule, dst) { Ok(m) => m, Err(_) => { return false; } };
    if meta.gen != 3 || meta.resume != 42 || meta.state_len != 48 || !bytes_eq(dst, 0, st, 0, 48) { return false; }

    bytes_put_be(frame, 88, 1, widen(bytes_get(frame, 88)) ^ 1);
    let none_raw = match ss_snap_decode(frame, cfg) { None => true, Some(_) => false };
    let bad_flip = match cqrs_snap_load_into(frame, cfg, rule, dst) { Err(CqrsErr::CorruptSnapshot) => true, _ => false };
    none_raw && bad_flip && cqrs_snap_load_or_cold(frame, cfg, rule, dst) == 0
}

fn test_tail_replay(): Bool {
    var evs: Vec[PodEventRec] = [];
    vec_push(evs, PodEventRec { version: 1, event_type: 1, schema_ver: 1, fencing_epoch: 0, arg0: 77, arg1: 840, arg2: 0, arg3: 0 });
    vec_push(evs, PodEventRec { version: 2, event_type: 2, schema_ver: 1, fencing_epoch: 0, arg0: 2000, arg1: 2, arg2: 1, arg3: 0 });
    vec_push(evs, PodEventRec { version: 3, event_type: 3, schema_ver: 2, fencing_epoch: 2, arg0: 1, arg1: 500, arg2: 2, arg3: 2 });
    vec_push(evs, PodEventRec { version: 4, event_type: 4, schema_ver: 1, fencing_epoch: 0, arg0: 1, arg1: 300, arg2: 3, arg3: 3 });
    vec_push(evs, PodEventRec { version: 5, event_type: 5, schema_ver: 2, fencing_epoch: 3, arg0: 1, arg1: 200, arg2: 3, arg3: 4 });
    vec_push(evs, PodEventRec { version: 6, event_type: 6, schema_ver: 1, fencing_epoch: 0, arg0: 88, arg1: 400, arg2: 4, arg3: 5 });

    var full = ledger_account_init();
    if !(cqrs_replay_tail(full, "acct/77", evs, 0, CQRS_SCHEMA_V2) is Ok(6)) { return false; }

    var prefix = ledger_account_init();
    var p_evs: Vec[PodEventRec] = [];
    vec_push(p_evs, evs[0]);
    vec_push(p_evs, evs[1]);
    vec_push(p_evs, evs[2]);
    if !(cqrs_replay_tail(prefix, "acct/77", p_evs, 0, CQRS_SCHEMA_V2) is Ok(3)) { return false; }

    var st = bytes_with_cap(48);
    cqrs_account_encode_state(prefix, st);
    if bytes_len(st) != 48 { return false; }
    var frame = bytes_with_cap(160);
    cqrs_snap_encode(frame, st, 0, 5, prefix.version, 9001, 9002);

    var dst = bytes_with_cap(64);
    let resume = cqrs_snap_load_or_cold(frame, 9001, 9002, dst);
    if resume != 3 { return false; }
    var restored = match cqrs_account_decode_state(dst, 0) { Ok(s) => s, Err(_) => { return false; } };
    if !(cqrs_replay_tail(restored, "acct/77", evs, resume, CQRS_SCHEMA_V2) is Ok(3)) { return false; }

    restored.account_id == full.account_id
        && restored.ccy == full.ccy
        && restored.posted_minor == full.posted_minor
        && restored.held_minor == full.held_minor
        && restored.active_epoch == full.active_epoch
        && restored.version == full.version
        && restored.opened == full.opened
}

pub fn main() {
    if !test_136b_vector() { print("BAD_VEC"); return {}; }
    if !test_tail_replay() { print("BAD_TAIL"); return {}; }
    print("T3_OK");
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(120));
    assert!(interp_out.status.success(), "t3 interp failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "T3_OK");

    let o2_out = compile_and_run_c(&src, &dir, "t3_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "t3 O2 failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "T3_OK");
    assert_zero_live(&o2_out, "t3_o2");

    let san_out = compile_and_run_c(&src, &dir, "t3_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "t3 ASan failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "T3_OK");
    assert_zero_live(&san_out, "t3_san");
    no_findings(&san_out);
}

#[test]
fn t4_saga_idempotent_10000_seed_sim_and_mir_parity() {
    let dir = private_dir(&repo_root().join("scratch/cqrs_pkg"), "saga_sim");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"cqrs_t4\"\nlayer = 3\ndepends = [\"std\", \"cqrs\"]\n",
    )
    .unwrap();

    let src = dir.join("sim10k.cm");
    fs::write(
        &src,
        r#"import std.cqrs.saga;
import std.cqrs.sim;

fn check_saga_edges(): Bool {
    let p1 = match saga_advance(SAGA_PENDING, SAGA_HELD, 11, 1000) { Ok(p) => p, Err(_) => { return false; } };
    let p2 = match saga_advance(p1.next_state, SAGA_SETTLING, 11, 1050) { Ok(p) => p, Err(_) => { return false; } };
    let p3 = match saga_advance(p2.next_state, SAGA_SETTLED, 11, 1100) { Ok(p) => p, Err(_) => { return false; } };
    let p4 = match saga_advance(p3.next_state, SAGA_REFUNDED, 11, 1200) { Ok(p) => p, Err(_) => { return false; } };
    let p5 = match saga_advance(p4.next_state, SAGA_SETTLED, 11, 1300) { Ok(p) => p, Err(_) => { return false; } };
    if p3.next_state != SAGA_SETTLED || p4.next_state != SAGA_REFUNDED || !p4.has_action || p5.has_action { return false; }

    let c0 = match saga_compensate(0, 7, 0, 1000) { Ok(v) => v, Err(_) => { return false; } };
    let c3 = match saga_compensate(3, 7, 0, 1000) { Ok(v) => v, Err(_) => { return false; } };
    let c3_r = match saga_compensate(3, 7, 4, 5000) { Ok(v) => v, Err(_) => { return false; } };
    if vec_len(c0) != 0 || vec_len(c3) != 3 { return false; }
    if c3[0].idem_key != 7902 || c3[1].idem_key != 7901 || c3[2].idem_key != 7900 { return false; }
    if c3_r[0].idem_key != c3[0].idem_key || c3_r[2].idem_key != c3[2].idem_key { return false; }
    let exh = match saga_compensate(2, 7, 8, 1000) { Err(SagaErr::CompensationExhausted) => true, _ => false };
    let bad_ret = match saga_run_with_retries(SAGA_PENDING, SAGA_HELD, 1, 0, 0) { Err(SagaErr::InvalidTransition) => true, _ => false };
    let ok_ret = match saga_run_with_retries(SAGA_PENDING, SAGA_HELD, 1, 0, 3) { Ok(p) => p.next_state == SAGA_HELD, _ => false };
    exh && bad_ret && ok_ret
}

pub fn main() {
    if !check_saga_edges() { print("BAD_SAGA"); return {}; }
    let r = cqrs_sim_run_range(0, 10000);
    print(r.seeds_run);
    print(r.events_evolved);
    print(r.dup_absorbed);
    print(r.zombie_fenced);
    print(r.ooo_webhooks);
    print(r.compensations);
    print(r.upcasted);
    print(r.failures);
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "t4 interp failed\n{}", report(&interp_out));
    let interp_txt = text(&interp_out.stdout).trim().to_string();
    let lines: Vec<&str> = interp_txt.lines().collect();
    assert_eq!(lines.len(), 8, "unexpected t4 output:\n{interp_txt}");
    assert_eq!(lines[0], "10000", "seeds_run");
    assert_eq!(lines[1], "50000", "events_evolved");
    assert_eq!(lines[2], "10000", "dup_absorbed");
    assert_eq!(lines[3], "10000", "zombie_fenced");
    assert_eq!(lines[6], "50000", "upcasted");
    assert_eq!(lines[7], "0", "failures must be 0");

    let mir_out = run_bin(&["--run-mir", src.to_str().unwrap()], &[], scaled(180));
    assert!(mir_out.status.success(), "t4 --run-mir failed\n{}", report(&mir_out));
    assert_eq!(text(&mir_out.stdout).trim(), interp_txt, "MIR diverged from interpreter");

    let o2_out = compile_and_run_c(&src, &dir, "t4_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "t4 O2 failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), interp_txt, "C -O2 diverged from interpreter");
    assert_zero_live(&o2_out, "t4_o2");

    let san_out = compile_and_run_c(&src, &dir, "t4_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "t4 ASan failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), interp_txt, "C ASan diverged from interpreter");
    assert_zero_live(&san_out, "t4_san");
    no_findings(&san_out);

    // Verify deterministic `--seed` trace-hash stability across repeated runs.
    let seed_src = dir.join("seed_trace.cm");
    fs::write(
        &seed_src,
        r#"import std.cqrs.sim;
pub fn main() {
    let r = cqrs_sim_run_range(0, 100);
    print(r.seeds_run);
    print(r.events_evolved);
    print(r.failures);
}
"#,
    )
    .unwrap();
    let s1 = run_bin(&["--seed", "42", seed_src.to_str().unwrap()], &[], scaled(120));
    let s2 = run_bin(&["--seed", "42", seed_src.to_str().unwrap()], &[], scaled(120));
    assert!(s1.status.success() && s2.status.success(), "seeded runs failed\n{}\n{}", report(&s1), report(&s2));
    let t1 = text(&s1.stdout);
    let t2 = text(&s2.stdout);
    assert!(t1.contains("trace-hash:"), "missing trace-hash in --seed output:\n{t1}");
    assert_eq!(t1, t2, "--seed 42 traces must be byte-identical across runs");
}

#[test]
fn t5_compile_fail_e0706_e0111_e1504_e1502_e0408() {
    let root = private_dir(&repo_root().join("scratch/cqrs_pkg"), "neg");

    // 1a. E0706: opaque StreamVersion field access & literal construction outside `cqrs`.
    let d_opaque = root.join("e0706_sv");
    fs::create_dir_all(&d_opaque).unwrap();
    fs::write(
        d_opaque.join("caiman.toml"),
        "package = \"neg_sv\"\nlayer = 3\ndepends = [\"std\", \"cqrs\"]\n",
    )
    .unwrap();
    let f_sv_field = d_opaque.join("sv_field.cm");
    fs::write(
        &f_sv_field,
        "import std.cqrs.core;\npub fn main() { let v = match stream_version_new(1) { Ok(x) => x, Err(_) => { return {}; } }; print(v.ver); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_sv_field.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0706"), "expected E0706:\n{}", report(&out));

    let f_sv_lit = d_opaque.join("sv_lit.cm");
    fs::write(
        &f_sv_lit,
        "import std.cqrs.core;\npub fn main() { let v = StreamVersion { ver: 1 }; print(stream_version_get(v)); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_sv_lit.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0706"), "expected E0706:\n{}", report(&out));

    // 1b. E0706: `aggregates = ["AccountState"]` external field access rejected.
    let d_agg_ws = root.join("e0706_agg");
    let d_dom = d_agg_ws.join("ledger_dom");
    let d_app = d_agg_ws.join("ledger_app");
    fs::create_dir_all(&d_dom).unwrap();
    fs::create_dir_all(&d_app).unwrap();
    fs::write(
        d_dom.join("caiman.toml"),
        "package = \"ledger_dom\"\nlayer = 1\ndepends = []\nexposes = [\"AccountState\", \"make_acct\"]\naggregates = [\"AccountState\"]\n",
    )
    .unwrap();
    fs::write(
        d_dom.join("dom.cm"),
        "struct AccountState { posted_minor: Int }\npub fn make_acct(): AccountState { AccountState { posted_minor: 100 } }\n",
    )
    .unwrap();
    fs::write(
        d_app.join("caiman.toml"),
        "package = \"ledger_app\"\nlayer = 2\ndepends = [\"ledger_dom\"]\n",
    )
    .unwrap();
    let f_agg = d_app.join("bad_peek.cm");
    fs::write(
        &f_agg,
        "import ledger_dom.dom;\npub fn main() { let a = make_acct(); print(a.posted_minor); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_agg.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0706"), "expected E0706 for aggregates:\n{}", report(&out));

    // 2. E0111: Str and Classified[Str] inside Vec[BadEvent].
    let d_e0111 = root.join("e0111");
    fs::create_dir_all(&d_e0111).unwrap();
    let f_str_vec = d_e0111.join("str_in_vec.cm");
    fs::write(
        &f_str_vec,
        "enum BadEvent { Memo(Str) }\npub fn main() { var v: Vec[BadEvent] = []; print(vec_len(v)); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_str_vec.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0111"), "expected E0111 for Str in Vec:\n{}", report(&out));

    let f_cls_vec = d_e0111.join("cls_in_vec.cm");
    fs::write(
        &f_cls_vec,
        "enum BadEvent { Pii(Classified[Str]) }\npub fn main() { var v: Vec[BadEvent] = []; print(vec_len(v)); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_cls_vec.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0111"), "expected E0111 for Classified in Vec:\n{}", report(&out));

    // 3. E1504: layer violation (layer 2 depending on layer 2 `cqrs`).
    let d_e1504 = root.join("e1504");
    fs::create_dir_all(&d_e1504).unwrap();
    fs::write(
        d_e1504.join("caiman.toml"),
        "package = \"bad_layer\"\nlayer = 2\ndepends = [\"std\", \"cqrs\"]\n",
    )
    .unwrap();
    let f_layer = d_e1504.join("main.cm");
    fs::write(&f_layer, "import std.cqrs.core;\npub fn main() { print(1); }\n").unwrap();
    let out = run_bin(&[f_layer.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E1504"), "expected E1504:\n{}", report(&out));

    // 4. E1502: undeclared dependency on `cqrs`.
    let d_e1502 = root.join("e1502");
    fs::create_dir_all(&d_e1502).unwrap();
    fs::write(
        d_e1502.join("caiman.toml"),
        "package = \"missing_dep\"\nlayer = 3\ndepends = [\"std\"]\n",
    )
    .unwrap();
    let f_dep = d_e1502.join("main.cm");
    fs::write(&f_dep, "import std.cqrs.core;\npub fn main() { print(1); }\n").unwrap();
    let out = run_bin(&[f_dep.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E1502"), "expected E1502:\n{}", report(&out));

    // 5. E0408: `idempotent fn` touching `wall_clock_ms()` / `Clock` and `Rand`.
    let d_e0408 = root.join("e0408");
    fs::create_dir_all(&d_e0408).unwrap();
    let f_clk = d_e0408.join("bad_clock.cm");
    fs::write(
        &f_clk,
        "idempotent fn bad_saga(): Int with Clock { wall_clock_ms() }\npub fn main() with Clock { print(bad_saga()); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_clk.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0408"), "expected E0408 for Clock:\n{}", report(&out));

    let f_rnd = d_e0408.join("bad_rand.cm");
    fs::write(
        &f_rnd,
        "idempotent fn bad_saga_rand(): Int with Rand { 1 }\npub fn main() with Rand { print(bad_saga_rand()); }\n",
    )
    .unwrap();
    let out = run_bin(&[f_rnd.to_str().unwrap()], &[], scaled(60));
    assert!(!out.status.success() && text(&out.stderr).contains("E0408"), "expected E0408 for Rand:\n{}", report(&out));
}

#[test]
fn t6_pg_numeric_oid1700_21_vectors_json_and_1500_python_decimal_roundtrip() {
    let lint = run_bin(&["--lint-report", "--lint-deny", "std/postgres/numeric.cm"], &[], scaled(120));
    assert!(lint.status.success(), "numeric.cm lint-deny failed\n{}", report(&lint));
    assert_dual_engine_unit("std/postgres/numeric.cm", 1);

    let dir = private_dir(&repo_root().join("scratch/cqrs_pkg"), "pg_num");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"pg_num_t6\"\nlayer = 4\ndepends = [\"std\", \"decimal\", \"postgres\"]\n",
    )
    .unwrap();

    // Main zero-Str-leak binary: all 21 Section 7.10 vectors + non-canonical rejections +
    // pg_params_push_numeric + pg_rows_dec128 (binary & text) + canonical JSON (jd_get_str_into,
    // js_str_into, js_num_end, 0 Float) + 1,500 randomized decimals verified by Python Decimal(prec=80).
    let src = dir.join("main.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.io;
import std.json;
import std.jsondecode;
import std.decimal.decimal;
import std.postgres.wire_v3;
import std.postgres.numeric;

fn hex_nib(c: Int): Int {
    if c >= 48 && c <= 57 { c - 48 } else if c >= 97 && c <= 102 { c - 87 } else { -1 }
}

fn from_hex(s: borrow Str): Bytes {
    let raw = bytes_from_str(s);
    let n = bytes_len(raw) / 2;
    var out = bytes_new(n);
    var i = 0;
    while i < n {
        let hi = hex_nib(widen(bytes_get(raw, i * 2)));
        let lo = hex_nib(widen(bytes_get(raw, i * 2 + 1)));
        bytes_put_be(out, i, 1, hi * 16 + lo);
        i = i + 1;
    }
    out
}

fn check_vec_ok(txt: borrow Str, exp_hex: borrow Str, exp_neg: Bool, exp_hi: Int, exp_lo: Int, exp_sc: Int): Bool {
    let d = match dec128_parse_str(txt) { Ok(x) => x, Err(_) => { return false; } };
    var w = bytes_with_cap(32);
    let wn = match pg_numeric_encode_dec128(w, d) { Ok(n) => n, Err(_) => { return false; } };
    let exp = from_hex(exp_hex);
    if wn != bytes_len(exp) || !bytes_eq(w, 0, exp, 0, wn) { return false; }
    let d2 = match pg_numeric_decode_dec128(exp, 0, bytes_len(exp)) { Ok(x) => x, Err(_) => { return false; } };
    let p = dec128_parts(d2);
    p.neg == exp_neg && p.hi == exp_hi && p.lo == exp_lo && p.scale == exp_sc
}

fn check_vec_err(bad_hex: borrow Str, want_kind: Int): Bool {
    let b = from_hex(bad_hex);
    match pg_numeric_decode_dec128(b, 0, bytes_len(b)) {
        Err(DecimalError::NaNOrInfinity) => want_kind == 1,
        Err(DecimalError::BadWireNumeric) => want_kind == 2,
        Err(DecimalError::InvalidScale) => want_kind == 3,
        Err(DecimalError::Overflow) => want_kind == 4,
        _ => false,
    }
}

fn test_21_vectors_and_noncanon(): Bool {
    // 1..10 positive & zero hex vectors (Section 7.10)
    if !check_vec_ok("0", "0000000000000000", false, 0, 0, 0) { return false; }
    if !check_vec_ok("0.00", "0000000000000002", false, 0, 0, 2) { return false; }
    if !check_vec_ok("-0.00", "0000000000000002", false, 0, 0, 2) { return false; }
    if !check_vec_ok("1", "00010000000000000001", false, 0, 1, 0) { return false; }
    if !check_vec_ok("-1", "00010000400000000001", true, 0, 1, 0) { return false; }
    if !check_vec_ok("0.1", "0001ffff0000000103e8", false, 0, 1, 1) { return false; }
    if !check_vec_ok("0.0001", "0001ffff000000040001", false, 0, 1, 4) { return false; }
    if !check_vec_ok("10000", "00010001000000000001", false, 0, 10000, 0) { return false; }
    if !check_vec_ok("12345.67", "0003000100000002000109291a2c", false, 0, 1234567, 2) { return false; }
    if !check_vec_ok("999999999999999999999999999999999999", "0009000800000000270f270f270f270f270f270f270f270f270f", false, 999999999999999999, 999999999999999999, 0) { return false; }
    // 11..21 error vectors (Section 7.10)
    if !check_vec_err("00000000c0000000", 1) { return false; }
    if !check_vec_err("00000000d0000000", 1) { return false; }
    if !check_vec_err("00000000f0000000", 1) { return false; }
    if !check_vec_err("000100000000", 2) { return false; }
    if !check_vec_err("0001000000000000", 2) { return false; }
    if !check_vec_err("0001000000000000000100", 2) { return false; }
    if !check_vec_err("00010000000000002710", 2) { return false; }
    if !check_vec_err("0000000012340000", 2) { return false; }
    if !check_vec_err("000000000000001d", 3) { return false; }
    if !check_vec_err("0001fff80000001c0001", 3) { return false; }
    if !check_vec_err("00010009000000000001", 4) { return false; }
    // Non-canonical rejections
    if !check_vec_err("0000000100000000", 2) { return false; }
    if !check_vec_err("0000000040000000", 2) { return false; }
    if !check_vec_err("000200010000000000000001", 2) { return false; }
    if !check_vec_err("000200010000000000010000", 2) { return false; }
    if !check_vec_err("00010000c00000000001", 2) { return false; }
    if !check_vec_err("0000000000004000", 2) { return false; }
    if !check_vec_err("0001000000000000ffff", 2) { return false; }
    true
}

fn test_params_rows_and_json(): Bool {
    let d = match dec128_parse_str("-12345.67") { Ok(x) => x, Err(_) => { return false; } };
    var params = pg_params_new();
    if !(pg_params_push_numeric(params, d) is Ok(1)) { return false; }
    if pg_params_count(params) != 1 || widen(bytes_get(params, 2)) != 1 { return false; }

    var bin_cell = bytes_with_cap(32);
    if !(pg_numeric_encode_dec128(bin_cell, d) is Ok(14)) { return false; }
    let txt_cell = bytes_from_str("9876543210.0125");
    let nan_cell = bytes_from_str("NaN");
    var body = bytes_with_cap(96);
    bytes_push_be(body, 2, 3);
    bytes_push_be(body, 4, bytes_len(bin_cell));
    bytes_push_copy(body, bin_cell, 0, bytes_len(bin_cell));
    bytes_push_be(body, 4, bytes_len(txt_cell));
    bytes_push_copy(body, txt_cell, 0, bytes_len(txt_cell));
    bytes_push_be(body, 4, bytes_len(nan_cell));
    bytes_push_copy(body, nan_cell, 0, bytes_len(nan_cell));
    var data = bytes_with_cap(128);
    var offs = bytes_with_cap(32);
    if !(pg_rows_push_into(data, offs, body, 0, bytes_len(body)) is Ok(3)) { return false; }
    let rows = pg_rows_finish(3, 1, 0, bytes_new(0), data, offs);
    let rb = match pg_rows_dec128(rows, 0, 0) { Ok(x) => dec128_parts(x), Err(_) => { return false; } };
    let rt = match pg_rows_dec128(rows, 0, 1) { Ok(x) => dec128_parts(x), Err(_) => { return false; } };
    let rn = match pg_rows_dec128(rows, 0, 2) { Err(DecimalError::NaNOrInfinity) => true, _ => false };
    if !rb.neg || rb.lo != 1234567 || rb.scale != 2 || rt.neg || rt.lo != 98765432100125 || rt.scale != 4 || !rn {
        return false;
    }

    // Canonical JSON via jd_get_str_into, js_str_into, js_num_end
    var jw = bytes_with_cap(64);
    io_w_text(jw, "{\"amt\":");
    if !(pg_json_write_dec128(jw, d) is Ok(_)) { return false; }
    io_w_text(jw, "}");
    var sc = jd_schema(4);
    let f_amt = jd_add_str(sc, -1, "amt", 0, 64);
    let obj = jd_decode(sc, jw, 1);
    if !jd_ok(obj) { return false; }
    var scratch = bytes_with_cap(64);
    let dj = match pg_json_decode_field_into(obj, f_amt, scratch) { Ok(x) => dec128_parts(x), Err(_) => { return false; } };
    if !dj.neg || dj.lo != 1234567 || dj.scale != 2 { return false; }

    let q_tok = bytes_from_str("  \"999999999999999999999.1234\"");
    let u_tok = bytes_from_str("  -0.00012500");
    let bad_e = bytes_from_str("1e5");
    let dq = match pg_json_parse_token(q_tok, 0, scratch) { Ok(x) => dec128_parts(x), Err(_) => { return false; } };
    let du = match pg_json_parse_token(u_tok, 0, scratch) { Ok(x) => dec128_parts(x), Err(_) => { return false; } };
    let be = match pg_json_parse_token(bad_e, 0, scratch) { Err(DecimalError::BadText) => true, _ => false };
    dq.hi == 9999999 && dq.lo == 999999999999991234 && dq.scale == 4 && du.neg && du.lo == 12500 && du.scale == 8 && be
}

fn rng_next(s: Int): Int { ((s * 1103515245) + 12345) & 2147483647 }

fn gen_limb(seed: Int, max_digits: Int): Int {
    var st = seed;
    var acc = 0;
    var i = 0;
    while i < max_digits {
        st = rng_next(st);
        acc = acc * 10 + ((st >> 8) % 10);
        i = i + 1;
    }
    acc
}

fn check_and_emit_one(d: Decimal128, wire: var Bytes, jbuf: var Bytes, scratch: var Bytes): Bool {
    let p0 = dec128_parts(d);
    bytes_clear(wire);
    let wn = match pg_numeric_encode_dec128(wire, d) { Ok(n) => n, Err(_) => { return false; } };
    let d2 = match pg_numeric_decode_dec128(wire, 0, wn) { Ok(x) => x, Err(_) => { return false; } };
    let p2 = dec128_parts(d2);
    if p2.neg != p0.neg || p2.hi != p0.hi || p2.lo != p0.lo || p2.scale != p0.scale { return false; }

    bytes_clear(jbuf);
    if !(pg_json_write_dec128(jbuf, d) is Ok(_)) { return false; }
    let dj = match pg_json_parse_token(jbuf, 0, scratch) { Ok(x) => x, Err(_) => { return false; } };
    let pj = dec128_parts(dj);
    if pj.neg != p0.neg || pj.hi != p0.hi || pj.lo != p0.lo || pj.scale != p0.scale { return false; }

    let nd = bytes_get_be(wire, 0, 2);
    let wt = widen(bytes_get_i16(wire, 2));
    let sg = bytes_get_be(wire, 4, 2);
    let ds = bytes_get_be(wire, 6, 2);
    var p_a = 0;
    var p_b = 0;
    var p_c = 0;
    var k = 0;
    while k < nd {
        let dig = widen(bytes_get_i16(wire, 8 + 2 * k));
        if k < 4 { p_a = p_a * 10000 + dig; }
        else if k < 8 { p_b = p_b * 10000 + dig; }
        else { p_c = p_c * 10000 + dig; }
        k = k + 1;
    }
    print(if p0.neg { 1 } else { 0 }, p0.hi, p0.lo, p0.scale, nd, wt, sg, ds, p_a, p_b, p_c);
    true
}

fn run_1500_random(): Bool {
    var rng = 20261229;
    var wire = bytes_with_cap(64);
    var jbuf = bytes_with_cap(64);
    var scratch = bytes_with_cap(64);
    var i = 0;
    while i < 1500 {
        rng = rng_next(rng);
        let sc = (rng >> 4) % 29;
        rng = rng_next(rng);
        let neg = ((rng >> 7) & 1) == 1;
        rng = rng_next(rng);
        let shape = (rng >> 5) % 6;
        var hi = 0;
        var lo = 0;
        if shape == 1 {
            lo = gen_limb(rng, 1 + ((rng >> 3) % 9));
        } else if shape == 2 {
            lo = gen_limb(rng, 10 + ((rng >> 3) % 9));
        } else if shape == 3 {
            hi = gen_limb(rng, 1 + ((rng >> 3) % 9));
            lo = gen_limb(rng_next(rng), 18);
        } else if shape == 4 {
            hi = gen_limb(rng, 18);
            lo = gen_limb(rng_next(rng), 18);
        } else if shape == 5 {
            lo = (1 + ((rng >> 4) % 9999)) * 1000000;
            if ((rng >> 10) & 1) == 1 { hi = 1 + ((rng >> 3) % 9999); }
        }
        let d = match dec128_from_parts(Dec128Parts { neg: neg, hi: hi, lo: lo, scale: sc }) {
            Ok(x) => x,
            Err(_) => { return false; },
        };
        if !check_and_emit_one(d, wire, jbuf, scratch) { return false; }
        i = i + 1;
    }
    true
}

pub fn main() {
    if !test_21_vectors_and_noncanon() { print("BAD_21"); return {}; }
    if !test_params_rows_and_json() { print("BAD_JSON"); return {}; }
    if !run_1500_random() { print("BAD_1500"); return {}; }
    print("T6_OK");
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "t6 interp failed\n{}", report(&interp_out));
    let interp_txt = text(&interp_out.stdout);
    assert!(interp_txt.trim_end().ends_with("T6_OK"), "t6 interp did not finish OK:\n{interp_txt}");

    let o2_out = compile_and_run_c(&src, &dir, "t6_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "t6 O2 failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout), interp_txt, "t6 C -O2 diverged from interp");
    assert_zero_live(&o2_out, "t6_o2");

    let san_out = compile_and_run_c(&src, &dir, "t6_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "t6 ASan failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout), interp_txt, "t6 C ASan diverged from interp");
    assert_zero_live(&san_out, "t6_san");
    no_findings(&san_out);

    // Independently verify ALL 1,500 emitted PostgreSQL NUMERIC frames against Python3 decimal.Decimal(prec=80).
    let py_script = r#"
import sys
from decimal import Decimal, getcontext
getcontext().prec = 80

lines = [l.strip() for l in sys.stdin if l.strip()]
assert lines[-1] == "T6_OK", f"missing T6_OK: {lines[-1]}"
rows = lines[:-1]
assert len(rows) == 1500, f"expected 1500 rows, got {len(rows)}"

for idx, line in enumerate(rows):
    parts = [int(x) for x in line.split()]
    neg, hi, lo, sc, nd, wt, sg, ds, p_a, p_b, p_c = parts
    mag = hi * 10**18 + lo
    val = Decimal(mag) / (Decimal(10) ** sc)
    if neg:
        val = -val
    # Expected Postgres NBASE=10000 wire encoding via exact Decimal arithmetic:
    if mag == 0:
        exp_nd, exp_wt, exp_sg, exp_ds, exp_digs = 0, 0, 0, sc, []
    else:
        s36 = f"{mag:036d}"
        int_s = s36[:36 - sc]
        frac_s = s36[36 - sc:]
        int_pad = (-len(int_s)) % 4
        frac_pad = (-len(frac_s)) % 4
        padded = ("0" * int_pad) + int_s + frac_s + ("0" * frac_pad)
        int_groups = (len(int_s) + int_pad) // 4
        groups = [int(padded[i:i+4]) for i in range(0, len(padded), 4)]
        first = next(i for i, g in enumerate(groups) if g != 0)
        last = len(groups) - 1 - next(i for i, g in enumerate(reversed(groups)) if g != 0)
        exp_digs = groups[first:last+1]
        exp_nd = len(exp_digs)
        exp_wt = int_groups - 1 - first
        exp_sg = 0x4000 if neg else 0x0000
        exp_ds = sc
        # Cross-check exact Decimal value reconstructed from exp_digs and exp_wt:
        rec = Decimal(0)
        for k, d in enumerate(exp_digs):
            rec += Decimal(d) * (Decimal(10000) ** (exp_wt - k))
        if exp_sg == 0x4000:
            rec = -rec
        assert rec == val, f"row {idx}: oracle mismatch {rec} != {val}"
    ea, eb, ec = 0, 0, 0
    for k, d in enumerate(exp_digs):
        if k < 4:
            ea = ea * 10000 + d
        elif k < 8:
            eb = eb * 10000 + d
        else:
            ec = ec * 10000 + d
    assert (nd, wt, sg, ds, p_a, p_b, p_c) == (exp_nd, exp_wt, exp_sg, exp_ds, ea, eb, ec), (
        f"row {idx} ({val}): got {(nd, wt, sg, ds, p_a, p_b, p_c)} != exp {(exp_nd, exp_wt, exp_sg, exp_ds, ea, eb, ec)}"
    )
print("PYTHON_ORACLE_1500_OK")
"#;
    let mut py = Command::new("python3")
        .arg("-c")
        .arg(py_script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3");
    py.stdin
        .as_mut()
        .unwrap()
        .write_all(interp_txt.as_bytes())
        .expect("write python3 stdin");
    let py_out = py.wait_with_output().expect("wait python3");
    assert!(py_out.status.success(), "python3 oracle failed\n{}", report(&py_out));
    assert_eq!(text(&py_out.stdout).trim(), "PYTHON_ORACLE_1500_OK");

    // Also exercise `pg_json_decode_field_str` (`jd_get_str` + `dec128_parse_str`) on interp, C -O2, and ASan.
    let src_str = dir.join("field_str.cm");
    fs::write(
        &src_str,
        r#"import std.data;
import std.jsondecode;
import std.decimal.decimal;
import std.postgres.numeric;

pub fn main() {
    var sc = jd_schema(2);
    let f = jd_add_str(sc, -1, "price", 0, 64);
    let obj = jd_decode(sc, bytes_from_str("{\"price\":\"-98765432109876543210.123456\"}"), 1);
    let d = match pg_json_decode_field_str(obj, f) { Ok(x) => dec128_parts(x), Err(_) => { print("ERR"); return {}; } };
    if d.neg && d.hi == 98765432 && d.lo == 109876543210123456 && d.scale == 6 { print("FIELD_STR_OK"); }
    else { print("MISMATCH"); }
}
"#,
    )
    .unwrap();
    let si = run_bin(&[src_str.to_str().unwrap()], &[], scaled(60));
    assert!(si.status.success() && text(&si.stdout).trim() == "FIELD_STR_OK", "{}", report(&si));
    let so2 = compile_and_run_c(&src_str, &dir, "fstr_o2", O2_FLAGS, &[]);
    assert!(so2.status.success() && text(&so2.stdout).trim() == "FIELD_STR_OK", "{}", report(&so2));
    let ssan = compile_and_run_c(&src_str, &dir, "fstr_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(ssan.status.success() && text(&ssan.stdout).trim() == "FIELD_STR_OK", "{}", report(&ssan));
    no_findings(&ssan);
}
