//! Package tests for `std/imgprep/` (`B-2383`):
//! - Runs `caiman-proto test --engine both --sanitize` on `std/imgprep/*.cm`
//! - Runs `caiman-proto bench` on `std/imgprep/*.cm`
//! - Verifies package lint limits (`max_fn_lines=60`, `max_nesting=4`, `max_params=6`, `max_file_lines=500`)
//! - Verifies bit-identical outputs between interpreter and `--emit-c --from-mir` C under ASan/UBSan/LSan
//! - Verifies 0 steady-state heap allocations via `CAIMAN_STATS=1` and `--stats-json`

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn path_with_macos_cc() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    let mac_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && mac_bin.join("cc").exists() {
        format!("{}:{}", mac_bin.display(), base)
    } else {
        base
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "status {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_no_san_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`:\n{}", report(out));
    }
    assert!(
        !err.contains("detect_leaks is not supported"),
        "{label}: LeakSanitizer not active (missing tools/macos/bin on PATH?):\n{}",
        report(out)
    );
}

fn run_proto(args: &[&str], cwd: &Path, extra_env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", path_with_macos_cc())
        .env("ASAN_OPTIONS", "detect_leaks=1");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn imgprep_unit_tests_both_engines_and_sanitized() {
    let root = repo();
    for file in [
        "std/imgprep/prep_math.cm",
        "std/imgprep/binarize.cm",
        "std/imgprep/phash.cm",
    ] {
        let out = run_proto(
            &["test", "--engine", "both", "--sanitize", file],
            &root,
            &[("CAIMAN_LINT", "deny")],
            300,
        );
        assert_eq!(out.status.code(), Some(0), "{file}:\n{}", report(&out));
        assert_no_san_findings(&out, file);
        let stdout = text(&out.stdout);
        assert!(stdout.contains("0 failed;"), "{file}:\n{}", report(&out));
        assert!(stdout.contains("0 engine diffs;"), "{file}:\n{}", report(&out));
    }
}

#[test]
fn imgprep_bench_rows_check_and_run() {
    let root = repo();
    for file in ["std/imgprep/binarize.cm", "std/imgprep/phash.cm"] {
        let chk = run_proto(&["bench", file, "--check-only"], &root, &[], 120);
        assert_eq!(chk.status.code(), Some(0), "bench --check-only {file}:\n{}", report(&chk));
    }
    let run_b = run_proto(
        &[
            "bench",
            "std/imgprep/binarize.cm",
            "_bench_clahe_loop",
            "--source",
            "wall",
            "--rounds",
            "1",
            "--pilot-ms",
            "10",
        ],
        &root,
        &[],
        180,
    );
    assert_eq!(run_b.status.code(), Some(0), "bench binarize:\n{}", report(&run_b));
    let run_p = run_proto(
        &[
            "bench",
            "std/imgprep/phash.cm",
            "--source",
            "wall",
            "--rounds",
            "1",
            "--pilot-ms",
            "10",
        ],
        &root,
        &[],
        180,
    );
    assert_eq!(run_p.status.code(), Some(0), "bench phash:\n{}", report(&run_p));
}

#[test]
fn imgprep_lint_limits_hold_under_deny() {
    let root = repo();
    let out = run_proto(
        &[
            "--lint-report",
            "std/imgprep/prep_math.cm",
            "std/imgprep/binarize.cm",
            "std/imgprep/phash.cm",
        ],
        &root,
        &[("CAIMAN_LINT", "deny")],
        120,
    );
    assert_eq!(out.status.code(), Some(0), "lint-report:\n{}", report(&out));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("package imgprep:"), "{}", stdout);
    for rule in [
        "too_long",
        "too_deep",
        "too_many_params",
        "too_complex",
        "file_too_long",
    ] {
        let line = stdout
            .lines()
            .find(|l| l.trim_start().starts_with(rule))
            .unwrap_or_else(|| panic!("missing lint line for {rule}:\n{stdout}"));
        assert!(line.contains("0 over the limit"), "{line}");
    }
}

const E2E_DRIVER: &str = r#"import std.imgprep.prep_math;
import std.imgprep.binarize;
import std.imgprep.phash;

fn mk_solid(w: Int, h: Int, stride: Int, val: Int): Bytes {
    var b = bytes_new(h * stride);
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            bytes_put_be(b, y * stride + x, 1, val);
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

fn mk_low_contrast(w: Int, h: Int, stride: Int): Bytes {
    var b = bytes_new(h * stride);
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            let v = 95 + ((x * 3 + y * 5) % 24);
            bytes_put_be(b, y * stride + x, 1, v);
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

fn mk_bimodal_uneven(w: Int, h: Int, stride: Int): Bytes {
    var b = bytes_new(h * stride);
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            let bg = 90 + (x * 110) / w + ((x + y) % 5);
            let fg = y >= h / 3 && y < (2 * h) / 3 && x >= w / 4 && x < (3 * w) / 4;
            let v = if fg { bg - 65 } else { bg };
            bytes_put_be(b, y * stride + x, 1, v);
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

fn mk_skewed_bars(w: Int, h: Int, angle_deg: Float): Bytes {
    var b = mk_solid(w, h, w, 250);
    let rad = angle_deg * 3.141592653589793 / 180.0;
    let c = prep_cos(rad);
    let s = prep_sin(rad);
    let cx = float(w - 1) * 0.5;
    let cy = float(h - 1) * 0.5;
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            let yp = (float(y) - cy) * c - (float(x) - cx) * s + cy;
            if to_int(floor(yp / 7.0)) % 2 == 0 {
                bytes_put_be(b, y * w + x, 1, 15);
            }
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

fn row_var(b: borrow Bytes, w: Int, h: Int): Float {
    var sum_sq = 0.0;
    var total = 0;
    var y = 0;
    while y < h {
        var rs = 0;
        var x = 0;
        while x < w {
            rs = rs + widen(bytes_get(b, y * w + x));
            x = x + 1;
        }
        sum_sq = sum_sq + (float(rs) * float(rs)) / float(w);
        total = total + rs;
        y = y + 1;
    }
    let gt = float(total);
    sum_sq - (gt * gt) / float(w * h)
}

fn mk_tex2d(w: Int, h: Int, stride: Int, shift: Int): Bytes {
    var b = bytes_new(h * stride);
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            let fx = float(x);
            let fy = float(y);
            let wave = prep_sin(fx * 0.12 + fy * 0.08) * 42.0 + prep_cos(fx * 0.07 - fy * 0.13) * 33.0;
            let box = if x >= 8 && x <= w / 2 && y >= 10 && y <= (2 * h) / 3 { 28.0 } else { 0.0 };
            let noise = if ((x * 7 + y * 5) % 13) == 0 { float(shift) * 0.2 } else { 0.0 };
            let v = prep_clamp_byte(to_int(round(122.0 + wave + box + float(shift) + noise)));
            bytes_put_be(b, y * stride + x, 1, v);
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

fn mk_diag(w: Int, h: Int, stride: Int): Bytes {
    var b = bytes_new(h * stride);
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            let v = if (((x + y) / 5) % 2) == 0 { 235 } else { 20 };
            bytes_put_be(b, y * stride + x, 1, v);
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

fn err_tag(e: ImgPrepError): Str {
    match e {
        ImgPrepError::InvalidDims => "InvalidDims",
        ImgPrepError::InvalidStride => "InvalidStride",
        ImgPrepError::BufferTooShort => "BufferTooShort",
        ImgPrepError::InvalidParam => "InvalidParam",
        ImgPrepError::Overflow => "Overflow",
        ImgPrepError::WorkspaceTooSmall => "WorkspaceTooSmall",
    }
}

fn show_ri(r: Result[ImgPrepError, Int]): Str {
    match r {
        Ok(n) => "Ok:" + int_str(n),
        Err(e) => "Err:" + err_tag(e),
    }
}

fn show_rf(r: Result[ImgPrepError, Float]): Str {
    match r {
        Ok(v) => "Ok:" + int_str(to_int(round(v * 10.0))),
        Err(e) => "Err:" + err_tag(e),
    }
}

fn unwrap_u64(r: Result[ImgPrepError, UInt64]): UInt64 {
    match r {
        Ok(v) => v,
        Err(_) => 0,
    }
}

fn min_byte(b: borrow Bytes): Int {
    var m = 255;
    var i = 0;
    while i < bytes_len(b) {
        let v = widen(bytes_get(b, i));
        if v < m { m = v; }
        i = i + 1;
    }
    m
}

fn max_byte(b: borrow Bytes): Int {
    var m = 0;
    var i = 0;
    while i < bytes_len(b) {
        let v = widen(bytes_get(b, i));
        if v > m { m = v; }
        i = i + 1;
    }
    m
}

pub fn main() {
    var out = bytes_new(0);
    var ws_i: Vec[Int] = vec_new();
    var ws_f: Vec[Float] = vec_new();
    let tiny = bytes_new(4);
    let empty = bytes_new(0);

    // 1. Typed errors
    print("err1", show_ri(img_clahe(tiny, img_dims(0, 4, 4), img_clahe_default(), out, ws_i)));
    print("err2", show_ri(img_clahe(tiny, img_dims(4, 2, 3), img_clahe_default(), out, ws_i)));
    print("err3", show_ri(img_clahe(empty, img_dims(2, 2, 2), img_clahe_default(), out, ws_i)));
    print("err4", show_ri(img_clahe(tiny, img_dims(2, 2, 4), img_clahe_default(), out, ws_i)));
    print("err5", show_ri(img_clahe(tiny, img_dims(10000000000, 10000000000, 10000000000), img_clahe_default(), out, ws_i)));
    print("err6", show_ri(img_sauvola_binarize(tiny, img_dims(10000000, 20000000, 10000000), img_sauvola_default(), out, ws_i)));
    print("err7", show_ri(img_sauvola_binarize(tiny, img_dims(2, 2, 2), SauvolaConfig { radius: 0, k: 0.2, dyn_range: 128.0 }, out, ws_i)));
    print("err8", show_rf(img_deskew_median(tiny, img_dims(2, 2, 2), DeskewConfig { max_angle_deg: 50.0, step_deg: 1.0, strips: 1 }, out, ws_i)));

    // 2. CLAHE contrast enhancement + stride equivalence + uniform
    let lc_tight = mk_low_contrast(20, 12, 20);
    let lc_pad = mk_low_contrast(20, 12, 28);
    let clahe_cfg = ClaheConfig { tiles_x: 2, tiles_y: 2, clip_limit: 20.0 };
    var out_tight = bytes_new(240);
    var out_pad = bytes_new(240);
    print("clahe_tight", show_ri(img_clahe(lc_tight, img_dims(20, 12, 20), clahe_cfg, out_tight, ws_i)));
    print("clahe_pad", show_ri(img_clahe(lc_pad, img_dims(20, 12, 28), clahe_cfg, out_pad, ws_i)));
    print("clahe_eq", out_tight == out_pad);
    print("clahe_span", max_byte(out_tight) - min_byte(out_tight) > 180);
    print("clahe_sample", widen(bytes_get(out_tight, 0)), widen(bytes_get(out_tight, 127)), widen(bytes_get(out_tight, 239)));

    let uni = mk_solid(16, 16, 16, 128);
    var out_u = bytes_new(256);
    discard img_clahe(uni, img_dims(16, 16, 16), img_clahe_default(), out_u, ws_i);
    print("clahe_uni", min_byte(out_u) == max_byte(out_u), widen(bytes_get(out_u, 0)));

    // 3. Sauvola adaptive binarization + stride equivalence
    let bm_tight = mk_bimodal_uneven(24, 18, 24);
    let bm_pad = mk_bimodal_uneven(24, 18, 32);
    let sv_cfg = SauvolaConfig { radius: 4, k: 0.2, dyn_range: 128.0 };
    var sv_out_t = bytes_new(24 * 18);
    var sv_out_p = bytes_new(24 * 18);
    print("sv_tight", show_ri(img_sauvola_binarize(bm_tight, img_dims(24, 18, 24), sv_cfg, sv_out_t, ws_i)));
    print("sv_pad", show_ri(img_sauvola_binarize(bm_pad, img_dims(24, 18, 32), sv_cfg, sv_out_p, ws_i)));
    print("sv_eq", sv_out_t == sv_out_p);
    print("sv_fg_bg", widen(bytes_get(sv_out_t, 9 * 24 + 12)), widen(bytes_get(sv_out_t, 1 * 24 + 1)), widen(bytes_get(sv_out_t, 1 * 24 + 22)));

    // 4. Deskew synthetic +8 deg and -6 deg patterns and uniform 0 deg
    let sk_pos = mk_skewed_bars(48, 48, 8.0);
    let sk_neg = mk_skewed_bars(48, 48, -6.0);
    let sk_uni = mk_solid(32, 32, 32, 128);
    var dk_out = bytes_new(48 * 48);
    let dk_cfg = DeskewConfig { max_angle_deg: 15.0, step_deg: 1.0, strips: 3 };
    let v_before_pos = row_var(sk_pos, 48, 48);
    let r_pos = img_deskew_median(sk_pos, img_dims(48, 48, 48), dk_cfg, dk_out, ws_i);
    let v_after_pos = row_var(dk_out, 48, 48);
    print("dk_pos", show_rf(r_pos), v_after_pos > v_before_pos);
    let v_before_neg = row_var(sk_neg, 48, 48);
    let r_neg = img_deskew_median(sk_neg, img_dims(48, 48, 48), dk_cfg, dk_out, ws_i);
    let v_after_neg = row_var(dk_out, 48, 48);
    print("dk_neg", show_rf(r_neg), v_after_neg > v_before_neg);
    var dk_u_out = bytes_new(32 * 32);
    print("dk_uni", show_rf(img_deskew_median(sk_uni, img_dims(32, 32, 32), dk_cfg, dk_u_out, ws_i)));

    // 5. pHash64: identical, duplicate, distinct, small bilinear path, stride equivalence
    let t1 = mk_tex2d(48, 48, 48, 0);
    let t1_pad = mk_tex2d(48, 48, 56, 0);
    let t2 = mk_tex2d(48, 48, 48, 12);
    let d1 = mk_diag(48, 48, 48);
    let h1 = unwrap_u64(img_phash64_dct(t1, img_dims(48, 48, 48), ws_f));
    let h1p = unwrap_u64(img_phash64_dct(t1_pad, img_dims(48, 48, 56), ws_f));
    let h2 = unwrap_u64(img_phash64_dct(t2, img_dims(48, 48, 48), ws_f));
    let hd = unwrap_u64(img_phash64_dct(d1, img_dims(48, 48, 48), ws_f));
    print("ph_eq", h1 == h1p, img_hamming64(h1, h1));
    print("ph_dup", img_hamming64(h1, h2) <= 5, img_is_duplicate(h1, h2, 5));
    print("ph_dist", img_hamming64(h1, hd) > 5, img_is_duplicate(h1, hd, 5));
    print("ph_vals", h1, h2, hd);
    let sm = mk_tex2d(12, 10, 12, 0);
    let h_sm = unwrap_u64(img_phash64_dct(sm, img_dims(12, 10, 12), ws_f));
    print("ph_small", img_hamming64(h_sm, h_sm) == 0, h_sm);
}
"#;

#[test]
fn imgprep_mir_c_and_interp_agree_bit_for_bit_under_sanitizers() {
    let root = repo();
    let scratch = private_dir(&root.join("scratch/imgprep_pkg"), "e2e_mir");
    let src = scratch.join("driver.cm");
    let c_path = scratch.join("driver.c");
    let bin_path = scratch.join("driver");
    fs::write(&src, E2E_DRIVER).expect("write driver.cm");

    let interp_out = run_proto(&[src.to_str().unwrap()], &root, &[], 180);
    assert_eq!(interp_out.status.code(), Some(0), "interp failed:\n{}", report(&interp_out));

    let emit_out = run_proto(
        &[
            "--emit-c",
            "--from-mir",
            src.to_str().unwrap(),
            "-o",
            c_path.to_str().unwrap(),
        ],
        &root,
        &[],
        120,
    );
    assert_eq!(emit_out.status.code(), Some(0), "emit-c --from-mir failed:\n{}", report(&emit_out));

    let mut cc_cmd = Command::new("cc");
    cc_cmd
        .args([
            "-O0",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-Wall",
            "-Werror",
            "-o",
        ])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm")
        .env("PATH", path_with_macos_cc());
    let cc_out = output_within(&mut cc_cmd, scaled(120), "cc driver.c").expect("run cc");
    assert_eq!(cc_out.status.code(), Some(0), "cc failed:\n{}", report(&cc_out));

    let mut run_cmd = Command::new(&bin_path);
    run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let c_out = output_within(&mut run_cmd, scaled(120), "run driver").expect("run driver");
    assert_eq!(c_out.status.code(), Some(0), "c binary failed:\n{}", report(&c_out));
    assert_no_san_findings(&c_out, "e2e_mir");

    let i_stdout = text(&interp_out.stdout);
    let c_stdout = text(&c_out.stdout);
    assert_eq!(i_stdout, c_stdout, "interp and --from-mir C differ!\ninterp:\n{i_stdout}\nC:\n{c_stdout}");
    assert!(c_stdout.contains("clahe_eq true"), "{c_stdout}");
    assert!(c_stdout.contains("clahe_span true"), "{c_stdout}");
    assert!(c_stdout.contains("sv_eq true"), "{c_stdout}");
    assert!(c_stdout.contains("sv_fg_bg 0 255 255"), "{c_stdout}");
    assert!(c_stdout.contains("dk_pos Ok:80 true"), "{c_stdout}");
    assert!(c_stdout.contains("dk_neg Ok:-60 true"), "{c_stdout}");
    assert!(c_stdout.contains("dk_uni Ok:0"), "{c_stdout}");
    assert!(c_stdout.contains("ph_eq true 0"), "{c_stdout}");
    assert!(c_stdout.contains("ph_dup true true"), "{c_stdout}");
    assert!(c_stdout.contains("ph_dist true false"), "{c_stdout}");
}

const ALLOC_DRIVER: &str = r#"import std.imgprep.binarize;
import std.imgprep.phash;

fn mk_img(w: Int, h: Int): Bytes {
    var b = bytes_new(w * h);
    var y = 0;
    while y < h {
        var x = 0;
        while x < w {
            let v = 80 + ((x * 5 + y * 3) % 100);
            bytes_put_be(b, y * w + x, 1, v);
            x = x + 1;
        }
        y = y + 1;
    }
    b
}

pub fn main() {
    let iters = match parse_int(arg(0)) {
        Ok(n) => n,
        Err(_) => 1,
    };
    let src = mk_img(24, 24);
    let dims = img_dims(24, 24, 24);
    let clahe_cfg = img_clahe_default();
    let sv_cfg = img_sauvola_default();
    let dk_cfg = DeskewConfig { max_angle_deg: 10.0, step_deg: 2.0, strips: 2 };

    // Pre-sized workspaces (init phase)
    var out = bytes_new(24 * 24);
    var ws_clahe = vec_fill(4 * 4 * 256, 0);
    var ws_sv = vec_fill(2 * 25 * 25, 0);
    var ws_dk = vec_fill(2 * (24 + 24 + 4) + 2, 0);
    var ws_ph = vec_fill(1664, 0.0);

    // Warm up once, then run steady-state iterations
    discard img_clahe(src, dims, clahe_cfg, out, ws_clahe);
    discard img_sauvola_binarize(src, dims, sv_cfg, out, ws_sv);
    discard img_deskew_median(src, dims, dk_cfg, out, ws_dk);
    discard img_phash64_dct(src, dims, ws_ph);

    var acc: UInt64 = 0;
    var i = 0;
    while i < iters {
        discard img_clahe(src, dims, clahe_cfg, out, ws_clahe);
        discard img_sauvola_binarize(src, dims, sv_cfg, out, ws_sv);
        discard img_deskew_median(src, dims, dk_cfg, out, ws_dk);
        match img_phash64_dct(src, dims, ws_ph) {
            Ok(h) => { acc = acc ^ h; },
            Err(_) => {},
        }
        i = i + 1;
    }
    print(iters, acc);
}
"#;

fn parse_allocs_json(path: &Path) -> u64 {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    for part in raw.trim().trim_start_matches('{').trim_end_matches('}').split(',') {
        if let Some((k, v)) = part.split_once(':') {
            if k.trim() == "\"allocs\"" {
                return v.trim().parse::<u64>().unwrap_or_else(|e| panic!("bad allocs {v}: {e}"));
            }
        }
    }
    panic!("missing allocs in {raw}");
}

fn parse_allocs_stderr(stderr: &str) -> u64 {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line in:\n{stderr}"));
    for kv in line["stats: ".len()..].split(' ') {
        if let Some(("allocs", v)) = kv.split_once('=') {
            return v.parse::<u64>().unwrap_or_else(|e| panic!("bad allocs {v}: {e}"));
        }
    }
    panic!("missing allocs= in {line}");
}

#[test]
fn imgprep_zero_steady_state_allocations_stats_json() {
    let root = repo();
    let scratch = private_dir(&root.join("scratch/imgprep_pkg"), "allocs");
    let src = scratch.join("alloc_driver.cm");
    let json1 = scratch.join("stats_1.json");
    let json25 = scratch.join("stats_25.json");
    fs::write(&src, ALLOC_DRIVER).expect("write alloc_driver.cm");

    let o1 = run_proto(
        &[
            "--run-c",
            "--from-mir",
            "--stats-json",
            json1.to_str().unwrap(),
            src.to_str().unwrap(),
            "1",
        ],
        &root,
        &[("CAIMAN_TRACE", "off"), ("CAIMAN_STATS", "1")],
        180,
    );
    assert_eq!(o1.status.code(), Some(0), "run-c iters=1 failed:\n{}", report(&o1));

    let o25 = run_proto(
        &[
            "--run-c",
            "--from-mir",
            "--stats-json",
            json25.to_str().unwrap(),
            src.to_str().unwrap(),
            "25",
        ],
        &root,
        &[("CAIMAN_TRACE", "off"), ("CAIMAN_STATS", "1")],
        180,
    );
    assert_eq!(o25.status.code(), Some(0), "run-c iters=25 failed:\n{}", report(&o25));

    let a1_json = parse_allocs_json(&json1);
    let a25_json = parse_allocs_json(&json25);
    let a1_line = parse_allocs_stderr(&text(&o1.stderr));
    let a25_line = parse_allocs_stderr(&text(&o25.stderr));
    assert_eq!(a1_json, a1_line);
    assert_eq!(a25_json, a25_line);
    assert_eq!(
        a25_json, a1_json,
        "steady-state iterations allocated! allocs(1)={a1_json}, allocs(25)={a25_json}"
    );
}
