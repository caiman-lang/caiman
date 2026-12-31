//! `B-2340`: Integration tests for `caiman-proto proto check` and `proto_gen` (`proto3` lexer, parser,
//! virtual `caiman/options.proto`, import cycles, boundary tags, `P0001..P0012`, Tarjan SCC, `--against`).

mod common;

use common::{output_within, private_dir, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch(label: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch/proto_parser");
    private_dir(&base, label)
}

fn run_proto(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("proto").args(args).current_dir(cwd);
    output_within(&mut cmd, scaled(60), &format!("caiman-proto proto {:?}", args))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn valid_comprehensive_proto3_and_boundary_tags() {
    let dir = scratch("valid");
    std::fs::write(
        dir.join("common.proto"),
        r#"syntax = "proto3";
package acme.common;

enum Kind {
    KIND_UNSPECIFIED = 0;
    KIND_A = 1;
    KIND_ALIAS = 1;
    option allow_alias = true;
    reserved 99, 100 to 110;
    reserved "OLD_KIND";
}

message Meta {
    string trace_id = 1;
}
"#,
    )
    .unwrap();

    std::fs::write(
        dir.join("order.proto"),
        r#"syntax = "proto3";
package acme.orders;

import "caiman/options.proto";
import "common.proto";

enum Status {
    STATUS_UNSPECIFIED = 0;
    STATUS_OPEN = 1;
    STATUS_DONE = 2;
}

message Order {
    reserved 50, 60 to 70;
    reserved "legacy_field";

    message LineItem {
        int32 sku = 1;
        int64 qty = 2;
    }

    int32 id = 1;
    uint64 seq = 18999;
    sint32 delta = 20000;
    fixed64 big_tag = 536870911;
    optional string note = 2 [(caiman.max_len) = 256];
    repeated int32 flags = 3 [packed = false];
    repeated LineItem items = 4 [(caiman.max_repeated) = 64];
    map<string, int64> attrs = 5;
    map<sint32, acme.common.Meta> metas = 6;
    acme.common.Kind kind = 7;
    Status status = 8;
    string buyer_email = 9 [(caiman.classified) = true];
    bytes raw_token = 10 [(caiman.classified) = true];
    sint64 secret_pin = 11 [(caiman.classified) = true];

    oneof payment {
        string card_last4 = 12;
        int64 wallet_id = 13;
        LineItem voucher = 14;
    }
}

service OrderSvc {
    rpc GetOrder(Order) returns (Order) {
        option (caiman.idempotent) = true;
    }
    rpc StreamOrders(stream Order) returns (stream Order);
}
"#,
    )
    .unwrap();

    // Subcommand form
    let out = run_proto(&["check", "order.proto", "-I", "."], &dir);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_str(&out));

    // Shorthand --check with order-independent flags
    let out2 = run_proto(&["order.proto", "--check", "--import-path=."], &dir);
    assert_eq!(out2.status.code(), Some(0), "stderr: {}", stderr_str(&out2));
}

#[test]
fn diagnostics_p0001_through_p0012_exact_file_line_col() {
    let dir = scratch("diags");

    let cases: &[(&str, &str, &str)] = &[
        // P0001: missing syntax and proto2 syntax
        ("p0001_missing.proto", "message M { int32 a = 1; }\n", "p0001_missing.proto:1:1: error[P0001]:"),
        ("p0001_proto2.proto", "syntax = \"proto2\";\nmessage M { int32 a = 1; }\n", "p0001_proto2.proto:1:10: error[P0001]:"),
        // P0002: proto2 required, group, extend, default
        ("p0002_req.proto", "syntax = \"proto3\";\nmessage M { required int32 a = 1; }\n", "p0002_req.proto:2:13: error[P0002]:"),
        ("p0002_grp.proto", "syntax = \"proto3\";\nmessage M { group G = 1 {} }\n", "p0002_grp.proto:2:13: error[P0002]:"),
        ("p0002_ext.proto", "syntax = \"proto3\";\nextend M { int32 a = 1; }\n", "p0002_ext.proto:2:1: error[P0002]:"),
        ("p0002_def.proto", "syntax = \"proto3\";\nmessage M { string a = 1 [default = \"x\"]; }\n", "p0002_def.proto:2:27: error[P0002]:"),
        // P0003: path escape
        ("p0003_esc.proto", "syntax = \"proto3\";\nimport \"../evil.proto\";\nmessage M {}\n", "p0003_esc.proto:2:8: error[P0003]:"),
        // P0004: tag 0, 19000, 19999, 536870912
        ("p0004_zero.proto", "syntax = \"proto3\";\nmessage M { int32 a = 0; }\n", "p0004_zero.proto:2:23: error[P0004]:"),
        ("p0004_res19k.proto", "syntax = \"proto3\";\nmessage M { int32 a = 19000; }\n", "p0004_res19k.proto:2:23: error[P0004]:"),
        ("p0004_res19999.proto", "syntax = \"proto3\";\nmessage M { int32 a = 19999; }\n", "p0004_res19999.proto:2:23: error[P0004]:"),
        ("p0004_max.proto", "syntax = \"proto3\";\nmessage M { int32 a = 536870912; }\n", "p0004_max.proto:2:23: error[P0004]:"),
        // P0005: duplicate tag, duplicate field name, duplicate enum number without allow_alias
        ("p0005_tag.proto", "syntax = \"proto3\";\nmessage M { int32 a = 1; int32 b = 1; }\n", "p0005_tag.proto:2:32: error[P0005]:"),
        ("p0005_name.proto", "syntax = \"proto3\";\nmessage M { int32 a = 1; oneof u { int32 a = 2; } }\n", "p0005_name.proto:2:42: error[P0005]:"),
        ("p0005_enum.proto", "syntax = \"proto3\";\nenum E { A = 0; B = 0; }\n", "p0005_enum.proto:2:17: error[P0005]:"),
        // P0006: reserved tag / name collision
        ("p0006_tag.proto", "syntax = \"proto3\";\nmessage M { reserved 5 to 10; int32 a = 7; }\n", "p0006_tag.proto:2:37: error[P0006]:"),
        ("p0006_name.proto", "syntax = \"proto3\";\nmessage M { reserved \"old\"; int32 old = 1; }\n", "p0006_name.proto:2:35: error[P0006]:"),
        // P0007: enum missing 0 first variant
        ("p0007_nz.proto", "syntax = \"proto3\";\nenum E { A = 1; B = 0; }\n", "p0007_nz.proto:2:14: error[P0007]:"),
        ("p0007_empty.proto", "syntax = \"proto3\";\nenum E {}\n", "p0007_empty.proto:2:1: error[P0007]:"),
        // P0008: invalid map keys
        ("p0008_flt.proto", "syntax = \"proto3\";\nmessage M { map<float, string> m = 1; }\n", "p0008_flt.proto:2:17: error[P0008]:"),
        ("p0008_bytes.proto", "syntax = \"proto3\";\nmessage M { map<bytes, int32> m = 1; }\n", "p0008_bytes.proto:2:17: error[P0008]:"),
        // P0009: invalid [(caiman.classified) = true] targets + bare name collision
        ("p0009_bool.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage M { bool ok = 1 [(caiman.classified) = true]; }\n", "p0009_bool.proto:3:18: error[P0009]:"),
        ("p0009_float.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage M { float f = 1 [(caiman.classified) = true]; }\n", "p0009_float.proto:3:19: error[P0009]:"),
        ("p0009_u64.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage M { uint64 u = 1 [(caiman.classified) = true]; }\n", "p0009_u64.proto:3:20: error[P0009]:"),
        ("p0009_rep.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage M { repeated string s = 1 [(caiman.classified) = true]; }\n", "p0009_rep.proto:3:29: error[P0009]:"),
        ("p0009_enum.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nenum E { Z = 0; }\nmessage M { E e = 1 [(caiman.classified) = true]; }\n", "p0009_enum.proto:4:15: error[P0009]:"),
        ("p0009_msg.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage Inner { int32 x = 1; }\nmessage M { Inner i = 1 [(caiman.classified) = true]; }\n", "p0009_msg.proto:4:19: error[P0009]:"),
        ("p0009_coll.proto", "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage A { string secret = 1 [(caiman.classified) = true]; }\nmessage B { string secret = 1; }\n", "p0009_coll.proto:4:20: error[P0009]:"),
        // P0010: unresolved type and missing import
        ("p0010_ty.proto", "syntax = \"proto3\";\nmessage M { Missing x = 1; }\n", "p0010_ty.proto:2:21: error[P0010]:"),
        ("p0010_imp.proto", "syntax = \"proto3\";\nimport \"missing.proto\";\nmessage M {}\n", "p0010_imp.proto:2:8: error[P0010]:"),
        // P0011: repeated/map inside oneof
        ("p0011_rep.proto", "syntax = \"proto3\";\nmessage M { oneof u { repeated int32 a = 1; } }\n", "p0011_rep.proto:2:23: error[P0011]:"),
        ("p0011_map.proto", "syntax = \"proto3\";\nmessage M { oneof u { map<string, int32> a = 1; } }\n", "p0011_map.proto:2:23: error[P0011]:"),
        // P0012: invalid (caiman.idempotent) target / non-bool
        ("p0012_top.proto", "syntax = \"proto3\";\noption (caiman.idempotent) = true;\nmessage M {}\n", "p0012_top.proto:2:8: error[P0012]:"),
        ("p0012_msg.proto", "syntax = \"proto3\";\nmessage M { option (caiman.idempotent) = true; }\n", "p0012_msg.proto:2:20: error[P0012]:"),
        ("p0012_val.proto", "syntax = \"proto3\";\nmessage M {}\nservice S { rpc Call(M) returns (M) { option (caiman.idempotent) = \"yes\"; } }\n", "p0012_val.proto:3:46: error[P0012]:"),
    ];

    for (fname, src, want_prefix) in cases {
        std::fs::write(dir.join(fname), src).unwrap();
        let out = run_proto(&["check", fname], &dir);
        assert_eq!(out.status.code(), Some(1), "{fname} stderr: {}", stderr_str(&out));
        let err = stderr_str(&out);
        assert!(err.contains(want_prefix), "{fname}: wanted `{want_prefix}` in:\n{err}");
        if *fname == "p0009_enum.proto" || *fname == "p0009_msg.proto" {
            assert_eq!(err.matches("error[P0009]:").count(), 1, "{fname} emitted duplicate P0009:\n{err}");
        }
    }
}

#[test]
fn cyclic_import_detected_with_p0003() {
    let dir = scratch("cycle");
    std::fs::write(dir.join("a.proto"), "syntax = \"proto3\";\nimport \"b.proto\";\nmessage A {}\n").unwrap();
    std::fs::write(dir.join("b.proto"), "syntax = \"proto3\";\nimport \"a.proto\";\nmessage B {}\n").unwrap();

    let out = run_proto(&["check", "a.proto"], &dir);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr_str(&out);
    assert!(err.contains("b.proto:2:8: error[P0003]: cyclic import detected"), "{err}");
}

#[test]
fn evolution_checker_against_baseline() {
    let dir = scratch("evo");
    std::fs::write(
        dir.join("v1.proto"),
        r#"syntax = "proto3";
package acme;

enum State {
    STATE_UNSPECIFIED = 0;
    STATE_ACTIVE = 1;
    STATE_CLOSED = 2;
}

message Record {
    int32 id = 1;
    string name = 2;
    State state = 3;
    int32 old_code = 4;
    oneof kind {
        string tag = 5;
    }
}
"#,
    )
    .unwrap();

    // Compatible evolution: reserved removed tag 4 & enum 2, added new field 6 & enum 3
    std::fs::write(
        dir.join("v2_ok.proto"),
        r#"syntax = "proto3";
package acme;

enum State {
    STATE_UNSPECIFIED = 0;
    STATE_ACTIVE = 1;
    STATE_PAUSED = 3;
    reserved 2;
}

message Record {
    reserved 4;
    int32 id = 1;
    string name = 2;
    State state = 3;
    oneof kind {
        string tag = 5;
    }
    bool verified = 6;
}
"#,
    )
    .unwrap();

    let ok_out = run_proto(&["check", "v2_ok.proto", "--against", "v1.proto"], &dir);
    assert_eq!(ok_out.status.code(), Some(0), "stderr: {}", stderr_str(&ok_out));

    // Incompatible: removed tag 4 without reserving, changed int32 -> fixed32 on 1, moved 2 into oneof, removed enum 2
    std::fs::write(
        dir.join("v2_bad.proto"),
        r#"syntax = "proto3";
package acme;

enum State {
    STATE_UNSPECIFIED = 0;
    STATE_ACTIVE = 1;
}

message Record {
    fixed32 id = 1;
    State state = 3;
    oneof kind {
        string name = 2;
        string tag = 5;
    }
}
"#,
    )
    .unwrap();

    let bad_out = run_proto(&["check", "v2_bad.proto", "--against", "v1.proto"], &dir);
    assert_eq!(bad_out.status.code(), Some(1));
    let err = stderr_str(&bad_out);
    assert!(err.contains("error[P0006]:"), "{err}");
    assert!(err.contains("tag 1") && err.contains("tag 2") && err.contains("tag 4") && err.contains("STATE_CLOSED"), "{err}");
}

#[test]
fn cli_invalid_usage_exits_2() {
    let dir = scratch("cli_err");
    let out = run_proto(&["check", "--unknown-flag", "x.proto"], &dir);
    assert_eq!(out.status.code(), Some(2));
    let out2 = run_proto(&["generate", "missing.proto", "--out", "out"], &dir);
    assert_eq!(out2.status.code(), Some(2));
}

#[test]
fn malformed_field_terminates_without_infinite_loop() {
    let dir = scratch("malformed_no_hang");
    let cases = [
        (
            "bad_map_opt.proto",
            "syntax = \"proto3\";\nimport \"caiman/options.proto\";\nmessage M { map<string [(caiman.classified) = true], int64> m = 1; }\n",
        ),
        ("bad_map_eof.proto", "syntax = \"proto3\";\nmessage M { map<\n"),
        ("bad_oneof.proto", "syntax = \"proto3\";\nmessage M { oneof u { [ }\n"),
        ("bad_rpc.proto", "syntax = \"proto3\";\nservice S { rpc }\n"),
        ("bad_enum.proto", "syntax = \"proto3\";\nenum E { 123 }\n"),
    ];
    for (fname, src) in cases {
        std::fs::write(dir.join(fname), src).unwrap();
        let out = run_proto(&["check", fname], &dir);
        assert_eq!(out.status.code(), Some(1), "{fname} stderr: {}", stderr_str(&out));
        let err = stderr_str(&out);
        assert!(err.contains("error[P0001]:"), "{fname}: expected P0001 in:\n{err}");
    }
}
