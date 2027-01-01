mod common;
use std::{fs, path::Path, process::Command};

fn run(driver: &str, arg: &str, native: bool) -> (String, Vec<String>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dir = common::private_dir(&root.join("scratch"), "ocr_oracle");
    let src = dir.join(format!("{}.cm", std::thread::current().name().unwrap()));
    fs::write(&src, driver).unwrap();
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
    cmd.current_dir(root).arg(&src).arg(arg);
    let out = common::output_within(&mut cmd, common::scaled(300), "OCR oracle").unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && common::sanitizer_setup_error(&err).is_none(),
        "{err}"
    );
    let mut stats = vec![];
    if native {
        for line in err.lines() {
            if line.starts_with("stats: ") {
                for field in line.split_whitespace() {
                    if field.starts_with("allocs=") || field.starts_with("alloc_grow=") {
                        stats.push(field.to_owned());
                    }
                }
            }
        }
        assert_eq!(stats.len(), 2);
    }
    (String::from_utf8(out.stdout).unwrap(), stats)
}

fn bits(s: &str) -> f64 {
    f64::from_bits(s.parse::<i64>().unwrap() as u64)
}

fn tensor(s: &str) -> Vec<f64> {
    let mut values = Vec::new();
    for field in s.split_whitespace() {
        values.push(bits(field));
    }
    values
}

const MODEL: &str = r#"
import std.ocr_ctc.conv2d_ctc;
fn dump(v: borrow Vec[Float]) {
    var i = 0;
    while i < vec_len(v) { print(float_bits(v[i])); i = i + 1; }
}
fn objective(s: OcrShape, p: borrow Vec[Float], x: borrow Vec[Float], a: var OcrTape, slab: var Bytes): Float with Foreign[OcrSimd] {
    let target: Vec[Int] = [1, 1];
    var grad: Vec[Float] = [];
    discard ocr_ctc_forward(s, p, x, a, slab);
    match ocr_ctc_loss_and_grad(a.logits, 3, 0, target, grad) { Ok(v) => v, Err(_) => 0.0 / 0.0, }
}
pub fn main() with Foreign[OcrSimd] {
    let x: Vec[Float] = INPUT;
    var p: Vec[Float] = PARAMS;
    let s = OcrShape { w: 8, h: 4, filters: 2, classes: 3 };
    var slab = ocr_ctc_scratch(s);
    var a = match ocr_ctc_tape(s) { Ok(t) => t, Err(_) => { return {}; }, };
    let n = match parse_int(arg(0)) { Ok(k) => k, Err(_) => 1, };
    var i = 0;
    while i < n || i == 0 {
        discard ocr_ctc_forward(s, p, x, a, slab);
        i = i + 1;
    }
    dump(a.conv); dump(a.relu); dump(a.pool); dump(a.col); dump(a.seq); dump(a.logits);
    if n > 0 { return {}; }
    let target: Vec[Int] = [1, 1];
    var dz: Vec[Float] = [];
    let loss = match ocr_ctc_loss_and_grad(a.logits, 3, 0, target, dz) { Ok(v) => v, Err(_) => { return {}; }, };
    print(float_bits(loss));
    dump(dz);
    discard ocr_ctc_backward(s, p, x, dz, a);
    dump(a.dc); dump(a.dx); dump(a.dp);
    if n < 0 { i = 0;
        while i < vec_len(p) {
            let old = p[i];
            p[i] = old + 1e-5;
            let hi = objective(s, p, x, a, slab);
            p[i] = old - 1e-5;
            let lo = objective(s, p, x, a, slab);
            p[i] = old;
            print(float_bits((hi - lo) / 2e-5));
            i = i + 1;
        }
    }
}
"#;

fn compare(actual: &[f64], expected: &[f64], tol: f64) {
    assert_eq!(actual.len(), expected.len());
    for i in 0..actual.len() {
        let (x, y) = (actual[i], expected[i]);
        assert!((x - y).abs() <= tol, "element {i}: {x} vs {y}");
    }
}

fn gradient(x: f64, y: f64) {
    let scale = if x.abs() > y.abs() { x.abs() } else { y.abs() };
    assert!(x.is_finite() && y.is_finite());
    if scale < 1e-9 {
        assert!((x - y).abs() < 1e-9);
    } else {
        assert!((x - y).abs() / scale < 1e-5, "{x} vs {y}");
    }
}

#[test]
fn torch_layers_backward_and_finite_differences() {
    let src = MODEL
        .replace("INPUT", &format!("{X:?}"))
        .replace("PARAMS", &format!("{P:?}"));
    let reference = run(&src, "0", false).0;
    let actual = run(&src, "-1", true).0;
    let suffix = actual
        .strip_prefix(&reference)
        .expect("interpreter/native mismatch");
    let values: Vec<_> = tensor(&reference);
    compare(
        &values,
        &[CONV, RELU, POOL, COL, SEQ, LOGITS, LOSS, DZ, DC, DX, DP].concat(),
        1e-11,
    );
    assert_eq!(X, X32);
    assert_eq!(P, P32);
    let mut f32_values = Vec::new();
    for &x in &values {
        f32_values.push(x as f32 as f64);
    }
    compare(
        &f32_values,
        &[
            CONV32, RELU32, POOL32, COL32, SEQ32, LOGITS32, LOSS32, DZ32, DC32, DX32, DP32,
        ]
        .concat(),
        1e-6,
    );
    let numeric: Vec<_> = tensor(suffix);
    assert_eq!(numeric.len(), P.len());
    for i in 0..P.len() {
        gradient(numeric[i], values[values.len() - P.len() + i]);
    }
}

#[test]
fn inference_workspace_is_stable() {
    let src = MODEL
        .replace("INPUT", &format!("{X:?}"))
        .replace("PARAMS", &format!("{P:?}"));
    let once = run(&src, "1", true);
    assert!(once.1.contains(&"alloc_grow=0".to_owned()), "{:?}", once.1);
    assert_eq!(once, run(&src, "50", true));
}

// PyTorch 2.16 CPU, nn.Conv2d(1,2,3,padding=1), ReLU, MaxPool2d(2),
// mean over height, grouped conv1d(padding=1), linear, log_softmax.
// CTCLoss(blank=0, unreduced single example, zero_infinity=True) with target [1,1].
// The two exports use identical exactly representable inputs in float64/float32.
const X: &[f64] = &[
    -0.25, 0.28125, -0.53125, 0.0, 0.53125, -0.28125, 0.25, -0.5625, -0.03125, 0.5, -0.3125,
    0.21875, -0.59375, -0.0625, 0.46875, -0.34375, 0.1875, -0.625, -0.09375, 0.4375, -0.375,
    0.15625, -0.65625, -0.125, 0.40625, -0.40625, 0.125, 0.65625, -0.15625, 0.375, -0.4375,
    0.09375,
];
const P: &[f64] = &[
    -0.03125, 0.375, 0.0625, -0.25, 0.15625, -0.15625, 0.25, -0.0625, 0.34375, 0.03125, -0.28125,
    0.125, -0.1875, 0.21875, -0.09375, 0.3125, 0.0, 0.40625, 0.09375, -0.21875, 0.1875, -0.125,
    0.28125, -0.03125, 0.375, 0.0625, -0.25, 0.15625, -0.15625, 0.25, -0.0625, 0.34375, 0.03125,
    -0.28125, 0.125, -0.1875, 0.21875,
];
const CONV: &[f64] = &[
    0.1845703125,
    0.13671875,
    0.16015625,
    -0.15234375,
    0.291015625,
    -0.10546875,
    0.1279296875,
    0.08203125,
    -0.2919921875,
    0.3623046875,
    -0.322265625,
    0.1689453125,
    0.32421875,
    -0.2763671875,
    0.3408203125,
    -0.4521484375,
    0.0751953125,
    0.302734375,
    0.1640625,
    0.2353515625,
    -0.029296875,
    0.1259765625,
    0.28125,
    -0.0205078125,
    0.251953125,
    -0.3369140625,
    0.1240234375,
    0.3330078125,
    -0.2978515625,
    0.2890625,
    -0.341796875,
    0.19140625,
    -0.0966796875,
    -0.197265625,
    -0.142578125,
    -0.5078125,
    -0.033203125,
    -0.3984375,
    -0.2177734375,
    -0.2421875,
    -0.4208984375,
    -0.20703125,
    -0.2607421875,
    -0.1884765625,
    -0.3681640625,
    -0.421875,
    -0.2236328125,
    -0.4208984375,
    -0.212890625,
    -0.384765625,
    0.107421875,
    -0.240234375,
    0.1259765625,
    -0.2216796875,
    -0.4013671875,
    -0.1484375,
    -0.22265625,
    -0.2255859375,
    -0.115234375,
    -0.2568359375,
    -0.2724609375,
    -0.2041015625,
    -0.2197265625,
    -0.1015625,
];
const RELU: &[f64] = &[
    0.1845703125,
    0.13671875,
    0.16015625,
    0.0,
    0.291015625,
    0.0,
    0.1279296875,
    0.08203125,
    0.0,
    0.3623046875,
    0.0,
    0.1689453125,
    0.32421875,
    0.0,
    0.3408203125,
    0.0,
    0.0751953125,
    0.302734375,
    0.1640625,
    0.2353515625,
    0.0,
    0.1259765625,
    0.28125,
    0.0,
    0.251953125,
    0.0,
    0.1240234375,
    0.3330078125,
    0.0,
    0.2890625,
    0.0,
    0.19140625,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.107421875,
    0.0,
    0.1259765625,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
];
const POOL: &[f64] = &[
    0.3623046875,
    0.1689453125,
    0.32421875,
    0.3408203125,
    0.302734375,
    0.3330078125,
    0.2890625,
    0.28125,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.107421875,
    0.1259765625,
    0.0,
];
const COL: &[f64] = &[
    0.33251953125,
    0.2509765625,
    0.306640625,
    0.31103515625,
    0.0,
    0.0537109375,
    0.06298828125,
    0.0,
];
const SEQ: &[f64] = &[
    -0.220977783203125,
    -0.132781982421875,
    -0.1537933349609375,
    -0.23138427734375,
    0.15960693359375,
    0.180328369140625,
    0.178192138671875,
    0.1542816162109375,
];
const LOGITS: &[f64] = &[
    0.19942951202392578,
    -0.11882400512695312,
    0.16695499420166016,
    0.19082927703857422,
    -0.11721324920654297,
    0.16388320922851562,
    0.19357824325561523,
    -0.11663436889648438,
    0.16382741928100586,
    0.1997241973876953,
    -0.12000417709350586,
    0.16812753677368164,
];
const LOSS: &[f64] = &[3.1106788069798283];
const DZ: &[f64] = &[
    0.14589018534621545,
    -0.5050293130511281,
    0.3591391277049127,
    -0.24191689818339948,
    -0.1175021202980743,
    0.3594190184814738,
    -0.24183847058501148,
    -0.1171464134607229,
    0.35898488404573436,
    0.14607716863929393,
    -0.5055612972469719,
    0.3594841286076779,
];
const DC: &[f64] = &[
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.004035673433429372,
    0.0,
    0.0045686088022752775,
    0.006282966198151143,
    0.0,
    0.006670579616899185,
    0.0,
    0.0,
    0.004035673433429372,
    0.0,
    0.0,
    0.0,
    0.0,
    0.006670579616899185,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0045686088022752775,
    0.0,
    0.006282966198151143,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    -0.04215736330667259,
    0.0,
    -0.04040406860449363,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
];
const DX: &[f64] = &[
    -0.00012611479479466788,
    0.0015133775375360146,
    0.00010946056451823335,
    0.0015168856071610059,
    0.0026416503744488835,
    0.00018422977435634692,
    0.0025014673563371944,
    0.00041691122605619905,
    -0.001135033153152011,
    0.0008265339081758355,
    0.010336261845048843,
    -0.007389193981406774,
    0.011631512638119438,
    -0.007908322561275716,
    0.003543745421477692,
    -0.0006253668390842986,
    0.0,
    0.008282850004385117,
    -0.007465851279068907,
    0.01452644747359192,
    -0.0075714207623853195,
    0.008303763386592411,
    0.001018052226468745,
    0.001250733678168597,
    0.001008918358357343,
    -0.01342640562292452,
    0.00024511054217252735,
    -0.029038855156884487,
    -0.002284586674893298,
    -0.013764794497889624,
    -0.0013986246945173152,
    0.0022930117433090946,
];
const DP: &[f64] = &[
    -0.008639537722189831,
    0.014265654581737331,
    -0.014626747922682103,
    0.0007920120500154698,
    0.0008679409887980367,
    -0.011334266228534205,
    0.0082604171590542,
    -0.011815080657518769,
    -0.0008138556506255444,
    -0.02991707166056928,
    0.03716409176725328,
    -0.006696668935553778,
    0.008671572052204406,
    0.019103778536685666,
    -0.02475698216612139,
    -0.009388741178363203,
    0.0010434653061180555,
    -0.042817295396689,
    0.043115656101509955,
    -0.08256143191116622,
    0.03901760258739291,
    0.044291678975829474,
    0.03982422129536572,
    -0.025847793055401268,
    -0.02355161708038812,
    -0.025511613009647917,
    0.15270142252712815,
    -0.8801618478889772,
    0.0032769003843403253,
    -0.04089608720992836,
    0.26219769554388406,
    -0.20066852974023278,
    -0.2654745959282244,
    0.24156461695016118,
    -0.19178801478290158,
    -1.245239144056897,
    1.4370271588397987,
];
const X32: &[f64] = &[
    -0.25, 0.28125, -0.53125, 0.0, 0.53125, -0.28125, 0.25, -0.5625, -0.03125, 0.5, -0.3125,
    0.21875, -0.59375, -0.0625, 0.46875, -0.34375, 0.1875, -0.625, -0.09375, 0.4375, -0.375,
    0.15625, -0.65625, -0.125, 0.40625, -0.40625, 0.125, 0.65625, -0.15625, 0.375, -0.4375,
    0.09375,
];
const P32: &[f64] = &[
    -0.03125, 0.375, 0.0625, -0.25, 0.15625, -0.15625, 0.25, -0.0625, 0.34375, 0.03125, -0.28125,
    0.125, -0.1875, 0.21875, -0.09375, 0.3125, 0.0, 0.40625, 0.09375, -0.21875, 0.1875, -0.125,
    0.28125, -0.03125, 0.375, 0.0625, -0.25, 0.15625, -0.15625, 0.25, -0.0625, 0.34375, 0.03125,
    -0.28125, 0.125, -0.1875, 0.21875,
];
const CONV32: &[f64] = &[
    0.1845703125,
    0.13671875,
    0.16015625,
    -0.15234375,
    0.291015625,
    -0.10546875,
    0.1279296875,
    0.08203125,
    -0.2919921875,
    0.3623046875,
    -0.322265625,
    0.1689453125,
    0.32421875,
    -0.2763671875,
    0.3408203125,
    -0.4521484375,
    0.0751953125,
    0.302734375,
    0.1640625,
    0.2353515625,
    -0.029296875,
    0.1259765625,
    0.28125,
    -0.0205078125,
    0.251953125,
    -0.3369140625,
    0.1240234375,
    0.3330078125,
    -0.2978515625,
    0.2890625,
    -0.341796875,
    0.19140625,
    -0.0966796875,
    -0.197265625,
    -0.142578125,
    -0.5078125,
    -0.033203125,
    -0.3984375,
    -0.2177734375,
    -0.2421875,
    -0.4208984375,
    -0.20703125,
    -0.2607421875,
    -0.1884765625,
    -0.3681640625,
    -0.421875,
    -0.2236328125,
    -0.4208984375,
    -0.212890625,
    -0.384765625,
    0.107421875,
    -0.240234375,
    0.1259765625,
    -0.2216796875,
    -0.4013671875,
    -0.1484375,
    -0.22265625,
    -0.2255859375,
    -0.115234375,
    -0.2568359375,
    -0.2724609375,
    -0.2041015625,
    -0.2197265625,
    -0.1015625,
];
const RELU32: &[f64] = &[
    0.1845703125,
    0.13671875,
    0.16015625,
    0.0,
    0.291015625,
    0.0,
    0.1279296875,
    0.08203125,
    0.0,
    0.3623046875,
    0.0,
    0.1689453125,
    0.32421875,
    0.0,
    0.3408203125,
    0.0,
    0.0751953125,
    0.302734375,
    0.1640625,
    0.2353515625,
    0.0,
    0.1259765625,
    0.28125,
    0.0,
    0.251953125,
    0.0,
    0.1240234375,
    0.3330078125,
    0.0,
    0.2890625,
    0.0,
    0.19140625,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.107421875,
    0.0,
    0.1259765625,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
];
const POOL32: &[f64] = &[
    0.3623046875,
    0.1689453125,
    0.32421875,
    0.3408203125,
    0.302734375,
    0.3330078125,
    0.2890625,
    0.28125,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.107421875,
    0.1259765625,
    0.0,
];
const COL32: &[f64] = &[
    0.33251953125,
    0.2509765625,
    0.306640625,
    0.31103515625,
    0.0,
    0.0537109375,
    0.06298828125,
    0.0,
];
const SEQ32: &[f64] = &[
    -0.220977783203125,
    -0.132781982421875,
    -0.1537933349609375,
    -0.23138427734375,
    0.15960693359375,
    0.180328369140625,
    0.178192138671875,
    0.1542816162109375,
];
const LOGITS32: &[f64] = &[
    0.19942951202392578,
    -0.11882400512695312,
    0.16695499420166016,
    0.19082927703857422,
    -0.11721324920654297,
    0.16388320922851562,
    0.19357824325561523,
    -0.11663436889648438,
    0.16382741928100586,
    0.1997241973876953,
    -0.12000417709350586,
    0.16812753677368164,
];
const LOSS32: &[f64] = &[3.1106786727905273];
const DZ32: &[f64] = &[
    0.1458902209997177,
    -0.5050293803215027,
    0.3591391444206238,
    -0.2419167459011078,
    -0.11750218272209167,
    0.35941892862319946,
    -0.24183842539787292,
    -0.11714639514684677,
    0.3589848279953003,
    0.14607717096805573,
    -0.5055612921714783,
    0.35948413610458374,
];
const DC32: &[f64] = &[
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.00403567124158144,
    0.0,
    0.004568608943372965,
    0.006282963789999485,
    0.0,
    0.006670577917248011,
    0.0,
    0.0,
    0.00403567124158144,
    0.0,
    0.0,
    0.0,
    0.0,
    0.006670577917248011,
    0.0,
    0.0,
    0.0,
    0.0,
    0.004568608943372965,
    0.0,
    0.006282963789999485,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    -0.042157359421253204,
    0.0,
    -0.0404040589928627,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
];
const DX32: &[f64] = &[
    -0.00012611472629942,
    0.00151337671559304,
    0.00010946042311843485,
    0.0015168858226388693,
    0.0026416496839374304,
    0.00018422967696096748,
    0.002501466777175665,
    0.00041691111982800066,
    -0.0011350325075909495,
    0.0008265328360721469,
    0.010336260311305523,
    -0.0073891920037567616,
    0.01163150928914547,
    -0.007908320054411888,
    0.0035437445621937513,
    -0.0006253666942939162,
    0.0,
    0.008282849565148354,
    -0.0074658505618572235,
    0.014526444487273693,
    -0.007571418769657612,
    0.008303760550916195,
    0.0010180518729612231,
    0.0012507333885878325,
    0.00100891781039536,
    -0.013426403515040874,
    0.00024510978255420923,
    -0.029038850218057632,
    -0.00228458596393466,
    -0.013764791190624237,
    -0.0013986241538077593,
    0.002293011173605919,
];
const DP32: &[f64] = &[
    -0.008639535866677761,
    0.014265650883316994,
    -0.014626741409301758,
    0.000792011443991214,
    0.0008679421152919531,
    -0.01133426371961832,
    0.008260414004325867,
    -0.011815075762569904,
    -0.0008138562552630901,
    -0.029917068779468536,
    0.03716408461332321,
    -0.006696668919175863,
    0.008671572431921959,
    0.019103774800896645,
    -0.024756979197263718,
    -0.009388735517859459,
    0.001043464057147503,
    -0.042817290872335434,
    0.04311564192175865,
    -0.0825614184141159,
    0.03901759162545204,
    0.044291671365499496,
    0.03982421010732651,
    -0.025847792625427246,
    -0.023551613092422485,
    -0.025511611253023148,
    0.15270137786865234,
    -0.8801618218421936,
    0.003276862669736147,
    -0.04089604318141937,
    0.26219770312309265,
    -0.2006685435771942,
    -0.2654745876789093,
    0.24156460165977478,
    -0.19178776443004608,
    -1.2452392578125,
    1.4370269775390625,
];
const SEED: &[f64] = &[
    -0.5, 0.3, 0.4, 0.9, -0.4, 0.6, 0.35, 0.28, -0.4, 0.75, -0.5, 0.2, 0.4, 0.5, 0.1,
];
const STEPS: &[f64] = &[
    2.6257543373184187,
    0.9730349318805577,
    1.8727332520543276,
    0.31495499965938173,
    2.578471844852565,
    0.9584184842132338,
    1.8861479256299278,
    0.3299035758771552,
    2.5319457406289905,
    0.9439108428187308,
    1.9012197532571053,
    0.34484282568681096,
    2.4861846257283284,
    0.9295230614049949,
    1.917898257027003,
    0.35976976913028963,
    2.441195761606001,
    0.9152660852808023,
    1.9361284159981993,
    0.374681358406865,
    2.3969850185243646,
    0.9011507333845302,
    1.9558511463580674,
    0.38957448763039265,
    2.353556825195748,
    0.8871876829159135,
    1.9770038061630475,
    0.4044460031447082,
    2.3109141197755143,
    0.8733874546187024,
    1.9995207123856966,
    0.41929271434244186,
    2.26905830240577,
    0.8597603972622374,
    2.023333659639896,
    0.4341114049273455,
    2.227989189567026,
    0.8463166701404906,
    2.0483724320843977,
    0.44889884455468626,
    2.1877049705750116,
    0.833066222518769,
    2.0745653024263473,
    0.46365180077846363,
    2.1482021666868825,
    0.8200187689584814,
    2.101839514495565,
    0.478367051228161,
    2.109475593477477,
    0.8071837593734525,
    2.1301217483923676,
    0.4930413959313432,
    2.0715183274325994,
    0.7945703425443655,
    2.1593385695928404,
    0.5076716696915008,
    2.0343216781005804,
    0.7821873216681268,
    2.1894168654917605,
    0.5222547544229149,
    1.9978751676575457,
    0.7700431003771699,
    2.220284274528397,
    0.5367875913357798,
    1.962166520377846,
    0.7581456175698641,
    2.2518696141049728,
    0.5512671928552122,
    1.927181665242839,
    0.7465022693988157,
    2.2841033137753364,
    0.5656906541470742,
    1.8929047557266363,
    0.735119816933846,
    2.3169178594369004,
    0.5800551641118956,
    1.8593182115887026,
    0.7240042784268212,
    2.3502482522938735,
    0.594358015696072,
];

#[test]
fn ctc_logit_gradients_and_adamw_shadow() {
    let src = r#"
import std.ocr_ctc.conv2d_ctc;
fn loss(z: borrow Vec[Float], y: borrow Vec[Int], g: var Vec[Float]): Float {
    match ocr_ctc_loss_and_grad(z, 3, 0, y, g) { Ok(l) => l, Err(_) => 0.0 / 0.0, }
}
fn norm(v: borrow Vec[Float]): Float {
    var sq = 0.0;
    var i = 0;
    while i < vec_len(v) { sq = sq + v[i] * v[i]; i = i + 1; }
    sqrt(sq)
}
fn probe(z: var Vec[Float], y: borrow Vec[Int]) {
    var g: Vec[Float] = [];
    var tmp: Vec[Float] = [];
    print(float_bits(loss(z, y, g)));
    var i = 0;
    while i < vec_len(z) {
        let old = z[i];
        z[i] = old + 1e-5;
        let hi = loss(z, y, tmp);
        z[i] = old - 1e-5;
        let lo = loss(z, y, tmp);
        z[i] = old;
        print(float_bits(g[i]));
        print(float_bits((hi - lo) / 2e-5));
        i = i + 1;
    }
}
pub fn main() {
    var z: Vec[Float] = SEED;
    let y: Vec[Int] = [1, 1];
    let empty: Vec[Int] = [];
    let ab: Vec[Int] = [1, 2];
    var extreme: Vec[Float] = [80.0,-80.0,0.0, -80.0,80.0,0.0, 80.0,-80.0,0.0, -80.0,80.0,0.0];
    var forced: Vec[Float] = [80.0,-80.0,0.0, -80.0,80.0,0.0, 80.0,-80.0,0.0];
    probe(z, y);
    probe(z, empty);
    probe(z, ab);
    probe(extreme, y);
    probe(extreme, empty);
    probe(forced, y);
    var g: Vec[Float] = [];
    var m = vec_fill(15, 0.0);
    var v = vec_fill(15, 0.0);
    var i = 1;
    while i <= 20 {
        print(float_bits(loss(z, y, g)));
        print(float_bits(norm(g)));
        let cfg = OcrStep { step: i, lr: 0.015, decay: 0.01 };
        discard ocr_ctc_adamw_step(z, g, m, v, cfg);
        print(float_bits(norm(z)));
        print(float_bits(z[1]));
        i = i + 1;
    }
}
"#
    .replace("SEED", &format!("{SEED:?}"));
    let out = run(&src, "0", true).0;
    assert_eq!(out, run(&src, "0", false).0);
    let mut it = tensor(&out).into_iter();
    for n in [15, 15, 15, 12, 12, 9] {
        let loss = it.next().unwrap();
        assert!(loss.is_finite());
        if n == 9 {
            assert_eq!(loss, 480.0);
        }
        for _ in 0..n {
            gradient(it.next().unwrap(), it.next().unwrap());
        }
    }
    let values = it.collect::<Vec<_>>();
    compare(&values, STEPS, 1e-11);
    for step in 1..20 {
        assert!(values[4 * step] < values[4 * (step - 1)]);
    }
}

const ALPHABET: &[u8] = b"_ALR015.,";
const WORDS: &[&str] = &[
    "", "A", "AA", "AAA", "L", "LL", "R", "RR", "0", "00", "1.500,00", "AR", "RA",
];

// Independent probability-domain trellis for one complete transcript. Enumerate
// each word independently with an unpruned beam.
fn class_id(c: u8) -> usize {
    for i in 1..ALPHABET.len() {
        if ALPHABET[i] == c {
            return i;
        }
    }
    panic!("unknown symbol {c}")
}

fn transcript(z: &[f64], word: &str) -> f64 {
    let mut labels = vec![0];
    for c in word.bytes() {
        labels.push(class_id(c));
        labels.push(0);
    }
    let mut d = vec![0.; labels.len()];
    d[0] = 1.;
    for row in z.chunks_exact(ALPHABET.len()) {
        let mut norm = 0.0;
        for x in row {
            norm += x.exp();
        }
        for j in (0..labels.len()).rev() {
            let mut mass = d[j];
            if j >= 1 {
                mass += d[j - 1];
            }
            if j >= 2 && labels[j] != 0 && labels[j] != labels[j - 2] {
                mass += d[j - 2];
            }
            d[j] = mass * row[labels[j]].exp() / norm;
        }
    }
    let n = d.len();
    if n == 1 {
        d[0].ln()
    } else {
        (d[n - 1] + d[n - 2]).ln()
    }
}

const BEAM: &str = r#"
import std.mlseq.ctc_trie;
pub fn main() {
    let symbols: Vec[Int] = [95,65,76,82,48,49,53,46,44];
    let words: Vec[Int] = WORD_IDS;
    let prior = vec_fill(12, 0.0);
    let trie = match mlseq_ctc_trie(symbols, words, prior) { Ok(t) => t, Err(_) => { return {}; }, };
    let cfg = CtcBeamConfig { beam: 32, beta: 0.0, grammar: false, temperature: 1.0 };
    var ws = match mlseq_ctc_workspace(20, 9, 32) { Ok(w) => w, Err(_) => { return {}; }, };
    let n = match parse_int(arg(0)) { Ok(k) => k, Err(_) => 1, };
    let pattern: Vec[Int] = PATTERN;
    var z = vec_fill(180, 0.0);
    var path = vec_fill(20, 0);
    var j = 0;
    while j < n {
        var i = 0;
        while i < 180 {
            let c = pattern[(j % 13) * 20 + i / 9];
            let noise = float(((j + 73) * (i * 37 + 17) + i * i * 13) % 997) / 211.0;
            let high = if j < 260 { 10.0 } else { 1.0 };
            z[i] = noise + (if i % 9 == c { high } else { 0.0 });
            i = i + 1;
        }
        match mlseq_ctc_beam_trie_decode(trie, cfg, z, ws, path) {
            Ok(r) => {
                print(float_bits(r.log_prob));
                print(float_bits(r.calibrated_conf));
                print(vec_len(path));
                i = 0;
                while i < vec_len(path) { print(path[i]); i = i + 1; }
            },
            Err(_) => { return {}; },
        }
        j = j + 1;
    }
}
"#;

#[test]
fn prefix_beam_matches_exact_dp_and_reuses_workspace() {
    let mut ids = vec![];
    let mut pattern = vec![0; 20 * WORDS.len()];
    for j in 1..WORDS.len() {
        let word = WORDS[j].as_bytes();
        for i in 0..word.len() {
            let c = word[i];
            let k = class_id(c);
            pattern[j * 20 + 2 * i] = k;
            ids.push(k);
        }
        ids.push(0);
    }
    let src = BEAM
        .replace("WORD_IDS", &format!("{ids:?}"))
        .replace("PATTERN", &format!("{pattern:?}"));
    let (out, stats) = run(&src, "520", true);
    assert!(stats.contains(&"alloc_grow=0".to_owned()), "{stats:?}");
    let once = run(&src, "1", true);
    assert_eq!(stats, once.1);
    assert_eq!(once.0, run(&src, "1", false).0);
    let mut it = out.split_whitespace();
    for j in 0..520 {
        let mut z = [0.0; 180];
        for i in 0..180 {
            let c = pattern[(j % 13) * 20 + i / 9];
            let noise = (((j + 73) * (i * 37 + 17) + i * i * 13) % 997) as f64 / 211.;
            z[i] = noise
                + if i % 9 != c {
                    0.
                } else if j < 260 {
                    10.
                } else {
                    1.
                };
        }
        let mut expected = "";
        let mut score = f64::NEG_INFINITY;
        for &word in WORDS {
            let p = transcript(&z, word);
            if p > score {
                expected = word;
                score = p;
            }
        }
        let prob = bits(it.next().unwrap());
        let conf = bits(it.next().unwrap());
        assert!((0.0..=1.0).contains(&conf));
        let n: usize = it.next().unwrap().parse().unwrap();
        let mut text = String::new();
        for _ in 0..n {
            text.push(ALPHABET[it.next().unwrap().parse::<usize>().unwrap()] as char);
        }
        if j < 260 {
            assert_eq!(expected, WORDS[j % 13]);
        }
        assert_eq!(text, expected, "case {j}");
        assert!((prob - score).abs() <= 1e-11, "case {j}: {prob} vs {score}");
    }
    assert!(it.next().is_none());
}

// Two dark strokes with one empty pool window between them should read "AA".
// Use identity spatial and temporal taps and a two-class linear readout.
#[test]
fn strip_to_repeated_text() {
    let src = r#"
import std.imgprep.binarize;
import std.imgprep.dewarp;
import std.ocr_ctc.conv2d_ctc;
import std.mlseq.ctc_trie;

pub fn main() with Foreign[OcrSimd] {
    let d = img_dims(6, 32, 6);
    let cfg = img_dewarp_config_default();
    var src = bytes_new(192);
    var dst = bytes_new(192);
    var i = 0;
    while i < 192 {
        let white = i % 6 == 2 || i % 6 == 3 || i / 6 < 4 || i / 6 >= 28;
        if white { bytes_put_be(src, i, 1, 255); }
        i = i + 1;
    }
    var fit = vec_fill(12, 0.0);
    let b = match img_estimate_strip_baseline(src, d, cfg, fit) { Ok(f) => f, Err(_) => { return {}; }, };
    let dims = match img_dewarp_strip_bilinear(src, d, b, cfg, dst) { Ok(r) => r, Err(_) => { return {}; }, };
    let s = OcrShape { w: dims.w, h: dims.h, filters: 1, classes: 2 };
    var x = vec_fill(192, 0.0);
    i = 0;
    while i < 192 {
        x[i] = 1.0 - float(widen(bytes_get(dst, i))) / 255.0;
        i = i + 1;
    }
    var p = vec_fill(18, 0.0);
    p[4] = 1.0; p[11] = 1.0; p[15] = 16.0; p[16] = 6.0;
    var a = match ocr_ctc_tape(s) { Ok(t) => t, Err(_) => { return {}; }, };
    var slab = ocr_ctc_scratch(s);
    discard ocr_ctc_forward(s, p, x, a, slab);
    let symbols: Vec[Int] = [95, 65];
    let labels: Vec[Int] = [1, 0, 1, 1, 0];
    let prior: Vec[Float] = [0.0, 0.0];
    let tr = match mlseq_ctc_trie(symbols, labels, prior) { Ok(t) => t, Err(_) => { return {}; }, };
    var ws = match mlseq_ctc_workspace(3, 2, 3) { Ok(w) => w, Err(_) => { return {}; }, };
    var ids = vec_fill(3, 0);
    let beam = CtcBeamConfig { beam: 3, beta: 0.0, grammar: false, temperature: 1.0 };
    match mlseq_ctc_beam_trie_decode(tr, beam, a.logits, ws, ids) {
        Ok(r) => {
            print(vec_len(ids));
            print(ids[0]);
            print(ids[1]);
            print(float_bits(r.log_prob));
        },
        Err(_) => { return {}; },
    }
}
"#;
    let out = run(src, "1", true).0;
    assert_eq!(out, run(src, "1", false).0);
    let fields: Vec<_> = out.split_whitespace().collect();
    assert_eq!(&fields[..3], ["2", "1", "1"]);
    let expected = -3.0 * (-6.0_f64).exp().ln_1p();
    assert!((bits(fields[3]) - expected).abs() < 1e-11);
}
