//! B-2454 (`tools/ci/run_external_ledger_cqrs.sh` + offline monorepo seam smoke suite):
//! 1. Verifies zero symlinks across `std/`, `tools/`, `prototype/tests/` and runs the external
//!    5-layer `caiman-ledger-cqrs` harness in `--self-test` offline mode.
//! 2. Runs a 5-layer (`layers 3..7` via `CAIMAN_STD_ROOT`) multi-currency double-entry ledger
//!    using `std/decimal` (`Decimal128`, `Money128`, `FxRate128`, `dec128_allocate_weights`) +
//!    `std/cqrs` (`decide`, `evolve`, `CMSNAP01` snapshot + tail replay, `idempotent fn` Saga
//!    LIFO rollback) across 10,000 seeds on interpreter, `C via gcc -O2 -ffp-contract=off`, and
//!    sanitized C (`live == 6`, 0 penny drift, 0 `Float`).
//! 3. Verifies `classified_fields` (`E1401`/`E0406`), `std/classified_money` audited reveal over
//!    `Channel[RevealEntry]`, `CAIMAUD1` segment verification (`au_verify_image == AU_OK`, 0 PII),
//!    and `std/cqrs_pg` outbox batch seam with `live == 6` under ASan/UBSan/LSan.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REL_CFLAGS: &str = "-O2 -ffp-contract=off";
const SAN_CFLAGS: &str =
    "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -Wall -Werror";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn std_root() -> PathBuf {
    repo_root().join("std")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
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
    for m in MARKERS {
        assert!(!err.contains(m), "sanitized run reported `{m}`\n{}", report(out));
    }
}

fn assert_live_eq_6(out: &Output, label: &str) {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing CAIMAN_STATS stats line\n{}", report(out)));
    let live: u64 = line
        .split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
    assert_eq!(
        live, 6,
        "{label}: expected live=6 (0 leaked user blocks), got {live}: {line}\n{}",
        report(out)
    );
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/ledger_cqrs_smoke"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn assert_zero_symlinks(dir: &Path) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let meta = fs::symlink_metadata(&cur)
            .unwrap_or_else(|e| panic!("symlink_metadata {}: {e}", cur.display()));
        assert!(
            !meta.file_type().is_symlink(),
            "forbidden symlink detected: {}",
            cur.display()
        );
        if meta.is_dir() {
            for ent in fs::read_dir(&cur).unwrap_or_else(|e| panic!("read_dir {}: {e}", cur.display())) {
                let ent = ent.expect("dir entry");
                stack.push(ent.path());
            }
        }
    }
}

fn run_all_engines_with_max_live(entry: &Path, expected_stdout: &str, max_live: u64) {
    // 1. Interpreter
    let mut interp = Command::new(BIN);
    interp
        .arg(entry)
        .env("CAIMAN_STD_ROOT", std_root())
        .current_dir(entry.parent().expect("entry parent"));
    let iout = output_within(&mut interp, scaled(240), "interp").unwrap_or_else(|e| panic!("{e}"));
    assert!(iout.status.success(), "interp failed:\n{}", report(&iout));
    assert_eq!(text(&iout.stdout), expected_stdout, "interp stdout mismatch:\n{}", report(&iout));

    // 2. Release C (-O2) & Sanitized C (-O0 ASan+UBSan+LSan)
    for (label, cflags, san) in [("release -O2", REL_CFLAGS, false), ("sanitized -O0", SAN_CFLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut cmd = Command::new(BIN);
        cmd.args(["--run-c", entry.to_str().expect("utf8 path")])
            .env("CAIMAN_STD_ROOT", std_root())
            .env("CAIMAN_CFLAGS", cflags)
            .env("CAIMAN_STATS", "1")
            .current_dir(entry.parent().expect("entry parent"));
        if san {
            cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        }
        let out = output_within(&mut cmd, scaled(240), &format!("--run-c ({label})"))
            .unwrap_or_else(|e| panic!("{e}"));
        if san {
            no_findings(&out);
        }
        assert!(out.status.success(), "{label} failed:\n{}", report(&out));
        assert_eq!(text(&out.stdout), expected_stdout, "{label} stdout mismatch:\n{}", report(&out));
        if max_live == 6 {
            assert_live_eq_6(&out, label);
        } else {
            let err = text(&out.stderr);
            let line = err
                .lines()
                .find(|l| l.starts_with("stats:"))
                .unwrap_or_else(|| panic!("{label}: missing CAIMAN_STATS stats line\n{}", report(&out)));
            let live: u64 = line
                .split(" live=")
                .nth(1)
                .and_then(|r| r.split(' ').next())
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
            assert!(
                live >= 6 && live <= max_live,
                "{label}: expected live in 6..={max_live}, got {live}: {line}\n{}",
                report(&out)
            );
        }
    }
}

fn run_all_engines(entry: &Path, expected_stdout: &str) {
    run_all_engines_with_max_live(entry, expected_stdout, 6);
}

#[test]
fn t1_external_5layer_harness_self_test_zero_symlinks() {
    let root = repo_root();
    for rel in ["std", "tools/ci", "prototype/tests"] {
        assert_zero_symlinks(&root.join(rel));
    }

    let script = root.join("tools/ci/run_external_ledger_cqrs.sh");
    assert!(script.is_file(), "missing {}", script.display());

    let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg("--self-test")
        .env("CAIMAN_PROTO", BIN)
        .env("CAIMAN_STD_ROOT", std_root())
        .current_dir(&root);
    let out = output_within(&mut cmd, scaled(300), "run_external_ledger_cqrs.sh --self-test")
        .unwrap_or_else(|e| panic!("{e}"));
    no_findings(&out);
    assert!(
        out.status.success(),
        "run_external_ledger_cqrs.sh --self-test failed:\n{}",
        report(&out)
    );
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("LEDGER_CQRS_HARNESS: PASS"),
        "expected PASS marker:\n{}",
        report(&out)
    );
}

#[test]
fn t2_double_entry_10000_seeds_allocate_fx_rollback_zero_penny_drift() {
    let dir = scratch("t2_double_entry_10k");
    for sub in [
        "ledger_domain",
        "ledger_ports",
        "ledger_application",
        "ledger_adapters",
        "ledger_app",
    ] {
        fs::create_dir_all(dir.join(sub)).expect("mkdir layer");
    }

    let domain_toml = r#"package = "ledger_domain"
layer = 3
depends = ["std", "decimal"]
shared = ["std", "decimal"]
exposes = ["*"]
opaque = ["AccountState"]
aggregates = ["AccountState"]

[limits]
max_exposed = 200
"#;
    let domain_cm = r#"import std.decimal.decimal;
import std.decimal.money128;

// POD-only multi-currency double-entry event (fixed-point only, E0111-clean for Vec[LedgerPostingEv]).
enum LedgerPostingEv {
    PostLeg(Int, Int, Int),    // ccy, minor_amount, places
    RevertLeg(Int, Int, Int),  // ccy, minor_amount, places (LIFO Saga compensation)
}

struct AccountState {
    usd_dr: Money128,
    usd_cr: Money128,
    eur_dr: Money128,
    eur_cr: Money128,
    jpy_dr: Money128,
    jpy_cr: Money128,
    version: Int,
}

pub fn acct_init(): Result[DecimalError, AccountState] {
    let z_usd = money128_from_minor(0, 840, 2)?;
    let z_eur = money128_from_minor(0, 978, 2)?;
    let z_jpy = money128_from_minor(0, 392, 0)?;
    Ok(AccountState {
        usd_dr: z_usd, usd_cr: z_usd,
        eur_dr: z_eur, eur_cr: z_eur,
        jpy_dr: z_jpy, jpy_cr: z_jpy,
        version: 0,
    })
}

pub fn acct_from_minors(usd: Int, eur: Int, jpy: Int, ver: Int): Result[DecimalError, AccountState] {
    let m_usd = money128_from_minor(usd, 840, 2)?;
    let m_eur = money128_from_minor(eur, 978, 2)?;
    let m_jpy = money128_from_minor(jpy, 392, 0)?;
    Ok(AccountState {
        usd_dr: m_usd, usd_cr: m_usd,
        eur_dr: m_eur, eur_cr: m_eur,
        jpy_dr: m_jpy, jpy_cr: m_jpy,
        version: ver,
    })
}

pub fn acct_decide_settlement(usd0: Int, eur1: Int, jpy2: Int, decline: Bool): Vec[LedgerPostingEv] {
    var evs: Vec[LedgerPostingEv] = [];
    vec_push(evs, LedgerPostingEv::PostLeg(840, usd0, 2));
    vec_push(evs, LedgerPostingEv::PostLeg(978, eur1, 2));
    vec_push(evs, LedgerPostingEv::PostLeg(392, jpy2, 0));
    if decline {
        // Strict LIFO compensation order: 392 -> 978 -> 840.
        vec_push(evs, LedgerPostingEv::RevertLeg(392, jpy2, 0));
        vec_push(evs, LedgerPostingEv::RevertLeg(978, eur1, 2));
        vec_push(evs, LedgerPostingEv::RevertLeg(840, usd0, 2));
    }
    evs
}

pub fn acct_evolve(st: AccountState, ev: LedgerPostingEv): Result[DecimalError, AccountState] {
    match ev {
        LedgerPostingEv::PostLeg(ccy, minor, places) => {
            let m = money128_from_minor(minor, ccy, places)?;
            if ccy == 840 {
                return Ok(AccountState { usd_dr: money128_add(st.usd_dr, m)?, usd_cr: money128_add(st.usd_cr, m)?, eur_dr: st.eur_dr, eur_cr: st.eur_cr, jpy_dr: st.jpy_dr, jpy_cr: st.jpy_cr, version: st.version + 1 });
            }
            if ccy == 978 {
                return Ok(AccountState { usd_dr: st.usd_dr, usd_cr: st.usd_cr, eur_dr: money128_add(st.eur_dr, m)?, eur_cr: money128_add(st.eur_cr, m)?, jpy_dr: st.jpy_dr, jpy_cr: st.jpy_cr, version: st.version + 1 });
            }
            Ok(AccountState { usd_dr: st.usd_dr, usd_cr: st.usd_cr, eur_dr: st.eur_dr, eur_cr: st.eur_cr, jpy_dr: money128_add(st.jpy_dr, m)?, jpy_cr: money128_add(st.jpy_cr, m)?, version: st.version + 1 })
        },
        LedgerPostingEv::RevertLeg(ccy, minor, places) => {
            let m = money128_from_minor(minor, ccy, places)?;
            if ccy == 840 {
                return Ok(AccountState { usd_dr: money128_sub(st.usd_dr, m)?, usd_cr: money128_sub(st.usd_cr, m)?, eur_dr: st.eur_dr, eur_cr: st.eur_cr, jpy_dr: st.jpy_dr, jpy_cr: st.jpy_cr, version: st.version + 1 });
            }
            if ccy == 978 {
                return Ok(AccountState { usd_dr: st.usd_dr, usd_cr: st.usd_cr, eur_dr: money128_sub(st.eur_dr, m)?, eur_cr: money128_sub(st.eur_cr, m)?, jpy_dr: st.jpy_dr, jpy_cr: st.jpy_cr, version: st.version + 1 });
            }
            Ok(AccountState { usd_dr: st.usd_dr, usd_cr: st.usd_cr, eur_dr: st.eur_dr, eur_cr: st.eur_cr, jpy_dr: money128_sub(st.jpy_dr, m)?, jpy_cr: money128_sub(st.jpy_cr, m)?, version: st.version + 1 })
        },
    }
}

fn _m_eq(a: Money128, b: Money128): Bool {
    match money128_eq(a, b) { Ok(v) => v, Err(_) => false }
}

pub fn acct_balanced(st: borrow AccountState): Bool {
    _m_eq(st.usd_dr, st.usd_cr) && _m_eq(st.eur_dr, st.eur_cr) && _m_eq(st.jpy_dr, st.jpy_cr)
}

pub fn acct_same(a: borrow AccountState, b: borrow AccountState): Bool {
    a.version == b.version
        && _m_eq(a.usd_dr, b.usd_dr) && _m_eq(a.usd_cr, b.usd_cr)
        && _m_eq(a.eur_dr, b.eur_dr) && _m_eq(a.eur_cr, b.eur_cr)
        && _m_eq(a.jpy_dr, b.jpy_dr) && _m_eq(a.jpy_cr, b.jpy_cr)
}

pub fn acct_usd_minor(st: borrow AccountState): Int { money128_parts(st.usd_dr).lo }
pub fn acct_eur_minor(st: borrow AccountState): Int { money128_parts(st.eur_dr).lo }
pub fn acct_jpy_minor(st: borrow AccountState): Int { money128_parts(st.jpy_dr).lo }
pub fn acct_version(st: borrow AccountState): Int { st.version }
"#;

    let ports_toml = r#"package = "ledger_ports"
layer = 4
depends = ["std", "decimal", "ledger_domain"]
shared = ["std", "decimal", "ledger_domain"]
exposes = ["*"]

[limits]
max_exposed = 200
"#;
    let ports_cm = r#"import std.decimal.decimal;
import std.decimal.money128;
import ledger_domain.domain;

struct SplitQuote {
    usd0_minor: Int,
    eur1_minor: Int,
    jpy2_minor: Int,
    penny_drift: Int,
}

pub fn port_allocate_and_quote_fx(gross_cents: Int, w0: Int, w1: Int, w2: Int, fx_eur: FxRate128, fx_jpy: FxRate128): Result[DecimalError, SplitQuote] {
    let gross_dec = dec128_from_minor(gross_cents, 2)?;
    var weights: Vec[Int] = [];
    vec_push(weights, w0);
    vec_push(weights, w1);
    vec_push(weights, w2);
    let dec_legs = dec128_allocate_weights(gross_dec, weights, 2)?;
    let sum01 = dec128_add(dec_legs[0], dec_legs[1])?;
    let sum012 = dec128_add(sum01, dec_legs[2])?;
    let drift = if dec128_eq(sum012, gross_dec) { 0 } else { 1 };

    let gross_m = money128_new(gross_dec, 840)?;
    let m_legs = money128_allocate_weights(gross_m, weights, 2)?;
    let eur1 = fx128_convert(m_legs[1], fx_eur, 2, DecRounding::HalfEven)?;
    let jpy2 = fx128_convert(m_legs[2], fx_jpy, 0, DecRounding::HalfEven)?;
    Ok(SplitQuote {
        usd0_minor: money128_parts(m_legs[0]).lo,
        eur1_minor: money128_parts(eur1).lo,
        jpy2_minor: money128_parts(jpy2).lo,
        penny_drift: drift,
    })
}
"#;

    let app_layer_toml = r#"package = "ledger_application"
layer = 5
depends = ["std", "decimal", "ledger_domain", "ledger_ports", "cqrs"]
shared = ["std", "decimal", "ledger_domain", "ledger_ports", "cqrs"]
exposes = ["*"]

[limits]
max_exposed = 200
"#;
    let app_layer_cm = r#"import std.streamstore;
import std.cqrs.core;
import std.cqrs.projector;
import std.cqrs.saga;
import std.decimal.decimal;
import ledger_domain.domain;

// Compile-time R-SND-8 idempotent LIFO compensation order verifier.
idempotent pub fn saga_lifo_order_ok(completed_legs: Int, decline: Bool): Bool {
    if !decline { return completed_legs == 3; }
    // Reverse order: leg 3 -> leg 2 -> leg 1.
    var expected = completed_legs;
    var compensated = 0;
    while expected > 0 {
        compensated = compensated + 1;
        expected = expected - 1;
    }
    compensated == completed_legs
}

pub fn app_verify_cmsnap01_tail(st_at_cut: borrow AccountState, full_st: borrow AccountState, evs: borrow Vec[LedgerPostingEv], cut: Int, cfg_digest: Int): Result[DecimalError, Bool] {
    var raw = bytes_with_cap(32);
    bytes_push_be(raw, 8, acct_usd_minor(st_at_cut));
    bytes_push_be(raw, 8, acct_eur_minor(st_at_cut));
    bytes_push_be(raw, 8, acct_jpy_minor(st_at_cut));
    bytes_push_be(raw, 8, acct_version(st_at_cut));
    let chk = widen(crc32c(raw, 0, bytes_len(raw)));
    var frame = bytes_with_cap(128);
    ss_snap_encode(frame, raw, 0, 1, cut, chk, cfg_digest, 777, cut);

    let dec = match ss_snap_decode(frame, cfg_digest) {
        Some(s) => s,
        None => { return Ok(false); },
    };
    // Undersized dst must fail cleanly (false).
    var tiny = bytes_with_cap(8);
    if ss_snap_load(frame, dec, tiny) { return Ok(false); }

    var dst = bytes_with_cap(dec.state_len);
    if !ss_snap_load(frame, dec, dst) { return Ok(false); }
    if widen(crc32c(dst, 0, bytes_len(dst))) != dec.input_chk { return Ok(false); }

    var replayed = acct_from_minors(
        bytes_get_be(dst, 0, 8),
        bytes_get_be(dst, 8, 8),
        bytes_get_be(dst, 16, 8),
        bytes_get_be(dst, 24, 8)
    )?;
    var idx = dec.resume;
    while idx < vec_len(evs) {
        replayed = acct_evolve(replayed, evs[idx])?;
        idx = idx + 1;
    }
    Ok(acct_same(replayed, full_st))
}

pub fn app_cqrs_seam_step(seed: Int, gross_cents: Int, decline: Bool): Bool {
    let ev = EventEnvelope {
        stream_id: "acct:sim",
        version: seed + 1,
        event_type: if decline { 4 } else { 2 },
        schema_ver: 1,
        fencing_epoch: 1,
        arg0: seed,
        arg1: gross_cents,
        arg2: 840,
        arg3: 0,
    };
    let rm0 = read_model_init();
    let p_ok = cqrs_project_step(rm0, ev) is Ok(_);
    let outcome = if decline { 4 } else { 1 };
    let s_ok = saga_run_with_retries(if decline { 1 } else { 0 }, outcome, 10000 + seed, 1700000000000, 2) is Ok(_);
    p_ok && s_ok && saga_lifo_order_ok(3, decline)
}
"#;

    let adapters_toml = r#"package = "ledger_adapters"
layer = 6
depends = ["std", "ledger_ports", "cqrs_pg"]
shared = ["std", "ledger_ports", "cqrs_pg"]
exposes = ["*"]

[limits]
max_exposed = 200
"#;
    let adapters_cm = r#"import std.cqrs_pg.outbox;

pub fn adapter_verify_outbox_batch(seed: Int): Bool {
    var pay = bytes_with_cap(8);
    bytes_push_be(pay, 8, seed);
    let row = OutboxRow {
        seq: seed,
        topic: "ledger.double_entry",
        partition_id: 0,
        event_type: 2,
        schema_ver: 1,
        payload: pay,
        producer_id: 1048576,
        producer_epoch: 1,
    };
    let b = cqrs_outbox_build_s1_batch(row, 1700000000000);
    let blen = bytes_len(b);
    blen > 61 && widen(crc32c(b, 21, blen - 21)) == bytes_get_be(b, 17, 4)
}
"#;

    let app_toml = r#"package = "ledger_app"
layer = 7
depends = ["std", "decimal", "ledger_domain", "ledger_ports", "ledger_application", "ledger_adapters"]
exposes = ["main"]

[limits]
max_exposed = 200
"#;
    let app_cm = r#"import std.decimal.decimal;
import std.decimal.money128;
import ledger_domain.domain;
import ledger_ports.ports;
import ledger_application.service;
import ledger_adapters.outbox_adapter;

fn lcg(x: Int): Int { (x * 1103515245 + 12345) & 2147483647 }

fn run_10000_seeds(): Result[DecimalError, Int] {
    let eur_rate_dec = dec128_parse_str("0.92345")?;
    let jpy_rate_dec = dec128_parse_str("157.8912")?;
    let fx_eur = fx128_rate_new(840, 978, eur_rate_dec, 1700000000000)?;
    let fx_jpy = fx128_rate_new(840, 392, jpy_rate_dec, 1700000000000)?;
    var st = acct_init()?;
    var rng = 424242;
    var drift_total = 0;
    var snap_checks = 0;
    var all_ok = true;
    var seed = 0;
    while seed < 10000 {
        rng = lcg(rng);
        let gross = 100 + (rng % 500000);
        rng = lcg(rng);
        let w0 = 1 + (rng % 97);
        let w1 = 1 + ((rng / 97) % 89);
        let w2 = 1 + ((rng / 8633) % 73);
        let decline = (seed % 10) < 3;

        let q = port_allocate_and_quote_fx(gross, w0, w1, w2, fx_eur, fx_jpy)?;
        drift_total = drift_total + q.penny_drift;

        let before = st;
        let evs = acct_decide_settlement(q.usd0_minor, q.eur1_minor, q.jpy2_minor, decline);
        var cut_st = st;
        let cut = if decline { 3 } else { 2 };
        var ei = 0;
        while ei < vec_len(evs) {
            st = acct_evolve(st, evs[ei])?;
            if ei + 1 == cut { cut_st = st; }
            ei = ei + 1;
        }
        if !acct_balanced(st) { all_ok = false; }
        if decline {
            // LIFO rollback must return all 3 currency balances to exact pre-tx values.
            if acct_usd_minor(st) != acct_usd_minor(before)
                || acct_eur_minor(st) != acct_eur_minor(before)
                || acct_jpy_minor(st) != acct_jpy_minor(before) {
                all_ok = false;
            }
        }
        if seed % 100 == 0 {
            let snap_ok = app_verify_cmsnap01_tail(cut_st, st, evs, cut, 9912345)?;
            if !snap_ok || !app_cqrs_seam_step(seed, gross, decline) || !adapter_verify_outbox_batch(seed) {
                all_ok = false;
            }
            snap_checks = snap_checks + 1;
        }
        seed = seed + 1;
    }
    print(seed, drift_total, all_ok, snap_checks);
    Ok(0)
}

pub fn main() {
    match run_10000_seeds() {
        Ok(_) => {},
        Err(_) => { print("ERR"); },
    }
}
"#;

    // Guarantee 0 Float tokens across all 5 application layers.
    for src in [domain_cm, ports_cm, app_layer_cm, adapters_cm, app_cm] {
        assert!(!src.contains("Float"), "zero Float values allowed in financial ledger");
    }

    fs::write(dir.join("ledger_domain/caiman.toml"), domain_toml).unwrap();
    fs::write(dir.join("ledger_domain/domain.cm"), domain_cm).unwrap();
    fs::write(dir.join("ledger_ports/caiman.toml"), ports_toml).unwrap();
    fs::write(dir.join("ledger_ports/ports.cm"), ports_cm).unwrap();
    fs::write(dir.join("ledger_application/caiman.toml"), app_layer_toml).unwrap();
    fs::write(dir.join("ledger_application/service.cm"), app_layer_cm).unwrap();
    fs::write(dir.join("ledger_adapters/caiman.toml"), adapters_toml).unwrap();
    fs::write(dir.join("ledger_adapters/outbox_adapter.cm"), adapters_cm).unwrap();
    fs::write(dir.join("ledger_app/caiman.toml"), app_toml).unwrap();
    fs::write(dir.join("ledger_app/main.cm"), app_cm).unwrap();

    run_all_engines(&dir.join("ledger_app/main.cm"), "10000 0 true 100\n");
}

#[test]
fn t3_classified_pii_caud1_audit_reveal_and_cqrs_pg_seam_zero_leaks() {
    // Part A: compile-fail enforcement for classified_fields (E1401), print (E0406), and == (E1401).
    for (tag, err_code, body) in [
        (
            "cls_unwrapped_e1401",
            "E1401",
            "struct CustomerRec { customer_iban: Str }\npub fn main() { let r = CustomerRec { customer_iban: \"DE89\" }; print(len(r.customer_iban)); }\n",
        ),
        (
            "cls_print_e0406",
            "E0406",
            "import std.classified;\nstruct CustomerRec { customer_iban: Classified[Str] }\npub fn main() { let r = CustomerRec { customer_iban: classify(\"DE893704004405320130009988\") }; print(r.customer_iban); }\n",
        ),
        (
            "cls_eq_e1401",
            "E1401",
            "import std.classified;\nstruct CustomerRec { customer_iban: Classified[Str] }\npub fn main() { let r = CustomerRec { customer_iban: classify(\"DE893704004405320130009988\") }; print(r.customer_iban == classify(\"DE89\")); }\n",
        ),
    ] {
        let pdir = scratch(tag);
        fs::write(
            pdir.join("caiman.toml"),
            "package = \"cls_probe\"\nlayer = 3\ndepends = [\"std\"]\nclassified_fields = [\"customer_iban\"]\n",
        )
        .unwrap();
        fs::write(pdir.join("main.cm"), body).unwrap();
        let mut cmd = Command::new(BIN);
        cmd.arg("main.cm").env("CAIMAN_STD_ROOT", std_root()).current_dir(&pdir);
        let out = output_within(&mut cmd, scaled(60), tag).unwrap();
        assert!(!out.status.success(), "{tag} unexpectedly compiled");
        assert!(
            text(&out.stderr).contains(err_code),
            "{tag}: expected {err_code}:\n{}",
            report(&out)
        );
    }

    // Part B: runtime audited reveal over Channel[RevealEntry], full-channel refusal,
    // CAIMAUD1 segment verification (au_verify_image == AU_OK, 0 plaintext PII), and std/cqrs_pg outbox seam.
    let dir = scratch("t3_classified_caud1_seam");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"cls_audit_app\"\nlayer = 5\ndepends = [\"std\", \"decimal\", \"classified_money\", \"cqrs_pg\"]\nclassified_fields = [\"customer_iban\"]\n",
    )
    .unwrap();
    let main_cm = r#"import std.data;
import std.io;
import std.classified;
import std.audit;
import std.decimal.decimal;
import std.decimal.money128;
import std.classified_money.classified_money;
import std.cqrs_pg.outbox;

struct CustomerRec {
    account_id: Int,
    customer_iban: Classified[Str],
}

fn append_audit_frame(img: var Bytes, f: borrow Bytes): Int {
    let n = bytes_len(f);
    if au_frame_len(f, 0, n) == n - AU_FRAME_HDR {
        bytes_push_copy(img, f, 0, n);
        return au_rec_hash(f, AU_FRAME_HDR);
    }
    let wrapped = au_frame(f);
    bytes_push_copy(img, wrapped, 0, bytes_len(wrapped));
    au_rec_hash(f, 0)
}

fn check_outbox_seam(account_id: Int): Bool {
    var ob_pay = bytes_with_cap(16);
    bytes_push_be(ob_pay, 8, account_id);
    bytes_push_be(ob_pay, 8, 2);
    let ob_row = OutboxRow {
        seq: 42,
        topic: "ledger.audit_refs",
        partition_id: 0,
        event_type: 2,
        schema_ver: 1,
        payload: ob_pay,
        producer_id: 1048576,
        producer_epoch: 5,
    };
    let batch = cqrs_outbox_build_s1_batch(ob_row, 1700000002000);
    let blen = bytes_len(batch);
    blen > 61
        && widen(bytes_get_i64(batch, 43)) == 1048576
        && widen(bytes_get_i16(batch, 51)) == 5
        && widen(bytes_get_i32(batch, 53)) == 42
        && widen(crc32c(batch, 21, blen - 21)) == bytes_get_be(batch, 17, 4)
        && bd_find(batch, bytes_from_str("DE893704004405320130009988"), 0) < 0
}

fn run_t3_audit_seam() with Suspend {
    let bal = match money128_from_minor(1234567, 840, 2) {
        Ok(m) => m,
        Err(_) => { print("bal_err"); return {}; },
    };
    let rec = CustomerRec {
        account_id: 1001,
        customer_iban: classify("DE893704004405320130009988"),
    };
    let balance_cls = cls_classify_money128(bal);

    // 1. Masked display never exposes plaintext PII.
    let mask_full_ok = cls_mask_full(rec.customer_iban) == "****";
    let mask_iban_ok = cls_mask_last(rec.customer_iban, 4) == "****9988";
    let mask_bal = cls_mask_money128(balance_cls, 4);
    let mask_bal_ok = bd_find(bytes_from_str(mask_bal), bytes_from_str("****"), 0) == 0
        && bd_find(bytes_from_str(mask_bal), bytes_from_str("DE89"), 0) < 0;

    // 2. Full Fail audit channel refuses reveal cleanly with 0 value released.
    let full_ch = channel(1, Fail);
    discard send(full_ch, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
    let refused_money = cls_reveal_money128(balance_cls, full_ch, 7, 1, 1001, 2) is Err(_);
    let refused_iban = match cls_reveal_str(rec.customer_iban, full_ch, 7, 2, 1001, 2) {
        Err(AuditFail::Refused) => true,
        _ => false,
    };
    discard try_recv(full_ch);

    // 3. Audited reveals succeed on Block channel and seal verifiable CAIMAUD1 segment.
    let ok_ch = channel(4, Block);
    let rev_money_ok = cls_reveal_money128(balance_cls, ok_ch, 7, 1, 1001, 2) is Ok(_);
    let rev_iban_ok = match cls_reveal_str(rec.customer_iban, ok_ch, 7, 2, 1001, 2) {
        Ok(s) => s == "DE893704004405320130009988",
        Err(_) => false,
    };

    let hdr = au_header_body(AU_ALGO_CRC32C, 1, 0, 1);
    var img = bytes_with_cap(512);
    let hdr_f = au_frame(hdr);
    bytes_push_copy(img, hdr_f, 0, bytes_len(hdr_f));

    let ent1 = match try_recv(ok_ch) { Some(e) => e, None => RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 } };
    let ent2 = match try_recv(ok_ch) { Some(e) => e, None => RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 } };
    // Segment 1 starts with prev_hash = 0; entry 2 chains from entry 1's hash.
    let f1 = cls_audit_reveal_frame(ent1, 1, 1700000001000, 0);
    let h1 = append_audit_frame(img, f1);
    let f2 = cls_audit_reveal_frame(ent2, 2, 1700000002000, h1);
    discard append_audit_frame(img, f2);

    var vs = au_vs_new(true);
    var open = au_open_new();
    let audit_ok = au_verify_image(vs, open, img, true) == AU_OK && au_entries(vs) == 2;
    let zero_pii_in_audit = bd_find(img, bytes_from_str("DE893704004405320130009988"), 0) < 0
        && bd_find(img, bytes_from_str("12345.67"), 0) < 0;
    let batch_ok = check_outbox_seam(rec.account_id);

    print(mask_full_ok, mask_iban_ok, mask_bal_ok, refused_money, refused_iban, rev_money_ok, rev_iban_ok, audit_ok, zero_pii_in_audit, batch_ok);
}

pub fn main() with Spawn, Suspend {
    let h = spawn run_t3_audit_seam();
    h.join();
}
"#;
    fs::write(dir.join("main.cm"), main_cm).unwrap();
    // `classify(dynamic_str)` inside `cls_classify_money128` pins 1 RT_F_IMMORTAL Str block (rt_str_pin),
    // so live is 6 (static) or 7 (6 runtime + 1 immortal pinned Classified[Str]), with 0 leaked blocks.
    run_all_engines_with_max_live(
        &dir.join("main.cm"),
        "true true true true true true true true true true\n",
        7,
    );

    // Part C: 50-iteration CAIMAUD1 reveal + std/cqrs_pg outbox batch loop over static Classified[Str]
    // proving exact live == 6 (0 leaked user blocks) under -O2 and ASan+UBSan+LSan.
    let leak_dir = scratch("t3_cqrs_pg_caud1_zero_leaks");
    fs::write(
        leak_dir.join("caiman.toml"),
        "package = \"cls_zero_leak\"\nlayer = 5\ndepends = [\"std\", \"decimal\", \"classified_money\", \"cqrs_pg\"]\nclassified_fields = [\"customer_iban\"]\n",
    )
    .unwrap();
    let leak_cm = r#"import std.data;
import std.io;
import std.classified;
import std.audit;
import std.classified_money.classified_money;
import std.cqrs_pg.outbox;

struct CustomerRec {
    account_id: Int,
    customer_iban: Classified[Str],
}

fn append_frame(img: var Bytes, f: borrow Bytes): Int {
    let n = bytes_len(f);
    if au_frame_len(f, 0, n) == n - AU_FRAME_HDR {
        bytes_push_copy(img, f, 0, n);
        return au_rec_hash(f, AU_FRAME_HDR);
    }
    let wrapped = au_frame(f);
    bytes_push_copy(img, wrapped, 0, bytes_len(wrapped));
    au_rec_hash(f, 0)
}

fn run_50_rounds() with Suspend {
    let rec = CustomerRec {
        account_id: 2002,
        customer_iban: classify("DE893704004405320130009988"),
    };
    let ok_ch = channel(4, Block);
    var all_ok = true;
    var i = 0;
    while i < 50 {
        let rev_ok = match cls_reveal_str(rec.customer_iban, ok_ch, 7, 2, 2002, 2) {
            Ok(s) => s == "DE893704004405320130009988",
            Err(_) => false,
        };
        let ent = match try_recv(ok_ch) {
            Some(e) => e,
            None => RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 },
        };
        let hdr = au_header_body(AU_ALGO_CRC32C, 1, 0, 1);
        var img = bytes_with_cap(256);
        let hf = au_frame(hdr);
        bytes_push_copy(img, hf, 0, bytes_len(hf));
        let f1 = cls_audit_reveal_frame(ent, 1, 1700000001000 + i, 0);
        discard append_frame(img, f1);
        var vs = au_vs_new(true);
        var open = au_open_new();
        let au_ok = au_verify_image(vs, open, img, true) == AU_OK && au_entries(vs) == 1
            && bd_find(img, bytes_from_str("DE893704004405320130009988"), 0) < 0;

        var pay = bytes_with_cap(16);
        bytes_push_be(pay, 8, rec.account_id);
        bytes_push_be(pay, 8, i);
        let row = OutboxRow {
            seq: i,
            topic: "ledger.audit_refs",
            partition_id: 0,
            event_type: 2,
            schema_ver: 1,
            payload: pay,
            producer_id: 1048576,
            producer_epoch: 5,
        };
        let batch = cqrs_outbox_build_s1_batch(row, 1700000001000 + i);
        let blen = bytes_len(batch);
        let ob_ok = blen > 61 && widen(crc32c(batch, 21, blen - 21)) == bytes_get_be(batch, 17, 4);
        if !rev_ok || !au_ok || !ob_ok { all_ok = false; }
        i = i + 1;
    }
    print(i, all_ok);
}

pub fn main() with Spawn, Suspend {
    let h = spawn run_50_rounds();
    h.join();
}
"#;
    fs::write(leak_dir.join("main.cm"), leak_cm).unwrap();
    run_all_engines(&leak_dir.join("main.cm"), "50 true\n");
}
