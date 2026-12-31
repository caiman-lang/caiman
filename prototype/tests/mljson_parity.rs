//! Parity, cryptographic verification, audit-seal hook, and negative bounds tests for `std/mljson` (`B-2382`).
//!
//! Invokes `tools/ml_golden_export.py` into `scratch/mljson_parity/` and verifies:
//! 1. SHA-256 verification (sidecar and embedded) accepts valid `< 16 KB` models and rejects 1-bit tampered hashes (`BadHash`),
//!    `>= 16 KB` (`SizeLimit`), `NaN`/`Inf` (`InvalidNumber`/`JsonSyntax`/`JsonSchema`), invalid dimensions (`BadDimension`),
//!    unsupported kinds (`UnsupportedKind`), and malformed JSON (`JsonSyntax`) with 0 panics under ASan/UBSan/LSan.
//! 2. `std/audit` `au_entry_seal` hook seals verified model loads and round-trips through `std/audit` `au_feed_w`, rejecting tampered records.
//! 3. Pure decode + scoring parity across Python golden fixtures, the Caiman interpreter, and `--run-c --from-mir` (`-ffp-contract=off`,
//!    ASan/UBSan/LSan): `max_diff == 0` on integer/fixed-point/tree margins, CRF Viterbi paths, and Conformal masks; `<= 4` ULP on IEEE-754 `Float` links.

mod common;

use common::{output_within, scaled};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O1 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const SAN_MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn proto_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    proto_dir().parent().expect("repository root").to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let dir = repo_root().join("scratch").join("mljson_parity").join(sub);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
    dir.canonicalize().unwrap_or(dir)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

fn no_san_findings(o: &Output) {
    let err = text(&o.stderr);
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "sanitizer finding `{m}`:\n{}", report(o));
    }
}

fn configure_env(cmd: &mut Command) {
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let mut path_parts: Vec<String> = Vec::new();
    let mac_bin = repo_root().join("tools/macos/bin");
    if mac_bin.is_dir() {
        path_parts.push(mac_bin.to_string_lossy().into_owned());
    }
    let ossl_bin = Path::new("/opt/homebrew/opt/openssl@3/bin");
    if ossl_bin.is_dir() {
        path_parts.push(ossl_bin.to_string_lossy().into_owned());
    }
    if let Ok(cur) = std::env::var("PATH") {
        path_parts.push(cur);
    }
    cmd.env("PATH", path_parts.join(":"));

    let ossl_inc = Path::new("/opt/homebrew/opt/openssl@3/include");
    if ossl_inc.is_dir() {
        let cur = std::env::var("CPATH").unwrap_or_default();
        let next = if cur.is_empty() { ossl_inc.to_string_lossy().into_owned() } else { format!("{}:{cur}", ossl_inc.display()) };
        cmd.env("CPATH", next);
    }
    let ossl_lib = Path::new("/opt/homebrew/opt/openssl@3/lib");
    if ossl_lib.is_dir() {
        let cur = std::env::var("LIBRARY_PATH").unwrap_or_default();
        let next = if cur.is_empty() { ossl_lib.to_string_lossy().into_owned() } else { format!("{}:{cur}", ossl_lib.display()) };
        cmd.env("LIBRARY_PATH", next);
    }
}

fn run_proto(args: &[&str], extra_env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(proto_dir());
    configure_env(&mut cmd);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn export_golden(dir: &Path) {
    let script = repo_root().join("tools/ml_golden_export.py");
    let mut cmd = Command::new("python3");
    cmd.args([script.to_str().unwrap(), "--out-dir", dir.to_str().unwrap(), "--seed", "2382"]);
    let out = output_within(&mut cmd, scaled(60), "ml_golden_export.py").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "ml_golden_export.py failed:\n{}", report(&out));
}

fn caiman_bytes_fn(fn_name: &str, data: &[u8]) -> String {
    if data.iter().all(|&b| b < 0x80) {
        let mut esc = String::with_capacity(data.len() + 32);
        for &b in data {
            match b {
                b'\\' => esc.push_str("\\\\"),
                b'"' => esc.push_str("\\\""),
                b'\n' => esc.push_str("\\n"),
                b'\r' => esc.push_str("\\r"),
                b'\t' => esc.push_str("\\t"),
                0x20..=0x7e => esc.push(b as char),
                _ => esc.push_str(&format!("\\x{:02x}", b)),
            }
        }
        return format!("fn {fn_name}(): Bytes {{\n    bytes_from_str(\"{esc}\")\n}}\n");
    }
    let mut s = format!("fn {fn_name}(): Bytes {{\n    var b = bytes_with_cap({});\n", data.len().max(1));
    for chunk in data.chunks(40) {
        let vals: Vec<String> = chunk.iter().map(|b| b.to_string()).collect();
        s.push_str(&format!("    let ch: Vec[Int] = [{}];\n    push_u8s(b, ch);\n", vals.join(", ")));
    }
    s.push_str("    b\n}\n");
    s
}

const HELPER_ERR_NAME: &str = r#"
fn err_name(e: MlJsonError): Str {
    match e {
        MlJsonError::BadHash => "BadHash",
        MlJsonError::SizeLimit => "SizeLimit",
        MlJsonError::JsonSyntax => "JsonSyntax",
        MlJsonError::JsonSchema => "JsonSchema",
        MlJsonError::BadDimension => "BadDimension",
        MlJsonError::InvalidNumber => "InvalidNumber",
        MlJsonError::UnsupportedKind => "UnsupportedKind",
        MlJsonError::CryptoUnavailable => "CryptoUnavailable",
    }
}

fn push_u8s(dst: var Bytes, vals: borrow Vec[Int]) {
    var i = 0;
    while i < vec_len(vals) {
        bytes_push_be(dst, 1, vals[i]);
        i = i + 1;
    }
}
"#;

#[allow(dead_code)]
#[derive(Debug)]
struct ModelMeta {
    name: String,
    kind: String,
    mode: String,
    link: String,
    compare: String,
    size: usize,
    embedded_sha256: String,
    sidecar_sha256: String,
}

#[derive(Debug)]
struct GoldenRow {
    model: String,
    row_idx: usize,
    steps: usize,
    inputs: Vec<f64>,
    margins_or_path: Vec<String>,
    outputs_or_card: Vec<String>,
}

fn parse_f64(s: &str) -> f64 {
    match s {
        "nan" | "NaN" => f64::NAN,
        "inf" | "Inf" => f64::INFINITY,
        "-inf" | "-Inf" => f64::NEG_INFINITY,
        _ => s.parse::<f64>().unwrap_or_else(|e| panic!("bad float `{s}`: {e}")),
    }
}

fn ulp_diff(a: f64, b: f64) -> u64 {
    if a.is_nan() && b.is_nan() {
        return 0;
    }
    if a == b {
        return 0;
    }
    fn ordered(x: f64) -> i64 {
        let bits = x.to_bits() as i64;
        if bits < 0 { i64::MIN - bits } else { bits }
    }
    ordered(a).abs_diff(ordered(b))
}

fn read_golden_tsv(dir: &Path) -> (Vec<ModelMeta>, Vec<GoldenRow>) {
    let raw = fs::read_to_string(dir.join("golden.tsv")).expect("golden.tsv");
    let mut models = Vec::new();
    let mut rows = Vec::new();
    let mut kinds: HashMap<String, String> = HashMap::new();
    for line in raw.lines() {
        let p: Vec<&str> = line.split('\t').collect();
        if p[0] == "MODEL" {
            let m = ModelMeta {
                name: p[1].to_string(),
                kind: p[2].to_string(),
                mode: p[3].to_string(),
                link: p[4].to_string(),
                compare: p[5].to_string(),
                size: p[6].parse().unwrap(),
                embedded_sha256: p[7].to_string(),
                sidecar_sha256: p[8].to_string(),
            };
            kinds.insert(m.name.clone(), m.kind.clone());
            models.push(m);
        } else if p[0] == "ROW" {
            let mname = p[1].to_string();
            let kind = &kinds[&mname];
            if kind == "crf" {
                rows.push(GoldenRow {
                    model: mname,
                    row_idx: p[2].parse().unwrap(),
                    steps: p[3].parse().unwrap(),
                    inputs: p[4].split_whitespace().map(parse_f64).collect(),
                    margins_or_path: p[5].split_whitespace().map(str::to_string).collect(),
                    outputs_or_card: vec![p[6].to_string()],
                });
            } else {
                rows.push(GoldenRow {
                    model: mname,
                    row_idx: p[2].parse().unwrap(),
                    steps: 0,
                    inputs: p[3].split_whitespace().map(parse_f64).collect(),
                    margins_or_path: p[4].split_whitespace().map(str::to_string).collect(),
                    outputs_or_card: p[5].split_whitespace().map(str::to_string).collect(),
                });
            }
        }
    }
    (models, rows)
}

#[test]
fn t1_sha256_verify_accepts_and_rejects_under_asan_lsan() {
    let dir = scratch("t1_crypto");
    export_golden(&dir);
    let (models, _) = read_golden_tsv(&dir);
    assert_eq!(models.len(), 10);
    for m in &models {
        assert!(m.size < 16384, "{} size {} >= 16384", m.name, m.size);
    }

    let neg_tsv = fs::read_to_string(dir.join("neg.tsv")).expect("neg.tsv");
    let mut negs: Vec<(String, String, String, String)> = Vec::new();
    for line in neg_tsv.lines() {
        let p: Vec<&str> = line.split('\t').collect();
        negs.push((p[0].to_string(), p[1].to_string(), p[2].to_string(), p[3].to_string()));
    }
    assert!(negs.len() >= 13);

    let mut prog = String::from("import std.io;\nimport std.data;\nimport std.mljson.pure;\nimport std.mljson.loader;\n");
    prog.push_str(HELPER_ERR_NAME);
    prog.push_str(
        r#"
fn check_valid(name: Str, jpath: Str, hpath: Str) with Disk, Foreign[Crypto] {
    let raw = match io_file_read_path(jpath, 32768) { Ok(b) => b, Err(_) => bytes_new(0) };
    let hraw = match io_file_read_path(hpath, 256) { Ok(b) => bd_sub(b, 0, 64), Err(_) => bytes_new(0) };
    let s_ok = match mljson_verify_hex_and_parse(raw, hraw) { Ok(b) => "Ok", Err(e) => err_name(e) };
    let e_ok = match mljson_verify_embedded(raw) { Ok(b) => "Ok", Err(e) => err_name(e) };
    print("VALID", name, s_ok, e_ok);
}

fn check_neg(name: Str, jpath: Str, hpath: Str, mode: Str) with Disk, Foreign[Crypto] {
    let raw = match io_file_read_path(jpath, 32768) { Ok(b) => b, Err(_) => bytes_new(0) };
    let hraw = match io_file_read_path(hpath, 256) { Ok(b) => bd_sub(b, 0, 64), Err(_) => bytes_new(0) };
    var s_res = "Skip";
    var e_res = "Skip";
    if mode == "sidecar" || mode == "both" {
        s_res = match mljson_verify_hex_and_parse(raw, hraw) { Ok(b) => "Ok", Err(e) => err_name(e) };
    }
    if mode == "embedded" || mode == "both" {
        e_res = match mljson_verify_embedded(raw) { Ok(b) => "Ok", Err(e) => err_name(e) };
    }
    print("NEG", name, s_res, e_res);
}

pub fn main() with Disk, Foreign[Crypto] {
"#,
    );

    for m in &models {
        let jp = dir.join(format!("{}.json", m.name));
        let hp = dir.join(format!("{}.json.sha256", m.name));
        prog.push_str(&format!("    check_valid(\"{}\", \"{}\", \"{}\");\n", m.name, jp.display(), hp.display()));
    }
    for (fname, _, _, mode) in &negs {
        let jp = dir.join("neg").join(fname);
        let hp = dir.join("neg").join(format!("{fname}.sha256"));
        prog.push_str(&format!("    check_neg(\"{}\", \"{}\", \"{}\", \"{}\");\n", fname, jp.display(), hp.display(), mode));
    }
    // Edge boundaries: empty input, bad digest length (31 bytes), exact 16384-byte payload
    prog.push_str(
        r#"    let empty_r = match mljson_verify_and_parse(bytes_new(0), bytes_new(32)) { Ok(b) => "Ok", Err(e) => err_name(e) };
    let bad31_r = match mljson_verify_and_parse(bytes_from_str("{}"), bytes_new(31)) { Ok(b) => "Ok", Err(e) => err_name(e) };
    var exact16k = bytes_new(16384);
    let exact16k_r = match mljson_verify_and_parse(exact16k, bytes_new(32)) { Ok(b) => "Ok", Err(e) => err_name(e) };
    print("EDGE", empty_r, bad31_r, exact16k_r);
}
"#,
    );

    let cm_path = dir.join("t1_crypto.cm");
    fs::write(&cm_path, &prog).expect("write t1_crypto.cm");
    let out = run_proto(&["--run-c", cm_path.to_str().unwrap()], &[("CAIMAN_CFLAGS", SAN_CFLAGS)], 300);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_san_findings(&out);

    let stdout = text(&out.stdout);
    let mut valid_count = 0usize;
    let mut neg_count = 0usize;
    let mut edge_seen = false;
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.first() == Some(&"VALID") {
            assert_eq!(parts[2], "Ok", "sidecar failed for {}: {line}", parts[1]);
            assert_eq!(parts[3], "Ok", "embedded failed for {}: {line}", parts[1]);
            valid_count += 1;
        } else if parts.first() == Some(&"NEG") {
            let exp = &negs.iter().find(|n| n.0 == parts[1]).expect("neg entry").2;
            if parts[2] != "Skip" {
                assert_eq!(parts[2], exp, "sidecar mismatch for {}: {line}", parts[1]);
            }
            if parts[3] != "Skip" {
                assert_eq!(parts[3], exp, "embedded mismatch for {}: {line}", parts[1]);
            }
            neg_count += 1;
        } else if parts.first() == Some(&"EDGE") {
            assert_eq!(&parts[1..], ["JsonSyntax", "BadHash", "SizeLimit"], "{line}");
            edge_seen = true;
        }
    }
    assert_eq!(valid_count, models.len());
    assert_eq!(neg_count, negs.len());
    assert!(edge_seen);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn t2_audit_entry_seal_hook_roundtrip_and_tamper() {
    let dir = scratch("t2_audit");
    export_golden(&dir);

    let mut prog = String::from("import std.io;\nimport std.data;\nimport std.audit;\nimport std.mljson.pure;\nimport std.mljson.loader;\n");
    prog.push_str(HELPER_ERR_NAME);
    prog.push_str(
        r#"
fn seal_and_verify(st: var Bytes, open: var Bytes, prev: var Bytes, seq: Int, jpath: Str, hpath: Str, label: Str) with Disk, Foreign[Crypto] {
    let raw = match io_file_read_path(jpath, 32768) { Ok(b) => b, Err(_) => bytes_new(0) };
    let hraw = match io_file_read_path(hpath, 256) { Ok(b) => bd_sub(b, 0, 64), Err(_) => bytes_new(0) };
    let expected = match mljson_parse_hex32(hraw) { Ok(d) => d, Err(_) => bytes_new(0) };
    let rec = match mljson_audit_entry(seq, 1700000000 + seq, 101, 500 + seq, expected) {
        Ok(entry) => match mljson_verify_and_audit_seal(raw, expected, entry, bytes_from_str(label), prev) {
            Ok(r) => r,
            Err(e) => { print("ERR seal", err_name(e)); bytes_new(0) },
        },
        Err(_) => { print("ERR entry"); bytes_new(0) },
    };
    if bytes_len(rec) > 0 {
        let inp = au_feed_input(st, rec, 0, bytes_len(rec));
        let dig = match mljson_sha256_bytes(inp) { Ok(d) => d, Err(_) => bytes_new(32) };
        let rc = au_feed_w(st, open, rec, 0, bytes_len(rec), dig);
        let head = au_last_hash_w(st);
        bytes_copy(prev, 0, head, 0, 32);
        print("SEALED", label, rc, au_entries(st));
    }
}

pub fn main() with Disk, Foreign[Crypto] {
    var prev = au_hash32(0);
    let hdr_part = au_header_part_w(AU_ALGO_SHA256, 1, prev, 1);
    let hdr_dig = match mljson_sha256_bytes(au_digest_input(prev, hdr_part)) { Ok(d) => d, Err(_) => bytes_new(32) };
    let hdr = au_header_seal(hdr_part, hdr_dig);
    var st = au_vs_new(false);
    var open = au_open_new();
    let hrc = au_feed_w(st, open, hdr, 0, bytes_len(hdr), hdr_dig);
    print("HDR", hrc);
"#,
    );

    for (idx, name) in ["linear_identity", "trees_f32", "crf_viterbi", "fm_sigmoid", "conformal_cls"].iter().enumerate() {
        let jp = dir.join(format!("{name}.json"));
        let hp = dir.join(format!("{name}.json.sha256"));
        prog.push_str(&format!(
            "    seal_and_verify(st, open, prev, {}, \"{}\", \"{}\", \"{}\");\n",
            idx + 1,
            jp.display(),
            hp.display(),
            name
        ));
    }

    // Verify tampered audit record fails AU_E_HASH (1) and tampered model fails BadHash before sealing
    let jp_ok = dir.join("linear_sigmoid.json");
    let jp_bad = dir.join("neg/neg_tamper_payload.json");
    let hp_bad = dir.join("neg/neg_tamper_payload.json.sha256");
    prog.push_str(&format!(
        r#"    let raw_ok = match io_file_read_path("{}", 32768) {{ Ok(b) => b, Err(_) => bytes_new(0) }};
    let d_ok = match mljson_sha256_bytes(raw_ok) {{ Ok(d) => d, Err(_) => bytes_new(32) }};
    let e_ok = match mljson_audit_entry(6, 1700000006, 101, 506, d_ok) {{
        Ok(e) => e,
        Err(_) => AuEntry {{ seq: 0, time_utc: 0, principal: 0, action: AuAction::Read, object: 0, link: 0, outcome: 0, reason: 0, input_digest: 0 }},
    }};
    var rec_tamper = match mljson_verify_and_audit_seal(raw_ok, d_ok, e_ok, bytes_from_str("tamper_test"), prev) {{
        Ok(r) => r,
        Err(_) => bytes_new(0),
    }};
    let inp_good = au_feed_input(st, rec_tamper, 0, bytes_len(rec_tamper));
    let dig_good = match mljson_sha256_bytes(inp_good) {{ Ok(d) => d, Err(_) => bytes_new(32) }};
    let last_pos = bytes_len(rec_tamper) - 1;
    bytes_put_be(rec_tamper, last_pos, 1, widen(bytes_get(rec_tamper, last_pos)) ^ 1);
    let rc_tamper = au_feed_w(st, open, rec_tamper, 0, bytes_len(rec_tamper), dig_good);
    print("AUDIT_TAMPER", rc_tamper, au_status(st));

    let raw_bad = match io_file_read_path("{}", 32768) {{ Ok(b) => b, Err(_) => bytes_new(0) }};
    let hraw_bad = match io_file_read_path("{}", 256) {{ Ok(b) => bd_sub(b, 0, 64), Err(_) => bytes_new(0) }};
    let exp_bad = match mljson_parse_hex32(hraw_bad) {{ Ok(d) => d, Err(_) => bytes_new(0) }};
    let bad_seal = match mljson_verify_and_audit_seal(raw_bad, exp_bad, e_ok, bytes_from_str("bad"), prev) {{
        Ok(_) => "Ok",
        Err(e) => err_name(e),
    }};
    print("MODEL_TAMPER", bad_seal);
}}
"#,
        jp_ok.display(),
        jp_bad.display(),
        hp_bad.display()
    ));

    let cm_path = dir.join("t2_audit.cm");
    fs::write(&cm_path, &prog).expect("write t2_audit.cm");
    let out = run_proto(&["--run-c", cm_path.to_str().unwrap()], &[("CAIMAN_CFLAGS", SAN_CFLAGS)], 300);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_san_findings(&out);

    let so = text(&out.stdout);
    assert!(so.contains("HDR 0\n"), "{so}");
    for (idx, name) in ["linear_identity", "trees_f32", "crf_viterbi", "fm_sigmoid", "conformal_cls"].iter().enumerate() {
        assert!(so.contains(&format!("SEALED {name} 0 {}\n", idx + 1)), "missing SEALED {name}:\n{so}");
    }
    assert!(so.contains("AUDIT_TAMPER 1 1\n"), "{so}");
    assert!(so.contains("MODEL_TAMPER BadHash\n"), "{so}");
    let _ = fs::remove_dir_all(&dir);
}

fn caiman_float_lit(x: f64) -> String {
    if x.is_nan() {
        "0.0 / 0.0".to_string()
    } else if x == f64::INFINITY {
        "1.0 / 0.0".to_string()
    } else if x == f64::NEG_INFINITY {
        "0.0 - 1.0 / 0.0".to_string()
    } else {
        let s = format!("{x:?}");
        if s.contains('.') || s.contains('e') || s.contains('E') {
            s
        } else {
            format!("{s}.0")
        }
    }
}

fn build_pure_parity_program(dir: &Path, models: &[ModelMeta], rows: &[GoldenRow]) -> String {
    let mut prog = String::from(
        "import std.data;\nimport std.mlscore;\nimport std.mljson.pure;\n",
    );
    prog.push_str(HELPER_ERR_NAME);
    prog.push_str(
        r#"
fn score_ml(name: Str, raw: borrow Bytes, row_idx: Int, x: borrow Vec[Float], tag: Str) {
    match mljson_parse_pure(raw) {
        Ok(b) => {
            match mljson_to_mlscore_model(b) {
                Ok(m) => {
                    var out: Vec[Float] = [];
                    let st = ml_score(m, x, out);
                    print("ML", name, row_idx, tag, st, vec_len(out));
                    var i = 0;
                    while i < vec_len(out) {
                        print("VAL", out[i]);
                        i = i + 1;
                    }
                }
                Err(e) => print("ERR mlscore", name, err_name(e)),
            }
        }
        Err(e) => print("ERR parse", name, err_name(e)),
    }
}

fn score_crf(name: Str, raw: borrow Bytes, row_idx: Int, steps: Int, obs: borrow Vec[Float]) {
    match mljson_parse_pure(raw) {
        Ok(b) => {
            var path: Vec[Int] = [];
            match mljson_crf_viterbi(b, obs, steps, path) {
                Ok(sc) => {
                    print("CRF", name, row_idx, vec_len(path), sc);
                    var i = 0;
                    while i < vec_len(path) {
                        print("PATH", path[i]);
                        i = i + 1;
                    }
                }
                Err(e) => print("ERR crf", name, err_name(e)),
            }
        }
        Err(e) => print("ERR parse", name, err_name(e)),
    }
}

fn score_fm(name: Str, raw: borrow Bytes, row_idx: Int, x: borrow Vec[Float]) {
    match mljson_parse_pure(raw) {
        Ok(b) => {
            var out: Vec[Float] = [];
            match mljson_fm_score(b, x, out) {
                Ok(v) => print("FM", name, row_idx, out[0], v),
                Err(e) => print("ERR fm", name, err_name(e)),
            }
        }
        Err(e) => print("ERR parse", name, err_name(e)),
    }
}

fn score_conf_reg(name: Str, raw: borrow Bytes, row_idx: Int, y_hat: Float) {
    match mljson_parse_pure(raw) {
        Ok(b) => {
            match mljson_conformal_interval(b, y_hat) {
                Ok(iv) => print("CREG", name, row_idx, iv.lo, iv.hi),
                Err(e) => print("ERR creg", name, err_name(e)),
            }
        }
        Err(e) => print("ERR parse", name, err_name(e)),
    }
}

fn score_conf_cls(name: Str, raw: borrow Bytes, row_idx: Int, probs: borrow Vec[Float]) {
    match mljson_parse_pure(raw) {
        Ok(b) => {
            var mask: Vec[Int] = [];
            match mljson_conformal_set(b, probs, mask) {
                Ok(card) => {
                    print("CCLS", name, row_idx, card, vec_len(mask));
                    var i = 0;
                    while i < vec_len(mask) {
                        print("MASK", mask[i]);
                        i = i + 1;
                    }
                }
                Err(e) => print("ERR ccls", name, err_name(e)),
            }
        }
        Err(e) => print("ERR parse", name, err_name(e)),
    }
}
"#,
    );

    for m in models {
        let bytes = fs::read(dir.join(format!("{}.json", m.name))).expect("json fixture");
        prog.push_str(&caiman_bytes_fn(&format!("fixture_{}", m.name), &bytes));
        if (m.kind == "linear" || m.kind == "trees") && (m.link == "sigmoid" || m.link == "softmax") {
            let s = String::from_utf8(bytes).expect("utf8");
            let margin_s = s
                .replace("\"link\":\"sigmoid\"", "\"link\":\"identity\"")
                .replace("\"link\":\"softmax\"", "\"link\":\"identity\"");
            prog.push_str(&caiman_bytes_fn(&format!("fixture_{}_margin", m.name), margin_s.as_bytes()));
        }
    }

    prog.push_str("pub fn main() {\n");
    for m in models {
        prog.push_str(&format!("    let b_{} = fixture_{}();\n", m.name, m.name));
        if (m.kind == "linear" || m.kind == "trees") && (m.link == "sigmoid" || m.link == "softmax") {
            prog.push_str(&format!("    let b_{}_mg = fixture_{}_margin();\n", m.name, m.name));
        }
    }
    for r in rows {
        let meta = models.iter().find(|m| m.name == r.model).unwrap();
        let lits: Vec<String> = r.inputs.iter().map(|&v| caiman_float_lit(v)).collect();
        let vec_name = format!("x_{}_{}", r.model, r.row_idx);
        prog.push_str(&format!("    let {vec_name}: Vec[Float] = [{}];\n", lits.join(", ")));
        match meta.kind.as_str() {
            "linear" | "trees" => {
                if meta.link == "sigmoid" || meta.link == "softmax" {
                    prog.push_str(&format!("    score_ml(\"{}\", b_{}_mg, {}, {vec_name}, \"margin\");\n", r.model, r.model, r.row_idx));
                }
                prog.push_str(&format!("    score_ml(\"{}\", b_{}, {}, {vec_name}, \"output\");\n", r.model, r.model, r.row_idx));
            }
            "crf" => {
                prog.push_str(&format!("    score_crf(\"{}\", b_{}, {}, {}, {vec_name});\n", r.model, r.model, r.row_idx, r.steps));
            }
            "fm" => {
                prog.push_str(&format!("    score_fm(\"{}\", b_{}, {}, {vec_name});\n", r.model, r.model, r.row_idx));
            }
            "conformal" => {
                if meta.mode == "regression" {
                    prog.push_str(&format!("    score_conf_reg(\"{}\", b_{}, {}, {});\n", r.model, r.model, r.row_idx, caiman_float_lit(r.inputs[0])));
                } else {
                    prog.push_str(&format!("    score_conf_cls(\"{}\", b_{}, {}, {vec_name});\n", r.model, r.model, r.row_idx));
                }
            }
            other => panic!("unexpected kind {other}"),
        }
    }
    prog.push_str("}\n");
    prog
}

fn strip_warnings(s: &str) -> String {
    s.lines()
        .filter(|l| !l.starts_with("warning[") && !l.starts_with("help:"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn t3_pure_parity_interpreter_and_from_mir_c() {
    let dir = scratch("t3_parity");
    export_golden(&dir);
    let (models, rows) = read_golden_tsv(&dir);

    let prog_src = build_pure_parity_program(&dir, &models, &rows);
    let cm_path = dir.join("t3_parity.cm");
    fs::write(&cm_path, &prog_src).expect("write t3_parity.cm");

    let interp_out = run_proto(&[cm_path.to_str().unwrap()], &[], 300);
    assert_eq!(interp_out.status.code(), Some(0), "interpreter failed:\n{}", report(&interp_out));
    let mir_out = run_proto(&["--run-c", "--from-mir", cm_path.to_str().unwrap()], &[("CAIMAN_CFLAGS", SAN_CFLAGS)], 300);
    assert_eq!(mir_out.status.code(), Some(0), "--run-c --from-mir failed:\n{}", report(&mir_out));
    no_san_findings(&mir_out);

    let interp_text = strip_warnings(&text(&interp_out.stdout));
    let mir_text = strip_warnings(&text(&mir_out.stdout));
    assert_eq!(interp_text, mir_text, "interpreter and --from-mir C outputs differ!");

    let lines: Vec<&str> = mir_text.lines().collect();
    let mut pos = 0usize;
    let mut exact_checks = 0usize;
    let mut link_checks = 0usize;
    let mut max_link_ulp = 0u64;

    for r in &rows {
        let meta = models.iter().find(|m| m.name == r.model).unwrap();
        match meta.kind.as_str() {
            "linear" | "trees" => {
                if meta.link == "sigmoid" || meta.link == "softmax" {
                    let hdr: Vec<&str> = lines[pos].split_whitespace().collect();
                    assert_eq!(&hdr[..5], ["ML", r.model.as_str(), &r.row_idx.to_string(), "margin", "0"]);
                    let cnt: usize = hdr[5].parse().unwrap();
                    assert_eq!(cnt, r.margins_or_path.len());
                    pos += 1;
                    for j in 0..cnt {
                        let vp: Vec<&str> = lines[pos].split_whitespace().collect();
                        assert_eq!(vp[0], "VAL");
                        let got = parse_f64(vp[1]);
                        let want = parse_f64(&r.margins_or_path[j]);
                        assert_eq!(ulp_diff(got, want), 0, "margin diff on {} row {} idx {}: got {got:?} want {want:?}", r.model, r.row_idx, j);
                        exact_checks += 1;
                        pos += 1;
                    }
                }
                let hdr: Vec<&str> = lines[pos].split_whitespace().collect();
                assert_eq!(&hdr[..5], ["ML", r.model.as_str(), &r.row_idx.to_string(), "output", "0"]);
                let cnt: usize = hdr[5].parse().unwrap();
                assert_eq!(cnt, r.outputs_or_card.len());
                pos += 1;
                for j in 0..cnt {
                    let vp: Vec<&str> = lines[pos].split_whitespace().collect();
                    assert_eq!(vp[0], "VAL");
                    let got = parse_f64(vp[1]);
                    let want = parse_f64(&r.outputs_or_card[j]);
                    let ulp = ulp_diff(got, want);
                    if meta.link == "identity" {
                        assert_eq!(ulp, 0, "identity diff on {} row {} idx {}: got {got:?} want {want:?}", r.model, r.row_idx, j);
                        exact_checks += 1;
                    } else {
                        assert!(ulp <= 4, "link ULP {ulp} > 4 on {} row {} idx {}: got {got:?} want {want:?}", r.model, r.row_idx, j);
                        max_link_ulp = max_link_ulp.max(ulp);
                        link_checks += 1;
                    }
                    pos += 1;
                }
            }
            "crf" => {
                let hdr: Vec<&str> = lines[pos].split_whitespace().collect();
                assert_eq!(&hdr[..4], ["CRF", r.model.as_str(), &r.row_idx.to_string(), &r.steps.to_string()]);
                let got_score = parse_f64(hdr[4]);
                let want_score = parse_f64(&r.outputs_or_card[0]);
                let ulp = ulp_diff(got_score, want_score);
                assert!(ulp <= 4, "CRF score ULP {ulp} > 4: got {got_score:?} want {want_score:?}");
                max_link_ulp = max_link_ulp.max(ulp);
                pos += 1;
                for j in 0..r.steps {
                    let pp: Vec<&str> = lines[pos].split_whitespace().collect();
                    assert_eq!(pp[0], "PATH");
                    let got_lbl: i64 = pp[1].parse().unwrap();
                    let want_lbl: i64 = r.margins_or_path[j].parse().unwrap();
                    assert_eq!(got_lbl, want_lbl, "CRF path mismatch step {j}");
                    exact_checks += 1;
                    pos += 1;
                }
            }
            "fm" => {
                let hdr: Vec<&str> = lines[pos].split_whitespace().collect();
                assert_eq!(&hdr[..3], ["FM", r.model.as_str(), &r.row_idx.to_string()]);
                let got_mg = parse_f64(hdr[3]);
                let want_mg = parse_f64(&r.margins_or_path[0]);
                assert_eq!(ulp_diff(got_mg, want_mg), 0, "FM margin mismatch on {} row {}", r.model, r.row_idx);
                exact_checks += 1;
                let got_out = parse_f64(hdr[4]);
                let want_out = parse_f64(&r.outputs_or_card[0]);
                let ulp = ulp_diff(got_out, want_out);
                if meta.link == "sigmoid" {
                    assert!(ulp <= 4, "FM sigmoid ULP {ulp} > 4");
                    max_link_ulp = max_link_ulp.max(ulp);
                    link_checks += 1;
                } else {
                    assert_eq!(ulp, 0, "FM identity output mismatch");
                    exact_checks += 1;
                }
                pos += 1;
            }
            "conformal" => {
                if meta.mode == "regression" {
                    let hdr: Vec<&str> = lines[pos].split_whitespace().collect();
                    assert_eq!(&hdr[..3], ["CREG", r.model.as_str(), &r.row_idx.to_string()]);
                    let got_lo = parse_f64(hdr[3]);
                    let got_hi = parse_f64(hdr[4]);
                    let want_lo = parse_f64(&r.margins_or_path[0]);
                    let want_hi = parse_f64(&r.outputs_or_card[0]);
                    assert_eq!(ulp_diff(got_lo, want_lo), 0);
                    assert_eq!(ulp_diff(got_hi, want_hi), 0);
                    exact_checks += 2;
                    pos += 1;
                } else {
                    let hdr: Vec<&str> = lines[pos].split_whitespace().collect();
                    assert_eq!(&hdr[..3], ["CCLS", r.model.as_str(), &r.row_idx.to_string()]);
                    let got_card: usize = hdr[3].parse().unwrap();
                    let want_card: usize = r.outputs_or_card[0].parse().unwrap();
                    assert_eq!(got_card, want_card);
                    exact_checks += 1;
                    let cnt: usize = hdr[4].parse().unwrap();
                    assert_eq!(cnt, r.margins_or_path.len());
                    pos += 1;
                    for j in 0..cnt {
                        let mp: Vec<&str> = lines[pos].split_whitespace().collect();
                        assert_eq!(mp[0], "MASK");
                        assert_eq!(mp[1], r.margins_or_path[j]);
                        exact_checks += 1;
                        pos += 1;
                    }
                }
            }
            other => panic!("unexpected kind {other}"),
        }
    }
    assert_eq!(pos, lines.len(), "unparsed output lines remaining");
    println!(
        "mljson_parity t3: {} models, {} rows; exact_checks={} (max_diff=0); float_link_checks={} (max_ulp={}, limit<=4); interpreter == --from-mir C byte-equal",
        models.len(),
        rows.len(),
        exact_checks,
        link_checks,
        max_link_ulp
    );
    assert!(exact_checks >= 50 && link_checks >= 12);
    assert!(max_link_ulp <= 4);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn t4_malformed_and_bounds_never_panic_from_mir() {
    let dir = scratch("t4_bounds");
    export_golden(&dir);

    let neg_tsv = fs::read_to_string(dir.join("neg.tsv")).expect("neg.tsv");
    let mut pure_negs: Vec<(String, String)> = Vec::new();
    for line in neg_tsv.lines() {
        let p: Vec<&str> = line.split('\t').collect();
        if !p[0].starts_with("neg_tamper_") {
            pure_negs.push((p[0].to_string(), p[2].to_string()));
        }
    }
    assert_eq!(pure_negs.len(), 10);

    let mut prog = String::from("import std.data;\nimport std.mlscore;\nimport std.mljson.pure;\n");
    prog.push_str(HELPER_ERR_NAME);
    for (idx, (fname, _)) in pure_negs.iter().enumerate() {
        let bytes = fs::read(dir.join("neg").join(fname)).expect("neg file");
        prog.push_str(&caiman_bytes_fn(&format!("neg_case_{idx}"), &bytes));
    }
    let crf_bytes = fs::read(dir.join("crf_viterbi.json")).expect("crf_viterbi.json");
    prog.push_str(&caiman_bytes_fn("valid_crf", &crf_bytes));

    prog.push_str("pub fn main() {\n");
    for (idx, (fname, _)) in pure_negs.iter().enumerate() {
        prog.push_str(&format!(
            "    let r_{idx} = match mljson_parse_pure(neg_case_{idx}()) {{ Ok(_) => \"Ok\", Err(e) => err_name(e) }};\n    print(\"PNEG\", \"{fname}\", r_{idx});\n"
        ));
    }
    // Runtime scoring dimension/number error checks (0 panics)
    prog.push_str(
        r#"    match mljson_parse_pure(valid_crf()) {
        Ok(b) => {
            var path: Vec[Int] = [];
            let bad_obs: Vec[Float] = [1.0, 2.0];
            let c1 = match mljson_crf_viterbi(b, bad_obs, 1, path) { Ok(_) => "Ok", Err(e) => err_name(e) };
            let nan_obs: Vec[Float] = [0.0 / 0.0, 1.0, 2.0];
            let c2 = match mljson_crf_viterbi(b, nan_obs, 1, path) { Ok(_) => "Ok", Err(e) => err_name(e) };
            let c3 = match mljson_to_mlscore_model(b) { Ok(_) => "Ok", Err(e) => err_name(e) };
            print("RBOUND", c1, c2, c3);
        }
        Err(e) => print("ERR crf", err_name(e)),
    }
}
"#,
    );

    let cm_path = dir.join("t4_bounds.cm");
    fs::write(&cm_path, &prog).expect("write t4_bounds.cm");

    let interp_out = run_proto(&[cm_path.to_str().unwrap()], &[], 300);
    assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
    let mir_out = run_proto(&["--run-c", "--from-mir", cm_path.to_str().unwrap()], &[("CAIMAN_CFLAGS", SAN_CFLAGS)], 300);
    assert_eq!(mir_out.status.code(), Some(0), "{}", report(&mir_out));
    no_san_findings(&mir_out);

    let interp_text = strip_warnings(&text(&interp_out.stdout));
    let mir_text = strip_warnings(&text(&mir_out.stdout));
    assert_eq!(interp_text, mir_text);

    for (fname, exp) in &pure_negs {
        assert!(mir_text.contains(&format!("PNEG {fname} {exp}")), "expected {exp} for {fname}:\n{mir_text}");
    }
    assert!(mir_text.contains("RBOUND BadDimension InvalidNumber UnsupportedKind"), "{mir_text}");
    let _ = fs::remove_dir_all(&dir);
}
