mod common;
use std::{fs, path::Path, process::Command};

const DRIVER: &str = r#"
import std.imgprep.binarize;
import std.imgprep.dewarp;


// Sample an analytic curved strip, fit it, then compare against the original
// straight strokes. The destination center falls between rows 15 and 16.
fn recovery() {
    let d = img_dims(33, 32, 33);
    let cfg = DewarpConfig { strip_h: 32, ink_threshold: 240, valley_limit: 0.35 };
    var src = bytes_new(1056);
    var dst = bytes_new(1056);
    var ws = vec_fill(66, 0.0);
    var i = 0;
    while i < 1056 {
        let u = float(i % 33 - 16);
        let dist = abs(float(i / 33) - 12.0 - u * u / 32.0);
        let ink = if dist < 6.0 && (i % 33) % 4 != 0 { (6.0 - dist) * 36.0 } else { 0.0 };
        bytes_put_be(src, i, 1, to_int(round(240.0 - ink)));
        i = i + 1;
    }
    let b = match img_estimate_strip_baseline(src, d, cfg, ws) { Ok(f) => f, Err(_) => { return {}; }, };
    discard img_dewarp_strip_bilinear(src, d, b, cfg, dst);
    i = 0;
    while i < 1056 { print(widen(bytes_get(dst, i))); i = i + 1; }
}

pub fn main() {
    let n = match parse_int(arg(0)) { Ok(k) => k, Err(_) => 1, };
    recovery();
    let dims = img_dims(13, 9, 15);
    let cfg = DewarpConfig { strip_h: 7, ink_threshold: 200, valley_limit: 0.3 };
    let line = StripBaseline { y0: 4.0, a1: 0.0, a2: 1.0 / 18.0 };
    var src = bytes_new(135);
    var i = 0;
    while i < 117 {
        let x = i % 13;
        let u = float(x - 6);
        let f = 3.0 - abs(float(i / 13 - 4) - u * u / 18.0);
        let ink = if f > 0.0 { f } else { 0.0 };
        let contrast = if x % 4 == 0 { 0.7 } else { 1.0 };
        bytes_put_be(src, (i / 13) * 15 + x, 1, to_int(round(245.0 - 42.0 * ink * contrast)));
        i = i + 1;
    }
    var dst = bytes_new(70);
    var ws = vec_fill(26, 0.0);
    i = 0;
    while i < n {
        discard img_estimate_strip_baseline(src, dims, cfg, ws);
        discard img_detect_merged_rows(src, dims, cfg, ws);
        match img_dewarp_strip_bilinear(src, dims, line, cfg, dst) {
            Ok(d) => { if d.w != 10 || d.h != 7 || d.stride != 10 { return {}; } },
            Err(_) => { return {}; },
        }
        i = i + 1;
    }
    i = 0;
    while i < 70 {
        let p = img_strip_source_point(dims, img_dims(10, 7, 10), line, i % 10, i / 10);
        print(float_bits(p.x));
        print(float_bits(p.y));
        print(widen(bytes_get(dst, i)));
        i = i + 1;
    }
}
"#;

#[test]
fn analytical_grid_opencv_pixels_and_allocations() {
    // cv2.remap(src, x.astype('f'), y.astype('f'), cv2.INTER_LINEAR,
    //           borderMode=cv2.BORDER_REPLICATE), OpenCV 5.1.
    let golden = [
        245, 244, 245, 245, 245, 245, 245, 245, 244, 245, 231, 224, 227, 230, 227, 227, 230, 227,
        224, 231, 191, 173, 173, 194, 173, 173, 194, 173, 173, 191, 157, 134, 139, 165, 121, 121,
        165, 139, 134, 157, 192, 173, 173, 194, 173, 173, 194, 173, 173, 192, 218, 225, 224, 232,
        227, 227, 232, 224, 225, 218, 218, 236, 245, 245, 245, 245, 245, 245, 236, 218,
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dir = common::private_dir(&root.join("scratch"), "strip");
    let src = dir.join("driver.cm");
    fs::write(&src, DRIVER).unwrap();
    let run = |native: bool, n: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_caiman-proto"));
        if native {
            cmd.args(["--run-c", "--from-mir"])
                .env("CAIMAN_STATS", "1")
                .env(
                    "CAIMAN_CFLAGS",
                    "-O2 -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined,address",
                )
                .env("ASAN_OPTIONS", "detect_leaks=1");
            if cfg!(target_os = "macos") {
                cmd.env(
                    "PATH",
                    format!(
                        "{}:{}",
                        root.join("tools/macos/bin").display(),
                        std::env::var("PATH").unwrap()
                    ),
                );
            }
        }
        cmd.current_dir(root).arg(&src).arg(n);
        let out = common::output_within(&mut cmd, common::scaled(180), "strip").unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && common::sanitizer_setup_error(&err).is_none(),
            "{err}"
        );
        let mut allocs = None;
        if native {
            for line in err.lines() {
                if line.starts_with("stats: ") {
                    assert!(
                        line.contains(" alloc_grow=0 ") || line.ends_with(" alloc_grow=0"),
                        "{line}"
                    );
                    for field in line.split_whitespace() {
                        if field.starts_with("allocs=") {
                            allocs = Some(field.to_owned());
                        }
                    }
                }
            }
            assert!(allocs.is_some(), "missing stats");
        }
        (String::from_utf8(out.stdout).unwrap(), allocs)
    };
    let (out, _) = run(false, "1");
    let once = run(true, "1");
    assert_eq!(out, once.0);
    assert_eq!(once, run(true, "25"));
    let mut it = out.split_whitespace();
    let mut number = || it.next().unwrap().parse::<i64>().unwrap();
    let mut error = 0.0;
    for i in 0..1056 {
        let dist = ((i / 33) as f64 - 15.5).abs();
        let ink = if i % 33 % 4 == 0 || dist >= 6.0 {
            0.0
        } else {
            (6.0 - dist) * 36.0
        };
        error += (number() as f64 - (240.0 - ink)).powi(2);
    }
    let psnr = 10.0 * (255.0_f64.powi(2) * 1056.0 / error).log10();
    assert!(psnr >= 36.0, "recovery PSNR {psnr}");
    let mut sq = 0.0;
    for i in 0..golden.len() {
        let px = golden[i];
        let x = (i % 10) as f64 * 1.3 + 0.15;
        let y = ((i / 10) as f64 + 0.5) * 9.0 / 7.0 - 0.5 + (x - 6.0).powi(2) / 18.0;
        for expected in [x, y] {
            assert!((f64::from_bits(number() as u64) - expected).abs() <= 1e-12);
        }
        let diff = (number() - px) as f64;
        assert!(diff.abs() <= 1.0, "pixel {i} error {diff}");
        sq += diff * diff;
    }
    assert!(it.next().is_none());
    assert!(10.0 * (255.0_f64.powi(2) * 70.0 / sq).log10() >= 36.0);
}
