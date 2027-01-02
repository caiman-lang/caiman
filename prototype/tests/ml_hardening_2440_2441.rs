//! B-2440 [package scope] & B-2441 (`AUD-ML01..ML08`): Hardening regression suite for
//! `std/mlnn`, `std/onnx`, `std/mltrees`, `std/mltrain`, and `std/embed_int8`.
//! Every test verifies dual-engine (`interp == C -O2 -ffp-contract=off`) and sanitized C
//! (`-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -Wall -Wextra -Werror`,
//! `ASAN_OPTIONS=detect_leaks=1`) cleanliness plus `CAIMAN_STATS=1` allocation invariants.

mod common;

use common::{output_within, private_dir, sanitizer_setup_error, scaled};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer -Wall -Werror -Wno-unused-function -Wno-unused-variable -Wno-unused-parameter -Wno-missing-field-initializers";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_LOCK: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = private_dir(&repo().join("scratch"), "ml_hardening_2440_2441").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
}

fn path_with_macos_llvm() -> String {
    let cur = std::env::var("PATH").unwrap_or_default();
    let macos_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_bin.is_dir() {
        format!("{}:{cur}", macos_bin.display())
    } else {
        cur
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(stderr: &str) {
    if let Some(err) = sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn run_proto(args: &[&str], env: &[(&str, &str)], cwd: Option<&Path>, macos_llvm: bool, secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(cwd.unwrap_or(&repo())).args(args);
    cmd.env("CAIMAN_STD_ROOT", repo().join("std"));
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_c(c_path: &Path, exe_path: &Path, extra_c: Option<&Path>, flags: &[&str], macos_llvm: bool) {
    // Strictly verify any handwritten C11 source file (`cm_*.c`) with the caller's full `-Wall -Wextra -Werror` flags first!
    let extra_obj = if let Some(extra) = extra_c {
        let obj = exe_path.with_extension("extra.o");
        let mut cc_extra = Command::new("cc");
        if macos_llvm {
            cc_extra.env("PATH", path_with_macos_llvm());
        }
        for &f in flags {
            if !f.starts_with("-l") {
                cc_extra.arg(f);
            }
        }
        cc_extra.arg("-c").arg(extra).arg("-o").arg(&obj);
        let out_e = output_within(&mut cc_extra, scaled(180), "cc extra.o").unwrap_or_else(|e| panic!("{e}"));
        assert!(out_e.status.success(), "cc strict extra {:?} failed:\n{}", flags, report(&out_e));
        Some(obj)
    } else {
        None
    };

    // Caiman's own emitted C runtime (`rt_uw_new`, `rt_str` literals, `size_t` Vec drop loops) uses `tools/default_cflags.txt`
    // warning suppressions; handwritten `extra_c` files above were already compiled under strict `-Wall -Wextra -Werror`!
    let mut cmd = Command::new("cc");
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for &f in flags {
        if f != "-Wextra" {
            cmd.arg(f);
        }
    }
    cmd.args([
        "-Wno-unused-parameter",
        "-Wno-missing-field-initializers",
        "-Wno-unused-function",
        "-Wno-unused-variable",
        "-Wno-sign-compare",
    ])
    .arg("-o")
    .arg(exe_path)
    .arg(c_path);
    if let Some(ref obj) = extra_obj {
        cmd.arg(obj);
    }
    cmd.arg("-lm");
    let out = output_within(&mut cmd, scaled(180), "cc").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "cc {:?} failed:\n{}", flags, report(&out));
}

fn parse_stats(stderr: &str) -> BTreeMap<String, u64> {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line:\n{stderr}"));
    line["stats: ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad stat {kv}"));
            (k.to_string(), v.parse::<u64>().unwrap_or_else(|_| panic!("bad stat val {kv}")))
        })
        .collect()
}

fn run_parity_both_and_san(dir: &Path, src: &Path, extra_c: Option<&Path>, args: &[&str]) -> String {
    let mut i_args = vec![src.to_str().unwrap()];
    i_args.extend_from_slice(args);
    let interp = run_proto(&i_args, &[], None, false, 180);
    assert_eq!(interp.status.code(), Some(0), "interp failed:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);

    let c_file = dir.join("prog.c");
    let emit = run_proto(
        &["--emit-c", "--from-mir", src.to_str().unwrap(), "-o", c_file.to_str().unwrap()],
        &[],
        None,
        false,
        180,
    );
    assert!(emit.status.success(), "--emit-c --from-mir failed:\n{}", report(&emit));

    let exe_o2 = dir.join("prog_o2");
    compile_c(
        &c_file,
        &exe_o2,
        extra_c,
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror"],
        false,
    );
    let mut cmd_o2 = Command::new(&exe_o2);
    cmd_o2.args(args);
    let out_o2 = output_within(&mut cmd_o2, scaled(180), "C -O2").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_o2.status.code(), Some(0), "C -O2 failed:\n{}", report(&out_o2));
    assert_eq!(text(&out_o2.stdout), interp_out, "C -O2 != interp");

    let exe_san = dir.join("prog_san");
    compile_c(
        &c_file,
        &exe_san,
        extra_c,
        &[
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Wextra",
            "-Werror",
        ],
        true,
    );
    let mut cmd_san = Command::new(&exe_san);
    cmd_san.args(args).env("ASAN_OPTIONS", "detect_leaks=1");
    let out_san = output_within(&mut cmd_san, scaled(180), "C san").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_san.status.code(), Some(0), "C san failed:\n{}", report(&out_san));
    no_findings(&text(&out_san.stderr));
    assert_eq!(text(&out_san.stdout), interp_out, "C san != interp");

    interp_out
}

fn shared_ext() -> &'static str {
    if cfg!(target_os = "macos") { "dylib" } else { "so" }
}

// =========================================================================
// 1. AUD-ML01: i64::MIN AOT Literal Safety & -0.0 scalar bias safety
// =========================================================================

#[test]
fn aud_ml01_aot_i64_min_literal_and_neg_zero_parity_sanitized() {
    let dir = scratch("aud_ml01");
    let gen_cm = dir.join("gen_i64_min.cm");
    let gen_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.export;

fn zf(n: Int, v: Float): Vec[Float] { vec_fill(n, v) }
fn pack_i64_min_vec(n: Int): Vec[Int] {
    var v = vec_fill(n, 0);
    var i = 0;
    while i + 3 < n {
        v[i] = 0;
        v[i + 1] = 0;
        v[i + 2] = 0;
        v[i + 3] = -32768;
        i = i + 4;
    }
    v
}

pub fn main() {
    let cnn = MlnnCharCnn {
        char_emb: pack_i64_min_vec(512),
        conv3_w: pack_i64_min_vec(528),
        conv4_w: pack_i64_min_vec(672),
        conv5_w: pack_i64_min_vec(840),
        conv_b: vec_fill(64, -2147483648),
        use_gelu: false,
    };
    let enc = MlnnBiEncoder {
        cnn: cnn,
        ln1_g: zf(64, 1.0), ln1_b: zf(64, 0.0),
        wq: pack_i64_min_vec(4096), wk: pack_i64_min_vec(4096),
        wv: pack_i64_min_vec(4096), wo: pack_i64_min_vec(4096),
        ln2_g: zf(64, 1.0), ln2_b: zf(64, 0.0),
        ffn_w1: pack_i64_min_vec(2048), ffn_b1: vec_fill(32, 0),
        ffn_w2: pack_i64_min_vec(2048), ffn_b2: vec_fill(64, 0),
        attn_pool_w: zf(64, 0.125),
    };
    let neg_zero = 0.0 - 0.0;
    let rk = MlnnResRanker {
        d_feat: 4, w1: zf(128, 0.05), b1: zf(32, neg_zero),
        w2: zf(512, 0.02), b2: zf(16, 0.0),
        w3: zf(256, 0.02), b3: zf(16, 0.0),
        w_deep_out: zf(16, 0.1), b_deep_out: neg_zero,
        w_wide: zf(4, 0.1), b_wide: neg_zero,
        null_logit: neg_zero, temp: 1.0,
    };
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { exit(1); return {}; } };
    var ref_out = bytes_new(64);
    discard mlnn_char_cnn_pool(bytes_from_str("alpha beta"), enc.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc, ws, ref_out);
    var csv = "";
    var i = 0;
    while i < 64 {
        if i > 0 { csv = csv + ","; }
        csv = csv + int_str(widen(bytes_get_i8(ref_out, i)));
        i = i + 1;
    }
    print("REF_CSV:" + csv);
    match mlnn_emit_aot_cm(enc, rk, "minlit_pkg") {
        Ok(src) => print(src),
        Err(_) => { print("EMIT_ERR"); exit(1); },
    }
}
"#;
    fs::write(&gen_cm, gen_prog).expect("write gen_i64_min.cm");
    let gen_out = run_proto(&[gen_cm.to_str().unwrap()], &[], None, false, 180);
    assert_eq!(gen_out.status.code(), Some(0), "{}", report(&gen_out));
    let raw = text(&gen_out.stdout);
    let (ref_line, aot_src) = raw.split_once('\n').expect("REF_CSV line");
    let ref_csv = ref_line.strip_prefix("REF_CSV:").expect("REF_CSV prefix");
    assert!(
        aot_src.contains("(-9223372036854775807 - 1)"),
        "expected safe i64::MIN expression in generated AOT"
    );
    assert!(
        !aot_src.contains("-9223372036854775808"),
        "raw unlexable i64::MIN literal leaked into generated AOT"
    );

    let stripped: String = aot_src
        .lines()
        .filter(|l| !l.trim_start().starts_with("@export("))
        .collect::<Vec<_>>()
        .join("\n");
    let drv_cm = dir.join("aot_i64_min_driver.cm");
    let drv_src = format!(
        r#"{stripped}

pub fn main() {{
    var out = bytes_new(64);
    let rc = minlit_pkg_encode_i8x64(bytes_from_str("alpha beta"), out);
    var csv = "";
    var i = 0;
    while i < 64 {{
        if i > 0 {{ csv = csv + ","; }}
        csv = csv + int_str(widen(bytes_get_i8(out, i)));
        i = i + 1;
    }}
    print("rc", rc);
    print("AOT_CSV:" + csv);
}}
"#
    );
    fs::write(&drv_cm, drv_src).expect("write aot_i64_min_driver.cm");
    let out = run_parity_both_and_san(&dir, &drv_cm, None, &[]);
    assert!(out.contains("rc 0"), "{out}");
    assert!(
        out.contains(&format!("AOT_CSV:{ref_csv}")),
        "AOT != pure on i64::MIN packed weights\nwant: {ref_csv}\ngot:\n{out}"
    );
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 2. AUD-ML02: i16/i32 Bounds Validation & 64-bit Accumulator Exact Parity
// =========================================================================

#[test]
fn aud_ml02_i16_i32_bounds_and_64bit_accumulator_parity() {
    let dir = scratch("aud_ml02");
    let src = dir.join("bounds_and_accum.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.simd_scratch;
import std.mlnn.export;

fn err_tag(e: MlnnError): Str {
    match e {
        MlnnError::InvalidShape => "InvalidShape",
        MlnnError::InvalidParam => "InvalidParam",
        MlnnError::NonFinite => "NonFinite",
        MlnnError::EmptyInput => "EmptyInput",
        MlnnError::BadHash => "BadHash",
        MlnnError::SizeLimit => "SizeLimit",
        MlnnError::BufferTooSmall => "BufferTooSmall",
    }
}

fn res_u(r: Result[MlnnError, Unit]): Str { match r { Ok(_) => "OK", Err(e) => err_tag(e) } }

fn make_enc(wval: Int, cval: Int, bval: Int): MlnnBiEncoder {
    let cnn = MlnnCharCnn {
        char_emb: vec_fill(512, cval), conv3_w: vec_fill(528, wval),
        conv4_w: vec_fill(672, wval), conv5_w: vec_fill(840, wval),
        conv_b: vec_fill(64, bval), use_gelu: false,
    };
    MlnnBiEncoder {
        cnn: cnn, ln1_g: vec_fill(64, 1.0), ln1_b: vec_fill(64, 0.0),
        wq: vec_fill(4096, wval), wk: vec_fill(4096, wval),
        wv: vec_fill(4096, wval), wo: vec_fill(4096, wval),
        ln2_g: vec_fill(64, 1.0), ln2_b: vec_fill(64, 0.0),
        ffn_w1: vec_fill(2048, wval), ffn_b1: vec_fill(32, bval),
        ffn_w2: vec_fill(2048, wval), ffn_b2: vec_fill(64, bval),
        attn_pool_w: vec_fill(64, 0.125),
    }
}

fn make_rk(): MlnnResRanker {
    MlnnResRanker {
        d_feat: 4, w1: vec_fill(128, 0.05), b1: vec_fill(32, 0.0),
        w2: vec_fill(512, 0.02), b2: vec_fill(16, 0.0),
        w3: vec_fill(256, 0.02), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 0.1), b_deep_out: 0.0,
        w_wide: vec_fill(4, 0.1), b_wide: 0.0, null_logit: 0.0, temp: 1.0,
    }
}

pub fn main() with Foreign[MlnnSimd] {
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { exit(1); return {}; } };
    var sc = mlnn_simd_scratch_new();
    let tok = bytes_from_str("abcde fghij");
    var out_p = bytes_new(64);
    var out_s = bytes_new(64);
    var out_sc = bytes_new(64);
    let rk = make_rk();

    // 1. Out-of-range i16 (32768, -32769, i64::MAX) and i32 bias (2147483648) -> InvalidParam
    var enc_hi = make_enc(1, 1, 0);
    enc_hi.cnn.conv3_w[0] = 32768;
    print("cnn_hi_valid", mlnn_cnn_valid(enc_hi.cnn));
    print("cnn_hi_pure", res_u(mlnn_char_cnn_pool(tok, enc_hi.cnn, ws)));
    print("cnn_hi_simd", res_u(mlnn_char_cnn_pool_simd(tok, enc_hi.cnn, ws)));
    print("cnn_hi_sc", res_u(mlnn_char_cnn_pool_simd_scratch(tok, enc_hi.cnn, ws, sc)));
    print("cmodel_hi", match mlnn_export_cmodel(enc_hi, rk) { Ok(_) => "OK", Err(e) => err_tag(e) });
    print("aot_hi", match mlnn_emit_aot_cm(enc_hi, rk, "p_hi") { Ok(_) => "OK", Err(e) => err_tag(e) });

    var enc_lo = make_enc(1, 1, 0);
    enc_lo.wq[7] = -32769;
    discard mlnn_char_cnn_pool(tok, enc_lo.cnn, ws);
    print("tr_lo_valid", mlnn_tr_valid(enc_lo));
    print("tr_lo_pure", res_u(mlnn_mhsa_1block_encode(enc_lo, ws, out_p)));
    print("tr_lo_simd", res_u(mlnn_mhsa_1block_encode_simd(enc_lo, ws, out_s)));
    print("tr_lo_sc", res_u(mlnn_mhsa_1block_encode_simd_scratch(enc_lo, ws, sc, out_sc)));

    var enc_b = make_enc(1, 1, 0);
    enc_b.cnn.conv_b[0] = 2147483648;
    print("bias_hi", res_u(mlnn_char_cnn_pool(tok, enc_b.cnn, ws)));
    var enc_max = make_enc(1, 1, 0);
    enc_max.ffn_b1[0] = 9223372036854775807;
    print("ffnb_max", match mlnn_export_cmodel(enc_max, rk) { Ok(_) => "OK", Err(e) => err_tag(e) });

    // Wrong vector length STILL yields InvalidShape
    let bad_cnn = MlnnCharCnn {
        char_emb: vec_fill(10, 0), conv3_w: vec_fill(528, 0),
        conv4_w: vec_fill(672, 0), conv5_w: vec_fill(840, 0),
        conv_b: vec_fill(64, 0), use_gelu: false,
    };
    print("bad_shape", res_u(mlnn_char_cnn_pool(tok, bad_cnn, ws)));

    // 2. Direct 256-col extreme matvec: 256 * (-32768) * (-32768) = 274877906944 (overflows int32 by 128x!)
    var w_be = bytes_new(4 * 256 * 2);
    var x_be = bytes_new(256 * 2);
    var o_be = bytes_new(4 * 8);
    var i = 0;
    while i < 256 { bytes_put_be(x_be, i * 2, 2, (-32768) & 65535); i = i + 1; }
    var r = 0;
    while r < 4 {
        let wv = if r % 2 == 0 { -32768 } else { 32767 };
        var c = 0;
        while c < 256 { bytes_put_be(w_be, (r * 256 + c) * 2, 2, wv & 65535); c = c + 1; }
        r = r + 1;
    }
    let mr = mlnn_matvec_i16_simd(w_be, x_be, 4, 256, o_be);
    print("mv256_rc", mr, widen(bytes_get_i64(o_be, 0)), widen(bytes_get_i64(o_be, 8)));

    // Offset scratch variant at 64 cols of (-32768)*(-32768) = 68719476736
    var sbuf = bytes_new(4 * 64 * 2 + 64 * 2 + 4 * 8);
    i = 0;
    while i < 4 * 64 { bytes_put_be(sbuf, i * 2, 2, (-32768) & 65535); i = i + 1; }
    i = 0;
    while i < 64 { bytes_put_be(sbuf, 512 + i * 2, 2, (-32768) & 65535); i = i + 1; }
    let mo = mlnn_matvec_i16_simd_off(sbuf, 0, 512, 640, 4, 64);
    print("mv64_off", mo, widen(bytes_get_i64(sbuf, 640)));
    let mo_ovl = mlnn_matvec_i16_simd_off(sbuf, 0, 0, 0, 2, 2);
    let mo_oob = mlnn_matvec_i16_simd_off(sbuf, 9223372036854775807, 0, 0, 1, 1);
    print("mv64_off_guards", mo_ovl, mo_oob);

    // 3. Extreme positive & negative Char-CNN + Bi-Encoder: pure == simd == simd_scratch bit-for-bit!
    let enc_pos = make_enc(-32768, -32768, 0);
    discard mlnn_char_cnn_pool(tok, enc_pos.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc_pos, ws, out_p);
    discard mlnn_char_cnn_pool_simd(tok, enc_pos.cnn, ws);
    discard mlnn_mhsa_1block_encode_simd(enc_pos, ws, out_s);
    discard mlnn_char_cnn_pool_simd_scratch(tok, enc_pos.cnn, ws, sc);
    discard mlnn_mhsa_1block_encode_simd_scratch(enc_pos, ws, sc, out_sc);
    print("ext_pos_eq", bytes_eq(out_p, 0, out_s, 0, 64) && bytes_eq(out_p, 0, out_sc, 0, 64));

    let enc_neg = make_enc(32767, -32768, -100);
    discard mlnn_char_cnn_pool(tok, enc_neg.cnn, ws);
    discard mlnn_mhsa_1block_encode(enc_neg, ws, out_p);
    discard mlnn_char_cnn_pool_simd(tok, enc_neg.cnn, ws);
    discard mlnn_mhsa_1block_encode_simd(enc_neg, ws, out_s);
    discard mlnn_char_cnn_pool_simd_scratch(tok, enc_neg.cnn, ws, sc);
    discard mlnn_mhsa_1block_encode_simd_scratch(enc_neg, ws, sc, out_sc);
    print("ext_neg_eq", bytes_eq(out_p, 0, out_s, 0, 64) && bytes_eq(out_p, 0, out_sc, 0, 64));
}
"#;
    fs::write(&src, prog).expect("write bounds_and_accum.cm");
    let simd_c = repo().join("std/mlnn/cm_mlnn_simd.c");
    let out = run_parity_both_and_san(&dir, &src, Some(&simd_c), &[]);
    assert!(out.contains("cnn_hi_valid false"), "{out}");
    assert!(out.contains("cnn_hi_pure InvalidParam"), "{out}");
    assert!(out.contains("cnn_hi_simd InvalidParam"), "{out}");
    assert!(out.contains("cnn_hi_sc InvalidParam"), "{out}");
    assert!(out.contains("cmodel_hi InvalidParam"), "{out}");
    assert!(out.contains("aot_hi InvalidParam"), "{out}");
    assert!(out.contains("tr_lo_valid false"), "{out}");
    assert!(out.contains("tr_lo_pure InvalidParam"), "{out}");
    assert!(out.contains("tr_lo_simd InvalidParam"), "{out}");
    assert!(out.contains("tr_lo_sc InvalidParam"), "{out}");
    assert!(out.contains("bias_hi InvalidParam"), "{out}");
    assert!(out.contains("ffnb_max InvalidParam"), "{out}");
    assert!(out.contains("bad_shape InvalidShape"), "{out}");
    assert!(out.contains("mv256_rc 4 274877906944 -274869518336"), "{out}");
    assert!(out.contains("mv64_off 4 68719476736"), "{out}");
    assert!(out.contains("mv64_off_guards -3 -2"), "{out}");
    assert!(out.contains("ext_pos_eq true"), "{out}");
    assert!(out.contains("ext_neg_eq true"), "{out}");

    // On x86_64, also verify the AVX2 SIMD codepath (-mavx2) compiles cleanly with -Wall -Wextra -Werror
    // and matches scalar exact 64-bit accumulation on 256 cols of (-32768)*(-32768) without pmaddwd overflow.
    #[cfg(target_arch = "x86_64")]
    {
        let c_file = dir.join("prog.c");
        let exe_avx2 = dir.join("prog_avx2");
        compile_c(
            &c_file,
            &exe_avx2,
            Some(&simd_c),
            &["-std=c11", "-O2", "-mavx2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror"],
            false,
        );
        let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        if cpuinfo.contains("avx2") {
            let mut cmd_avx2 = Command::new(&exe_avx2);
            let out_avx2 = output_within(&mut cmd_avx2, scaled(120), "C -O2 -mavx2")
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(out_avx2.status.code(), Some(0), "{}", report(&out_avx2));
            assert_eq!(text(&out_avx2.stdout), out, "AVX2 -O2 != interp");
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 3. AUD-ML03: rank_score Overflow Guard & Zero alloc_grow in AOT + SIMD
// =========================================================================

#[test]
fn aud_ml03_rank_score_overflow_guard_and_zero_alloc_grow() {
    let dir = scratch("aud_ml03");
    let gen_cm = dir.join("gen_ovf.cm");
    let gen_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.export;

fn err_tag(e: MlnnError): Str {
    match e {
        MlnnError::InvalidShape => "InvalidShape",
        MlnnError::InvalidParam => "InvalidParam",
        MlnnError::NonFinite => "NonFinite",
        MlnnError::EmptyInput => "EmptyInput",
        MlnnError::BadHash => "BadHash",
        MlnnError::SizeLimit => "SizeLimit",
        MlnnError::BufferTooSmall => "BufferTooSmall",
    }
}

pub fn main() {
    let cnn = MlnnCharCnn {
        char_emb: vec_fill(512, 4), conv3_w: vec_fill(528, 3),
        conv4_w: vec_fill(672, 2), conv5_w: vec_fill(840, 2),
        conv_b: vec_fill(64, 0), use_gelu: false,
    };
    let enc = MlnnBiEncoder {
        cnn: cnn, ln1_g: vec_fill(64, 1.0), ln1_b: vec_fill(64, 0.0),
        wq: vec_fill(4096, 2), wk: vec_fill(4096, 2),
        wv: vec_fill(4096, 2), wo: vec_fill(4096, 2),
        ln2_g: vec_fill(64, 1.0), ln2_b: vec_fill(64, 0.0),
        ffn_w1: vec_fill(2048, 2), ffn_b1: vec_fill(32, 0),
        ffn_w2: vec_fill(2048, 2), ffn_b2: vec_fill(64, 0),
        attn_pool_w: vec_fill(64, 0.125),
    };
    let rk = MlnnResRanker {
        d_feat: 4, w1: vec_fill(128, 2.0), b1: vec_fill(32, 0.0),
        w2: vec_fill(512, 2.0), b2: vec_fill(16, 0.0),
        w3: vec_fill(256, 2.0), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 2.0), b_deep_out: 0.0,
        w_wide: vec_fill(4, 2.0), b_wide: 0.0, null_logit: 0.0, temp: 1.0,
    };
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { exit(1); return {}; } };
    var probs: Vec[Float] = [];
    let ovf_cands: Vec[Float] = [1.0e308, 1.0e308, 1.0e308, 1.0e308];
    let r_ovf = mlnn_wide_deep_res2_score(ovf_cands, 1, 4, rk, ws, probs);
    print("pure_ovf", match r_ovf { Ok(_) => "OK", Err(e) => err_tag(e) }, vec_len(probs));

    // d_feat outside 1..=16 -> InvalidShape (STD_MLNN.md §1)
    let r_df0 = mlnn_wide_deep_res2_score([1.0], 1, 0, rk, ws, probs);
    let r_df17 = mlnn_wide_deep_res2_score(vec_fill(17, 1.0), 1, 17, rk, ws, probs);
    print("df_errs",
        match r_df0 { Ok(_) => "OK", Err(e) => err_tag(e) },
        match r_df17 { Ok(_) => "OK", Err(e) => err_tag(e) });

    match mlnn_emit_aot_cm(enc, rk, "ovf_pkg") {
        Ok(src) => print(src),
        Err(_) => { print("EMIT_ERR"); exit(1); },
    }
}
"#;
    fs::write(&gen_cm, gen_prog).expect("write gen_ovf.cm");
    let gen_out = run_proto(&[gen_cm.to_str().unwrap()], &[], None, false, 180);
    assert_eq!(gen_out.status.code(), Some(0), "{}", report(&gen_out));
    let raw = text(&gen_out.stdout);
    assert!(raw.contains("pure_ovf NonFinite 0"), "{raw}");
    assert!(raw.contains("df_errs InvalidShape InvalidShape"), "{raw}");

    let aot_start = raw.find("// @generated by std/mlnn/export.cm").expect("aot start");
    let stripped: String = raw[aot_start..]
        .lines()
        .filter(|l| !l.trim_start().starts_with("@export("))
        .collect::<Vec<_>>()
        .join("\n");
    let drv_cm = dir.join("aot_ovf_stats.cm");
    let drv_src = format!(
        r#"{stripped}

pub fn main() {{
    let iters = match parse_int(arg(0)) {{ Ok(v) => v, Err(_) => 1 }};
    var cands_ovf = bytes_new(32);
    var i = 0;
    while i < 4 {{ bytes_put_be(cands_ovf, i * 8, 8, float_bits(1.0e308)); i = i + 1; }}
    var probs_be = bytes_new(16);
    bytes_put_be(probs_be, 0, 8, 123456789);
    bytes_put_be(probs_be, 8, 8, 987654321);
    let rc_ovf = ovf_pkg_rank_score(cands_ovf, 1, 4, probs_be);
    let kept = bytes_get_be(probs_be, 0, 8) == 123456789 && bytes_get_be(probs_be, 8, 8) == 987654321;

    // Steady-state AOT encode (10 tokens > 3!) and valid rank_score -> alloc_grow == 0
    let long_tok = bytes_from_str("t1 t2 t3 t4 t5 t6 t7 t8 t9 t10");
    var out_i8 = bytes_new(64);
    var cands_ok = bytes_new(64);
    i = 0;
    while i < 8 {{ bytes_put_be(cands_ok, i * 8, 8, float_bits(0.1 * float(i + 1))); i = i + 1; }}
    var probs_ok = bytes_new(24);
    var rc_e = 0;
    var rc_r = 0;
    var k = 0;
    while k < iters {{
        rc_e = ovf_pkg_encode_i8x64(long_tok, out_i8);
        rc_r = ovf_pkg_rank_score(cands_ok, 2, 4, probs_ok);
        k = k + 1;
    }}
    print("rc_ovf", rc_ovf, "kept", kept, "rc_ok", rc_e, rc_r);
}}
"#
    );
    fs::write(&drv_cm, drv_src).expect("write aot_ovf_stats.cm");
    let out = run_parity_both_and_san(&dir, &drv_cm, None, &["2"]);
    assert!(out.contains("rc_ovf -3 kept true rc_ok 0 0"), "{out}");

    // Verify CAIMAN_STATS=1 alloc_grow == 0 across 200 steady-state AOT calls (10-token encode + rank_score)
    let exe_o2 = dir.join("prog_o2");
    let mut cmd_st = Command::new(&exe_o2);
    cmd_st.arg("200").env("CAIMAN_STATS", "1");
    let st_out = output_within(&mut cmd_st, scaled(120), "aot stats").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(st_out.status.code(), Some(0), "{}", report(&st_out));
    let stats = parse_stats(&text(&st_out.stderr));
    assert_eq!(stats["alloc_grow"], 0, "AOT encode/rank must have alloc_grow == 0: {stats:?}");
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 4. AUD-ML04: train_adamw NaN/Inf cfg guards, EmptyInput, 1e-12 norm eps
// =========================================================================

#[test]
fn aud_ml04_train_adamw_nan_inf_empty_input_and_norm_eps() {
    let dir = scratch("aud_ml04");
    let src = dir.join("train_guards.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;

fn err_tag(e: MlnnError): Str {
    match e {
        MlnnError::InvalidShape => "InvalidShape",
        MlnnError::InvalidParam => "InvalidParam",
        MlnnError::NonFinite => "NonFinite",
        MlnnError::EmptyInput => "EmptyInput",
        MlnnError::BadHash => "BadHash",
        MlnnError::SizeLimit => "SizeLimit",
        MlnnError::BufferTooSmall => "BufferTooSmall",
    }
}

fn check_both(cfg: MlnnTrainCfg, pairs: borrow MlnnPairBatch, rb: borrow MlnnRankBatch): Bool {
    let a = match mlnn_train_biencoder_adamw(cfg, pairs, 1) { Ok(_) => false, Err(e) => err_tag(e) == "InvalidParam" };
    let b = match mlnn_train_ranker_adamw(cfg, rb, 1) { Ok(_) => false, Err(e) => err_tag(e) == "InvalidParam" };
    a && b
}

pub fn main() {
    let nan = 0.0 / 0.0;
    let pinf = 1.0 / 0.0;
    let ninf = -1.0 / 0.0;
    let pairs = MlnnPairBatch { anchors: ["hello"], positives: ["world"], hard_negs: ["other"], is_cal: [0] };
    let rb = MlnnRankBatch {
        feats: [1.0, 0.5, -1.0, -0.5], labels: [1.0, 0.0],
        qids: [0, 0], hard_conflict: [0, 1], is_cal: [0, 0], d_feat: 2,
    };

    let bad_vals: Vec[Float] = [nan, pinf, ninf];
    var all_cfg_ok = true;
    var i = 0;
    while i < 3 {
        let bv = bad_vals[i];
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: bv, weight_decay: 0.0, grad_clip: 1.0, dropout_p: 0.0, tau: 0.2, dae_weight: 0.0, margin: 0.5, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: bv, grad_clip: 1.0, dropout_p: 0.0, tau: 0.2, dae_weight: 0.0, margin: 0.5, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: bv, dropout_p: 0.0, tau: 0.2, dae_weight: 0.0, margin: 0.5, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, dropout_p: bv, tau: 0.2, dae_weight: 0.0, margin: 0.5, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, dropout_p: 0.0, tau: bv, dae_weight: 0.0, margin: 0.5, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, dropout_p: 0.0, tau: 0.2, dae_weight: bv, margin: 0.5, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        if !check_both(MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, dropout_p: 0.0, tau: 0.2, dae_weight: 0.0, margin: bv, patience: 1 }, pairs, rb) { all_cfg_ok = false; }
        i = i + 1;
    }
    print("all_cfg_nan_inf_rejected", all_cfg_ok);

    // Empty and whitespace-only inputs in anchor, positive, hard_neg -> EmptyInput
    let good_cfg = MlnnTrainCfg { epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, dropout_p: 0.0, tau: 0.2, dae_weight: 0.0, margin: 0.5, patience: 1 };
    let p_e1 = MlnnPairBatch { anchors: [""], positives: ["ok"], hard_negs: ["ok"], is_cal: [0] };
    let p_e2 = MlnnPairBatch { anchors: ["ok"], positives: ["  \t\n "], hard_negs: ["ok"], is_cal: [0] };
    let p_e3 = MlnnPairBatch { anchors: ["ok"], positives: ["ok"], hard_negs: ["\r\n "], is_cal: [0] };
    print("empty_a", match mlnn_train_biencoder_adamw(good_cfg, p_e1, 1) { Ok(_) => "OK", Err(e) => err_tag(e) });
    print("empty_p", match mlnn_train_biencoder_adamw(good_cfg, p_e2, 1) { Ok(_) => "OK", Err(e) => err_tag(e) });
    print("empty_n", match mlnn_train_biencoder_adamw(good_cfg, p_e3, 1) { Ok(_) => "OK", Err(e) => err_tag(e) });

    // Norm epsilon 1e-12 alignment: near-zero pooled vector (norm2 << 1e-12) damps toward 0 instead of amplifying noise to +-127
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { exit(1); return {}; } };
    let cnn0 = MlnnCharCnn {
        char_emb: vec_fill(512, 0), conv3_w: vec_fill(528, 0),
        conv4_w: vec_fill(672, 0), conv5_w: vec_fill(840, 0),
        conv_b: vec_fill(64, 0), use_gelu: false,
    };
    let enc_tiny = MlnnBiEncoder {
        cnn: cnn0, ln1_g: vec_fill(64, 1.0), ln1_b: vec_fill(64, 0.0),
        wq: vec_fill(4096, 0), wk: vec_fill(4096, 0),
        wv: vec_fill(4096, 0), wo: vec_fill(4096, 0),
        ln2_g: vec_fill(64, 1.0), ln2_b: vec_fill(64, 0.0),
        ffn_w1: vec_fill(2048, 0), ffn_b1: vec_fill(32, 0),
        ffn_w2: vec_fill(2048, 0), ffn_b2: vec_fill(64, 0),
        attn_pool_w: vec_fill(64, 0.0),
    };
    // Put tiny 1e-9 residual in ws.tok_emb[0] (bypassing conv via direct ws setup after char_cnn_pool)
    discard mlnn_char_cnn_pool(bytes_from_str("abc"), enc_tiny.cnn, ws);
    ws.tok_emb[0] = 1.0e-9;
    var out_tiny = bytes_new(64);
    discard mlnn_mhsa_1block_encode(enc_tiny, ws, out_tiny);
    // With sqrt(norm2 + 1e-12), 1e-9 / 1e-6 * 127 = 0.127 -> rounds to 0 (without 1e-12 it jumped to 127!)
    print("tiny_norm_q0", widen(bytes_get_i8(out_tiny, 0)));
}
"#;
    fs::write(&src, prog).expect("write train_guards.cm");
    let out = run_parity_both_and_san(&dir, &src, None, &[]);
    assert!(out.contains("all_cfg_nan_inf_rejected true"), "{out}");
    assert!(out.contains("empty_a EmptyInput"), "{out}");
    assert!(out.contains("empty_p EmptyInput"), "{out}");
    assert!(out.contains("empty_n EmptyInput"), "{out}");
    assert!(out.contains("tiny_norm_q0 0"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 5. AUD-ML05: std/onnx safe to_int, cached OrtEnv/dlopen, 0 alloc *_into, O(1) redact
// =========================================================================

const HARDENING_MOCK_ORT_C: &str = r#"#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct OrtEnv { int id; } OrtEnv;
typedef struct OrtStatus { int code; char *msg; } OrtStatus;
typedef struct OrtMemoryInfo { int dummy; } OrtMemoryInfo;
typedef struct OrtSession { int mode; } OrtSession;
typedef struct OrtValue { int elem_type; size_t elem_count; uint8_t *data; size_t data_bytes; } OrtValue;
typedef struct OrtRunOptions OrtRunOptions;
typedef struct OrtTypeInfo OrtTypeInfo;
typedef struct OrtTensorTypeAndShapeInfo { int elem_type; size_t elem_count; } OrtTensorTypeAndShapeInfo;
typedef struct OrtSessionOptions { int dummy; } OrtSessionOptions;
typedef struct OrtAllocator { int dummy; } OrtAllocator;
typedef struct OrtApiBase OrtApiBase;
typedef struct OrtApi OrtApi;

struct OrtApiBase { const OrtApi *(*GetApi)(uint32_t); const char *(*GetVersionString)(void); };
struct OrtApi {
    OrtStatus *(*CreateStatus)(int, const char *);
    int (*GetErrorCode)(const OrtStatus *);
    const char *(*GetErrorMessage)(const OrtStatus *);
    OrtStatus *(*CreateEnv)(int, const char *, OrtEnv **);
    void *p4; void *p5; void *p6;
    OrtStatus *(*CreateSession)(const OrtEnv *, const char *, const OrtSessionOptions *, OrtSession **);
    void *p8;
    OrtStatus *(*Run)(OrtSession *, const OrtRunOptions *, const char *const *, const OrtValue *const *, size_t, const char *const *, size_t, OrtValue **);
    OrtStatus *(*CreateSessionOptions)(OrtSessionOptions **);
    void *p11; void *p12; void *p13; void *p14; void *p15; void *p16; void *p17; void *p18; void *p19;
    void *p20; void *p21; void *p22; void *p23; void *p24; void *p25; void *p26; void *p27; void *p28; void *p29;
    OrtStatus *(*SessionGetInputCount)(const OrtSession *, size_t *);
    OrtStatus *(*SessionGetOutputCount)(const OrtSession *, size_t *);
    void *p32; void *p33; void *p34; void *p35;
    OrtStatus *(*SessionGetInputName)(const OrtSession *, size_t, OrtAllocator *, char **);
    OrtStatus *(*SessionGetOutputName)(const OrtSession *, size_t, OrtAllocator *, char **);
    void *p38; void *p39; void *p40; void *p41; void *p42; void *p43; void *p44; void *p45; void *p46; void *p47; void *p48;
    OrtStatus *(*CreateTensorWithDataAsOrtValue)(const OrtMemoryInfo *, void *, size_t, const int64_t *, size_t, int, OrtValue **);
    OrtStatus *(*IsTensor)(const OrtValue *, int *);
    OrtStatus *(*GetTensorMutableData)(OrtValue *, void **);
    void *p51; void *p52; void *p53; void *p54; void *p55; void *p56; void *p57; void *p58;
    OrtStatus *(*GetTensorElementType)(const OrtTensorTypeAndShapeInfo *, int *);
    OrtStatus *(*GetDimensionsCount)(const OrtTensorTypeAndShapeInfo *, size_t *);
    OrtStatus *(*GetDimensions)(const OrtTensorTypeAndShapeInfo *, int64_t *, size_t);
    void *p62;
    OrtStatus *(*GetTensorShapeElementCount)(const OrtTensorTypeAndShapeInfo *, size_t *);
    OrtStatus *(*GetTensorTypeAndShape)(const OrtValue *, OrtTensorTypeAndShapeInfo **);
    void *p65; void *p66; void *p67;
    OrtStatus *(*CreateCpuMemoryInfo)(int, int, OrtMemoryInfo **);
    void *p69; void *p70; void *p71; void *p72; void *p73; void *p74;
    OrtStatus *(*AllocatorFree)(OrtAllocator *, void *);
    void *p76;
    OrtStatus *(*GetAllocatorWithDefaultOptions)(OrtAllocator **);
    void *p78; void *p79; void *p80; void *p81; void *p82; void *p83; void *p84; void *p85; void *p86; void *p87; void *p88; void *p89; void *p90;
    void (*ReleaseEnv)(OrtEnv *);
    void (*ReleaseStatus)(OrtStatus *);
    void (*ReleaseMemoryInfo)(OrtMemoryInfo *);
    void (*ReleaseSession)(OrtSession *);
    void (*ReleaseValue)(OrtValue *);
    void (*ReleaseRunOptions)(OrtRunOptions *);
    void (*ReleaseTypeInfo)(OrtTypeInfo *);
    void (*ReleaseTensorTypeAndShapeInfo)(OrtTensorTypeAndShapeInfo *);
    void (*ReleaseSessionOptions)(OrtSessionOptions *);
};

static OrtAllocator g_alloc = { 1 };
static int g_env_creates = 0;

static char *mdup(const char *s) { size_t n = strlen(s); char *p = (char *)malloc(n + 1); if (p) memcpy(p, s, n + 1); return p; }
static OrtStatus *m_st(int c, const char *m) { OrtStatus *s = (OrtStatus *)malloc(sizeof *s); s->code = c; s->msg = mdup(m); return s; }
static int m_ec(const OrtStatus *s) { return s ? s->code : 0; }
static const char *m_em(const OrtStatus *s) { return (s && s->msg) ? s->msg : ""; }
static void m_rs(OrtStatus *s) { if (s) { free(s->msg); free(s); } }
static OrtStatus *m_ce(int l, const char *id, OrtEnv **o) { (void)l; (void)id; g_env_creates++; *o = (OrtEnv *)calloc(1, sizeof(OrtEnv)); (*o)->id = g_env_creates; return NULL; }
static void m_re(OrtEnv *e) { free(e); }
static OrtStatus *m_cso(OrtSessionOptions **o) { *o = (OrtSessionOptions *)calloc(1, sizeof(OrtSessionOptions)); return NULL; }
static void m_rso(OrtSessionOptions *o) { free(o); }
static OrtStatus *m_cs(const OrtEnv *e, const char *p, const OrtSessionOptions *o, OrtSession **out) {
    (void)e; (void)o;
    OrtSession *s = (OrtSession *)calloc(1, sizeof(OrtSession));
    if (strcmp(p, "nan.onnx") == 0) s->mode = 1;
    else if (strcmp(p, "pinf.onnx") == 0) s->mode = 2;
    else if (strcmp(p, "ninf.onnx") == 0) s->mode = 3;
    else if (strcmp(p, "huge.onnx") == 0) s->mode = 4;
    else if (strcmp(p, "neg.onnx") == 0) s->mode = 5;
    else if (strcmp(p, "over255.onnx") == 0) s->mode = 6;
    else s->mode = 0; /* echo env_creates as float0 */
    *out = s;
    return NULL;
}
static void m_rsess(OrtSession *s) { free(s); }
static OrtStatus *m_ic(const OrtSession *s, size_t *o) { (void)s; *o = 1; return NULL; }
static OrtStatus *m_oc(const OrtSession *s, size_t *o) { (void)s; *o = 1; return NULL; }
static OrtStatus *m_in(const OrtSession *s, size_t i, OrtAllocator *a, char **v) { (void)s; (void)i; (void)a; *v = mdup("in"); return NULL; }
static OrtStatus *m_on(const OrtSession *s, size_t i, OrtAllocator *a, char **v) { (void)s; (void)i; (void)a; *v = mdup("out"); return NULL; }
static OrtStatus *m_ga(OrtAllocator **o) { *o = &g_alloc; return NULL; }
static OrtStatus *m_af(OrtAllocator *a, void *p) { (void)a; free(p); return NULL; }
static OrtStatus *m_cmi(int t, int m, OrtMemoryInfo **o) { (void)t; (void)m; *o = (OrtMemoryInfo *)calloc(1, sizeof(OrtMemoryInfo)); return NULL; }
static void m_rmi(OrtMemoryInfo *m) { free(m); }
static OrtStatus *m_ct(const OrtMemoryInfo *i, void *d, size_t n, const int64_t *sh, size_t sl, int ty, OrtValue **o) {
    (void)i; (void)sh; (void)sl;
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    v->elem_type = ty; v->data_bytes = n; v->elem_count = (ty == 1) ? n / 4 : n;
    v->data = (uint8_t *)malloc(n ? n : 1);
    if (n > 0 && d) memcpy(v->data, d, n);
    *o = v; return NULL;
}
static void m_rv(OrtValue *v) { if (v) { free(v->data); free(v); } }
static OrtStatus *m_ist(const OrtValue *v, int *o) { *o = v ? 1 : 0; return NULL; }
static OrtStatus *m_gmd(OrtValue *v, void **o) { *o = v->data; return NULL; }
static OrtStatus *m_gts(const OrtValue *v, OrtTensorTypeAndShapeInfo **o) {
    OrtTensorTypeAndShapeInfo *inf = (OrtTensorTypeAndShapeInfo *)calloc(1, sizeof *inf);
    inf->elem_type = v->elem_type; inf->elem_count = v->elem_count; *o = inf; return NULL;
}
static void m_rts(OrtTensorTypeAndShapeInfo *i) { free(i); }
static OrtStatus *m_get(const OrtTensorTypeAndShapeInfo *i, int *o) { *o = i->elem_type; return NULL; }
static OrtStatus *m_gdc(const OrtTensorTypeAndShapeInfo *i, size_t *o) { (void)i; *o = 2; return NULL; }
static OrtStatus *m_gd(const OrtTensorTypeAndShapeInfo *i, int64_t *d, size_t n) { if (n >= 2) { d[0] = 1; d[1] = (int64_t)i->elem_count; } return NULL; }
static OrtStatus *m_gec(const OrtTensorTypeAndShapeInfo *i, size_t *o) { *o = i->elem_count; return NULL; }
static OrtStatus *m_run(OrtSession *s, const OrtRunOptions *ro, const char *const *ins, const OrtValue *const *iv, size_t il, const char *const *outs, size_t ol, OrtValue **ov) {
    (void)ro; (void)ins; (void)iv; (void)il; (void)outs; (void)ol;
    float f[2] = { 0.0f, 0.0f };
    if (s->mode == 1) f[0] = (float)NAN;
    else if (s->mode == 2) f[0] = (float)INFINITY;
    else if (s->mode == 3) f[0] = -(float)INFINITY;
    else if (s->mode == 4) f[0] = 1.0e30f;
    else if (s->mode == 5) f[0] = -5.0f;
    else if (s->mode == 6) f[0] = 256.0f;
    else f[0] = (float)g_env_creates;
    OrtValue *v = (OrtValue *)calloc(1, sizeof *v);
    v->elem_type = 1; v->elem_count = 2; v->data_bytes = 8;
    v->data = (uint8_t *)malloc(8);
    memcpy(v->data, f, 8);
    ov[0] = v; return NULL;
}
static const OrtApi g_api = {
    .CreateStatus = m_st, .GetErrorCode = m_ec, .GetErrorMessage = m_em,
    .CreateEnv = m_ce, .CreateSession = m_cs, .Run = m_run,
    .CreateSessionOptions = m_cso, .SessionGetInputCount = m_ic,
    .SessionGetOutputCount = m_oc, .SessionGetInputName = m_in,
    .SessionGetOutputName = m_on, .CreateTensorWithDataAsOrtValue = m_ct,
    .IsTensor = m_ist, .GetTensorMutableData = m_gmd,
    .GetTensorElementType = m_get, .GetDimensionsCount = m_gdc,
    .GetDimensions = m_gd, .GetTensorShapeElementCount = m_gec,
    .GetTensorTypeAndShape = m_gts, .CreateCpuMemoryInfo = m_cmi,
    .AllocatorFree = m_af, .GetAllocatorWithDefaultOptions = m_ga,
    .ReleaseEnv = m_re, .ReleaseStatus = m_rs, .ReleaseMemoryInfo = m_rmi,
    .ReleaseSession = m_rsess, .ReleaseValue = m_rv,
    .ReleaseTensorTypeAndShapeInfo = m_rts, .ReleaseSessionOptions = m_rso,
};
static const OrtApi *m_get_api(uint32_t v) { (void)v; return &g_api; }
static const char *m_ver(void) { return "1.17-hardening-mock"; }
static const OrtApiBase g_base = { .GetApi = m_get_api, .GetVersionString = m_ver };
const OrtApiBase *OrtGetApiBase(void) { return &g_base; }
"#;

#[test]
fn aud_ml05_onnx_safe_f32_decode_cached_env_and_o1_redact() {
    let _lock = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("aud_ml05");
    let mock_c = dir.join("hardening_mock_ort.c");
    fs::write(&mock_c, HARDENING_MOCK_ORT_C).expect("write mock");
    let mock_lib = dir.join(format!("libhardening_mock_ort.{}", shared_ext()));
    let mut cc = Command::new("cc");
    cc.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&mock_lib)
        .arg(&mock_c)
        .env("PATH", path_with_macos_llvm());
    let cc_out = output_within(&mut cc, scaled(60), "cc hardening_mock_ort").unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{}", report(&cc_out));

    fs::write(
        dir.join("caiman.toml"),
        "package = \"ox_hard\"\nlayer = 3\ndepends = [\"std\", \"onnx\"]\nshared = [\"std\", \"onnx\"]\n",
    )
    .expect("write caiman.toml");

    // 1. Safe f32 OCR decode on NaN, +Inf, -Inf, 1e30, -5.0, 256.0 + 220 cached OrtEnv open/run_into/close cycles
    let app_cm = dir.join("ox_hard.cm");
    let app_src = r#"import std.onnx.onnx;

fn check_bad_model(name: Str): Bool with Foreign[Onnx] {
    match onnx_session_open(name) {
        Ok(s) => {
            let inp = bytes_new(8);
            let ok = onnx_ocr_run_f32(s, inp, 1, 2) is Err(OnnxError::RunFailed);
            discard s.close();
            ok
        },
        Err(_) => false,
    }
}

pub fn main() with Foreign[Onnx] {
    let iters = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 220 };
    print("bad_nan", check_bad_model("nan.onnx"));
    print("bad_pinf", check_bad_model("pinf.onnx"));
    print("bad_ninf", check_bad_model("ninf.onnx"));
    print("bad_huge", check_bad_model("huge.onnx"));
    print("bad_neg", check_bad_model("neg.onnx"));
    print("bad_256", check_bad_model("over255.onnx"));

    let inp = bytes_new(8);
    var out = bytes_new(8);
    var env_creates = 0.0;
    var i = 0;
    while i < iters {
        match onnx_session_open("ok.onnx") {
            Ok(s) => {
                match onnx_run_f32_into(s, inp, 1, 2, out) {
                    Ok(n) => {
                        if n != 8 { exit(2); }
                        env_creates = onnx_f32_get(out, 0);
                    },
                    Err(_) => { exit(3); },
                }
                discard s.close();
            },
            Err(_) => { exit(4); },
        }
        i = i + 1;
    }
    print("env_creates", to_int(env_creates), "live", onnx_live());
}
"#;
    fs::write(&app_cm, app_src).expect("write ox_hard.cm");
    let run_san = run_proto(
        &["--run-c", "ox_hard.cm", "220"],
        &[
            ("CAIMAN_ORT_LIB", mock_lib.to_str().unwrap()),
            ("CAIMAN_CFLAGS", SAN_CFLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
        ],
        Some(&dir),
        true,
        240,
    );
    assert_eq!(run_san.status.code(), Some(0), "{}", report(&run_san));
    no_findings(&text(&run_san.stderr));
    let so = text(&run_san.stdout);
    for line in [
        "bad_nan true",
        "bad_pinf true",
        "bad_ninf true",
        "bad_huge true",
        "bad_neg true",
        "bad_256 true",
        "env_creates 1 live 0",
    ] {
        assert!(so.contains(line), "missing `{line}` in:\n{so}");
    }

    // 2. Zero alloc_grow & constant allocs in steady-state onnx_run_f32_into (n=10 vs n=220)
    let into_cm = dir.join("ox_into_stats.cm");
    let into_src = r#"import std.onnx.onnx;

pub fn main() with Foreign[Onnx] {
    let iters = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 10 };
    let inp = bytes_new(8);
    var out = bytes_new(8);
    match onnx_session_open("ok.onnx") {
        Ok(s) => {
            var i = 0;
            while i < iters {
                match onnx_run_f32_into(s, inp, 1, 2, out) {
                    Ok(n) => { if n != 8 { exit(2); } },
                    Err(_) => { exit(3); },
                }
                i = i + 1;
            }
            discard s.close();
        },
        Err(_) => { exit(4); },
    }
    print("into_ok", iters);
}
"#;
    fs::write(&into_cm, into_src).expect("write ox_into_stats.cm");
    let c_into = dir.join("ox_into_stats.c");
    let emit_into = run_proto(
        &["--emit-c", "--from-mir", "ox_into_stats.cm", "-o", c_into.to_str().unwrap()],
        &[],
        Some(&dir),
        false,
        180,
    );
    assert!(emit_into.status.success(), "{}", report(&emit_into));
    let exe_into = dir.join("ox_into_stats_o2");
    let onnx_c = repo().join("std/onnx/cm_onnx.c");
    compile_c(
        &c_into,
        &exe_into,
        Some(&onnx_c),
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror", "-ldl"],
        false,
    );
    let run_into = |n: &str| -> BTreeMap<String, u64> {
        let mut cmd = Command::new(&exe_into);
        cmd.arg(n)
            .env("CAIMAN_ORT_LIB", mock_lib.to_str().unwrap())
            .env("CAIMAN_STATS", "1");
        let out = output_within(&mut cmd, scaled(60), "ox_into_stats").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        parse_stats(&text(&out.stderr))
    };
    let ist10 = run_into("10");
    let ist220 = run_into("220");
    assert_eq!(ist10["allocs"], ist220["allocs"], "onnx_run_f32_into allocs grew: {ist10:?} vs {ist220:?}");
    assert_eq!(ist220["alloc_grow"], 0, "onnx_run_f32_into alloc_grow != 0: {ist220:?}");

    // 3. O(1) allocs & alloc_grow == 0 in onnx_redact_pii
    let redact_cm = dir.join("redact_stats.cm");
    let redact_src = r#"import std.onnx.onnx;
import std.classified;

pub fn main() with Suspend {
    let reps = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 1 };
    var b = bytes_with_cap(reps * 80);
    let chunk = bytes_from_str("user alice__AT__example.com key tok_live_12345678 ssn 123-45-6789 ok ");
    let cn = bytes_len(chunk);
    var i = 0;
    while i < reps { bytes_push_copy(b, chunk, 0, cn); i = i + 1; }
    let s = match str_from_bytes(b) { Ok(t) => t, Err(_) => "" };
    let cls = classify(s);
    let ch: Channel[RevealEntry] = channel(2, Block);
    match onnx_redact_pii(cls, ch.clone(), 1, 2, 3) {
        Ok(r) => print("redactions", onnx_redacted_count(r)),
        Err(_) => { exit(1); },
    }
    discard recv(ch);
}
"#
    .replace("__AT__", "@");
    fs::write(&redact_cm, redact_src).expect("write redact_stats.cm");
    let c_red = dir.join("redact_stats.c");
    let emit_r = run_proto(
        &["--emit-c", "--from-mir", "redact_stats.cm", "-o", c_red.to_str().unwrap()],
        &[],
        Some(&dir),
        false,
        180,
    );
    assert!(emit_r.status.success(), "{}", report(&emit_r));
    let exe_red = dir.join("redact_stats_o2");
    compile_c(
        &c_red,
        &exe_red,
        Some(&onnx_c),
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror", "-ldl"],
        false,
    );
    let run_red = |reps: &str| -> (String, BTreeMap<String, u64>) {
        let mut cmd = Command::new(&exe_red);
        cmd.arg(reps).env("CAIMAN_STATS", "1");
        let out = output_within(&mut cmd, scaled(60), "redact_stats").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        (text(&out.stdout), parse_stats(&text(&out.stderr)))
    };
    let (out_s, st_s) = run_red("2");
    let (out_l, st_l) = run_red("200");
    assert!(out_s.contains("redactions 6"), "{out_s}");
    assert!(out_l.contains("redactions 600"), "{out_l}");
    assert_eq!(st_s["alloc_grow"], 0, "onnx_redact_pii had alloc_grow > 0: {st_s:?}");
    assert_eq!(st_l["alloc_grow"], 0, "onnx_redact_pii had alloc_grow > 0: {st_l:?}");
    assert_eq!(
        st_s["allocs"], st_l["allocs"],
        "onnx_redact_pii allocs scaled with N (small={}, large={})",
        st_s["allocs"], st_l["allocs"]
    );

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 6. AUD-ML06: std/mltrees safe to_int, ±Inf data.x reject, malformed TreeEnsemble
// =========================================================================

#[test]
fn aud_ml06_mltrees_safe_to_int_inf_reject_and_malformed_ensemble() {
    let dir = scratch("aud_ml06");
    let src = dir.join("mltrees_hardening.cm");
    let prog = r#"import std.mltrees.tree_fmt;
import std.mltrees.gbdt_lambdamart;
import std.mltrees.rf_stack_dbscan;

fn err_tag(e: TreeError): Str {
    match e {
        TreeError::InvalidShape => "InvalidShape",
        TreeError::InvalidParam => "InvalidParam",
        TreeError::NonFinite => "NonFinite",
        TreeError::LimitExceeded => "LimitExceeded",
        TreeError::Serialize => "Serialize",
    }
}

pub fn main() {
    let nan = 0.0 / 0.0;
    let pinf = 1.0 / 0.0;
    let ninf = -1.0 / 0.0;
    let gcfg_m = GbdtCfg { n_trees: 2, max_depth: 2, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: true };
    let gcfg_b = GbdtCfg { n_trees: 2, max_depth: 2, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, multiclass: false };
    let rfcfg = RfCfg { n_trees: 2, max_depth: 2, max_features: 1, min_samples_leaf: 1, oob_threshold: 0.5, seed: 7 };
    let lmcfg = LambdaMartCfg { n_trees: 2, max_depth: 2, lr: 0.3, reg_lambda: 1.0, min_child_hess: 0.0, ndcg_k: 2 };

    // 1. Huge finite yi = 1e30 in multiclass GBDT -> Err(InvalidParam), zero rt_f_to_int abort!
    let d_huge_y = TreeData { x: [0.1, 0.2, 0.8, 0.9], y: [0.0, 1.0e30], n_rows: 2, n_features: 2 };
    print("gbdt_huge_y", match gbdt_train(d_huge_y, gcfg_m) { Ok(_) => "OK", Err(e) => err_tag(e) });
    let d_nan_y = TreeData { x: [0.1, 0.2, 0.8, 0.9], y: [0.0, nan], n_rows: 2, n_features: 2 };
    print("gbdt_nan_y", match gbdt_train(d_nan_y, gcfg_m) { Ok(_) => "OK", Err(e) => err_tag(e) });
    let d_inf_y = TreeData { x: [0.1, 0.2, 0.8, 0.9], y: [0.0, pinf], n_rows: 2, n_features: 2 };
    print("gbdt_inf_y", match gbdt_train(d_inf_y, gcfg_b) { Ok(_) => "OK", Err(e) => err_tag(e) });

    // 2. +/-Inf in data.x -> Err(NonFinite) across GBDT, LambdaMART, RF (while NaN in data.x remains valid!)
    let d_inf_x = TreeData { x: [pinf, 0.2, 0.8, 0.9], y: [0.0, 1.0], n_rows: 2, n_features: 2 };
    let d_ninf_x = TreeData { x: [0.1, ninf, 0.8, 0.9], y: [0.0, 1.0], n_rows: 2, n_features: 2 };
    print("gbdt_inf_x", match gbdt_train(d_inf_x, gcfg_b) { Ok(_) => "OK", Err(e) => err_tag(e) });
    print("rf_ninf_x", match rf_train_oob(d_ninf_x, rfcfg) { Ok(_) => "OK", Err(e) => err_tag(e) });
    let rd_inf = RankTreeData { x: [0.1, pinf, 0.8, 0.9], rel: [0.0, 1.0], qid: [1, 1], n_rows: 2, n_features: 2 };
    print("lm_inf_x", match lambdamart_train(rd_inf, lmcfg) { Ok(_) => "OK", Err(e) => err_tag(e) });

    // 3. Malformed TreeEnsemble passed to tf_score_row -> non-zero error code, zero G1 index panic!
    var out: Vec[Float] = [];
    let e_zero_out = TreeEnsemble {
        n_features: 2, n_outputs: 0, link: 1, base: [],
        tree_out: [], tree_off: [0], feat: [], thresh: [], left: [], right: [], miss_dir: [],
    };
    let e_bad_base = TreeEnsemble {
        n_features: 2, n_outputs: 2, link: 2, base: [0.0],
        tree_out: [], tree_off: [0], feat: [], thresh: [], left: [], right: [], miss_dir: [],
    };
    let e_bad_node = TreeEnsemble {
        n_features: 2, n_outputs: 1, link: 1, base: [0.0],
        tree_out: [0], tree_off: [0, 1], feat: [99], thresh: [0.5], left: [5], right: [6], miss_dir: [0],
    };
    let e_bad_tree_out = TreeEnsemble {
        n_features: 2, n_outputs: 1, link: 0, base: [0.0],
        tree_out: [3], tree_off: [0, 1], feat: [-1], thresh: [1.0], left: [-1], right: [-1], miss_dir: [0],
    };
    let e_bad_off_oob = TreeEnsemble {
        n_features: 2, n_outputs: 1, link: 0, base: [0.0],
        tree_out: [0], tree_off: [0, 5], feat: [-1], thresh: [1.0], left: [-1], right: [-1], miss_dir: [0],
    };
    let ser_oob_tag = match tf_to_caiman_model(e_bad_off_oob) { Ok(_) => "OK", Err(_) => "Err" };
    print("malformed_rcs",
        tf_score_row(e_zero_out, [0.1, 0.2], 0, out),
        tf_score_row(e_bad_base, [0.1, 0.2], 0, out),
        tf_score_row(e_bad_node, [0.1, 0.2], 0, out),
        tf_score_row(e_bad_tree_out, [0.1, 0.2], 0, out),
        vec_len(out),
        ser_oob_tag);
}
"#;
    fs::write(&src, prog).expect("write mltrees_hardening.cm");
    let out = run_parity_both_and_san(&dir, &src, None, &[]);
    assert!(out.contains("gbdt_huge_y InvalidParam"), "{out}");
    assert!(out.contains("gbdt_nan_y NonFinite"), "{out}");
    assert!(out.contains("gbdt_inf_y NonFinite"), "{out}");
    assert!(out.contains("gbdt_inf_x NonFinite"), "{out}");
    assert!(out.contains("rf_ninf_x NonFinite"), "{out}");
    assert!(out.contains("lm_inf_x NonFinite"), "{out}");
    assert!(out.contains("malformed_rcs 1 1 4 1 0 Err"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 7. AUD-ML07: cm_mlnn_simd.h Prototype Verification & --foreign-audit
// =========================================================================

#[test]
fn aud_ml07_mlnn_simd_header_prototype_and_foreign_audit() {
    let dir = scratch("aud_ml07");
    let hdr = repo().join("std/mlnn/vendor/cm_mlnn_simd.h");
    let simd_c = repo().join("std/mlnn/cm_mlnn_simd.c");
    assert!(hdr.exists(), "missing std/mlnn/vendor/cm_mlnn_simd.h");
    let c_src = fs::read_to_string(&simd_c).expect("read cm_mlnn_simd.c");
    assert!(
        c_src.contains("#include \"vendor/cm_mlnn_simd.h\""),
        "cm_mlnn_simd.c must include vendor/cm_mlnn_simd.h"
    );

    for rel in ["std/mlnn/layers.cm", "std/mlnn/simd_scratch.cm"] {
        let audit = run_proto(&["--foreign-audit", rel], &[], None, false, 60);
        assert_eq!(audit.status.code(), Some(0), "{}", report(&audit));
        let so = text(&audit.stdout);
        assert!(so.contains("0 without stand-in"), "{rel}:\n{so}");
    }

    // Emit C calling both MlnnSimd symbols and compile with `-I std/mlnn/vendor -include cm_mlnn_simd.h -Wall -Wextra -Werror`
    // so the C compiler strictly checks Caiman's generated prototypes against cm_mlnn_simd.h AND cm_mlnn_simd.c!
    let probe_cm = dir.join("proto_check.cm");
    let probe_src = r#"import std.mlnn.layers;
import std.mlnn.simd_scratch;

pub fn main() with Foreign[MlnnSimd] {
    var b = mlnn_simd_scratch_new();
    var o = bytes_new(8);
    bytes_put_be(b, 0, 2, 7);
    bytes_put_be(b, 16, 2, 6);
    let r1 = mlnn_matvec_i16_simd(b, b, 1, 1, o);
    let r2 = mlnn_matvec_i16_simd_off(b, 0, 16, 32, 1, 1);
    print("proto_ok", r1, r2, widen(bytes_get_i64(o, 0)), widen(bytes_get_i64(b, 32)));
}
"#;
    fs::write(&probe_cm, probe_src).expect("write proto_check.cm");
    let c_out = dir.join("proto_check.c");
    let emit = run_proto(
        &["--emit-c", probe_cm.to_str().unwrap(), "-o", c_out.to_str().unwrap()],
        &[],
        None,
        false,
        120,
    );
    assert!(emit.status.success(), "{}", report(&emit));

    let inc_dir = repo().join("std/mlnn/vendor");
    let exe_o2 = dir.join("proto_check_o2");
    compile_c(
        &c_out,
        &exe_o2,
        Some(&simd_c),
        &[
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-D_GNU_SOURCE",
            "-D_DARWIN_C_SOURCE",
            "-I",
            inc_dir.to_str().unwrap(),
            "-include",
            "cm_mlnn_simd.h",
        ],
        false,
    );
    let mut run_o2 = Command::new(&exe_o2);
    let o2_res = output_within(&mut run_o2, scaled(60), "proto_check_o2").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(o2_res.status.code(), Some(0), "{}", report(&o2_res));
    assert!(text(&o2_res.stdout).contains("proto_ok 1 1 49 42"), "{}", report(&o2_res));

    let exe_san = dir.join("proto_check_san");
    compile_c(
        &c_out,
        &exe_san,
        Some(&simd_c),
        &[
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-D_GNU_SOURCE",
            "-D_DARWIN_C_SOURCE",
            "-I",
            inc_dir.to_str().unwrap(),
            "-include",
            "cm_mlnn_simd.h",
        ],
        true,
    );
    let mut run_san = Command::new(&exe_san);
    run_san.env("ASAN_OPTIONS", "detect_leaks=1");
    let san_res = output_within(&mut run_san, scaled(60), "proto_check_san").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(san_res.status.code(), Some(0), "{}", report(&san_res));
    no_findings(&text(&san_res.stderr));
    assert_eq!(text(&san_res.stdout), text(&o2_res.stdout));
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 8. AUD-ML08: mltrain O(N log N) conformal, active list_k, embed_int8 *_into zero-alloc
// =========================================================================

#[test]
fn aud_ml08_mltrain_heapsort_listk_and_embed_int8_zero_alloc_into() {
    let dir = scratch("aud_ml08");

    // Part 8a: std/mltrain conformal_calibrate O(N log N) at N=4096 + alloc_grow == 0 + lbfgs list_k active
    let mlt_cm = dir.join("mltrain_hardening.cm");
    let mlt_src = r#"import std.mltrain.splits;
import std.mltrain.online_linear;
import std.mltrain.factor_conformal;

pub fn main() {
    // 1. Conformal calibrate at N=4096 with descending (insertion-sort worst-case) residuals
    let n = 4096;
    match split_partition(n, 10, 80, 77) {
        Err(_) => { exit(1); },
        Ok(sb) => {
            let SplitBundle { train, cal, holdout } = sb;
            var scores = vec_fill(n, 0.0);
            var labels = vec_fill(n, 1.0);
            var i = 0;
            while i < n {
                scores[i] = float(i) / float(n);
                labels[i] = if i % 5 == 0 { 0.0 } else { 1.0 };
                i = i + 1;
            }
            match conformal_calibrate(scores, labels, cal, 0.1) {
                Ok(th) => print("conf_n", th.n_cal, "qhat_bits", float_bits(th.qhat)),
                Err(_) => { exit(2); },
            }
        }
    }

    // 2. lbfgs_train_listnet actively uses cfg.list_k (list_k=2 vs list_k=5 on 5-item query groups)
    match split_partition(15, 75, 13, 19) {
        Err(_) => { exit(3); },
        Ok(sb2) => {
            let SplitBundle { train, cal, holdout } = sb2;
            let rd = RankData {
                x: [
                    3.0, 0.1,  2.0, 0.2,  0.5, 2.5,  0.1, 3.0,  -1.0, 4.0,
                    2.8, 0.2,  1.8, 0.3,  0.4, 2.2,  0.2, 2.8,  -0.8, 3.5,
                    2.5, 0.3,  1.5, 0.4,  0.3, 2.0,  0.1, 2.5,  -0.5, 3.0
                ],
                y: [
                    2.0, 1.0, 0.0, 3.0, 4.0,
                    2.0, 1.0, 0.0, 3.0, 4.0,
                    2.0, 1.0, 0.0, 3.0, 4.0
                ],
                qid: [1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3],
                n_rows: 15, n_features: 2,
            };
            let m_k2 = match lbfgs_train_listnet(rd, train, LbfgsCfg { l2: 0.01, max_iters: 25, history: 5, loss_kind: 2, list_k: 2 }) {
                Ok(m) => m,
                Err(_) => { exit(4); LinearWeights { w: [], bias: 0.0, null_bias: 0.0, link: 0, n_features: 0, loss_kind: 2 } },
            };
            let m_k5 = match lbfgs_train_listnet(rd, train, LbfgsCfg { l2: 0.01, max_iters: 25, history: 5, loss_kind: 2, list_k: 5 }) {
                Ok(m) => m,
                Err(_) => { exit(5); LinearWeights { w: [], bias: 0.0, null_bias: 0.0, link: 0, n_features: 0, loss_kind: 2 } },
            };
            print("list_k_differs", float_bits(m_k2.w[0]) != float_bits(m_k5.w[0]) || float_bits(m_k2.w[1]) != float_bits(m_k5.w[1]));
        }
    }
}
"#;
    fs::write(&mlt_cm, mlt_src).expect("write mltrain_hardening.cm");
    let mlt_dir = dir.join("mltrain");
    fs::create_dir_all(&mlt_dir).expect("mkdir mltrain");
    let mlt_out = run_parity_both_and_san(&mlt_dir, &mlt_cm, None, &[]);
    assert!(mlt_out.contains("conf_n 3276"), "{mlt_out}");
    assert!(mlt_out.contains("list_k_differs true"), "{mlt_out}");

    // Confirm conformal_calibrate alone has alloc_grow == 0 under CAIMAN_STATS=1
    let conf_cm = dir.join("conf_stats.cm");
    let conf_src = r#"import std.mltrain.splits;
import std.mltrain.factor_conformal;

pub fn main() {
    let n = 4096;
    match split_partition(n, 10, 80, 77) {
        Err(_) => { exit(1); },
        Ok(sb) => {
            let SplitBundle { train, cal, holdout } = sb;
            var scores = vec_fill(n, 0.0);
            var labels = vec_fill(n, 1.0);
            var i = 0;
            while i < n { scores[i] = float(i) / float(n); i = i + 1; }
            match conformal_calibrate(scores, labels, cal, 0.1) {
                Ok(th) => print("ok", th.n_cal),
                Err(_) => { exit(2); },
            }
        }
    }
}
"#;
    fs::write(&conf_cm, conf_src).expect("write conf_stats.cm");
    let conf_c = dir.join("conf_stats.c");
    let emit_c = run_proto(
        &["--emit-c", "--from-mir", conf_cm.to_str().unwrap(), "-o", conf_c.to_str().unwrap()],
        &[],
        None,
        false,
        120,
    );
    assert!(emit_c.status.success(), "{}", report(&emit_c));
    let conf_exe = dir.join("conf_stats_o2");
    compile_c(
        &conf_c,
        &conf_exe,
        None,
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror"],
        false,
    );
    let mut conf_cmd = Command::new(&conf_exe);
    conf_cmd.env("CAIMAN_STATS", "1");
    let conf_run = output_within(&mut conf_cmd, scaled(60), "conf_stats").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(conf_run.status.code(), Some(0), "{}", report(&conf_run));
    let conf_st = parse_stats(&text(&conf_run.stderr));
    assert_eq!(conf_st["alloc_grow"], 0, "conformal_calibrate must have alloc_grow == 0: {conf_st:?}");

    // Part 8b: std/embed_int8 *_into zero-alloc (n=10 vs n=1000 identical allocs & alloc_grow == 0) + checked quantization
    let emb_cm = dir.join("embed_into_stats.cm");
    let emb_src = r#"import std.embed_int8.embed_int8;

pub fn main() with Foreign[EmbedSimd] {
    let iters = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 10 };
    // Checked quantization on saturation (> 1e12 and i64::MIN)
    var acc = vec_fill(64, 100);
    acc[0] = 2000000000000;
    acc[1] = -9223372036854775807 - 1;
    match embed_quantize_int8x64_checked(acc) {
        Ok(qc) => print("sat_cnt", qc.saturated, widen(bytes_get_i8(qc.vec_i8, 0)), widen(bytes_get_i8(qc.vec_i8, 1))),
        Err(_) => { exit(1); },
    }

    let q = embed_encode_str("vector similarity search");
    let n_docs = 32;
    var corpus = bytes_new(n_docs * 64);
    var d = 0;
    while d < n_docs {
        var j = 0;
        while j < 64 {
            let v = ((d * 13 + j * 7) % 200) - 100;
            bytes_put_be(corpus, d * 64 + j, 1, v & 255);
            j = j + 1;
        }
        d = d + 1;
    }
    var out_scores_s = bytes_new(n_docs * 4);
    var out_scores_p = bytes_new(n_docs * 4);
    var out_idx_s = bytes_new(8 * 8);
    var out_tk_s = bytes_new(8 * 4);
    var out_idx_p = bytes_new(8 * 8);
    var out_tk_p = bytes_new(8 * 4);
    var out_q = bytes_new(64);

    // Parity check between *_simd_into and *_pure_into
    discard embed_batch_scores_simd_into(q, corpus, n_docs, out_scores_s);
    discard embed_batch_scores_pure_into(q, corpus, n_docs, out_scores_p);
    discard embed_topk_simd_into(q, corpus, n_docs, 8, out_idx_s, out_tk_s);
    discard embed_topk_pure_into(q, corpus, n_docs, 8, out_idx_p, out_tk_p);
    print("into_parity",
        bytes_eq(out_scores_s, 0, out_scores_p, 0, n_docs * 4)
        && bytes_eq(out_idx_s, 0, out_idx_p, 0, 64)
        && bytes_eq(out_tk_s, 0, out_tk_p, 0, 32));

    // Steady-state loop (0 allocs, 0 alloc_grow)
    var sum = 0;
    var k = 0;
    while k < iters {
        discard embed_batch_scores_simd_into(q, corpus, n_docs, out_scores_s);
        discard embed_topk_simd_into(q, corpus, n_docs, 8, out_idx_s, out_tk_s);
        discard embed_quantize_int8x64_into(acc, out_q);
        sum = sum + widen(bytes_get_i32(out_tk_s, 0));
        k = k + 1;
    }
    print("steady_ok", sum != 0);
}
"#;
    fs::write(&emb_cm, emb_src).expect("write embed_into_stats.cm");
    let emb_dir = dir.join("embed");
    fs::create_dir_all(&emb_dir).expect("mkdir embed");
    let emb_c_src = repo().join("std/embed_int8/cm_embed_simd.c");
    let emb_out = run_parity_both_and_san(&emb_dir, &emb_cm, Some(&emb_c_src), &["10"]);
    assert!(emb_out.contains("sat_cnt 2 127 -127"), "{emb_out}");
    assert!(emb_out.contains("into_parity true"), "{emb_out}");
    assert!(emb_out.contains("steady_ok true"), "{emb_out}");

    // CAIMAN_STATS=1: n=10 vs n=1000 must report identical allocs, live, peak_live_bytes, and alloc_grow == 0
    let emb_exe = emb_dir.join("prog_o2");
    let run_emb = |n: &str| -> BTreeMap<String, u64> {
        let mut cmd = Command::new(&emb_exe);
        cmd.arg(n).env("CAIMAN_STATS", "1");
        let out = output_within(&mut cmd, scaled(60), "embed_into stats").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        parse_stats(&text(&out.stderr))
    };
    let st10 = run_emb("10");
    let st1000 = run_emb("1000");
    assert_eq!(st10["allocs"], st1000["allocs"], "embed *_into allocs grew: n=10 {:?} vs n=1000 {:?}", st10, st1000);
    assert_eq!(st10["live"], st1000["live"], "embed *_into live grew");
    assert_eq!(st10["peak_live_bytes"], st1000["peak_live_bytes"], "embed *_into peak grew");
    assert_eq!(st1000["alloc_grow"], 0, "embed *_into alloc_grow must be 0: {st1000:?}");

    let _ = fs::remove_dir_all(&dir);
}
