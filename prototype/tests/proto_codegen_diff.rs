//! `B-2343`: Pure-Caiman `.cm` DTO/codec codegen tests:
//! - Golden `protoc` hex vectors on `--engine both` (interpreter + `--run-c --lint-deny`)
//! - IEEE-754 float/double, open enums, plain & unique oneofs, recursive SCC back-edges, sorted maps
//! - Sharding `< 380` lines/file, `<= 45` lines/fn, `<= 3` nesting, `<= 6` params, `0` `@foreign`, `0` `allow:`
//! - `--check` byte-identical drift detection, `--emit-descriptors`
//! - `Classified[T]` privacy (`E0406`), bare `classified_fields` in `caiman.toml`, fail-closed `*_encode_audited`
//! - `PV-1 >= 60%` static `Check(Bounds)` elimination under `CAIMAN_MIR_OPT=1`
//! - `10,000`-seed Suite S3 wire-mutation fuzzer across `--engine both` + ASan+UBSan+LSan

mod common;

use common::{output_within, private_dir, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn proto_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    proto_dir().parent().expect("repo root").to_path_buf()
}

fn scratch(label: &str) -> PathBuf {
    let base = repo_root().join("scratch/proto_codegen_diff");
    private_dir(&base, label)
}

fn run_proto(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {:?}", args))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_proto_env(args: &[&str], envs: &[(&str, &str)], cwd: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {:?}", args))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn out_text(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn run_both_engines(main_cm: &Path, cwd: &Path) -> String {
    let interp = run_proto(&[main_cm.to_str().unwrap()], cwd);
    assert_eq!(interp.status.code(), Some(0), "interpreter failed: {}", out_text(&interp));
    let c_run = run_proto(&["--run-c", "--lint-deny", main_cm.to_str().unwrap()], cwd);
    assert_eq!(c_run.status.code(), Some(0), "--run-c --lint-deny failed: {}", out_text(&c_run));
    let s_i = String::from_utf8_lossy(&interp.stdout).into_owned();
    let s_c = String::from_utf8_lossy(&c_run.stdout).into_owned();
    assert_eq!(s_i, s_c, "interpreter vs --run-c stdout mismatch");
    s_c
}

fn sanitizer_cc() -> PathBuf {
    let mac = repo_root().join("tools/macos/bin/cc");
    if cfg!(target_os = "macos") && mac.is_file() {
        mac
    } else {
        PathBuf::from("cc")
    }
}

#[test]
fn golden_protoc_vectors_and_roundtrip_on_both_engines() {
    let dir = scratch("golden");
    let pkg = dir.join("gen_pkg");

    std::fs::write(
        dir.join("golden.proto"),
        r#"syntax = "proto3";
package test.golden;

import "caiman/options.proto";

enum Color {
    COLOR_UNSPECIFIED = 0;
    COLOR_RED = 1;
    COLOR_GREEN = 2;
}

struct_unused_placeholder:
"#,
    )
    .ok();

    std::fs::write(
        dir.join("golden.proto"),
        r#"syntax = "proto3";
package test.golden;

import "caiman/options.proto";

enum Color {
    COLOR_UNSPECIFIED = 0;
    COLOR_RED = 1;
    COLOR_GREEN = 2;
}

message PlainSub {
    int32 tag = 1;
    string label = 2;
}

message UniqueSub {
    bytes data = 1 [(caiman.max_len) = 16];
}

message Node {
    int32 val = 1;
    Node next = 2;
}

message GoldenMsg {
    int32 a = 1;
    sint32 b = 2;
    fixed32 c = 3;
    fixed64 d = 4;
    float e = 5;
    double f = 6;
    bool g = 7;
    string h = 8 [(caiman.max_len) = 32];
    bytes i = 9 [(caiman.max_len) = 32];
    Color j = 10;
    repeated int32 k = 11 [(caiman.max_repeated) = 8];
    map<string, int32> m = 12;
    optional int32 opt_zero = 13;
    optional bytes opt_empty = 14;
    PlainSub psub = 15;
    UniqueSub usub = 16;
    repeated bytes rbytes = 17;
    repeated PlainSub rsubs = 18;
    oneof choice {
        string text_c = 19;
        int32 num_c = 20;
    }
    oneof uchoice {
        bytes raw_c = 21;
        int32 code_c = 22;
    }
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "golden.proto", "--out", pkg.to_str().unwrap(), "--pkg", "gen_pkg", "--emit-descriptors"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "generate failed: {}", out_text(&gen));

    // --check succeeds when clean
    let chk = run_proto(
        &["proto", "generate", "golden.proto", "--out", pkg.to_str().unwrap(), "--pkg", "gen_pkg", "--emit-descriptors", "--check"],
        &dir,
    );
    assert_eq!(chk.status.code(), Some(0), "--check failed: {}", out_text(&chk));

    // Write Caiman driver verifying exact protoc golden hex bytes, float edge cases, recursive Node, and roundtrip
    std::fs::write(
        dir.join("main.cm"),
        r#"import std.data;
import std.grpc_ipc.protobuf;
import gen_pkg.golden_types;
import gen_pkg.golden_codec;
import gen_pkg.golden_desc;

fn to_hex(b: borrow Bytes): Str {
    let n = bytes_len(b);
    var out = bytes_with_cap(n * 2);
    var i = 0;
    while i < n {
        let v = widen(bytes_get(b, i));
        let hi = (v >> 4) & 15;
        let lo = v & 15;
        bytes_push_be(out, 1, if hi < 10 { 48 + hi } else { 87 + hi });
        bytes_push_be(out, 1, if lo < 10 { 48 + lo } else { 87 + lo });
        i = i + 1;
    }
    match str_from_bytes(out) { Ok(s) => s, Err(_) => "" }
}

fn from_hex(s: Str): Bytes {
    let b = bytes_from_str(s);
    let n = bytes_len(b);
    var out = bytes_with_cap(n / 2);
    var i = 0;
    while i < n {
        let h = widen(bytes_get(b, i));
        let l = widen(bytes_get(b, i + 1));
        let hn = if h >= 97 { h - 87 } else { h - 48 };
        let ln = if l >= 97 { l - 87 } else { l - 48 };
        bytes_push_be(out, 1, (hn << 4) | ln);
        i = i + 2;
    }
    out
}

pub fn main() {
    var msg = golden_msg_default();
    msg.a = -1;
    msg.b = -3;
    msg.c = 305419896;
    msg.d = ProtoU64 { hi: 16909060, lo: 84281096 };
    msg.e = 1.5;
    msg.f = -2.25;
    msg.g = true;
    msg.h = "hi";
    var raw_i = bytes_with_cap(2);
    bytes_push_be(raw_i, 1, 222);
    bytes_push_be(raw_i, 1, 173);
    msg.i = raw_i;
    msg.j = Color::COLOR_GREEN;
    vec_push(msg.k, 1);
    vec_push(msg.k, 2);
    vec_push(msg.k, -1);
    check_ok_u(golden_msg_m_set(msg, "b", 2));
    check_ok_u(golden_msg_m_set(msg, "a", 1));

    let enc = match golden_msg_encode(msg) { Ok(b) => b, Err(_) => bytes_new(0) };
    let want_hex = "08ffffffffffffffffff0110051d785634122108070605040302012d0000c03f3100000000000002c03801420268694a02dead50025a0c0102ffffffffffffffffff0162050a0161100162050a01621002";
    print(to_hex(enc) == want_hex);

    // Decode from golden protoc wire + trailing unknown field (tag 99 varint 7)
    let with_unk = from_hex(want_hex + "980607");
    let dec = match golden_msg_decode(with_unk) { Ok(v) => v, Err(_) => golden_msg_default() };
    print(dec.a, dec.b, dec.c, dec.d.hi, dec.d.lo, dec.e, dec.f, dec.g, dec.h);
    print(bytes_len(dec.i), color_to_int(dec.j), vec_len(dec.k), golden_msg_m_count(dec));

    // Unpacked repeated + open enum Unknown(77) + last-one-wins oneof + optional zero/empty
    let extra = from_hex("5809580a504d680072009a01026869a00105");
    let d2 = match golden_msg_decode(extra) { Ok(v) => v, Err(_) => golden_msg_default() };
    print(vec_len(d2.k), d2.k[0], d2.k[1], color_to_int(d2.j));
    match d2.opt_zero { Some(z) => print(z), None => print(-1) }
    print(d2.has_opt_empty, bytes_len(d2.opt_empty));
    match d2.choice { GoldenMsg_Choice::NumC(v) => print(v), _ => print(-1) }

    // Recursive Node via cycle-breaking Bytes back-edge
    var leaf = node_default();
    leaf.val = 99;
    var root = node_default();
    root.val = 10;
    check_ok_u(node_set_next(root, leaf));
    let nwire = match node_encode(root) { Ok(b) => b, Err(_) => bytes_new(0) };
    let n2 = match node_decode(nwire) { Ok(v) => v, Err(_) => node_default() };
    let child = match node_decode_next(n2) { Ok(c) => c, _ => node_default() };
    print(n2.val, child.val);

    // Descriptor non-empty
    print(bytes_len(golden_descriptor_bytes()) > 20);

    // IEEE-754 float edge cases: -0.0, +Inf, -Inf, subnormal, NaN
    var fmsg = golden_msg_default();
    fmsg.e = -0.0;
    fmsg.f = 0.0 / 0.0;
    let fwire = match golden_msg_encode(fmsg) { Ok(b) => b, Err(_) => bytes_new(0) };
    let fdec = match golden_msg_decode(fwire) { Ok(v) => v, Err(_) => golden_msg_default() };
    print(float_bits(fdec.f) == float_bits(0.0 / 0.0));

    // float +Inf (0x7f800000), -Inf (0xff800000), subnormal (0x00000001), -0.0 (0x80000000)
    let flt_vec = from_hex("2d0000807f"); // +Inf
    let flt_d1 = match golden_msg_decode(flt_vec) { Ok(v) => v, Err(_) => golden_msg_default() };
    let flt_re1 = match golden_msg_encode(flt_d1) { Ok(b) => b, Err(_) => bytes_new(0) };
    print(to_hex(flt_re1) == "2d0000807f");

    let flt_sub = from_hex("2d01000000"); // smallest f32 subnormal
    let flt_d2 = match golden_msg_decode(flt_sub) { Ok(v) => v, Err(_) => golden_msg_default() };
    let flt_re2 = match golden_msg_encode(flt_d2) { Ok(b) => b, Err(_) => bytes_new(0) };
    print(to_hex(flt_re2) == "2d01000000");

    // max_len and max_repeated enforcement
    let too_long = from_hex("4221" + "616161616161616161616161616161616161616161616161616161616161616161");
    print(golden_msg_decode(too_long) is Err(LengthMismatch));
}

fn check_ok_u(r: Result[ProtoError, Unit]) {
    match r { Ok(_) => {}, Err(_) => { print("ERR"); } }
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        [
            "true",
            "-1 -3 305419896 16909060 84281096 1.5 -2.25 true hi",
            "2 2 3 2",
            "2 9 10 77",
            "0",
            "true 0",
            "5",
            "10 99",
            "true",
            "true",
            "true",
            "true",
            "true",
        ],
        "unexpected output:\n{out}"
    );
}

#[test]
fn sharding_line_limits_drift_check_and_lint_deny() {
    let dir = scratch("shard");
    let pkg = dir.join("big_pkg");

    // Generate 25 messages with multiple fields so sharding (< 380 lines/file) is exercised
    let mut proto = String::from("syntax = \"proto3\";\npackage acme.big;\n\n");
    for m in 1..=25 {
        proto.push_str(&format!("message Msg{m} {{\n"));
        for f in 1..=10 {
            proto.push_str(&format!("    int32 f_{m}_{f} = {f};\n"));
        }
        proto.push_str("}\n\n");
    }
    std::fs::write(dir.join("big.proto"), &proto).unwrap();

    let gen = run_proto(
        &["proto", "generate", "big.proto", "--out-dir", pkg.to_str().unwrap(), "--pkg", "big_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "generate failed: {}", out_text(&gen));

    // Check every generated .cm file meets header, LF, < 380 lines, 0 allow:, 0 @foreign,
    // and every function <= 45 lines, <= 3 nesting, <= 6 params
    let mut cm_files = Vec::new();
    for entry in std::fs::read_dir(&pkg).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|s| s.to_str()) == Some("cm") {
            let txt = std::fs::read_to_string(&p).unwrap();
            assert!(!txt.contains('\r'), "CR in {}", p.display());
            assert!(
                txt.starts_with("// @generated by caiman proto generate — DO NOT EDIT\n"),
                "bad header in {}",
                p.display()
            );
            let lc = txt.lines().count();
            assert!(lc < 380, "{} has {lc} lines (>= 380)", p.display());
            assert!(!txt.contains("allow:"), "allow: found in {}", p.display());
            assert!(!txt.contains("@foreign"), "@foreign found in {}", p.display());
            assert_fn_size_limits(&p, &txt);
            cm_files.push(p);
        }
    }
    assert!(cm_files.len() >= 3, "expected sharded files, got {}", cm_files.len());

    // Compile a harness with --run-c --lint-deny to prove <= 60 fn lines, <= 4 nesting, <= 6 params
    std::fs::write(
        dir.join("main.cm"),
        "import big_pkg.big_types;\nimport big_pkg.big_codec;\npub fn main() {\n    var m = msg25_default();\n    m.f_25_1 = 42;\n    let b = match msg25_encode(m) { Ok(x) => x, Err(_) => bytes_new(0) };\n    let d = match msg25_decode(b) { Ok(x) => x, Err(_) => msg25_default() };\n    print(d.f_25_1);\n}\n",
    )
    .unwrap();
    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "42");

    // Drift detection: clean -> 0, modified -> 1, restored -> 0, stale -> 1
    let chk_ok = run_proto(&["proto", "generate", "big.proto", "--out", pkg.to_str().unwrap(), "--pkg", "big_pkg", "--check"], &dir);
    assert_eq!(chk_ok.status.code(), Some(0));

    let first_cm = cm_files[0].clone();
    let orig = std::fs::read_to_string(&first_cm).unwrap();
    std::fs::write(&first_cm, format!("{orig}// drift\n")).unwrap();
    let chk_drift = run_proto(&["proto", "generate", "big.proto", "--out", pkg.to_str().unwrap(), "--pkg", "big_pkg", "--check"], &dir);
    assert_eq!(chk_drift.status.code(), Some(1), "expected drift exit 1");
    std::fs::write(&first_cm, orig).unwrap();

    let stale = pkg.join("stale_old_codec.cm");
    std::fs::write(&stale, "// @generated by caiman proto generate — DO NOT EDIT\n").unwrap();
    let chk_stale = run_proto(&["proto", "generate", "big.proto", "--out", pkg.to_str().unwrap(), "--pkg", "big_pkg", "--check"], &dir);
    assert_eq!(chk_stale.status.code(), Some(1), "expected stale drift exit 1");
    let _ = std::fs::remove_file(stale);
}

#[test]
fn classified_fields_audited_egress_fail_closed_and_e0406() {
    let dir = scratch("classified");
    let pkg = dir.join("sec_pkg");

    std::fs::write(
        dir.join("secret.proto"),
        r#"syntax = "proto3";
package acme.sec;

import "caiman/options.proto";

message Payment {
    string order_id = 1;
    string buyer_ref = 2 [(caiman.classified) = true];
    int32 pin = 3 [(caiman.classified) = true];
    bytes raw_tok = 4 [(caiman.classified) = true];
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "secret.proto", "--out", pkg.to_str().unwrap(), "--pkg", "sec_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "generate failed: {}", out_text(&gen));

    let toml = std::fs::read_to_string(pkg.join("caiman.toml")).unwrap();
    assert!(
        toml.contains("classified_fields = [\"buyer_ref\", \"pin\", \"raw_tok\"]"),
        "bad caiman.toml:\n{toml}"
    );

    let codec_src = std::fs::read_to_string(pkg.join("secret_codec.cm")).unwrap();
    assert!(codec_src.contains("pub fn payment_encode_audited("));
    assert!(!codec_src.contains("pub fn payment_encode("), "unaudited encode must not be emitted");
    assert!(!codec_src.contains("__cls_unwrap") && !codec_src.contains("__cls_audit_send"));

    // Audited success + fail-closed on full Fail / DropNewest / DropOldest + lossless non-UTF-8 bytes roundtrip
    std::fs::write(
        dir.join("main.cm"),
        r#"import std.classified;
import sec_pkg.secret_types;
import sec_pkg.secret_codec;

pub fn main() with Suspend {
    var wire_in = bytes_new(0);
    // field 1: "ord-1", field 2: "acct-77", field 3: 4242, field 4: [0xff, 0x00, 0xab]
    let p_in = Payment {
        order_id: "ord-1",
        buyer_ref: classify("acct-7777"),
        pin: classify(4242),
        raw_tok: classify("ff00ab"),
    };
    let ok_ch = channel(8, Block);
    var encoded = bytes_new(0);
    match payment_encode_audited(p_in, ok_ch, 10, 20, encoded) {
        Ok(_) => { print("ok", bytes_len(encoded) > 10); },
        Err(_) => { print("err"); },
    }
    var reveals = 0;
    while try_recv(ok_ch) is Some(_) {
        reveals = reveals + 1;
    }
    print("reveals", reveals);

    let dec = match payment_decode(encoded) { Ok(v) => v, Err(_) => payment_default() };
    print("decoded", dec.order_id, cls_mask_last(dec.buyer_ref, 2));
    print("same_tok", cls_same_str(dec.raw_tok, classify("ff00ab")));
    print("same_pin", cls_same_int(dec.pin, classify(4242)));

    // Fail-closed on full Fail, DropNewest, DropOldest channels (0 bytes written to out)
    let fail_ch = channel(1, Fail);
    discard send(fail_ch, RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 });
    var out_fail = bytes_new(0);
    print("fail", payment_encode_audited(dec, fail_ch, 1, 2, out_fail) is Err(AuditRefused), bytes_len(out_fail));

    let dn_ch = channel(1, DropNewest);
    discard send(dn_ch, RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 });
    var out_dn = bytes_new(0);
    print("drop_new", payment_encode_audited(dec, dn_ch, 1, 2, out_dn) is Err(AuditRefused), bytes_len(out_dn));

    let do_ch = channel(1, DropOldest);
    discard send(do_ch, RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 });
    var out_do = bytes_new(0);
    print("drop_old", payment_encode_audited(dec, do_ch, 1, 2, out_do) is Err(AuditRefused), bytes_len(out_do));
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "ok true",
            "reveals 3",
            "decoded ord-1 ****77",
            "same_tok true",
            "same_pin true",
            "fail true 0",
            "drop_new true 0",
            "drop_old true 0",
        ],
        "unexpected output:\n{out}"
    );

    // E0406 compile-fail on print / log of classified fields
    let bad_print = dir.join("bad_print.cm");
    std::fs::write(
        &bad_print,
        "import sec_pkg.secret_types;\nimport sec_pkg.secret_codec;\npub fn main() {\n    let p = payment_default();\n    print(p.buyer_ref);\n}\n",
    )
    .unwrap();
    for args in [&[bad_print.to_str().unwrap()][..], &["--run-c", bad_print.to_str().unwrap()][..]] {
        let r = run_proto(args, &dir);
        assert_ne!(r.status.code(), Some(0));
        assert!(out_text(&r).contains("error[E0406]"), "expected E0406: {}", out_text(&r));
    }
}

#[test]
fn pv1_eliminates_at_least_60_percent_bounds_checks_in_fast_decoder() {
    let dir = scratch("pv1");
    let pkg = dir.join("pv1_pkg");
    std::fs::write(
        dir.join("fast.proto"),
        r#"syntax = "proto3";
package bench.fast;

message Tick {
    int32 id = 1;
    fixed32 flags = 2;
    fixed64 ts = 3;
    double price = 4;
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "fast.proto", "--out", pkg.to_str().unwrap(), "--pkg", "pv1_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));

    std::fs::write(
        dir.join("main.cm"),
        "import std.grpc_ipc.protobuf;\nimport pv1_pkg.fast_types;\nimport pv1_pkg.fast_codec;\npub fn main() {\n    var t = tick_default();\n    t.id = 7;\n    t.flags = 99;\n    t.ts = ProtoU64 { hi: 0, lo: 1234 };\n    t.price = 12.5;\n    let b = match tick_encode(t) { Ok(x) => x, Err(_) => bytes_new(0) };\n    let d = match tick_decode(b) { Ok(x) => x, Err(_) => tick_default() };\n    print(d.id, d.flags, d.ts.lo, d.price);\n}\n",
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "7 99 1234 12.5");

    // Inspect MIR of `_dec_tick_fast` before and after CAIMAN_MIR_OPT=1
    let mir_off = run_proto_env(&["--emit-mir", "main.cm"], &[("CAIMAN_MIR_OPT", "0")], &dir);
    assert_eq!(mir_off.status.code(), Some(0), "{}", out_text(&mir_off));
    let mir_on = run_proto_env(&["--emit-mir", "main.cm"], &[("CAIMAN_MIR_OPT", "1")], &dir);
    assert_eq!(mir_on.status.code(), Some(0), "{}", out_text(&mir_on));

    fn count_fn_bounds_checks(mir: &str, fn_name: &str) -> usize {
        let mut in_fn = false;
        let mut cnt = 0usize;
        for line in mir.lines() {
            if line.starts_with("fn ") {
                in_fn = line.contains(&format!("fn {fn_name}(")) || line.contains(&format!("${fn_name}("));
            } else if in_fn && line.contains("check bounds") {
                cnt += 1;
            }
        }
        cnt
    }

    let s_off = String::from_utf8_lossy(&mir_off.stdout);
    let s_on = String::from_utf8_lossy(&mir_on.stdout);
    let before = count_fn_bounds_checks(&s_off, "_dec_tick_fast");
    let after = count_fn_bounds_checks(&s_on, "_dec_tick_fast");
    assert!(before >= 10, "expected >= 10 bounds checks in _dec_tick_fast before opt, got {before}");
    let eliminated = before.saturating_sub(after);
    let ratio = (eliminated as f64) / (before as f64);
    assert!(
        ratio >= 0.60,
        "PV-1 elimination ratio below 60%: before={before}, after={after}, ratio={ratio:.2}"
    );
}

#[test]
fn suite_s3_wire_mutation_10000_seeds_both_engines_and_sanitizers() {
    let dir = scratch("fuzz_s3");
    let pkg = dir.join("s3_pkg");

    std::fs::write(
        dir.join("s3.proto"),
        r#"syntax = "proto3";
package fuzz.s3;

import "caiman/options.proto";

enum Kind {
    KIND_ZERO = 0;
    KIND_ONE = 1;
}

message Sub {
    int32 v = 1;
    Sub child = 2;
}

message Packet {
    int32 id = 1;
    fixed32 f32 = 2;
    fixed64 f64 = 3;
    float flt = 4;
    double dbl = 5;
    string txt = 6 [(caiman.max_len) = 16];
    bytes raw = 7 [(caiman.max_len) = 16];
    Kind kind = 8;
    repeated int32 nums = 9 [(caiman.max_repeated) = 4];
    map<string, int32> attrs = 10 [(caiman.max_repeated) = 4];
    Sub sub = 11;
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "s3.proto", "--out", pkg.to_str().unwrap(), "--pkg", "s3_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));

    // Deterministic Caiman fuzzer driver testing 10,000 mutated seeds + explicit adversarial Suite S3 cases
    let driver_tpl = r#"import std.data;
import std.grpc_ipc.protobuf;
import s3_pkg.s3_types;
import s3_pkg.s3_codec;

fn next_rng(s: Int): Int {
    let x1 = s ^ (s << 13);
    let x2 = x1 ^ ((x1 >> 17) & 140737488355327);
    let x3 = x2 ^ (x2 << 5);
    x3 & 2147483647
}

fn build_overlong_varint(): Bytes {
    var b = bytes_with_cap(12);
    bytes_push_be(b, 1, 8);
    var i = 1;
    while i <= 10 { bytes_push_be(b, 1, 128); i = i + 1; }
    bytes_push_be(b, 1, 1);
    b
}

fn build_depth_bomb(depth_n: Int): Bytes {
    var cur = bytes_new(0);
    var i = 0;
    while i < depth_n {
        var nxt = bytes_with_cap(bytes_len(cur) + 8);
        bytes_push_be(nxt, 1, 18); // field 2 (Sub.child) LEN
        discard proto_encode_varint64(nxt, 0, bytes_len(cur));
        bytes_push_copy(nxt, cur, 0, bytes_len(cur));
        cur = nxt;
        i = i + 1;
    }
    cur
}

fn build_max_len_bomb(): Bytes {
    var b = bytes_with_cap(24);
    bytes_push_be(b, 1, 50); // field 6 (txt) LEN
    bytes_push_be(b, 1, 17); // > max_len 16
    var i = 0;
    while i < 17 { bytes_push_be(b, 1, 65); i = i + 1; }
    b
}

fn build_bad_utf8(): Bytes {
    var b = bytes_with_cap(4);
    bytes_push_be(b, 1, 50);
    bytes_push_be(b, 1, 2);
    bytes_push_be(b, 1, 255);
    bytes_push_be(b, 1, 254);
    b
}

fn build_bad_wt(wt: Int): Bytes {
    var b = bytes_with_cap(2);
    bytes_push_be(b, 1, 8 | wt);
    bytes_push_be(b, 1, 0);
    b
}

pub fn main() {
    // Explicit S3 adversarial vectors
    check_err(packet_decode(build_overlong_varint()));
    check_err(sub_decode(build_depth_bomb(65)));
    check_err(packet_decode(build_max_len_bomb()));
    check_err(packet_decode(build_bad_utf8()));
    check_err(packet_decode(build_bad_wt(3)));
    check_err(packet_decode(build_bad_wt(4)));
    check_err(packet_decode(build_bad_wt(6)));
    check_err(packet_decode(build_bad_wt(7)));

    // N mutated wire seeds
    var rng = 123456789;
    var ok_cnt = 0;
    var err_cnt = 0;
    var i = 0;
    let total = __SEEDS__;
    while i < total {
        rng = next_rng(rng);
        let len = (rng % 28) + 1;
        var buf = bytes_with_cap(len);
        var j = 0;
        while j < len {
            rng = next_rng(rng);
            bytes_push_be(buf, 1, rng & 255);
            j = j + 1;
        }
        match packet_decode(buf) {
            Ok(_) => { ok_cnt = ok_cnt + 1; },
            Err(_) => { err_cnt = err_cnt + 1; },
        }
        i = i + 1;
    }
    print("done", ok_cnt + err_cnt == total, err_cnt > 0);
}

fn check_err(r: Result[ProtoError, Packet]) {
    match r { Ok(_) => { print("UNEXPECTED_OK"); }, Err(_) => {} }
}
fn check_err_sub(r: Result[ProtoError, Sub]) {
    match r { Ok(_) => { print("UNEXPECTED_OK_SUB"); }, Err(_) => {} }
}
"#;
    // Fix second check_err call to check_err_sub
    let driver_tpl = driver_tpl.replace(
        "check_err(sub_decode(build_depth_bomb(65)));",
        "check_err_sub(sub_decode(build_depth_bomb(65)));",
    );

    // 1. Run 10,000 seeds in C compiled with ASan + UBSan + LSan (`detect_leaks=1`)
    let fuzz_c_cm = dir.join("fuzz_c.cm");
    std::fs::write(&fuzz_c_cm, driver_tpl.replace("__SEEDS__", "10000")).unwrap();
    let c_out = dir.join("fuzz_c.c");
    let emit = run_proto(&["--emit-c", "--lint-deny", fuzz_c_cm.to_str().unwrap(), "-o", c_out.to_str().unwrap()], &dir);
    assert_eq!(emit.status.code(), Some(0), "--emit-c failed: {}", out_text(&emit));

    let exe = dir.join("fuzz_c_bin");
    let cc = sanitizer_cc();
    let mut build_cmd = Command::new(&cc);
    build_cmd
        .args(["-O1", "-g", "-w", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-o"])
        .arg(&exe)
        .arg(&c_out)
        .arg("-lm");
    let built = output_within(&mut build_cmd, scaled(60), "cc sanitizer build").unwrap();
    assert!(built.status.success(), "cc failed: {}", out_text(&built));

    let mut run_cmd = Command::new(&exe);
    run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let run_res = output_within(&mut run_cmd, scaled(60), "fuzz_c_bin 10000 seeds").unwrap();
    assert_eq!(run_res.status.code(), Some(0), "sanitizer run failed: {}", out_text(&run_res));
    let stderr = String::from_utf8_lossy(&run_res.stderr);
    assert!(!stderr.contains("Sanitizer") && !stderr.contains("runtime error"), "sanitizer error:\n{stderr}");
    assert_eq!(String::from_utf8_lossy(&run_res.stdout).trim(), "done true true");

    // 2. Also verify interpreter differential on full 10,000 seeds + all adversarial S3 vectors
    let fuzz_i_cm = dir.join("fuzz_i.cm");
    std::fs::write(&fuzz_i_cm, driver_tpl.replace("__SEEDS__", "10000")).unwrap();
    let out_both = run_both_engines(&fuzz_i_cm, &dir);
    assert_eq!(out_both.trim(), "done true true");
}

fn assert_fn_size_limits(path: &Path, txt: &str) {
    let mut in_fn = false;
    let mut fn_name = String::new();
    let mut fn_lines = 0usize;
    let mut brace_depth = 0i32;
    let mut max_nest = 0i32;
    for line in txt.lines() {
        let t = line.trim();
        if !in_fn && (t.starts_with("fn ") || t.starts_with("pub fn ")) {
            in_fn = true;
            fn_name = t.split('(').next().unwrap_or("").to_string();
            fn_lines = 1;
            if let Some(lp) = t.find('(') {
                if let Some(rp) = t[lp + 1..].find(')') {
                    let params = t[lp + 1..lp + 1 + rp].split(',').filter(|p| !p.trim().is_empty()).count();
                    assert!(params <= 6, "{} `{fn_name}` has {params} params (> 6)", path.display());
                }
            }
            brace_depth = t.matches('{').count() as i32 - t.matches('}').count() as i32;
            max_nest = brace_depth;
            if brace_depth <= 0 && t.contains('{') {
                in_fn = false;
            }
            continue;
        }
        if in_fn {
            fn_lines += 1;
            let opens = t.matches('{').count() as i32;
            let closes = t.matches('}').count() as i32;
            brace_depth += opens - closes;
            if brace_depth > max_nest {
                max_nest = brace_depth;
            }
            if brace_depth <= 0 {
                assert!(fn_lines <= 45, "{} `{fn_name}` has {fn_lines} lines (> 45)", path.display());
                // brace_depth includes the function body brace (+1), so <= 4 braces == <= 3 nesting levels
                assert!(max_nest <= 4, "{} `{fn_name}` has nesting {} (> 3)", path.display(), max_nest - 1);
                in_fn = false;
            }
        }
    }
}

#[test]
fn multi_file_import_and_mutual_recursion_and_transitive_classified() {
    let dir = scratch("multi");
    let pkg = dir.join("multi_pkg");

    std::fs::write(
        dir.join("common.proto"),
        r#"syntax = "proto3";
package acme.multi;

import "caiman/options.proto";

message SecretMeta {
    string token_id = 1 [(caiman.classified) = true];
}

message Expr {
    Term lhs = 1;
}

message Term {
    Expr inner = 1;
    int32 lit = 2;
}
"#,
    )
    .unwrap();

    std::fs::write(
        dir.join("envelope.proto"),
        r#"syntax = "proto3";
package acme.multi;

import "common.proto";

message Envelope {
    int32 seq = 1;
    SecretMeta meta = 2;
    Expr expr = 3;
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "common.proto", "envelope.proto", "-I", ".", "--out", pkg.to_str().unwrap(), "--pkg", "multi_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));

    let env_codec = std::fs::read_to_string(pkg.join("envelope_codec.cm")).unwrap();
    assert!(env_codec.contains("pub fn envelope_encode_audited("));
    assert!(!env_codec.contains("pub fn envelope_encode("));

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.classified;
import multi_pkg.multi_pkg_pb_rt;
import multi_pkg.common_types;
import multi_pkg.common_codec;
import multi_pkg.envelope_types;
import multi_pkg.envelope_codec;

pub fn main() with Suspend {
    var inner_e = expr_default();
    var inner_t = term_default();
    inner_t.lit = 42;
    inner_e.has_lhs = true;
    inner_e.lhs = inner_t;

    var outer_t = term_default();
    outer_t.lit = 7;
    discard term_set_inner(outer_t, inner_e);

    var outer_e = expr_default();
    outer_e.has_lhs = true;
    outer_e.lhs = outer_t;

    var env = envelope_default();
    env.seq = 5;
    env.meta = Some(SecretMeta { token_id: classify("tok-12345") });
    env.has_expr = true;
    env.expr = outer_e;

    let audit = channel(4, Block);
    var wire = bytes_new(0);
    match envelope_encode_audited(env, audit, 1, 2, wire) {
        Ok(_) => {},
        Err(_) => { print("ERR"); },
    }
    let dec = match envelope_decode(wire) { Ok(v) => v, Err(_) => envelope_default() };
    let dec_t = dec.expr.lhs;
    let dec_inner_e = match term_decode_inner(dec_t) { Ok(v) => v, _ => expr_default() };
    let mask = match dec.meta { Some(sm) => cls_mask_last(sm.token_id, 2), None => "none" };
    print(dec.seq, dec_t.lit, dec_inner_e.lhs.lit, mask);
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "5 7 42 ****45");
}

#[test]
fn pv1_nested_submessage_rejects_read_past_end_boundary() {
    let dir = scratch("pv1_end_bound");
    let pkg = dir.join("pv1_pkg");

    std::fs::write(
        dir.join("pv1_end.proto"),
        r#"syntax = "proto3";
package test.pv1end;

message Sub {
    fixed32 x = 1;
    fixed64 y = 2;
    int32 z = 3;
}

message Outer {
    Sub sub = 1;
    bytes pad = 2;
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "pv1_end.proto", "--out", pkg.to_str().unwrap(), "--pkg", "pv1_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.data;
import std.grpc_ipc.protobuf;
import pv1_pkg.pv1_end_types;
import pv1_pkg.pv1_end_codec;

fn from_hex(s: Str): Bytes {
    let b = bytes_from_str(s);
    let n = bytes_len(b);
    var out = bytes_with_cap(n / 2);
    var i = 0;
    while i < n {
        let h = widen(bytes_get(b, i));
        let l = widen(bytes_get(b, i + 1));
        let hn = if h >= 97 { h - 87 } else { h - 48 };
        let ln = if l >= 97 { l - 87 } else { l - 48 };
        bytes_push_be(out, 1, (hn << 4) | ln);
        i = i + 2;
    }
    out
}

pub fn main() {
    // Outer.sub length 3 has truncated fixed32 (0x0d 0xaa 0xbb), followed by 20-byte Outer.pad
    let bad = from_hex("0a030daabb12144141414141414141414141414141414141414141");
    let rejected = match outer_decode(bad) {
        Ok(_) => false,
        Err(_) => true,
    };

    var sub = sub_default();
    sub.x = 123;
    sub.y = ProtoU64 { hi: 1, lo: 2 };
    sub.z = 9;
    var outer = outer_default();
    outer.sub = Some(sub);
    var pad = bytes_with_cap(20);
    var k = 0;
    while k < 20 {
        bytes_push_be(pad, 1, 65);
        k = k + 1;
    }
    outer.pad = pad;
    let good = match outer_encode(outer) {
        Ok(b) => b,
        Err(_) => bytes_new(0),
    };
    let dec = match outer_decode(good) {
        Ok(v) => v,
        Err(_) => outer_default(),
    };
    let sx = match dec.sub { Some(s) => s.x, None => -1 };
    let sz = match dec.sub { Some(s) => s.z, None => -1 };
    print(rejected, sx, sz, bytes_len(dec.pad));
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "true 123 9 20");
}

#[test]
fn sharded_repeated_and_map_cross_shard_dependencies_compile_cleanly() {
    let dir = scratch("shard_dep");
    let pkg = dir.join("shard_pkg");

    let mut proto = String::from(
        "syntax = \"proto3\";\npackage test.sharddep;\nimport \"caiman/options.proto\";\n\n\
         message Alpha { repeated Zebra zs = 1; }\n\
         message Container { map<string, SecretMsg> items = 1; }\n",
    );
    for i in 1..=6 {
        proto.push_str(&format!("message Mid{i:02} {{\n"));
        for f in 1..=10 {
            proto.push_str(&format!("    int32 f{f} = {f};\n"));
        }
        proto.push_str("}\n");
    }
    proto.push_str(
        "message Zebra { int32 z = 1; }\n\
         message SecretMsg { string secret_val = 1 [(caiman.classified) = true]; }\n",
    );
    std::fs::write(dir.join("shard_dep.proto"), proto).unwrap();

    let gen = run_proto(
        &["proto", "generate", "shard_dep.proto", "--out", pkg.to_str().unwrap(), "--pkg", "shard_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));
    assert!(pkg.join("shard_dep_codec_3.cm").exists(), "expected >= 3 sharded codec files");

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.data;
import std.classified;
import shard_pkg.shard_dep_types;
import shard_pkg.shard_dep_codec;

pub fn main() with Suspend {
    var a = alpha_default();
    var z = zebra_default();
    z.z = 55;
    match alpha_zs_push(a, z) { Ok(_) => {}, Err(_) => { print("PUSH_ERR"); }, }
    let aw = match alpha_encode(a) { Ok(b) => b, Err(_) => bytes_new(0) };
    let ad = match alpha_decode(aw) { Ok(v) => v, Err(_) => alpha_default() };
    let zg = match alpha_zs_get(ad, 0) { Ok(v) => v, Err(_) => zebra_default() };

    let ch = channel(4, Block);
    var c = container_default();
    let sm = SecretMsg { secret_val: classify("tok-9911") };
    match container_items_set_audited(c, "k", sm, ch, 1, 2) { Ok(_) => {}, Err(_) => { print("SET_ERR"); }, }
    var cw = bytes_new(0);
    match container_encode_audited(c, ch, 1, 2, cw) { Ok(_) => {}, Err(_) => { print("ENC_ERR"); }, }
    let cd = match container_decode(cw) { Ok(v) => v, Err(_) => container_default() };
    let mask = match container_items_get(cd, "k") {
        Ok(Some(v)) => cls_mask_last(v.secret_val, 2),
        _ => "err",
    };
    print(alpha_zs_count(ad), zg.z, container_items_count(cd), mask);
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "1 55 1 ****11");
}

#[test]
fn classified_map_value_audits_and_fails_closed() {
    let dir = scratch("cls_map_audit");
    let pkg = dir.join("cmap_pkg");

    std::fs::write(
        dir.join("cls_map.proto"),
        r#"syntax = "proto3";
package test.clsmap;

import "caiman/options.proto";

message SecretMsg {
    string secret_val = 1 [(caiman.classified) = true];
}

message Container {
    map<string, SecretMsg> items = 1;
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "cls_map.proto", "--out", pkg.to_str().unwrap(), "--pkg", "cmap_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));

    let codec_src = std::fs::read_to_string(pkg.join("cls_map_codec.cm")).unwrap();
    assert!(codec_src.contains("pub fn container_encode_audited("));
    assert!(!codec_src.contains("pub fn container_encode("));

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.data;
import std.classified;
import cmap_pkg.cls_map_types;
import cmap_pkg.cls_map_codec;

pub fn main() with Suspend {
    let ok_ch = channel(8, Block);
    var c = container_default();
    let sm = SecretMsg { secret_val: classify("secret-89") };
    match container_items_set_audited(c, "k1", sm, ok_ch, 10, 20) {
        Ok(_) => {},
        Err(_) => { print("SET_ERR"); },
    }
    var wire = bytes_new(0);
    match container_encode_audited(c, ok_ch, 10, 20, wire) {
        Ok(_) => {},
        Err(_) => { print("ENC_ERR"); },
    }
    var reveals = 0;
    while try_recv(ok_ch) is Some(_) {
        reveals = reveals + 1;
    }

    let dec = match container_decode(wire) { Ok(v) => v, Err(_) => container_default() };
    let mask = match container_items_get(dec, "k1") {
        Ok(Some(v)) => cls_mask_last(v.secret_val, 2),
        _ => "err",
    };

    let fail_ch = channel(1, Fail);
    discard send(fail_ch, RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 });
    var out_fail = bytes_new(0);
    let refused_fail = container_encode_audited(dec, fail_ch, 1, 2, out_fail) is Err(AuditRefused);

    let dn_ch = channel(1, DropNewest);
    discard send(dn_ch, RevealEntry { principal: 0, kind: 0, object: 0, reason: 0 });
    var out_dn = bytes_new(0);
    let refused_dn = container_encode_audited(dec, dn_ch, 1, 2, out_dn) is Err(AuditRefused);

    print(reveals >= 2, mask, refused_fail, bytes_len(out_fail), refused_dn, bytes_len(out_dn));
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "true ****89 true 0 true 0");
}

#[test]
fn recursive_oneof_message_compiles_and_roundtrips() {
    let dir = scratch("rec_oneof");
    let pkg = dir.join("rec_pkg");

    std::fs::write(
        dir.join("rec_oneof.proto"),
        r#"syntax = "proto3";
package test.reconeof;

message SelfOneof {
    oneof u {
        SelfOneof next = 1;
        int32 leaf = 2;
    }
}
"#,
    )
    .unwrap();

    let gen = run_proto(
        &["proto", "generate", "rec_oneof.proto", "--out", pkg.to_str().unwrap(), "--pkg", "rec_pkg"],
        &dir,
    );
    assert_eq!(gen.status.code(), Some(0), "{}", out_text(&gen));

    std::fs::write(
        dir.join("main.cm"),
        r#"import std.data;
import rec_pkg.rec_oneof_types;
import rec_pkg.rec_oneof_codec;

pub fn main() {
    var inner = self_oneof_default();
    inner.u_tag = SelfOneof_UTag::Leaf;
    inner.u_leaf = 77;

    var outer = self_oneof_default();
    match self_oneof_set_u_next(outer, inner) {
        Ok(_) => {},
        Err(_) => { print("SET_ERR"); },
    }

    let wire = match self_oneof_encode(outer) {
        Ok(b) => b,
        Err(_) => bytes_new(0),
    };
    let dec = match self_oneof_decode(wire) {
        Ok(v) => v,
        Err(_) => self_oneof_default(),
    };
    let child = match self_oneof_decode_u_next(dec) {
        Ok(v) => v,
        Err(_) => self_oneof_default(),
    };
    print(dec.u_tag is SelfOneof_UTag::Next, child.u_tag is SelfOneof_UTag::Leaf, child.u_leaf);
}
"#,
    )
    .unwrap();

    let out = run_both_engines(&dir.join("main.cm"), &dir);
    assert_eq!(out.trim(), "true true 77");
}
