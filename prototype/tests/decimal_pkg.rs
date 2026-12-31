//! B-2446, B-2447, B-2449 (`std/decimal/`, `std/classified_money/`):
//! Fixed-point Decimal64/Decimal128, Money128/FxRate128, canonical & exact codecs, DecBin128 (30-bit limbs),
//! PCI/GDPR compliance boundary, Section 7.2-7.9 golden vectors, 2,600+ vector Python Decimal(prec=80)
//! cross-check, zero-Str alloc_grow=0 writers, POD Vec checks, negative compile-fail pins, dual-engine
//! parity (`interp` vs `gcc -O2 -ffp-contract=off`), and ASan+UBSan+LSan (`live == 6`).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off -Wall -Wextra -Wno-missing-field-initializers -Wno-unused-parameter -Werror";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer -Wall -Wextra -Wno-missing-field-initializers -Wno-unused-parameter -Werror";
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

fn parse_stat(out: &Output, key: &str, label: &str) -> u64 {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    let needle = format!(" {key}=");
    line.split(&needle)
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: missing `{key}` in stats line: {line}"))
}

fn assert_zero_live(out: &Output, label: &str) {
    let live = parse_stat(out, "live", label);
    // Process-init runtime tables allocate 6 fixed blocks (also true for `fn main() { print(1); }`).
    assert_eq!(live, 6, "{label}: leaked user blocks beyond 6 process-init blocks\n{}", report(out));
}

fn run_bin(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(repo_root())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_and_run_c(
    src: &Path,
    dir: &Path,
    tag: &str,
    cflags: &str,
    extra_env: &[(&str, &str)],
    prog_args: &[&str],
) -> Output {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit = run_bin(&["--emit-c", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()], &[], scaled(120));
    assert!(emit.status.success(), "{tag}: --emit-c failed\n{}", report(&emit));

    let mut cc = Command::new("gcc");
    cc.args(cflags.split_whitespace())
        .arg("-o")
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), &format!("gcc {tag}")).unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{tag}: gcc failed\n{}", report(&cc_out));

    let mut run = Command::new(&bin_path);
    run.env("CAIMAN_STATS", "1").args(prog_args);
    for (k, v) in extra_env {
        run.env(k, v);
    }
    output_within(&mut run, scaled(180), &format!("run {tag}")).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn t1_manifest_lint_zero_core_and_no_forbidden_primitives() {
    let root = repo_root();
    let dec_toml = fs::read_to_string(root.join("std/decimal/caiman.toml")).expect("decimal caiman.toml");
    for expected in [
        "package = \"decimal\"",
        "layer = 2",
        "depends = [\"std\"]",
        "shared = [\"std\"]",
        "exposes = [\"*\"]",
        "opaque = [\"Decimal64\", \"Decimal128\", \"Money128\"]",
        "max_exposed = 200",
    ] {
        assert!(dec_toml.contains(expected), "missing `{expected}` in std/decimal/caiman.toml");
    }

    let cls_toml = fs::read_to_string(root.join("std/classified_money/caiman.toml")).expect("classified_money caiman.toml");
    for expected in [
        "package = \"classified_money\"",
        "layer = 3",
        "depends = [\"std\", \"decimal\"]",
        "shared = [\"std\", \"decimal\"]",
        "exposes = [\"*\"]",
        "max_exposed = 50",
    ] {
        assert!(cls_toml.contains(expected), "missing `{expected}` in std/classified_money/caiman.toml");
    }

    let files = [
        "std/decimal/limbs.cm",
        "std/decimal/decimal.cm",
        "std/decimal/codec.cm",
        "std/decimal/money128.cm",
        "std/classified_money/classified_money.cm",
    ];
    for rel in files {
        let s = fs::read_to_string(root.join(rel)).expect(rel);
        assert!(!s.contains("// core:"), "{rel} must contain ZERO `// core:` comments");
        let code_only: String = s
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!code_only.contains("__int128"), "{rel} must not use __int128");
        assert!(!code_only.contains("_umul128"), "{rel} must not use _umul128");
        assert!(!code_only.contains("Float"), "{rel} must not use Float");
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/decimal/limbs.cm",
            "std/decimal/decimal.cm",
            "std/decimal/codec.cm",
            "std/decimal/money128.cm",
            "std/classified_money/classified_money.cm",
        ],
        &[],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
    let out = text(&lint.stdout);
    assert!(out.contains("package decimal:"), "{}", report(&lint));
    assert!(out.contains("package classified_money:"), "{}", report(&lint));
    // Neither package decimal nor package classified_money may report any top violation.
    for line in out.lines() {
        if line.trim_start().starts_with("top:") {
            assert!(
                !line.contains("std/decimal/") && !line.contains("std/classified_money/"),
                "lint violation in owned package: {line}\n{}",
                report(&lint)
            );
        }
    }
}

#[test]
fn t2_dual_engine_unit_tests_pass_and_leak_zero() {
    for (rel, min_units) in [
        ("std/decimal/limbs.cm", 4usize),
        ("std/decimal/decimal.cm", 3usize),
        ("std/decimal/codec.cm", 1usize),
        ("std/decimal/money128.cm", 1usize),
        ("std/classified_money/classified_money.cm", 1usize),
    ] {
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
}

#[test]
fn t3_golden_vectors_sec72_to_sec79_dual_engine_and_sanitizers() {
    let dir = private_dir(&repo_root().join("scratch/decimal_pkg"), "golden");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"dec_golden\"\nlayer = 3\ndepends = [\"std\", \"decimal\"]\n",
    )
    .unwrap();
    let src = dir.join("golden.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.money;
import std.decimal.decimal;
import std.decimal.codec;
import std.decimal.money128;

fn must_d128(s: Str): Decimal128 {
    let b = bytes_from_str(s);
    match dec128_parse(b, 0, bytes_len(b)) { Ok(x) => x, Err(_) => dec128_zero() }
}

fn eq_txt(d: Decimal128, want: Str): Bool {
    var w = bytes_with_cap(64);
    match dec128_write(w, d) {
        Ok(_) => bytes_eq_str(w, want),
        Err(_) => false,
    }
}

fn eq_parts(d: Decimal128, hi: Int, lo: Int, meta: Int): Bool {
    let p = dec128_parts(d);
    let m = (if p.neg { 256 } else { 0 }) | p.scale;
    p.hi == hi && p.lo == lo && m == meta
}

fn hex_nib(n: Int): Int { if n < 10 { 48 + n } else { 87 + n } }

fn bytes_eq_hex(b: borrow Bytes, hex: Str): Bool {
    let n = bytes_len(b);
    var out = bytes_with_cap(n * 2);
    var i = 0;
    while i < n {
        let v = widen(bytes_get(b, i));
        bytes_push_be(out, 1, hex_nib((v >> 4) & 15));
        bytes_push_be(out, 1, hex_nib(v & 15));
        i = i + 1;
    }
    bytes_eq_str(out, hex)
}

fn check_sec72(): Bool {
    let ok1 = match dec128_add(must_d128("9223372036854775807"), must_d128("1")) {
        Ok(r) => eq_parts(r, 9, 223372036854775808, 0) && eq_txt(r, "9223372036854775808"), Err(_) => false
    };
    let ok2 = match dec128_add(must_d128("999999999999999999"), must_d128("1")) {
        Ok(r) => eq_parts(r, 1, 0, 0) && eq_txt(r, "1000000000000000000"), Err(_) => false
    };
    let ok3 = dec128_mul(must_d128("1000000000000000000"), must_d128("1000000000000000000")) is Err(Overflow);
    let ok4 = match dec128_add(must_d128("18446744073709551615"), must_d128("1")) {
        Ok(r) => eq_parts(r, 18, 446744073709551616, 0), Err(_) => false
    };
    let ok5 = match dec128_add(must_d128("79228162514264337593543950335"), must_d128("1")) {
        Ok(r) => eq_parts(r, 79228162514, 264337593543950336, 0), Err(_) => false
    };
    let max36 = must_d128("999999999999999999999999999999999999");
    let ok6 = dec128_add(max36, must_d128("1")) is Err(Overflow);
    let ok7 = match dec128_add(must_d128("10000000000000000000000000000000000"), must_d128("-9999999999999999999999999999999999.99")) {
        Ok(r) => eq_parts(r, 0, 1, 2) && eq_txt(r, "0.01"), Err(_) => false
    };
    let ok8 = eq_parts(must_d128("99999999.9999999999999999999999999999"), 999999999999999999, 999999999999999999, 28);
    let min64 = 0 - 9223372036854775807 - 1;
    let ok9 = match dec128_from_int(min64) { Ok(r) => eq_txt(r, "-9223372036854775808"), Err(_) => false };
    let ok10 = dec64_from_int(min64) is Err(Overflow);
    let b1 = dec128_parse_str("") is Err(BadText) && dec128_parse_str(".") is Err(BadText)
        && dec128_parse_str("1.") is Err(BadText) && dec128_parse_str(".5") is Err(BadText)
        && dec128_parse_str("1e5") is Err(BadText) && dec128_parse_str("1,000") is Err(BadText)
        && dec128_parse_str("NaN") is Err(BadText) && dec128_parse_str("Infinity") is Err(BadText)
        && dec128_parse_str(" 1") is Err(BadText) && dec128_parse_str("1.00000000000000000000000000000") is Err(InvalidScale)
        && dec128_parse_str("1000000000000000000000000000000000000") is Err(Overflow);
    ok1 && ok2 && ok3 && ok4 && ok5 && ok6 && ok7 && ok8 && ok9 && ok10 && b1
}

fn check_row73(inp: Str, sc: Int, he: Str, hu: Str, dn: Str, fl: Str, cl: Str): Bool {
    let d = must_d128(inp);
    let r1 = match dec128_rescale(d, sc, DecRounding::HalfEven) { Ok(x) => eq_txt(x, he) && (!dec128_is_zero(x) || !dec128_is_neg(x)), Err(_) => false };
    let r2 = match dec128_rescale(d, sc, DecRounding::HalfUp) { Ok(x) => eq_txt(x, hu) && (!dec128_is_zero(x) || !dec128_is_neg(x)), Err(_) => false };
    let r3 = match dec128_rescale(d, sc, DecRounding::Down) { Ok(x) => eq_txt(x, dn) && (!dec128_is_zero(x) || !dec128_is_neg(x)), Err(_) => false };
    let r4 = match dec128_rescale(d, sc, DecRounding::Floor) { Ok(x) => eq_txt(x, fl) && (!dec128_is_zero(x) || !dec128_is_neg(x)), Err(_) => false };
    let r5 = match dec128_rescale(d, sc, DecRounding::Ceiling) { Ok(x) => eq_txt(x, cl) && (!dec128_is_zero(x) || !dec128_is_neg(x)), Err(_) => false };
    r1 && r2 && r3 && r4 && r5
}

fn check_sec73(): Bool {
    check_row73("0.5", 0, "0", "1", "0", "0", "1")
        && check_row73("1.5", 0, "2", "2", "1", "1", "2")
        && check_row73("2.5", 0, "2", "3", "2", "2", "3")
        && check_row73("-0.5", 0, "0", "-1", "0", "-1", "0")
        && check_row73("-1.5", 0, "-2", "-2", "-1", "-2", "-1")
        && check_row73("-2.5", 0, "-2", "-3", "-2", "-3", "-2")
        && check_row73("1.250000000000000001", 1, "1.3", "1.3", "1.2", "1.2", "1.3")
        && check_row73("-1.250000000000000001", 1, "-1.3", "-1.3", "-1.2", "-1.3", "-1.2")
        && check_row73("1.249999999999999999", 1, "1.2", "1.2", "1.2", "1.2", "1.3")
        && check_row73("-1.249999999999999999", 1, "-1.2", "-1.2", "-1.2", "-1.3", "-1.2")
        && check_row73("-0.04", 0, "0", "0", "0", "-1", "0")
        && check_row73("0.04", 0, "0", "0", "0", "0", "1")
        && check_row73("-0.00", 0, "0", "0", "0", "0", "0")
        && check_row73("-0.50", 0, "0", "-1", "0", "-1", "0")
        && check_row73("99.995", 2, "100.00", "100.00", "99.99", "99.99", "100.00")
        && check_row73("-99.995", 2, "-100.00", "-100.00", "-99.99", "-100.00", "-99.99")
}

fn check_divr(a_s: Str, b_s: Str, qhi: Int, qlo: Int, qm: Int, rhi: Int, rlo: Int, rm: Int): Bool {
    let a = must_d128(a_s);
    let b = must_d128(b_s);
    match dec128_div_rem(a, b) {
        Ok(dr) => {
            let p_ok = eq_parts(dr.quot, qhi, qlo, qm) && eq_parts(dr.rem, rhi, rlo, rm);
            let id_ok = match dec128_mul(dr.quot, b) {
                Ok(qb) => match dec128_add(qb, dr.rem) { Ok(s) => dec128_eq(s, a), Err(_) => false },
                Err(_) => false,
            };
            let lt_ok = match dec128_abs(dr.rem) {
                Ok(ar) => match dec128_abs(b) { Ok(ab) => dec128_lt(ar, ab), Err(_) => false },
                Err(_) => false,
            };
            p_ok && id_ok && lt_ok
        },
        Err(_) => false,
    }
}

fn check_sec74(): Bool {
    check_divr("100.00", "3", 0, 33, 0, 0, 100, 2)
        && check_divr("-100.00", "3", 0, 33, 256, 0, 100, 258)
        && check_divr("100.00", "-3", 0, 33, 256, 0, 100, 2)
        && check_divr("999999999999999999999999999999999999", "999999999999999999", 1, 1, 0, 0, 0, 0)
        && check_divr("1.0000000000000000000000000001", "0.0000000000000000000000000003", 3333333333, 333333333333333333, 0, 0, 2, 28)
        && (dec128_div_rem(must_d128("1"), dec128_zero()) is Err(DivideByZero))
}

fn check_sec75(): Bool {
    var w1: Vec[Int] = vec_new();
    vec_push(w1, 3); vec_push(w1, 7); vec_push(w1, 13); vec_push(w1, 97);
    let ok1 = match dec128_allocate_weights(must_d128("100.00"), w1, 2) {
        Ok(p) => eq_txt(p[0], "2.50") && eq_txt(p[1], "5.84") && eq_txt(p[2], "10.83") && eq_txt(p[3], "80.83"),
        Err(_) => false,
    };
    let ok2 = match dec128_allocate_weights(must_d128("-100.00"), w1, 2) {
        Ok(p) => eq_txt(p[0], "-2.50") && eq_txt(p[1], "-5.84") && eq_txt(p[2], "-10.83") && eq_txt(p[3], "-80.83"),
        Err(_) => false,
    };
    var w2: Vec[Int] = vec_new();
    vec_push(w2, 9000000000000000001); vec_push(w2, 97); vec_push(w2, 3);
    let ok3 = match dec128_allocate_weights(must_d128("10000000000000000000.01"), w2, 2) {
        Ok(p) => eq_txt(p[0], "9999999999999999888.90") && eq_txt(p[1], "107.78") && eq_txt(p[2], "3.33"),
        Err(_) => false,
    };
    var w3: Vec[Int] = vec_new();
    vec_push(w3, 1); vec_push(w3, 1); vec_push(w3, 1);
    let ok4 = match dec128_allocate_weights(must_d128("0.05"), w3, 2) {
        Ok(p) => eq_txt(p[0], "0.02") && eq_txt(p[1], "0.02") && eq_txt(p[2], "0.01"),
        Err(_) => false,
    };
    let ok5 = match dec128_allocate_equal(must_d128("-0.05"), 3, 2) {
        Ok(p) => eq_txt(p[0], "-0.02") && eq_txt(p[1], "-0.02") && eq_txt(p[2], "-0.01"),
        Err(_) => false,
    };
    let ok6 = dec128_allocate_weights(must_d128("1.001"), w3, 2) is Err(AllocationError);
    ok1 && ok2 && ok3 && ok4 && ok5 && ok6
}

fn check_fx(amt: Str, from: Int, to: Int, rate_s: Str, pl: Int, mode: DecRounding, want: Str, hi: Int, lo: Int, meta: Int): Bool {
    let m = match money128_new(must_d128(amt), from) { Ok(x) => x, Err(_) => { return false; } };
    let fx = match fx128_rate_new(from, to, must_d128(rate_s), 1700000000) { Ok(x) => x, Err(_) => { return false; } };
    match fx128_convert(m, fx, pl, mode) {
        Ok(out) => money128_ccy(out) == to && eq_txt(money128_amount(out), want) && eq_parts(money128_amount(out), hi, lo, meta),
        Err(_) => false,
    }
}

fn check_sec76_77(): Bool {
    let f1 = check_fx("1000000.00", 840, 392, "157.891234567891", 0, DecRounding::HalfEven, "157891235", 0, 157891235, 0);
    let f2 = check_fx("1000000.00", 840, 360, "16234.56789123", 2, DecRounding::HalfEven, "16234567891.23", 0, 1623456789123, 2);
    let f3 = check_fx("1000000.00", 840, 704, "25412.8765432198", 0, DecRounding::HalfUp, "25412876543", 0, 25412876543, 0);
    let f4 = check_fx("100000000.00", 360, 840, "0.000064123456", 2, DecRounding::HalfEven, "6412.35", 0, 641235, 2);
    let f5 = check_fx("100.00", 840, 978, "0.92345000", 2, DecRounding::HalfEven, "92.34", 0, 9234, 2);
    let f6 = check_fx("10.00", 840, 978, "1.0045000001", 2, DecRounding::HalfEven, "10.05", 0, 1005, 2);

    // Section 7.7 double-entry reconciliation: 12345.67 = 358.02 (2.9%) + 8391.36 (70%) + 3596.29 (30%)
    let gross = must_d128("12345.67");
    let fee = match dec128_mul_round(gross, must_d128("0.029"), 2, DecRounding::HalfEven) { Ok(x) => x, Err(_) => dec128_zero() };
    let net = match dec128_sub(gross, fee) { Ok(x) => x, Err(_) => dec128_zero() };
    var mw: Vec[Int] = vec_new();
    vec_push(mw, 70); vec_push(mw, 30);
    let ok77 = match dec128_allocate_weights(net, mw, 2) {
        Ok(ps) => {
            let s1 = match dec128_add(fee, ps[0]) { Ok(x) => x, Err(_) => dec128_zero() };
            let s2 = match dec128_add(s1, ps[1]) { Ok(x) => x, Err(_) => dec128_zero() };
            eq_txt(fee, "358.02") && eq_txt(ps[0], "8391.36") && eq_txt(ps[1], "3596.29") && dec128_eq(s2, gross)
        },
        Err(_) => false,
    };
    f1 && f2 && f3 && f4 && f5 && f6 && ok77
}

fn check_hex78(inp: Str, canon_hex: Str, exact_hex: Str): Bool {
    let d = must_d128(inp);
    var wc = bytes_with_cap(24);
    var we = bytes_with_cap(24);
    let c_ok = match dec128_encode_canon(d, wc) { Ok(n) => n == 24 && bytes_eq_hex(wc, canon_hex), Err(_) => false };
    let e_ok = match dec128_encode_exact(d, we) { Ok(n) => n == 24 && bytes_eq_hex(we, exact_hex), Err(_) => false };
    let dec_ok = match dec128_decode_exact(we, 0) {
        Ok(back) => dec128_eq(back, d) && dec128_scale(back) == dec128_scale(d),
        Err(_) => false,
    };
    c_ok && e_ok && dec_ok
}

fn check_sec78_79(): Bool {
    let h1 = check_hex78("1.2", "0000000000000000000000000000000c0000000000000001", "0000000000000000000000000000000c0000000000000001");
    let h2 = check_hex78("1.20", "0000000000000000000000000000000c0000000000000001", "000000000000000000000000000000780000000000000002");
    let h3 = check_hex78("0", "000000000000000000000000000000000000000000000000", "000000000000000000000000000000000000000000000000");
    let h4 = check_hex78("0.00", "000000000000000000000000000000000000000000000000", "000000000000000000000000000000000000000000000002");
    let h5 = check_hex78("-0.00", "000000000000000000000000000000000000000000000000", "000000000000000000000000000000000000000000000002");

    var m128 = hk_new(16, 24);
    let hk1 = hk_put(m128, must_d128("1.2"), 42) && hk_get(m128, must_d128("1.20")) == Some(42)
        && hk_put(m128, must_d128("0.00"), 9) && hk_get(m128, must_d128("-0.00")) == Some(9)
        && hk_get(m128, must_d128("0")) == Some(9);

    var m64 = hk_new(16, 16);
    let d64a = match dec64_new(12, 1) { Ok(x) => x, Err(_) => { return false; } };
    let d64b = match dec64_new(120, 2) { Ok(x) => x, Err(_) => { return false; } };
    let hk2 = hk_put(m64, d64a, 99) && hk_get(m64, d64b) == Some(99);

    // Section 7.9 Option A 30-bit limb boundary vectors
    let one = Bin128U { hi_bits: 0, lo_bits: 1 };
    let min64 = 0 - 9223372036854775807 - 1;
    let b1 = match bin128_uadd(Bin128U { hi_bits: 0, lo_bits: 9223372036854775807 }, one) {
        Ok(r) => r.hi_bits == 0 && r.lo_bits == min64, Err(_) => false
    };
    let b2 = match bin128_uadd(Bin128U { hi_bits: 0, lo_bits: 0 - 1 }, one) {
        Ok(r) => r.hi_bits == 1 && r.lo_bits == 0, Err(_) => false
    };
    let b3 = match bin128_uadd(Bin128U { hi_bits: 4294967295, lo_bits: 0 - 1 }, one) {
        Ok(r) => r.hi_bits == 4294967296 && r.lo_bits == 0, Err(_) => false
    };
    let b4 = bin128_uadd(Bin128U { hi_bits: 0 - 1, lo_bits: 0 - 1 }, one) is Err(Overflow);
    let b5 = dec128_from_bin128(DecBin128 { hi_bits: 0 - 1, lo_bits: 0 - 1, scale: 0, neg: false }) is Err(Overflow);
    let max36 = must_d128("999999999999999999999999999999999999");
    let rt = match dec128_from_bin128(dec128_to_bin128(max36)) { Ok(x) => dec128_eq(x, max36), Err(_) => false };
    h1 && h2 && h3 && h4 && h5 && hk1 && hk2 && b1 && b2 && b3 && b4 && b5 && rt
}

pub fn main() {
    if !check_sec72() { print("FAIL_72"); return {}; }
    if !check_sec73() { print("FAIL_73"); return {}; }
    if !check_sec74() { print("FAIL_74"); return {}; }
    if !check_sec75() { print("FAIL_75"); return {}; }
    if !check_sec76_77() { print("FAIL_76_77"); return {}; }
    if !check_sec78_79() { print("FAIL_78_79"); return {}; }
    print("GOLDEN_ALL_OK");
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "interp golden failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "GOLDEN_ALL_OK", "{}", report(&interp_out));

    let o2_out = compile_and_run_c(&src, &dir, "golden_o2", O2_FLAGS, &[], &[]);
    assert!(o2_out.status.success(), "O2 golden failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "GOLDEN_ALL_OK", "{}", report(&o2_out));
    assert_zero_live(&o2_out, "golden_o2");

    let san_out = compile_and_run_c(&src, &dir, "golden_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")], &[]);
    assert!(san_out.status.success(), "ASan golden failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "GOLDEN_ALL_OK", "{}", report(&san_out));
    assert_zero_live(&san_out, "golden_san");
    no_findings(&san_out);
}

#[test]
fn t4_python_decimal_prec80_randomized_crosscheck_2600_vectors() {
    let dir = private_dir(&repo_root().join("scratch/decimal_pkg"), "py_oracle");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"dec_oracle\"\nlayer = 3\ndepends = [\"std\", \"decimal\"]\n",
    )
    .unwrap();

    let vec_path = dir.join("vectors.txt");
    let py_script = dir.join("gen_vectors.py");
    fs::write(
        &py_script,
        r#"import random, sys
from decimal import Decimal, getcontext, ROUND_HALF_EVEN, ROUND_HALF_UP, ROUND_DOWN, ROUND_FLOOR, ROUND_CEILING
from fractions import Fraction

getcontext().prec = 80
rng = random.Random(20261229)

MODES = [
    (0, ROUND_HALF_EVEN),
    (1, ROUND_HALF_UP),
    (2, ROUND_DOWN),
    (3, ROUND_FLOOR),
    (4, ROUND_CEILING),
]
LIMIT = 10 ** 36

def fmt_dec(val_int, scale):
    if val_int == 0:
        return "0" if scale == 0 else "0." + ("0" * scale)
    neg = val_int < 0
    s = str(abs(val_int))
    if scale == 0:
        return ("-" if neg else "") + s
    if len(s) <= scale:
        s = ("0" * (scale - len(s) + 1)) + s
    out = s[:-scale] + "." + s[-scale:]
    return ("-" if neg else "") + out

def rand_dec_parts(max_digits=36, max_scale=28):
    kind = rng.randrange(10)
    scale = rng.randint(0, max_scale)
    if kind == 0:
        return 0, scale
    if kind == 1:
        digits = rng.randint(1, min(6, max_digits))
    elif kind == 2:
        digits = rng.randint(min(16, max_digits), min(22, max_digits))
    elif kind == 3:
        digits = rng.randint(min(28, max_digits), max_digits)
    else:
        digits = rng.randint(1, max_digits)
    lo = 10 ** (digits - 1) if digits > 1 else 0
    hi = (10 ** digits) - 1
    mag = rng.randint(lo, hi)
    if rng.randrange(2) == 0:
        mag = -mag
    return mag, scale

def round_frac_to_int(num, den, mode_id):
    # exact rounding of num / den (den > 0)
    neg = num < 0
    an = abs(num)
    q, r = divmod(an, den)
    if r == 0:
        return -q if (neg and q != 0) else q
    two_r = 2 * r
    if mode_id == 0:
        inc = 1 if (two_r > den or (two_r == den and (q % 2 == 1))) else 0
    elif mode_id == 1:
        inc = 1 if two_r >= den else 0
    elif mode_id == 2:
        inc = 0
    elif mode_id == 3:
        inc = 1 if neg else 0
    else:
        inc = 1 if not neg else 0
    res = q + inc
    return -res if (neg and res != 0) else res

def py_dec_quantize(d, scale, py_mode):
    q = d.quantize(Decimal(10) ** (-scale), rounding=py_mode)
    if q == 0:
        q = Decimal(0).quantize(Decimal(10) ** (-scale))
    scaled_int = int((q * (Decimal(10) ** scale)).to_integral_exact())
    if abs(scaled_int) >= LIMIT:
        return "OVF"
    return fmt_dec(scaled_int, scale)

rows = []

# 1. 400 add & sub
for i in range(400):
    ma, sa = rand_dec_parts(35, 28)
    mb, sb = rand_dec_parts(35, 28)
    if i % 10 == 0:
        # near cancellation across scales
        sa = rng.randint(0, 10)
        sb = rng.randint(sa, 20)
        ma = rng.randint(10**25, 10**34)
        mb = -(ma * (10 ** (sb - sa)) - rng.randint(-50, 50))
        if abs(mb) >= LIMIT:
            mb = -((LIMIT - 1))
    a_s, b_s = fmt_dec(ma, sa), fmt_dec(mb, sb)
    da, db = Decimal(a_s), Decimal(b_s)
    s = max(sa, sb)
    op = "add" if i % 2 == 0 else "sub"
    res = da + db if op == "add" else da - db
    ri = int((res * (Decimal(10) ** s)).to_integral_exact())
    exp = "OVF" if abs(ri) >= LIMIT else fmt_dec(ri, s)
    rows.append(f"{op}|{a_s}|{b_s}|0|0|{exp}")

# 2. 300 mul & mul_round
for i in range(300):
    ma, sa = rand_dec_parts(28, 20)
    mb, sb = rand_dec_parts(28, 20)
    a_s, b_s = fmt_dec(ma, sa), fmt_dec(mb, sb)
    da, db = Decimal(a_s), Decimal(b_s)
    prod = da * db
    if i < 100:
        s_raw = sa + sb
        if prod == 0:
            exp = fmt_dec(0, min(s_raw, 28))
        else:
            P = abs(ma * mb)
            digs = len(str(P))
            k = max(max(0, s_raw - 28), max(0, digs - 36))
            if k > s_raw:
                exp = "OVF"
            else:
                out_s = s_raw - k
                exp = py_dec_quantize(prod, out_s, ROUND_HALF_EVEN)
                if exp == "OVF" and out_s > 0:
                    exp = py_dec_quantize(prod, out_s - 1, ROUND_HALF_EVEN)
        rows.append(f"mul|{a_s}|{b_s}|0|0|{exp}")
    else:
        ts = rng.randint(0, 28)
        mid, pm = MODES[i % 5]
        exp = py_dec_quantize(prod, ts, pm)
        rows.append(f"mulr|{a_s}|{b_s}|{ts}|{mid}|{exp}")

# 3. 300 div_rem
for i in range(300):
    ma, sa = rand_dec_parts(34, 24)
    mb, sb = rand_dec_parts(24, 24)
    if mb == 0:
        mb = rng.randint(1, 999999)
    a_s, b_s = fmt_dec(ma, sa), fmt_dec(mb, sb)
    s = max(sa, sb)
    A = ma * (10 ** (s - sa))
    B = mb * (10 ** (s - sb))
    q_mag, r_mag = divmod(abs(A), abs(B))
    q_neg = (A < 0) != (B < 0)
    r_neg = A < 0
    q = -q_mag if (q_neg and q_mag != 0) else q_mag
    r = -r_mag if (r_neg and r_mag != 0) else r_mag
    if abs(q) >= LIMIT:
        exp = "OVF"
    else:
        exp = fmt_dec(q, 0) + "," + fmt_dec(r, s)
    rows.append(f"divr|{a_s}|{b_s}|0|0|{exp}")

# 4. 500 div (100 pairs x 5 modes)
for i in range(100):
    ma, sa = rand_dec_parts(26, 18)
    mb, sb = rand_dec_parts(20, 18)
    if mb == 0:
        mb = rng.randint(1, 99999)
    a_s, b_s = fmt_dec(ma, sa), fmt_dec(mb, sb)
    ts = rng.randint(0, 24)
    e = ts + sb - sa
    if e >= 0:
        num = ma * (10 ** e)
        den = mb
    else:
        num = ma
        den = mb * (10 ** (-e))
    if den < 0:
        num, den = -num, -den
    for mid, pm in MODES:
        qi = round_frac_to_int(num, den, mid)
        exp = "OVF" if abs(qi) >= LIMIT else fmt_dec(qi, ts)
        # Cross-verify exact Fraction against Decimal(prec=80) for non-extreme cases
        if exp != "OVF" and abs(num) < 10**60:
            d_check = py_dec_quantize(Decimal(a_s) / Decimal(b_s), ts, pm)
            if d_check != "OVF" and (abs(num) * 2) % den != 0:
                assert exp == d_check, f"oracle mismatch {a_s}/{b_s} sc={ts} m={mid}: {exp} vs {d_check}"
        rows.append(f"div|{a_s}|{b_s}|{ts}|{mid}|{exp}")

# 5. 500 rescale (100 inputs x 5 modes)
for i in range(100):
    ma, sa = rand_dec_parts(34, 28)
    if i % 4 == 0:
        # force exact half ties like x.50000000
        sa = rng.randint(1, 20)
        ts = rng.randint(0, sa - 1)
        base = rng.randint(-999999999, 999999999)
        ma = (base * 10 + (5 if base >= 0 else -5)) * (10 ** (sa - ts - 1))
    else:
        ts = rng.randint(0, 28)
    a_s = fmt_dec(ma, sa)
    da = Decimal(a_s)
    for mid, pm in MODES:
        exp = py_dec_quantize(da, ts, pm)
        rows.append(f"rsc|{a_s}|0|{ts}|{mid}|{exp}")

# 6. 200 allocate_weights (4 weights including huge 64-bit weights)
for i in range(200):
    sc = rng.randint(0, 8)
    ma, _ = rand_dec_parts(28, sc)
    tot_s = fmt_dec(ma, sc)
    if i % 5 == 0:
        ws = [rng.randint(1, 9000000000000000000), rng.randint(1, 1000), rng.randint(0, 500), rng.randint(1, 1000)]
    else:
        ws = [rng.randint(0, 100000), rng.randint(1, 100000), rng.randint(0, 100000), rng.randint(1, 100000)]
    W = sum(ws)
    U = abs(ma)
    neg = ma < 0
    qs, rs = [], []
    for wi in ws:
        q, r = divmod(U * wi, W)
        qs.append(q)
        rs.append(r)
    left = U - sum(qs)
    order = sorted(range(4), key=lambda idx: (-rs[idx], idx))
    for k in range(left):
        qs[order[k]] += 1
    parts = [fmt_dec(-q if (neg and q != 0) else q, sc) for q in qs]
    w_str = ",".join(str(x) for x in ws)
    rows.append(f"alw|{tot_s}|{w_str}|{sc}|0|{','.join(parts)}")

# 7. 200 fx128_convert (8-12 decimal FX rates)
for i in range(200):
    ma, sa = rand_dec_parts(16, 4)
    rate_sc = rng.randint(8, 12)
    rmag = rng.randint(1, 10 ** (rate_sc + 6))
    a_s = fmt_dec(ma, sa)
    r_s = fmt_dec(rmag, rate_sc)
    pl = rng.choice([0, 2, 3, 6])
    mid, pm = MODES[i % 5]
    exp = py_dec_quantize(Decimal(a_s) * Decimal(r_s), pl, pm)
    rows.append(f"fx|{a_s}|{r_s}|{pl}|{mid}|{exp}")

# 8. 200 bin128 (uadd, usub, umul, udiv_rem)
MASK64 = (1 << 64) - 1
def to_i64(u):
    u &= MASK64
    return u - (1 << 64) if u >= (1 << 63) else u

for i in range(200):
    op_k = i % 4
    if op_k == 0:
        x = rng.getrandbits(128)
        y = rng.getrandbits(127)
        s = x + y
        exp = "OVF" if s >= (1 << 128) else f"{to_i64(s >> 64)},{to_i64(s)}"
        rows.append(f"badd|{to_i64(x >> 64)},{to_i64(x)}|{to_i64(y >> 64)},{to_i64(y)}|0|0|{exp}")
    elif op_k == 1:
        x = rng.getrandbits(128)
        y = rng.getrandbits(128)
        exp = "OVF" if x < y else f"{to_i64((x - y) >> 64)},{to_i64(x - y)}"
        rows.append(f"bsub|{to_i64(x >> 64)},{to_i64(x)}|{to_i64(y >> 64)},{to_i64(y)}|0|0|{exp}")
    elif op_k == 2:
        x = rng.getrandbits(rng.randint(1, 96))
        y = rng.getrandbits(rng.randint(1, 64))
        p = x * y
        exp = "OVF" if p >= (1 << 128) else f"{to_i64(p >> 64)},{to_i64(p)}"
        rows.append(f"bmul|{to_i64(x >> 64)},{to_i64(x)}|{to_i64(y >> 64)},{to_i64(y)}|0|0|{exp}")
    else:
        x = rng.getrandbits(128)
        y = rng.getrandbits(rng.randint(1, 128)) or 1
        q, r = divmod(x, y)
        exp = f"{to_i64(q >> 64)},{to_i64(q)},{to_i64(r >> 64)},{to_i64(r)}"
        rows.append(f"bdiv|{to_i64(x >> 64)},{to_i64(x)}|{to_i64(y >> 64)},{to_i64(y)}|0|0|{exp}")

with open(sys.argv[1], "w") as f:
    f.write("\n".join(rows) + "\n")
print(len(rows))
"#,
    )
    .unwrap();

    let mut py = Command::new("python3");
    py.arg(&py_script).arg(&vec_path);
    let py_out = output_within(&mut py, scaled(60), "python3 gen_vectors.py").unwrap_or_else(|e| panic!("{e}"));
    assert!(py_out.status.success(), "python3 oracle failed\n{}", report(&py_out));
    let count_str = text(&py_out.stdout).trim().to_string();
    let total_vecs: usize = count_str.parse().expect("vector count");
    assert!(total_vecs >= 2600, "expected >= 2600 vectors, got {total_vecs}");

    let vec_contents = fs::read_to_string(&vec_path).expect("read vectors.txt");
    let vec_lines: Vec<&str> = vec_contents.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(vec_lines.len(), total_vecs);
    let mut loader_fns = String::new();
    let mut loader_calls = String::new();
    for (ci, chunk) in vec_lines.chunks(40).enumerate() {
        let mut payload = String::new();
        for l in chunk {
            payload.push_str(l);
            payload.push_str("\\n");
        }
        let byte_len: usize = chunk.iter().map(|l| l.len() + 1).sum();
        loader_fns.push_str(&format!(
            "fn load_chunk_{ci}(dst: var Bytes) {{\n    let s = bytes_from_str(\"{payload}\");\n    bytes_push_copy(dst, s, 0, {byte_len});\n}}\n"
        ));
        loader_calls.push_str(&format!("    load_chunk_{ci}(data);\n"));
    }
    let total_bytes: usize = vec_lines.iter().map(|l| l.len() + 1).sum();
    let loader_block = format!(
        "{loader_fns}\nfn load_all_vectors(): Bytes {{\n    var data = bytes_with_cap({cap});\n{loader_calls}    data\n}}\n",
        cap = total_bytes + 64
    );

    let driver = dir.join("oracle.cm");
    let driver_src = r#"import std.data;
import std.decimal.decimal;
import std.decimal.codec;
import std.decimal.money128;

fn mode_of(m: Int): DecRounding {
    match m {
        0 => DecRounding::HalfEven,
        1 => DecRounding::HalfUp,
        2 => DecRounding::Down,
        3 => DecRounding::Floor,
        _ => DecRounding::Ceiling,
    }
}

fn parse_i64_seg(b: borrow Bytes, s: Int, e: Int): Int {
    var i = s;
    var neg = false;
    if i < e && widen(bytes_get(b, i)) == 45 { neg = true; i = i + 1; }
    var acc = 0;
    while i < e {
        let d = widen(bytes_get(b, i)) - 48;
        if neg { acc = acc * 10 - d; } else { acc = acc * 10 + d; }
        i = i + 1;
    }
    acc
}

fn find_ch(b: borrow Bytes, from: Int, end: Int, ch: Int): Int {
    var i = from;
    while i < end {
        if widen(bytes_get(b, i)) == ch { return i; }
        i = i + 1;
    }
    end
}

fn w_i64(w: var Bytes, v: Int) {
    let at = bytes_len(w);
    var j = 0;
    while j < 24 { bytes_push_be(w, 1, 0); j = j + 1; }
    let end = bytes_put_text_int(w, at, v);
    bytes_truncate(w, end);
}

fn w_ovf(w: var Bytes) {
    bytes_push_be(w, 1, 79); bytes_push_be(w, 1, 86); bytes_push_be(w, 1, 70);
}

fn w_res_dec(w: var Bytes, r: Result[DecimalError, Decimal128]) {
    match r {
        Ok(d) => { discard dec128_write(w, d); },
        Err(_) => { w_ovf(w); },
    }
}

fn parse_b128(b: borrow Bytes, s: Int, e: Int): Bin128U {
    let c = find_ch(b, s, e, 44);
    Bin128U { hi_bits: parse_i64_seg(b, s, c), lo_bits: parse_i64_seg(b, c + 1, e) }
}

struct RowSpan { op_s: Int, op_e: Int, as_: Int, ae: Int, bs: Int, be: Int, sc: Int, md: Int }

fn run_bin_op(b: borrow Bytes, sp: RowSpan, out: var Bytes) {
    let a = parse_b128(b, sp.as_, sp.ae);
    let bv = parse_b128(b, sp.bs, sp.be);
    let op1 = widen(bytes_get(b, sp.op_s + 1));
    if op1 == 97 {
        match bin128_uadd(a, bv) {
            Ok(r) => { w_i64(out, r.hi_bits); bytes_push_be(out, 1, 44); w_i64(out, r.lo_bits); },
            Err(_) => { w_ovf(out); },
        }
    } else if op1 == 115 {
        match bin128_usub(a, bv) {
            Ok(r) => { w_i64(out, r.hi_bits); bytes_push_be(out, 1, 44); w_i64(out, r.lo_bits); },
            Err(_) => { w_ovf(out); },
        }
    } else if op1 == 109 {
        match bin128_umul(a, bv) {
            Ok(r) => { w_i64(out, r.hi_bits); bytes_push_be(out, 1, 44); w_i64(out, r.lo_bits); },
            Err(_) => { w_ovf(out); },
        }
    } else {
        match bin128_udiv_rem(a, bv) {
            Ok(dr) => {
                w_i64(out, dr.quot.hi_bits); bytes_push_be(out, 1, 44); w_i64(out, dr.quot.lo_bits);
                bytes_push_be(out, 1, 44);
                w_i64(out, dr.rem.hi_bits); bytes_push_be(out, 1, 44); w_i64(out, dr.rem.lo_bits);
            },
            Err(_) => { w_ovf(out); },
        }
    }
}

fn run_alw(b: borrow Bytes, sp: RowSpan, out: var Bytes) {
    let tot = match dec128_parse(b, sp.as_, sp.ae - sp.as_) { Ok(x) => x, Err(_) => dec128_zero() };
    var ws: Vec[Int] = vec_new();
    var p = sp.bs;
    while p < sp.be {
        let c = find_ch(b, p, sp.be, 44);
        vec_push(ws, parse_i64_seg(b, p, c));
        p = if c < sp.be { c + 1 } else { sp.be };
    }
    match dec128_allocate_weights(tot, ws, sp.sc) {
        Ok(ps) => {
            var i = 0;
            while i < vec_len(ps) {
                if i > 0 { bytes_push_be(out, 1, 44); }
                discard dec128_write(out, ps[i]);
                i = i + 1;
            }
        },
        Err(_) => { w_ovf(out); },
    }
}

fn run_dec_op(b: borrow Bytes, sp: RowSpan, out: var Bytes) {
    let op_len = sp.op_e - sp.op_s;
    let c0 = widen(bytes_get(b, sp.op_s));
    if c0 == 98 { run_bin_op(b, sp, out); return {}; }
    if c0 == 97 && widen(bytes_get(b, sp.op_s + 1)) == 108 { run_alw(b, sp, out); return {}; }
    let a = match dec128_parse(b, sp.as_, sp.ae - sp.as_) { Ok(x) => x, Err(_) => dec128_zero() };
    if c0 == 114 { w_res_dec(out, dec128_rescale(a, sp.sc, mode_of(sp.md))); return {}; }
    let bv = match dec128_parse(b, sp.bs, sp.be - sp.bs) { Ok(x) => x, Err(_) => dec128_zero() };
    if c0 == 97 { w_res_dec(out, dec128_add(a, bv)); }
    else if c0 == 115 { w_res_dec(out, dec128_sub(a, bv)); }
    else if c0 == 109 && op_len == 3 { w_res_dec(out, dec128_mul(a, bv)); }
    else if c0 == 109 { w_res_dec(out, dec128_mul_round(a, bv, sp.sc, mode_of(sp.md))); }
    else if c0 == 100 && op_len == 4 {
        match dec128_div_rem(a, bv) {
            Ok(dr) => { discard dec128_write(out, dr.quot); bytes_push_be(out, 1, 44); discard dec128_write(out, dr.rem); },
            Err(_) => { w_ovf(out); },
        }
    } else if c0 == 100 { w_res_dec(out, dec128_div(a, bv, sp.sc, mode_of(sp.md))); }
    else if c0 == 102 {
        let m = match money128_new(a, 840) { Ok(x) => x, Err(_) => { w_ovf(out); return {}; } };
        let fx = match fx128_rate_new(840, 978, bv, 1000) { Ok(x) => x, Err(_) => { w_ovf(out); return {}; } };
        match fx128_convert(m, fx, sp.sc, mode_of(sp.md)) {
            Ok(res) => { discard money128_write(out, res); },
            Err(_) => { w_ovf(out); },
        }
    }
}

__LOADERS__

pub fn main() {
    let data = load_all_vectors();
    let n = bytes_len(data);
    var pos = 0;
    var ok_cnt = 0;
    var line_no = 0;
    var out = bytes_with_cap(256);
    while pos < n {
        let nl = find_ch(data, pos, n, 10);
        if nl > pos {
            line_no = line_no + 1;
            let p1 = find_ch(data, pos, nl, 124);
            let p2 = find_ch(data, p1 + 1, nl, 124);
            let p3 = find_ch(data, p2 + 1, nl, 124);
            let p4 = find_ch(data, p3 + 1, nl, 124);
            let p5 = find_ch(data, p4 + 1, nl, 124);
            let sp = RowSpan {
                op_s: pos, op_e: p1, as_: p1 + 1, ae: p2, bs: p2 + 1, be: p3,
                sc: parse_i64_seg(data, p3 + 1, p4), md: parse_i64_seg(data, p4 + 1, p5),
            };
            bytes_clear(out);
            run_dec_op(data, sp, out);
            let exp_len = nl - (p5 + 1);
            if bytes_len(out) != exp_len || !bytes_eq(out, 0, data, p5 + 1, exp_len) {
                print("MISMATCH");
                print(line_no);
                print(match str_from_bytes(out) { Ok(s) => s, Err(_) => "BAD" });
                return {};
            }
            ok_cnt = ok_cnt + 1;
        }
        pos = nl + 1;
    }
    print(ok_cnt);
}
"#
    .replace("__LOADERS__", &loader_block);
    fs::write(&driver, driver_src).unwrap();

    let interp_out = run_bin(&[driver.to_str().unwrap()], &[], scaled(240));
    assert!(interp_out.status.success(), "interp oracle failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), count_str, "interp mismatch\n{}", report(&interp_out));

    let o2_out = compile_and_run_c(&driver, &dir, "oracle_o2", O2_FLAGS, &[], &[]);
    assert!(o2_out.status.success(), "O2 oracle failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), count_str, "O2 mismatch\n{}", report(&o2_out));
    assert_zero_live(&o2_out, "oracle_o2");

    let san_out = compile_and_run_c(
        &driver,
        &dir,
        "oracle_san",
        SAN_FLAGS,
        &[("ASAN_OPTIONS", "detect_leaks=1")],
        &[],
    );
    assert!(san_out.status.success(), "ASan oracle failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), count_str, "ASan mismatch\n{}", report(&san_out));
    assert_zero_live(&san_out, "oracle_san");
    no_findings(&san_out);
}

#[test]
fn t5_zero_str_writer_alloc_grow_zero_pod_vec_json_and_money_bridge() {
    let dir = private_dir(&repo_root().join("scratch/decimal_pkg"), "pod_zero_alloc");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"dec_pod\"\nlayer = 3\ndepends = [\"std\", \"decimal\"]\n",
    )
    .unwrap();
    let src = dir.join("pod.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.money;
import std.json;
import std.jsondecode;
import std.decimal.decimal;
import std.decimal.money128;

fn check_zero_alloc_writers(): Bool with Clock {
    let d64 = match dec64_new(0 - 1234567, 2) { Ok(x) => x, Err(_) => { return false; } };
    let b = bytes_from_str("-99999999.9999999999999999999999999999");
    let d128 = match dec128_parse(b, 0, bytes_len(b)) { Ok(x) => x, Err(_) => { return false; } };
    let m128 = match money128_new(d128, 840) { Ok(x) => x, Err(_) => { return false; } };
    var w = bytes_with_cap(128);
    let a0 = runtime_stat(0);
    var i = 0;
    while i < 1000 {
        bytes_clear(w);
        if !(dec64_write(w, d64) is Ok(_)) { return false; }
        bytes_clear(w);
        if !(dec128_write(w, d128) is Ok(_)) { return false; }
        bytes_clear(w);
        if !(dec128_write_json(w, d128) is Ok(_)) { return false; }
        bytes_clear(w);
        if !(money128_write(w, m128) is Ok(_)) { return false; }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    a1 == a0
}

fn check_pod_vecs(): Bool {
    var v64: Vec[Decimal64] = vec_new();
    var v128: Vec[Decimal128] = vec_new();
    var vm: Vec[Money128] = vec_new();
    var i = 0;
    while i < 50 {
        let d64 = match dec64_new(i * 100 + 5, 2) { Ok(x) => x, Err(_) => { return false; } };
        let d128 = match dec64_to_dec128(d64) { Ok(x) => x, Err(_) => { return false; } };
        let m = match money128_new(d128, 840) { Ok(x) => x, Err(_) => { return false; } };
        vec_push(v64, d64);
        vec_push(v128, d128);
        vec_push(vm, m);
        i = i + 1;
    }
    if vec_len(v64) != 50 || vec_len(v128) != 50 || vec_len(vm) != 50 { return false; }
    let p49 = dec64_parts(v64[49]);
    p49.coeff == 4905 && p49.scale == 2 && dec128_eq(v128[49], money128_amount(vm[49]))
}

fn check_money_bridge_and_fault_order(): Bool {
    let min64 = 0 - 9223372036854775807 - 1;
    let bad_m = Money { minor: min64, ccy: 840 };
    if !(money_to_dec64(bad_m, 2) is Err(Overflow)) { return false; }
    if !(money_to_dec128(bad_m, 2) is Err(Overflow)) { return false; }
    if !(money_to_money128(bad_m, 2) is Err(Overflow)) { return false; }
    let max_m = Money { minor: 9223372036854775807, ccy: 840 };
    let d64 = match money_to_dec64(max_m, 2) { Ok(x) => x, Err(_) => { return false; } };
    let d128 = match money_to_dec128(max_m, 2) { Ok(x) => x, Err(_) => { return false; } };
    let m128 = match money_to_money128(max_m, 2) { Ok(x) => x, Err(_) => { return false; } };
    let rm1: DecRounding = convert(Rounding::Down);
    let rm2: DecRounding = convert(Rounding::HalfUp);
    let rm3: DecRounding = convert(Rounding::HalfEven);
    let back1 = match money128_to_money(m128, 2, rm3) { Ok(x) => x, Err(_) => { return false; } };
    let back2 = match dec128_to_money(d128, 840, 2, rm2) { Ok(x) => x, Err(_) => { return false; } };
    let back3 = match dec128_to_money(d128, 840, 2, rm1) { Ok(x) => x, Err(_) => { return false; } };
    let ccy_ok = match currency_new(840, 2) { Ok(c) => c.code == 840 && c.places == 2, Err(_) => false };
    let bad_fx = FxRate128 { from: 978, to: 978, rate: dec128_zero(), at: 0 - 1 };
    let mm_first = fx128_convert(m128, bad_fx, 99, DecRounding::HalfEven) is Err(CurrencyMismatch);
    dec64_parts(d64).coeff == 9223372036854775807
        && back1.minor == max_m.minor && back2.minor == max_m.minor && back3.minor == max_m.minor
        && ccy_ok && mm_first
}

fn check_json_zero_float(): Bool {
    let b = bytes_from_str("-12345.67");
    let d = match dec128_parse(b, 0, bytes_len(b)) { Ok(x) => x, Err(_) => { return false; } };
    var js = bytes_with_cap(64);
    bytes_push_copy(js, bytes_from_str("{\"amount\":"), 0, 10);
    if !(dec128_write_json(js, d) is Ok(_)) { return false; }
    bytes_push_be(js, 1, 125);

    var sc = jd_schema(8);
    let f_amt = jd_add_str(sc, 0 - 1, "amount", 0, 64);
    let obj = jd_decode(sc, js, 0);
    if !jd_ok(obj) { return false; }
    var scratch = bytes_with_cap(64);
    if !jd_get_str_into(obj, f_amt, scratch) { return false; }
    let p1 = match dec128_parse(scratch, 0, bytes_len(scratch)) { Ok(x) => dec128_eq(x, d), Err(_) => false };

    // Streaming token-level js_str_into & js_num_end
    var tok = bytes_with_cap(64);
    let raw_s = bytes_from_str("\"123.45\"");
    if !js_str_into(raw_s, 0, tok) { return false; }
    let p2 = match dec128_parse(tok, 0, bytes_len(tok)) { Ok(x) => dec128_parts(x).lo == 12345 && dec128_scale(x) == 2, Err(_) => false };

    let raw_n = bytes_from_str("98765432109876543210.125,");
    let ne = js_num_end(raw_n, 0);
    let p3 = ne == 24 && match dec128_parse(raw_n, 0, ne) { Ok(x) => dec128_scale(x) == 3, Err(_) => false };
    p1 && p2 && p3
}

pub fn main() with Clock {
    if !check_zero_alloc_writers() { print("FAIL_WRITER_ALLOC"); return {}; }
    if !check_pod_vecs() { print("FAIL_POD_VEC"); return {}; }
    if !check_money_bridge_and_fault_order() { print("FAIL_BRIDGE"); return {}; }
    if !check_json_zero_float() { print("FAIL_JSON"); return {}; }
    print("POD_ZERO_ALLOC_OK");
}
"#,
    )
    .unwrap();

    // Pure zero-Str writer program: asserts alloc_grow == 0, live == 6, and runtime_stat(0) delta == 0 across 4,000 writes.
    let wsrc = dir.join("zero_write.cm");
    fs::write(
        &wsrc,
        r#"import std.decimal.decimal;
import std.decimal.money128;

pub fn main() with Clock {
    let d64 = match dec64_new(0 - 1234567, 2) { Ok(x) => x, Err(_) => { print("E1"); return {}; } };
    let b = bytes_from_str("-99999999.9999999999999999999999999999");
    let d128 = match dec128_parse(b, 0, bytes_len(b)) { Ok(x) => x, Err(_) => { print("E2"); return {}; } };
    let m128 = match money128_new(d128, 840) { Ok(x) => x, Err(_) => { print("E3"); return {}; } };
    var w = bytes_with_cap(128);
    let a0 = runtime_stat(0);
    var i = 0;
    while i < 1000 {
        bytes_clear(w);
        if !(dec64_write(w, d64) is Ok(_)) { print("W1"); return {}; }
        bytes_clear(w);
        if !(dec128_write(w, d128) is Ok(_)) { print("W2"); return {}; }
        bytes_clear(w);
        if !(dec128_write_json(w, d128) is Ok(_)) { print("W3"); return {}; }
        bytes_clear(w);
        if !(money128_write(w, m128) is Ok(_)) { print("W4"); return {}; }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    if a1 != a0 { print("ALLOC_DELTA"); return {}; }
    print("ZERO_WRITE_OK");
}
"#,
    )
    .unwrap();

    let w_o2 = compile_and_run_c(&wsrc, &dir, "zw_o2", O2_FLAGS, &[], &[]);
    assert!(w_o2.status.success(), "O2 zero_write failed\n{}", report(&w_o2));
    assert_eq!(text(&w_o2.stdout).trim(), "ZERO_WRITE_OK", "{}", report(&w_o2));
    assert_zero_live(&w_o2, "zw_o2");
    assert_eq!(parse_stat(&w_o2, "alloc_grow", "zw_o2"), 0, "expected alloc_grow=0\n{}", report(&w_o2));

    let w_san = compile_and_run_c(&wsrc, &dir, "zw_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")], &[]);
    assert!(w_san.status.success(), "ASan zero_write failed\n{}", report(&w_san));
    assert_eq!(text(&w_san.stdout).trim(), "ZERO_WRITE_OK", "{}", report(&w_san));
    assert_zero_live(&w_san, "zw_san");
    assert_eq!(parse_stat(&w_san, "alloc_grow", "zw_san"), 0, "expected alloc_grow=0\n{}", report(&w_san));
    no_findings(&w_san);

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "interp pod failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "POD_ZERO_ALLOC_OK", "{}", report(&interp_out));

    let o2_out = compile_and_run_c(&src, &dir, "pod_o2", O2_FLAGS, &[], &[]);
    assert!(o2_out.status.success(), "O2 pod failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "POD_ZERO_ALLOC_OK", "{}", report(&o2_out));
    assert_zero_live(&o2_out, "pod_o2");

    let san_out = compile_and_run_c(&src, &dir, "pod_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")], &[]);
    assert!(san_out.status.success(), "ASan pod failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "POD_ZERO_ALLOC_OK", "{}", report(&san_out));
    assert_zero_live(&san_out, "pod_san");
    no_findings(&san_out);
}

#[test]
fn t6_classified_money_runtime_audit_and_caimaud1_frames() {
    let dir = private_dir(&repo_root().join("scratch/decimal_pkg"), "cls_runtime");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"cls_e2e\"\nlayer = 4\ndepends = [\"std\", \"decimal\", \"classified_money\"]\nclassified_fields = [\"salary\", \"credit_limit\"]\n",
    )
    .unwrap();
    let src = dir.join("cls_e2e.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.money;
import std.classified;
import std.audit;
import std.decimal.decimal;
import std.decimal.money128;
import std.classified_money.classified_money;

struct PayrollRecord {
    employee_id: Int,
    ccy: Int,
    salary: Classified[Str],
    credit_limit: Classified[Int],
}

fn check_refusal_policy(ch: Channel[RevealEntry], c_str: borrow Classified[Str], c_int: borrow Classified[Int]): Bool with Suspend {
    // First reveal succeeds and occupies the single slot.
    let ok1 = cls_reveal_money_str(c_str, ch, 11, 1, 501, 7) is Ok(_);
    // Second reveal MUST be refused with nothing dropped.
    let ref_str = cls_reveal_money128(c_str, ch, 11, 1, 502, 7) is Err(AuditFail::Refused);
    let ref_dec = cls_reveal_dec128(c_str, ch, 11, 1, 503, 7) is Err(ClsMoneyErr::Refused);
    let ref_m128 = cls_reveal_money128_val(c_str, 840, ch, 11, 7) is Err(ClsMoneyErr::Refused);
    let ref_int = cls_reveal_money_minor(c_int, ch, 11, 2, 504, 7) is Err(AuditFail::Refused);
    // Channel still holds ONLY the first entry (object == 501).
    let kept = match try_recv(ch) {
        Some(e) => e.principal == 11 && e.object == 501 && (try_recv(ch) is None),
        None => false,
    };
    ok1 && ref_str && ref_dec && ref_m128 && ref_int && kept
}

pub fn main() with Suspend {
    let amt = match dec128_parse_str("987654.32") { Ok(x) => x, Err(_) => dec128_zero() };
    let m128 = match money128_new(amt, 840) { Ok(x) => x, Err(_) => { print("M_ERR"); return {}; } };
    let rec = PayrollRecord {
        employee_id: 77,
        ccy: 840,
        salary: cls_classify_money128(m128),
        credit_limit: cls_classify_money_minor(Money { minor: 500000, ccy: 840 }),
    };

    if cls_mask_money128(rec.salary, 2) != "****32" { print("MASK_ERR"); return {}; }
    if cls_mask_money_str(rec.salary, 0) != "****" { print("MASK0_ERR"); return {}; }
    let same_dec = cls_classify_dec128(amt);
    if !cls_same_money_str(rec.salary, same_dec) { print("SAME_S_ERR"); return {}; }
    if !cls_same_money_minor(rec.credit_limit, cls_classify_money_minor(Money { minor: 500000, ccy: 840 })) {
        print("SAME_I_ERR"); return {};
    }

    let ch_fail: Channel[RevealEntry] = channel(1, Fail);
    let ch_dn: Channel[RevealEntry] = channel(1, DropNewest);
    let ch_do: Channel[RevealEntry] = channel(1, DropOldest);
    if !check_refusal_policy(ch_fail, rec.salary, rec.credit_limit) { print("FAIL_POL"); return {}; }
    if !check_refusal_policy(ch_dn, rec.salary, rec.credit_limit) { print("DN_POL"); return {}; }
    if !check_refusal_policy(ch_do, rec.salary, rec.credit_limit) { print("DO_POL"); return {}; }

    // Audited reveal + CAIMAUD1 hash-chained verification with zero plaintext
    let ch_ok: Channel[RevealEntry] = channel(4, Fail);
    let rev_m = match cls_reveal_money128_val(rec.salary, rec.ccy, ch_ok, 42, 9) {
        Ok(x) => x,
        Err(_) => { print("REV_ERR"); return {}; },
    };
    if !dec128_eq(money128_amount(rev_m), amt) || money128_ccy(rev_m) != 840 { print("REV_VAL"); return {}; }
    let ent = match try_recv(ch_ok) {
        Some(e) => e,
        None => { print("NO_ENT"); return {}; },
    };
    let hdr = au_frame(au_header_body(AU_ALGO_CRC32C, 1, 0, 1));
    var st = au_vs_new(true);
    var open = au_open_new();
    let hlen = au_frame_len(hdr, 0, bytes_len(hdr));
    if au_feed(st, open, hdr, 8, hlen) != AU_OK { print("HDR_FEED_ERR"); return {}; }
    let prev_h = au_last_hash(st);
    let frame = cls_audit_reveal_frame(ent, 1, 1735490000000, prev_h);
    // Plaintext "987654.32" must NEVER appear in the sealed audit frame!
    if bd_find(frame, bytes_from_str("987654"), 0) >= 0 { print("PLAINTEXT_LEAK"); return {}; }

    let flen = au_frame_len(frame, 0, bytes_len(frame));
    if au_feed(st, open, frame, 8, flen) != AU_OK { print("FRM_FEED_ERR"); return {}; }
    if au_entries(st) != 1 { print("CNT_ERR"); return {}; }
    print("CLS_MONEY_OK");
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "interp cls failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "CLS_MONEY_OK", "{}", report(&interp_out));

    let o2_out = compile_and_run_c(&src, &dir, "cls_o2", O2_FLAGS, &[], &[]);
    assert!(o2_out.status.success(), "O2 cls failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "CLS_MONEY_OK", "{}", report(&o2_out));

    let san_out = compile_and_run_c(&src, &dir, "cls_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")], &[]);
    assert!(san_out.status.success(), "ASan cls failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "CLS_MONEY_OK", "{}", report(&san_out));
    no_findings(&san_out);
}

#[test]
fn t7_negative_compile_fail_pins_e0706_e1401_e0406() {
    let dir = private_dir(&repo_root().join("scratch/decimal_pkg"), "neg_pins");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"neg_probe\"\nlayer = 4\ndepends = [\"std\", \"decimal\", \"classified_money\"]\n",
    )
    .unwrap();

    let cases: &[(&str, &str, &str)] = &[
        (
            "opaque_d64_lit.cm",
            "import std.decimal.decimal;\npub fn main() { let d = Decimal64 { coeff: 1, scale: 2 }; print(dec64_show(d)); }\n",
            "E0706",
        ),
        (
            "opaque_d64_field.cm",
            "import std.decimal.decimal;\npub fn main() { let d = match dec64_new(1, 2) { Ok(x) => x, Err(_) => { return {}; } }; print(d.coeff); }\n",
            "E0706",
        ),
        (
            "opaque_d128_lit.cm",
            "import std.decimal.decimal;\npub fn main() { let d = Decimal128 { hi: 0, lo: 1, meta: 0 }; print(dec128_show(d)); }\n",
            "E0706",
        ),
        (
            "opaque_d128_field.cm",
            "import std.decimal.decimal;\npub fn main() { let d = dec128_zero(); print(d.hi); }\n",
            "E0706",
        ),
        (
            "opaque_m128_lit.cm",
            "import std.decimal.decimal;\nimport std.decimal.money128;\npub fn main() { let m = Money128 { amount: dec128_zero(), ccy: 840 }; print(money128_show(m)); }\n",
            "E0706",
        ),
        (
            "opaque_m128_field.cm",
            "import std.decimal.decimal;\nimport std.decimal.money128;\npub fn main() { let m = match money128_zero(840, 2) { Ok(x) => x, Err(_) => { return {}; } }; print(m.ccy); }\n",
            "E0706",
        ),
        (
            "money128_plus_int.cm",
            "import std.decimal.decimal;\nimport std.decimal.money128;\npub fn main() { let m = match money128_zero(840, 2) { Ok(x) => x, Err(_) => { return {}; } }; let x = m + 1; print(x); }\n",
            "E1401",
        ),
        (
            "print_classified_money.cm",
            "import std.decimal.decimal;\nimport std.decimal.money128;\nimport std.classified_money.classified_money;\npub fn main() { let m = match money128_zero(840, 2) { Ok(x) => x, Err(_) => { return {}; } }; print(cls_classify_money128(m)); }\n",
            "E0406",
        ),
        (
            "log_classified_dec.cm",
            "import std.decimal.decimal;\nimport std.classified_money.classified_money;\npub fn main() { log(cls_classify_dec128(dec128_zero())); }\n",
            "E0406",
        ),
        (
            "eq_classified_dec.cm",
            "import std.decimal.decimal;\nimport std.classified_money.classified_money;\npub fn main() { let a = cls_classify_dec128(dec128_zero()); let b = cls_classify_dec128(dec128_zero()); print(a == b); }\n",
            "E1401",
        ),
    ];

    for (fname, src, code) in cases {
        let p = dir.join(fname);
        fs::write(&p, src).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], scaled(60));
        assert!(!out.status.success(), "{fname}: expected compile failure {code}, but succeeded\n{}", report(&out));
        let err = text(&out.stderr);
        assert!(err.contains(code), "{fname}: expected `{code}` in stderr\n{}", report(&out));
    }

    // Separate package with `classified_fields = ["salary"]` to test missing Classified[...] wrapper (E1401).
    let cf_dir = private_dir(&repo_root().join("scratch/decimal_pkg"), "neg_cls_field");
    fs::write(
        cf_dir.join("caiman.toml"),
        "package = \"neg_cf\"\nlayer = 4\ndepends = [\"std\"]\nclassified_fields = [\"salary\"]\n",
    )
    .unwrap();
    let cf_src = cf_dir.join("missing_classified_field.cm");
    fs::write(
        &cf_src,
        "struct BadPayroll { salary: Str }\npub fn main() { let p = BadPayroll { salary: \"100.00\" }; print(p.salary); }\n",
    )
    .unwrap();
    let cf_out = run_bin(&[cf_src.to_str().unwrap()], &[], scaled(60));
    assert!(!cf_out.status.success(), "missing_classified_field: expected E1401\n{}", report(&cf_out));
    assert!(text(&cf_out.stderr).contains("E1401"), "{}", report(&cf_out));
}
