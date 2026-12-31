//! Issue #119 (`B-2487`): `.rodata` static constant lowering + `@export`-rooted DCE for
//! `--emit-c-lib` / `--emit-lib`.
//!
//! Verifies:
//! 1. Trained `std/mlnn` Bi-Encoder + ResRanker AOT module (`mlnn_emit_aot_cm`) plus GBDT tables
//!    (`vec_new`+`vec_push` Float chain, `Vec[Int16]`, `Vec[UInt8]`, `Vec[Int]`, pure
//!    `bytes_from_hex`) and dead imports/structs/enums/traits/`main()`:
//!    - Emitted `<stem>.c` < 200 KB (`< 200_000` bytes) and `lib<stem>.a` < 120 KB (`< 120_000` bytes).
//!    - File-scope `static const` `.rodata` declarations (`__cm_ro_f64_`, `__cm_ro_i64_`,
//!      `__cm_ro_u8_`, `__cm_ro_i16_`) and ELF `.rodata` / Mach-O `__const` symbols in `<stem>.o`.
//!    - `@export`-rooted DCE strips dead helpers, structs, enums, traits, `main()`, and unused
//!      `std.json` (`js_*`) / `std.data` from both `.c` and `<stem>.o`.
//!    - Bit-exact parity between Caiman interpreter, C `-O2 -ffp-contract=off` (`lib<stem>.a`),
//!      and C `-O0` ASan+UBSan+LSan (`detect_leaks=1`, `RT_ARENA_GUARD_FORCE`, `-Wall -Wextra -Werror`)
//!      across 3 `cm_runtime_init()` / `cm_runtime_shutdown()` cycles.
//!    - `CAIMAN_STATS=1` reports `alloc_grow=0` across repeated init/shutdown cycles and scoring calls.
//! 2. IEEE-754 edge constants (`-0.0` vs `+0.0`, subnormals `+/-5e-324`, `DBL_MAX`, `DBL_MIN`),
//!    `i64::MIN`/`i64::MAX`, `Int16`/`UInt8` extremes, `vec_fill`, `bytes_with_cap` builders,
//!    `slice(ro_bytes, 2, 4)` under `RT_ARENA_GUARD_FORCE`, copy-on-mutate safety for `.rodata`
//!    `Vec` and `Bytes`, and reachable vs unreachable `TraitImpl` / `resource type ... on_unwind`
//!    across both `--from-mir --emit-c-lib` and AST `--emit-c-lib`.

mod common;

use common::{output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn fresh_dir(sub: &str) -> PathBuf {
    let d = common::private_dir(&repo_root().join("scratch"), "emit_c_lib_rodata_dce").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("UTF-8 path")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn run_proto(args: &[&str], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo_root()).args(args);
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_cmd(mut cmd: Command, what: &str, limit: Duration) -> Output {
    output_within(&mut cmd, limit, what).unwrap_or_else(|e| panic!("{e}"))
}

fn san_cc() -> PathBuf {
    if cfg!(target_os = "macos") {
        let p = repo_root().join("tools/macos/bin/cc");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cc")
}

fn check_no_sanitizer_findings(stderr: &str) {
    if let Some(err) = common::sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in SAN_MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn parse_stat_u64(stderr: &str, key: &str) -> u64 {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("missing `stats:` line in stderr:\n{stderr}"));
    let needle = format!(" {key}=");
    let rest = line
        .split(&needle)
        .nth(1)
        .unwrap_or_else(|| panic!("missing `{key}=` in stats line:\n{line}"));
    let val_str = rest.split_whitespace().next().unwrap_or("");
    val_str
        .parse::<u64>()
        .unwrap_or_else(|e| panic!("cannot parse `{key}` value `{val_str}` in `{line}`: {e}"))
}

fn matches_c_sym_prefix(sym_name: &str, c_prefix: &str) -> bool {
    if cfg!(target_os = "macos") {
        sym_name
            .strip_prefix('_')
            .is_some_and(|s| s.starts_with(c_prefix))
            || sym_name.starts_with(c_prefix)
    } else {
        sym_name.starts_with(c_prefix)
    }
}

fn assert_rodata_sections_and_dce_in_obj(obj_path: &Path, required_prefixes: &[&str]) {
    let mut nm_cmd = Command::new("nm");
    nm_cmd.arg(path_str(obj_path));
    let nm_out = run_cmd(nm_cmd, "nm object symbols", scaled(30));
    assert!(nm_out.status.success(), "{}", report(&nm_out));
    let nm_text = text(&nm_out.stdout);

    for prefix in required_prefixes {
        let found = nm_text.lines().any(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 3 {
                return false;
            }
            let sym_type = parts[1];
            let sym_name = parts[2];
            let is_ro = if cfg!(target_os = "macos") {
                matches!(sym_type, "r" | "R" | "s" | "S")
            } else {
                matches!(sym_type, "r" | "R")
            };
            is_ro && matches_c_sym_prefix(sym_name, prefix)
        });
        assert!(
            found,
            "missing read-only symbol `{prefix}*` in `nm {}`:\n{nm_text}",
            obj_path.display()
        );
    }

    assert!(
        !nm_text.contains("dead_helper_never_called"),
        "dead_helper_never_called leaked into `nm {}`:\n{nm_text}",
        obj_path.display()
    );
    assert!(
        !nm_text.contains("DeadUnusedStruct"),
        "DeadUnusedStruct leaked into `nm {}`:\n{nm_text}",
        obj_path.display()
    );
    assert!(
        !nm_text.contains("js_"),
        "unused std.json `js_*` symbol leaked into `nm {}`:\n{nm_text}",
        obj_path.display()
    );
    assert!(
        !nm_text.lines().any(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            parts.len() >= 3
                && matches!(parts[1], "T" | "t")
                && matches!(parts[2], "main" | "_main")
        }),
        "`main` symbol leaked into `nm {}`:\n{nm_text}",
        obj_path.display()
    );

    if cfg!(target_os = "macos") {
        let mut nm_m = Command::new("nm");
        nm_m.args(["-m", path_str(obj_path)]);
        let nm_m_out = run_cmd(nm_m, "nm -m Mach-O const sections", scaled(30));
        assert!(nm_m_out.status.success(), "{}", report(&nm_m_out));
        let nm_m_text = text(&nm_m_out.stdout);
        for prefix in required_prefixes {
            let in_const = nm_m_text.lines().any(|line| {
                let has_const =
                    line.contains("(__TEXT,__const)") || line.contains("(__DATA_CONST,__const)");
                let last_tok = line.split_whitespace().last().unwrap_or("");
                has_const && matches_c_sym_prefix(last_tok, prefix)
            });
            assert!(
                in_const,
                "symbol `{prefix}*` not in (__TEXT,__const) or (__DATA_CONST,__const) in `nm -m`:\n{nm_m_text}"
            );
        }
    } else if cfg!(target_os = "linux") {
        let mut objdump = Command::new("objdump");
        objdump.args(["-h", path_str(obj_path)]);
        let od_out = run_cmd(objdump, "objdump -h ELF sections", scaled(30));
        assert!(od_out.status.success(), "{}", report(&od_out));
        let od_text = text(&od_out.stdout);
        assert!(
            od_text.contains(".rodata"),
            "expected `.rodata` section in `objdump -h {}`:\n{od_text}",
            obj_path.display()
        );
    }
}

#[test]
fn mlnn_aot_60kb_archive_under_120kb_c_under_200kb_rodata_parity_and_lsan() {
    let dir = fresh_dir("mlnn_rodata_dce");

    // 1. Train std/mlnn Bi-Encoder + ResRanker and emit AOT `.cm` module via `mlnn_emit_aot_cm`.
    let gen_cm = dir.join("train_and_emit.cm");
    let gen_src = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.train_adamw;
import std.mlnn.export;

pub fn main() {
    let cfg = MlnnTrainCfg {
        epochs: 2,
        warmup_steps: 1,
        lr: 0.01,
        weight_decay: 0.01,
        grad_clip: 1.0,
        dropout_p: 0.1,
        tau: 0.2,
        dae_weight: 0.25,
        margin: 0.5,
        patience: 2,
    };
    let pairs = MlnnPairBatch {
        anchors: [
            "vector search fast",
            "neural network train",
            "conformal risk control",
            "static binary export"
        ],
        positives: [
            "fast vector index",
            "train neural net",
            "risk conformal set",
            "export static lib"
        ],
        hard_negs: [
            "weather forecast rain",
            "cooking pasta dinner",
            "mountain bike trail",
            "piano jazz chord"
        ],
        is_cal: [0, 0, 1, 1],
    };
    let enc = match mlnn_train_biencoder_adamw(cfg, pairs, 42) {
        Ok(m) => m,
        Err(_) => { print("ERR_ENC"); return {}; },
    };
    let rbatch = MlnnRankBatch {
        feats: [
            2.0, 1.5, 0.8, 0.5,
            -0.5, 0.1, -0.2, 0.0,
            -1.5, -1.0, -0.4, -0.3,
            0.1, 0.2, 0.0, -0.1,
            2.2, 1.7, 0.9, 0.6,
            -1.0, -0.8, -0.5, -0.2
        ],
        labels: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        qids: [0, 0, 0, 1, 1, 1],
        hard_conflict: [0, 1, 0, 1, 0, 0],
        is_cal: [0, 0, 0, 1, 1, 1],
        d_feat: 4,
    };
    let ranker = match mlnn_train_ranker_adamw(cfg, rbatch, 42) {
        Ok(r) => r,
        Err(_) => { print("ERR_RANK"); return {}; },
    };
    match mlnn_emit_aot_cm(enc, ranker, "cm_aot") {
        Ok(src) => print(src),
        Err(_) => print("ERR_AOT"),
    }
}
"#;
    fs::write(&gen_cm, gen_src).expect("write train_and_emit.cm");
    let gen_out = run_proto(&[path_str(&gen_cm)], scaled(180));
    assert_eq!(gen_out.status.code(), Some(0), "{}", report(&gen_out));
    let raw_aot_cm = text(&gen_out.stdout);
    assert!(!raw_aot_cm.contains("ERR_"), "AOT generation failed:\n{raw_aot_cm}");
    assert!(raw_aot_cm.contains("import std.num;\n"), "expected `import std.num;` header");
    assert!(raw_aot_cm.contains("@export(symbol: \"cm_aot_encode_i8x64\")"));
    assert!(raw_aot_cm.contains("@export(symbol: \"cm_aot_rank_score\")"));

    // Inject unused `import std.json; import std.data;` at top, plus dead items and GBDT/hex-blob @export.
    let with_unused_imports = raw_aot_cm.replacen(
        "import std.num;\n",
        "import std.num;\nimport std.json;\nimport std.data;\n",
        1,
    );

    let extra_gbdt_and_dead = r#"
struct DeadUnusedStruct {
    x: Int,
    y: Float,
}

enum DeadUnusedEnum {
    DeadA(Int),
    DeadB(Str),
}

trait DeadTrait {
    fn dead_eval(borrow self): Int;
}

impl DeadTrait for DeadUnusedStruct {
    fn dead_eval(borrow self): Int {
        self.x * 7 + 13
    }
}

fn dead_helper_never_called(n: Int): Int {
    let s = DeadUnusedStruct { x: n, y: 1.5 };
    let e = DeadUnusedEnum::DeadA(s.dead_eval());
    let k = js_kind(bytes_from_str("[1,2,3]"), 0);
    let d = if tx_is_digit(53) { 1 } else { 0 };
    match e {
        DeadUnusedEnum::DeadA(v) => v + k + d,
        DeadUnusedEnum::DeadB(t) => len(t) + k + d,
    }
}

fn _gbdt_thresholds(): Vec[Float] {
    var t: Vec[Float] = vec_new();
    vec_push(t, 0.5);
    vec_push(t, -0.25);
    vec_push(t, 1.25);
    vec_push(t, 0.0);
    vec_push(t, 0.75);
    vec_push(t, -0.5);
    vec_push(t, 2.0);
    vec_push(t, -1.5);
    vec_push(t, -0.75);
    vec_push(t, 0.125);
    vec_push(t, 0.375);
    vec_push(t, 0.625);
    vec_push(t, 1.125);
    vec_push(t, 1.5);
    vec_push(t, 2.25);
    vec_push(t, 3.0);
    t
}

fn _gbdt_feat_idx(): Vec[Int16] {
    [0, 1, 2, 3, 0, 1, 2, -1, -1, -1, -1, -1, -1, -1, -1, -1]
}

fn _gbdt_split_flags(): Vec[UInt8] {
    [0, 1, 0, 1, 0, 1, 0, 2, 3, 2, 3, 2, 3, 2, 3, 2]
}

fn _gbdt_left_child(): Vec[Int] {
    [1, 3, 5, 7, 9, 11, 13, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

fn bytes_from_hex(s: borrow Str): Bytes {
    let raw = bytes_from_str(s);
    let n = bytes_len(raw) / 2;
    var out = bytes_with_cap(n);
    var i = 0;
    while i < n {
        let c0 = widen(bytes_get(raw, i * 2));
        let hi = if c0 >= 48 && c0 <= 57 { c0 - 48 }
            else if c0 >= 97 && c0 <= 102 { c0 - 87 }
            else if c0 >= 65 && c0 <= 70 { c0 - 55 }
            else { 0 };
        let c1 = widen(bytes_get(raw, i * 2 + 1));
        let lo = if c1 >= 48 && c1 <= 57 { c1 - 48 }
            else if c1 >= 97 && c1 <= 102 { c1 - 87 }
            else if c1 >= 65 && c1 <= 70 { c1 - 55 }
            else { 0 };
        bytes_push_be(out, 1, hi * 16 + lo);
        i = i + 1;
    }
    out
}

fn _gbdt_hex_lut(): Bytes {
    bytes_from_hex("0102030405060708090a0b0c0d0e0f10deadbeefcafebabe1122334455667788")
}

@export(symbol: "cm_aot_gbdt_score")
pub fn cm_aot_gbdt_score(feats_be: borrow Bytes, n_feat: Int, salt_idx: Int): Float {
    if n_feat != 4 || bytes_len(feats_be) != 32 { return 0.0; }
    let thresh = _gbdt_thresholds();
    let fidx = _gbdt_feat_idx();
    let flags = _gbdt_split_flags();
    let lchild = _gbdt_left_child();
    let lut = _gbdt_hex_lut();
    var node = 0;
    var steps = 0;
    while steps < 4 {
        let fi = widen(fidx[node]);
        if fi < 0 { break; }
        let fv = float_from_bits(bytes_get_be(feats_be, fi * 8, 8));
        let fl = widen(flags[node]);
        let go_left = if fl == 0 { fv <= thresh[node] } else { fv < thresh[node] };
        let lc = lchild[node];
        node = if go_left { lc } else { lc + 1 };
        steps = steps + 1;
    }
    let leaf = thresh[node];
    let lflag = widen(flags[node]);
    let lut_pos = (node + salt_idx) & 31;
    let lut_b = widen(bytes_get(lut, lut_pos));
    leaf + float(lflag) * 0.0625 + float(lut_b) * 0.00390625
}
"#;

    let combined_lib_body = format!("{with_unused_imports}\n{extra_gbdt_and_dead}");
    let dual_use_model_cm = format!(
        "{combined_lib_body}\npub fn main() {{\n    print(dead_helper_never_called(9));\n}}\n"
    );
    let model_cm_path = dir.join("mlnn_rodata_model.cm");
    fs::write(&model_cm_path, &dual_use_model_cm).expect("write mlnn_rodata_model.cm");

    // 2. Run the exact same model functions in the Caiman interpreter for bit-exact ground truth.
    let interp_cm_path = dir.join("mlnn_rodata_interp.cm");
    let interp_src = format!(
        r#"{combined_lib_body}

fn dump_i8x64(tag: Str, b: borrow Bytes) {{
    var i = 0;
    while i < 64 {{
        print(tag, i, widen(bytes_get_i8(b, i)));
        i = i + 1;
    }}
}}

fn pack_f4(a: Float, b: Float, c: Float, d: Float): Bytes {{
    var out = bytes_new(32);
    bytes_put_be(out, 0, 8, float_bits(a));
    bytes_put_be(out, 8, 8, float_bits(b));
    bytes_put_be(out, 16, 8, float_bits(c));
    bytes_put_be(out, 24, 8, float_bits(d));
    out
}}

pub fn main() {{
    var out0 = bytes_new(64);
    var out1 = bytes_new(64);
    var out2 = bytes_new(64);
    let rc_e0 = cm_aot_encode_i8x64(bytes_from_str("vector search fast"), out0);
    let rc_e1 = cm_aot_encode_i8x64(bytes_from_str("neural network train"), out1);
    let rc_e2 = cm_aot_encode_i8x64(bytes_from_str("mountain bike trail"), out2);
    print("ENC_RC", rc_e0, rc_e1, rc_e2);
    dump_i8x64("E0", out0);
    dump_i8x64("E1", out1);
    dump_i8x64("E2", out2);

    var cands_be = bytes_new(3 * 4 * 8);
    let feats: Vec[Float] = [
        2.5, 2.0, 1.0, 0.7,
        0.1, 0.2, 0.0, -0.1,
        -1.5, -1.0, -0.4, -0.3
    ];
    var i = 0;
    while i < 12 {{
        bytes_put_be(cands_be, i * 8, 8, float_bits(feats[i]));
        i = i + 1;
    }}
    var probs_be = bytes_new(4 * 8);
    let rc_r = cm_aot_rank_score(cands_be, 3, 4, probs_be);
    print("RANK_RC", rc_r);
    i = 0;
    while i < 4 {{
        print("P_BITS", i, bytes_get_be(probs_be, i * 8, 8));
        i = i + 1;
    }}

    print("GBDT_BITS", 0, float_bits(cm_aot_gbdt_score(pack_f4(0.1, -1.0, 0.2, -0.5), 4, 0)));
    print("GBDT_BITS", 1, float_bits(cm_aot_gbdt_score(pack_f4(0.5, 0.0, 0.2, 0.5), 4, 7)));
    print("GBDT_BITS", 2, float_bits(cm_aot_gbdt_score(pack_f4(1.0, 0.2, 0.5, 0.0), 4, 15)));
    print("GBDT_BITS", 3, float_bits(cm_aot_gbdt_score(pack_f4(2.0, 0.2, 2.5, 1.0), 4, 23)));
}}
"#
    );
    fs::write(&interp_cm_path, interp_src).expect("write mlnn_rodata_interp.cm");
    let interp_out = run_proto(&[path_str(&interp_cm_path)], scaled(180));
    assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
    let interp_stdout = text(&interp_out.stdout);
    assert!(interp_stdout.contains("ENC_RC 0 0 0"), "{interp_stdout}");
    assert!(interp_stdout.contains("RANK_RC 0"), "{interp_stdout}");
    assert!(interp_stdout.contains("GBDT_BITS 3 "), "{interp_stdout}");

    // 3. Emit C11 library via `caiman-proto --from-mir --emit-c-lib`.
    let clib_dir = dir.join("clib");
    let emit_out = run_proto(
        &[
            "--from-mir",
            "--emit-c-lib",
            path_str(&clib_dir),
            path_str(&model_cm_path),
        ],
        scaled(180),
    );
    assert_eq!(emit_out.status.code(), Some(0), "{}", report(&emit_out));

    let c_path = clib_dir.join("mlnn_rodata_model.c");
    let h_path = clib_dir.join("mlnn_rodata_model.h");
    assert!(c_path.exists(), "missing mlnn_rodata_model.c");
    assert!(h_path.exists(), "missing mlnn_rodata_model.h");

    let h_text = fs::read_to_string(&h_path).expect("read mlnn_rodata_model.h");
    for expected in [
        "void cm_runtime_init(void);",
        "void cm_runtime_shutdown(void);",
        "cm_aot_encode_i8x64(",
        "cm_aot_rank_score(",
        "cm_aot_gbdt_score(",
    ] {
        assert!(h_text.contains(expected), "missing `{expected}` in header:\n{h_text}");
    }

    let c_bytes = fs::read(&c_path).expect("read mlnn_rodata_model.c bytes");
    assert!(
        c_bytes.len() < 200_000,
        "emitted C size {} bytes >= 200_000 bytes (and 200 KiB budget)",
        c_bytes.len()
    );
    let c_text = String::from_utf8(c_bytes).expect("UTF-8 C output");

    for ro_decl in [
        "static const double __cm_ro_f64_",
        "static const int64_t __cm_ro_i64_",
        "static const uint8_t __cm_ro_u8_",
        "static const int16_t __cm_ro_i16_",
    ] {
        assert!(
            c_text.contains(ro_decl),
            "missing `.rodata` declaration `{ro_decl}` in emitted C"
        );
    }
    for stripped in [
        "dead_helper_never_called",
        "DeadUnusedStruct",
        "DeadUnusedEnum",
        "DeadTrait",
        "\nint main(",
    ] {
        assert!(
            !c_text.contains(stripped),
            "unreachable symbol/code `{stripped}` was not stripped by @export-rooted DCE"
        );
    }

    // 4. Compile `<stem>.c` into `<stem>.o` and archive `lib<stem>.a`.
    let obj_path = clib_dir.join("mlnn_rodata_model.o");
    let archive_path = clib_dir.join("libmlnn_rodata_model.a");
    let mut cc_obj = Command::new("cc");
    cc_obj.args([
        "-std=c11",
        "-O2",
        "-fPIC",
        "-ffp-contract=off",
        "-fvisibility=hidden",
        "-c",
        path_str(&c_path),
        "-o",
        path_str(&obj_path),
    ]);
    let cc_obj_out = run_cmd(cc_obj, "cc -c -O2 -fPIC -fvisibility=hidden", scaled(180));
    assert!(cc_obj_out.status.success(), "{}", report(&cc_obj_out));

    let mut ar_cmd = Command::new("ar");
    ar_cmd.args(["rcs", path_str(&archive_path), path_str(&obj_path)]);
    let ar_out = run_cmd(ar_cmd, "ar rcs", scaled(60));
    assert!(ar_out.status.success(), "{}", report(&ar_out));
    assert!(archive_path.exists(), "missing libmlnn_rodata_model.a");

    let archive_len = fs::metadata(&archive_path)
        .expect("stat libmlnn_rodata_model.a")
        .len();
    assert!(
        archive_len < 120_000,
        "static archive size {} bytes >= 120_000 bytes (and 120 KiB budget)",
        archive_len
    );

    // 5. Verify ELF `.rodata` / Mach-O `__const` symbols and DCE stripping in `<stem>.o`.
    assert_rodata_sections_and_dce_in_obj(
        &obj_path,
        &[
            "__cm_ro_f64_",
            "__cm_ro_i64_",
            "__cm_ro_u8_",
            "__cm_ro_i16_",
        ],
    );

    // 6. C11 host driver: bit-exact parity, repeated init/shutdown cycles, and CAIMAN_STATS=1.
    let host_c_path = dir.join("host_driver.c");
    let host_c = r#"#include "mlnn_rodata_model.h"
#include <assert.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint64_t fbits(double x) {
    uint64_t u = 0;
    memcpy(&u, &x, sizeof u);
    return u;
}

static void put_be64(uint8_t* p, uint64_t u) {
    for (int i = 0; i < 8; i++) {
        p[i] = (uint8_t)(u >> (8 * (7 - i)));
    }
}

static uint64_t get_be64(const uint8_t* p) {
    uint64_t u = 0;
    for (int i = 0; i < 8; i++) {
        u = (u << 8) | (uint64_t)p[i];
    }
    return u;
}

static void print_i8x64(const char* tag, const uint8_t* buf) {
    for (int i = 0; i < 64; i++) {
        int8_t s = 0;
        memcpy(&s, &buf[i], 1);
        printf("%s %d %d\n", tag, i, (int)s);
    }
}

static void pack_f4(uint8_t out[32], double a, double b, double c, double d) {
    put_be64(out + 0, fbits(a));
    put_be64(out + 8, fbits(b));
    put_be64(out + 16, fbits(c));
    put_be64(out + 24, fbits(d));
}

int main(int argc, char** argv) {
    int cycles = 1;
    if (argc >= 3 && strcmp(argv[1], "--cycles") == 0) {
        cycles = atoi(argv[2]);
        if (cycles < 1) cycles = 1;
    }

    const char* s0 = "vector search fast";
    const char* s1 = "neural network train";
    const char* s2 = "mountain bike trail";
    const double feats[12] = {
        2.5, 2.0, 1.0, 0.7,
        0.1, 0.2, 0.0, -0.1,
        -1.5, -1.0, -0.4, -0.3
    };
    uint8_t cands_be[12 * 8];
    for (int i = 0; i < 12; i++) {
        put_be64(cands_be + i * 8, fbits(feats[i]));
    }
    uint8_t gf[4][32];
    pack_f4(gf[0], 0.1, -1.0, 0.2, -0.5);
    pack_f4(gf[1], 0.5, 0.0, 0.2, 0.5);
    pack_f4(gf[2], 1.0, 0.2, 0.5, 0.0);
    pack_f4(gf[3], 2.0, 0.2, 2.5, 1.0);
    const int64_t salts[4] = {0, 7, 15, 23};

    uint8_t ref_e0[64], ref_e1[64], ref_e2[64];
    uint8_t ref_probs[4 * 8];
    uint64_t ref_gbdt[4] = {0, 0, 0, 0};

    for (int cyc = 0; cyc < cycles; cyc++) {
        cm_runtime_init();

        uint8_t out0[64], out1[64], out2[64];
        int64_t rc_e0 = cm_aot_encode_i8x64((const uint8_t*)s0, strlen(s0), out0, sizeof out0);
        int64_t rc_e1 = cm_aot_encode_i8x64((const uint8_t*)s1, strlen(s1), out1, sizeof out1);
        int64_t rc_e2 = cm_aot_encode_i8x64((const uint8_t*)s2, strlen(s2), out2, sizeof out2);
        assert(rc_e0 == 0 && rc_e1 == 0 && rc_e2 == 0);

        uint8_t probs_be[4 * 8];
        int64_t rc_r = cm_aot_rank_score(cands_be, sizeof cands_be, 3, 4, probs_be, sizeof probs_be);
        assert(rc_r == 0);

        uint64_t gbits[4];
        for (int g = 0; g < 4; g++) {
            double sc = cm_aot_gbdt_score(gf[g], sizeof gf[g], 4, salts[g]);
            gbits[g] = fbits(sc);
        }

        if (cyc == 0) {
            memcpy(ref_e0, out0, sizeof out0);
            memcpy(ref_e1, out1, sizeof out1);
            memcpy(ref_e2, out2, sizeof out2);
            memcpy(ref_probs, probs_be, sizeof probs_be);
            memcpy(ref_gbdt, gbits, sizeof gbits);

            printf("ENC_RC %" PRId64 " %" PRId64 " %" PRId64 "\n", rc_e0, rc_e1, rc_e2);
            print_i8x64("E0", out0);
            print_i8x64("E1", out1);
            print_i8x64("E2", out2);
            printf("RANK_RC %" PRId64 "\n", rc_r);
            for (int i = 0; i < 4; i++) {
                printf("P_BITS %d %" PRId64 "\n", i, (int64_t)get_be64(probs_be + i * 8));
            }
            for (int g = 0; g < 4; g++) {
                printf("GBDT_BITS %d %" PRId64 "\n", g, (int64_t)gbits[g]);
            }
        } else {
            assert(memcmp(ref_e0, out0, sizeof out0) == 0);
            assert(memcmp(ref_e1, out1, sizeof out1) == 0);
            assert(memcmp(ref_e2, out2, sizeof out2) == 0);
            assert(memcmp(ref_probs, probs_be, sizeof probs_be) == 0);
            for (int g = 0; g < 4; g++) {
                assert(ref_gbdt[g] == gbits[g]);
            }
        }

        // Repeated calls within each cycle to stress allocation stability.
        for (int rep = 0; rep < 4; rep++) {
            assert(cm_aot_encode_i8x64((const uint8_t*)s0, strlen(s0), out0, sizeof out0) == 0);
            assert(memcmp(ref_e0, out0, sizeof out0) == 0);
            assert(cm_aot_rank_score(cands_be, sizeof cands_be, 3, 4, probs_be, sizeof probs_be) == 0);
            assert(memcmp(ref_probs, probs_be, sizeof probs_be) == 0);
            assert(fbits(cm_aot_gbdt_score(gf[rep], sizeof gf[rep], 4, salts[rep])) == ref_gbdt[rep]);
        }

        cm_runtime_shutdown();
    }
    return 0;
}
"#;
    fs::write(&host_c_path, host_c).expect("write host_driver.c");

    // Link pure C `-O2 -ffp-contract=off` host binary against `libmlnn_rodata_model.a` (`-lm`).
    let host_o2 = dir.join("host_o2");
    let mut link_o2 = Command::new("cc");
    link_o2.args([
        "-std=c11",
        "-O2",
        "-ffp-contract=off",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-I",
        path_str(&clib_dir),
        "-o",
        path_str(&host_o2),
        path_str(&host_c_path),
        path_str(&archive_path),
        "-lm",
    ]);
    let link_o2_out = run_cmd(link_o2, "link host_o2 against libmlnn_rodata_model.a", scaled(120));
    assert!(link_o2_out.status.success(), "{}", report(&link_o2_out));

    // Run with CAIMAN_STATS=1 across 3 init/shutdown cycles + repeated calls -> parity & alloc_grow == 0.
    let mut run_o2 = Command::new(&host_o2);
    run_o2.args(["--cycles", "3"]).env("CAIMAN_STATS", "1");
    let o2_out = run_cmd(run_o2, "run host_o2 --cycles 3 CAIMAN_STATS=1", scaled(120));
    assert_eq!(o2_out.status.code(), Some(0), "{}", report(&o2_out));
    assert_eq!(
        text(&o2_out.stdout),
        interp_stdout,
        "C -O2 (.a/.h) differs from interpreter!\n--- interp\n{interp_stdout}\n--- C\n{}",
        text(&o2_out.stdout)
    );
    let stats_err = text(&o2_out.stderr);
    let alloc_grow = parse_stat_u64(&stats_err, "alloc_grow");
    assert_eq!(
        alloc_grow, 0,
        "expected alloc_grow == 0 under CAIMAN_STATS=1:\n{stats_err}"
    );

    // 7. Full sanitizer & strict warning check across 3 init/shutdown cycles.
    let host_san = dir.join("host_san");
    let mut link_san = Command::new(san_cc());
    link_san.args([
        "-std=c11",
        "-O0",
        "-g",
        "-ffp-contract=off",
        "-fsanitize=address,undefined",
        "-fno-sanitize-recover=undefined",
        "-fno-omit-frame-pointer",
        "-DRT_ARENA_GUARD",
        "-DRT_ARENA_GUARD_FORCE",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-I",
        path_str(&clib_dir),
        "-o",
        path_str(&host_san),
        path_str(&host_c_path),
        path_str(&c_path),
        "-lm",
    ]);
    let link_san_out = run_cmd(link_san, "compile host_san -Wall -Wextra -Werror", scaled(180));
    assert!(link_san_out.status.success(), "{}", report(&link_san_out));

    let mut run_san = Command::new(&host_san);
    run_san
        .args(["--cycles", "3"])
        .env("ASAN_OPTIONS", "detect_leaks=1");
    let san_out = run_cmd(run_san, "run host_san --cycles 3 (LSan)", scaled(180));
    assert_eq!(san_out.status.code(), Some(0), "{}", report(&san_out));
    check_no_sanitizer_findings(&text(&san_out.stderr));
    assert_eq!(
        text(&san_out.stdout),
        interp_stdout,
        "C sanitized differs from interpreter!\n--- interp\n{interp_stdout}\n--- C san\n{}",
        text(&san_out.stdout)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ieee754_edge_constants_i64_min_and_cow_mutation_safety() {
    let dir = fresh_dir("edge_constants_cow");

    let lib_src = r#"trait Scorer {
    fn score(borrow self): Int;
}

struct UsedScorer {
    weight: Int,
    bias: Int,
}

impl Scorer for UsedScorer {
    fn score(borrow self): Int {
        self.weight * 3 + self.bias
    }
}

struct UnusedScorer {
    weight: Int,
    bias: Int,
}

impl Scorer for UnusedScorer {
    fn score(borrow self): Int {
        self.weight * 99 + self.bias
    }
}

enum DeadErr {
    Closed,
}

impl Error for DeadErr {
    code: "E_DEAD_RES",
    retryable: false,
    personal: false,
}

fn dead_res_unwind_marker(h: Int): Int {
    h * 31 + 7
}

resource type DeadRes closes DeadErr {
    handle: Int,
    on_unwind(self) {
        discard dead_res_unwind_marker(self.handle);
        discard self.close();
    }
}

fn edge_floats(): Vec[Float] {
    [
        -0.0,
        0.0,
        float_from_bits(1),
        0.0 - float_from_bits(1),
        1.7976931348623157e308,
        2.2250738585072014e-308,
        -1.7976931348623157e308,
        -2.2250738585072014e-308
    ]
}

fn edge_ints(): Vec[Int] {
    [
        (-9223372036854775807 - 1),
        9223372036854775807,
        0,
        -1,
        1,
        -42,
        42,
        1000000000000
    ]
}

fn edge_i16s(): Vec[Int16] {
    [-32768, 32767, 0, -1, 1, -12345, 12345, -256]
}

fn edge_u8s(): Vec[UInt8] {
    [0, 255, 1, 127, 128, 42, 200, 13]
}

fn filled_ints(): Vec[Int] {
    vec_fill(8, -77)
}

fn built_bytes(): Bytes {
    var b = bytes_with_cap(8);
    bytes_push_be(b, 2, 0x1234);
    bytes_push_be(b, 2, 0xabcd);
    bytes_push_be(b, 4, 0x01020304);
    bytes_put_be(b, 2, 1, 0xfe);
    bytes_set(b, 3, 0xed);
    b
}

fn ro_slice_source(): Bytes {
    bytes_from_str("0123456789ABCDEF")
}

fn base_vec(): Vec[Int] {
    [10, 20, 30, 40]
}

fn base_bytes(): Bytes {
    bytes_from_str("ABCD")
}

@export(symbol: "cm_edge_float_bits")
pub fn cm_edge_float_bits(idx: Int): Int {
    let t = edge_floats();
    float_bits(t[idx])
}

@export(symbol: "cm_edge_int_at")
pub fn cm_edge_int_at(idx: Int): Int {
    let t = edge_ints();
    t[idx]
}

@export(symbol: "cm_edge_i16_at")
pub fn cm_edge_i16_at(idx: Int): Int {
    let t = edge_i16s();
    widen(t[idx])
}

@export(symbol: "cm_edge_u8_at")
pub fn cm_edge_u8_at(idx: Int): Int {
    let t = edge_u8s();
    widen(t[idx])
}

@export(symbol: "cm_filled_int_at")
pub fn cm_filled_int_at(idx: Int): Int {
    let t = filled_ints();
    t[idx]
}

@export(symbol: "cm_built_byte_at")
pub fn cm_built_byte_at(idx: Int): Int {
    let b = built_bytes();
    widen(bytes_get(b, idx))
}

@export(symbol: "cm_ro_slice_byte")
pub fn cm_ro_slice_byte(idx: Int): Int {
    let ro = ro_slice_source();
    let sl = slice(ro, 2, 4);
    if idx < 0 {
        bytes_len(sl)
    } else {
        widen(bytes_get(sl, idx))
    }
}

@export(symbol: "cm_cow_vec_test")
pub fn cm_cow_vec_test(delta: Int): Int {
    let r0 = base_vec();
    let before0 = r0[0];
    var m = base_vec();
    m[0] = 999 + delta;
    vec_push(m, 50);
    let r1 = base_vec();
    let after0 = r1[0];
    let after_len = vec_len(r1);
    before0 * 1000000 + m[0] * 1000 + m[4] * 10 + after0 + after_len * 100000000
}

@export(symbol: "cm_cow_bytes_test")
pub fn cm_cow_bytes_test(new_byte: Int): Int {
    let rb0 = base_bytes();
    let before0 = widen(bytes_get(rb0, 0));
    var mb = base_bytes();
    bytes_set(mb, 0, 90);
    var mb2 = base_bytes();
    bytes_push_be(mb2, 1, new_byte);
    let rb1 = base_bytes();
    let after0 = widen(bytes_get(rb1, 0));
    before0 * 1000000 + widen(bytes_get(mb, 0)) * 10000 + widen(bytes_get(mb2, 4)) * 100 + after0
}

@export(symbol: "cm_cow_float_test")
pub fn cm_cow_float_test(): Int {
    var mf = edge_floats();
    mf[0] = 42.0;
    let fresh = edge_floats();
    float_bits(fresh[0])
}

@export(symbol: "cm_used_scorer")
pub fn cm_used_scorer(w: Int, b: Int): Int {
    let s = UsedScorer { weight: w, bias: b };
    s.score()
}
"#;

    let lib_cm = dir.join("edge_lib.cm");
    fs::write(&lib_cm, lib_src).expect("write edge_lib.cm");

    // 1. Interpreter ground truth.
    let interp_cm = dir.join("edge_interp.cm");
    let interp_src = format!(
        r#"{lib_src}

pub fn main() {{
    var i = 0;
    while i < 8 {{ print("F", i, cm_edge_float_bits(i)); i = i + 1; }}
    i = 0;
    while i < 8 {{ print("I", i, cm_edge_int_at(i)); i = i + 1; }}
    i = 0;
    while i < 8 {{ print("I16", i, cm_edge_i16_at(i)); i = i + 1; }}
    i = 0;
    while i < 8 {{ print("U8", i, cm_edge_u8_at(i)); i = i + 1; }}
    print("FILL", cm_filled_int_at(0), cm_filled_int_at(7));
    i = 0;
    while i < 8 {{ print("B", i, cm_built_byte_at(i)); i = i + 1; }}
    print("SL_LEN", cm_ro_slice_byte(-1));
    i = 0;
    while i < 4 {{ print("SL", i, cm_ro_slice_byte(i)); i = i + 1; }}
    print("COW_V", cm_cow_vec_test(0), cm_cow_vec_test(5));
    print("COW_B", cm_cow_bytes_test(69), cm_cow_bytes_test(70));
    print("COW_F", cm_cow_float_test());
    print("SCORER", cm_used_scorer(7, 4));
}}
"#
    );
    fs::write(&interp_cm, interp_src).expect("write edge_interp.cm");
    let interp_out = run_proto(&[path_str(&interp_cm)], scaled(120));
    assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
    let interp_stdout = text(&interp_out.stdout);
    assert!(interp_stdout.contains("F 0 -9223372036854775808\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("F 1 0\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("F 2 1\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("F 3 -9223372036854775807\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("I 0 -9223372036854775808\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("I 1 9223372036854775807\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("I16 0 -32768\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("I16 1 32767\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("U8 0 0\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("U8 1 255\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("COW_F -9223372036854775808\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("SCORER 25\n"), "{interp_stdout}");

    // 2. Host C11 driver shared across `--from-mir` and AST modes.
    let host_c = dir.join("edge_host.c");
    let host_src = r#"#include "edge_lib.h"
#include <assert.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>

int main(void) {
    for (int cyc = 0; cyc < 3; cyc++) {
        cm_runtime_init();

        int64_t f0 = cm_edge_float_bits(0);
        int64_t f1 = cm_edge_float_bits(1);
        assert(f0 == INT64_MIN);
        assert(f1 == 0);
        assert(f0 != f1);
        assert(cm_edge_float_bits(2) == 1);
        assert((uint64_t)cm_edge_float_bits(3) == UINT64_C(0x8000000000000001));

        assert(cm_edge_int_at(0) == INT64_MIN);
        assert(cm_edge_int_at(1) == INT64_MAX);
        assert(cm_edge_i16_at(0) == -32768 && cm_edge_i16_at(1) == 32767);
        assert(cm_edge_u8_at(0) == 0 && cm_edge_u8_at(1) == 255);
        assert(cm_filled_int_at(0) == -77 && cm_filled_int_at(7) == -77);
        assert(cm_ro_slice_byte(-1) == 4);
        assert(cm_ro_slice_byte(0) == '2' && cm_ro_slice_byte(3) == '5');
        assert(cm_cow_float_test() == INT64_MIN);
        assert(cm_used_scorer(7, 4) == 25);

        int64_t cv0 = cm_cow_vec_test(0);
        int64_t cv1 = cm_cow_vec_test(5);
        int64_t cb0 = cm_cow_bytes_test(69);
        int64_t cb1 = cm_cow_bytes_test(70);
        int64_t cf = cm_cow_float_test();
        int64_t sc = cm_used_scorer(7, 4);

        if (cyc == 0) {
            for (int i = 0; i < 8; i++) {
                printf("F %d %" PRId64 "\n", i, cm_edge_float_bits(i));
            }
            for (int i = 0; i < 8; i++) {
                printf("I %d %" PRId64 "\n", i, cm_edge_int_at(i));
            }
            for (int i = 0; i < 8; i++) {
                printf("I16 %d %" PRId64 "\n", i, cm_edge_i16_at(i));
            }
            for (int i = 0; i < 8; i++) {
                printf("U8 %d %" PRId64 "\n", i, cm_edge_u8_at(i));
            }
            printf("FILL %" PRId64 " %" PRId64 "\n", cm_filled_int_at(0), cm_filled_int_at(7));
            for (int i = 0; i < 8; i++) {
                printf("B %d %" PRId64 "\n", i, cm_built_byte_at(i));
            }
            printf("SL_LEN %" PRId64 "\n", cm_ro_slice_byte(-1));
            for (int i = 0; i < 4; i++) {
                printf("SL %d %" PRId64 "\n", i, cm_ro_slice_byte(i));
            }
            printf("COW_V %" PRId64 " %" PRId64 "\n", cv0, cv1);
            printf("COW_B %" PRId64 " %" PRId64 "\n", cb0, cb1);
            printf("COW_F %" PRId64 "\n", cf);
            printf("SCORER %" PRId64 "\n", sc);
        }

        cm_runtime_shutdown();
    }
    return 0;
}
"#;
    fs::write(&host_c, host_src).expect("write edge_host.c");

    // 3. Test BOTH `--from-mir --emit-c-lib` and AST `--emit-c-lib`.
    let cc_san = san_cc();
    for mode in ["mir", "ast"] {
        let clib_dir = dir.join(format!("clib_{mode}"));
        let mut emit_args = vec!["--emit-c-lib", path_str(&clib_dir), path_str(&lib_cm)];
        if mode == "mir" {
            emit_args.insert(0, "--from-mir");
        }
        let emit_out = run_proto(&emit_args, scaled(120));
        assert_eq!(emit_out.status.code(), Some(0), "{mode}:\n{}", report(&emit_out));

        let c_path = clib_dir.join("edge_lib.c");
        let h_path = clib_dir.join("edge_lib.h");
        assert!(c_path.exists(), "{mode}: missing edge_lib.c");
        assert!(h_path.exists(), "{mode}: missing edge_lib.h");

        let c_text = fs::read_to_string(&c_path).expect("read edge_lib.c");
        for ro_decl in [
            "static const double __cm_ro_f64_",
            "static const int64_t __cm_ro_i64_",
            "static const int16_t __cm_ro_i16_",
            "static const uint8_t __cm_ro_u8_",
        ] {
            assert!(
                c_text.contains(ro_decl),
                "{mode}: missing `.rodata` declaration `{ro_decl}` in edge_lib.c"
            );
        }
        for stripped in [
            "UnusedScorer",
            "DeadRes",
            "dead_res_unwind_marker",
            "\nint main(",
        ] {
            assert!(
                !c_text.contains(stripped),
                "{mode}: unreachable `{stripped}` was not stripped from edge_lib.c"
            );
        }

        // 3a. Release `-O2 -ffp-contract=off -Wall -Wextra -Werror`.
        let bin_o2 = dir.join(format!("edge_o2_{mode}"));
        let mut cc_o2 = Command::new("cc");
        cc_o2.args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            path_str(&clib_dir),
            "-o",
            path_str(&bin_o2),
            path_str(&host_c),
            path_str(&c_path),
            "-lm",
        ]);
        let cc_o2_out = run_cmd(cc_o2, &format!("cc -O2 edge_lib ({mode})"), scaled(120));
        assert!(cc_o2_out.status.success(), "{mode}:\n{}", report(&cc_o2_out));

        let run_o2 = run_cmd(Command::new(&bin_o2), &format!("run edge_o2 ({mode})"), scaled(60));
        assert_eq!(run_o2.status.code(), Some(0), "{mode}:\n{}", report(&run_o2));
        assert_eq!(
            text(&run_o2.stdout),
            interp_stdout,
            "{mode} -O2 output differs from interpreter!\n--- interp\n{interp_stdout}\n--- C\n{}",
            text(&run_o2.stdout)
        );

        // 3b. Sanitized `-O0 -g -ffp-contract=off -fsanitize=address,undefined` + LSan + arena guard.
        let bin_san = dir.join(format!("edge_san_{mode}"));
        let mut cc_san_cmd = Command::new(&cc_san);
        cc_san_cmd.args([
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-fno-omit-frame-pointer",
            "-DRT_ARENA_GUARD",
            "-DRT_ARENA_GUARD_FORCE",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            path_str(&clib_dir),
            "-o",
            path_str(&bin_san),
            path_str(&host_c),
            path_str(&c_path),
            "-lm",
        ]);
        let cc_san_out = run_cmd(cc_san_cmd, &format!("cc san edge_lib ({mode})"), scaled(120));
        assert!(cc_san_out.status.success(), "{mode}:\n{}", report(&cc_san_out));

        let mut run_san_cmd = Command::new(&bin_san);
        run_san_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        let run_san = run_cmd(run_san_cmd, &format!("run edge_san ({mode})"), scaled(120));
        assert_eq!(run_san.status.code(), Some(0), "{mode}:\n{}", report(&run_san));
        check_no_sanitizer_findings(&text(&run_san.stderr));
        assert_eq!(
            text(&run_san.stdout),
            interp_stdout,
            "{mode} sanitized output differs from interpreter!\n--- interp\n{interp_stdout}\n--- C san\n{}",
            text(&run_san.stdout)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gate2_regression_u64_shift_bytes_cap_static_shadow_and_div0_guard() {
    let dir = fresh_dir("gate2_regressions");

    let lib_src = r#"static X: Int = 100;
static S: Str = "WRONG";

fn make_n(k: Int): Vec[Int] {
    vec_fill(k, k)
}

fn mk_buf(): Bytes {
    var b = bytes_with_cap(100);
    bytes_push_be(b, 4, 0x12345678);
    b
}

fn mk_loop_buf(): Bytes {
    var b = bytes_with_cap(100);
    var i = 0;
    while i < 4 {
        bytes_push_be(b, 1, i + 10);
        i = i + 1;
    }
    b
}

fn bomb(): Vec[Int] {
    var v: Vec[Int] = [];
    let x = 1 / 0;
    vec_push(v, x);
    v
}

fn same_helper(x: Int): Int {
    x * 3 + 1
}

fn same_tbl(): Vec[Int] {
    [10, 20, 30]
}

fn same_norm(x: Int): Int {
    x * x
}

struct RetryErr {
    n: Int,
}

impl Error for RetryErr {
    code: "E",
    retryable: false,
    personal: false,
}

idempotent fn attempt(): Result[RetryErr, Int] {
    Ok(7)
}

@export(symbol: "cm_u64_shr_1024")
pub fn cm_u64_shr_1024(sh: Int): UInt64 {
    let z: UInt64 = 1024 >> sh;
    z
}

@export(symbol: "cm_spare_helper")
pub fn cm_spare_helper(v: UInt8): Int {
    var b = mk_buf();
    bytes_set(b, 4, v);
    widen(bytes_get(b, 4)) * 1000 + bytes_cap(b)
}

@export(symbol: "cm_spare_inline")
pub fn cm_spare_inline(v: UInt8): Int {
    var b = bytes_with_cap(100);
    bytes_push_be(b, 4, 0x12345678);
    bytes_set(b, 4, v);
    widen(bytes_get(b, 4)) * 1000 + bytes_cap(b)
}

@export(symbol: "cm_spare_loop")
pub fn cm_spare_loop(v: UInt8): Int {
    var b = mk_loop_buf();
    bytes_set(b, 4, v);
    widen(bytes_get(b, 4)) * 1000 + bytes_cap(b)
}

@export(symbol: "cm_trunc_set")
pub fn cm_trunc_set(x: UInt8): Int {
    var b = bytes_new(10);
    bytes_truncate(b, 2);
    bytes_set(b, 2, x);
    bytes_len(b) * 10000 + widen(bytes_get(b, 2)) * 100 + bytes_cap(b)
}

@export(symbol: "cm_push3_set")
pub fn cm_push3_set(x: UInt8): Int {
    var b = bytes_new(0);
    bytes_push_be(b, 1, 1);
    bytes_push_be(b, 1, 2);
    bytes_push_be(b, 1, 3);
    bytes_set(b, 3, x);
    widen(bytes_get(b, 3)) * 100 + bytes_cap(b)
}

@export(symbol: "cm_shadow_param")
pub fn cm_shadow_param(X: Int): Int {
    let v = [X, X + 1];
    v[0] + v[1]
}

@export(symbol: "cm_shadow_local")
pub fn cm_shadow_local(n: Int): Int {
    let X = n;
    let v = [X, X + 1];
    v[0] + v[1]
}

@export(symbol: "cm_shadow_str")
pub fn cm_shadow_str(n: Int): Int {
    let S = if n == 0 { "OK" } else { "YES" };
    let b = bytes_from_str(S);
    widen(bytes_get(b, 0))
}

@export(symbol: "cm_call_shadow")
pub fn cm_call_shadow(X: Int): Int {
    let v = make_n(X);
    vec_len(v)
}

@export(symbol: "cm_guarded_bomb")
pub fn cm_guarded_bomb(flag: Bool): Int {
    if flag {
        let t = bomb();
        t[0]
    } else {
        7
    }
}

@export(symbol: "cm_same_name_ns")
pub fn cm_same_name_ns(same_helper: Int): Int {
    let a = same_helper(same_helper + 1);
    let same_tbl = 1;
    let v = same_tbl();
    var same_norm = 0;
    same_norm = same_norm(6);
    let make_n = 4;
    let vn = make_n(3);
    a + v[same_tbl] + same_norm + vec_len(vn) + make_n
}

@export(symbol: "cm_retry_same_ns")
pub fn cm_retry_same_ns(attempt: Int): Int {
    let r = match retry(attempt) {
        Ok(val) => val,
        Err(e) => e.n,
    };
    r + attempt
}
"#;

    let lib_cm = dir.join("reg_lib.cm");
    fs::write(&lib_cm, lib_src).expect("write reg_lib.cm");

    let interp_cm = dir.join("reg_interp.cm");
    let interp_src = format!(
        r#"{lib_src}

pub fn main() {{
    print("SHR", cm_u64_shr_1024(40), cm_u64_shr_1024(4));
    print("SPARE", cm_spare_helper(99), cm_spare_inline(77), cm_spare_loop(55));
    print("TRUNC", cm_trunc_set(33), cm_push3_set(44));
    print("SHADOW", cm_shadow_param(5), cm_shadow_local(5), cm_shadow_str(0), cm_shadow_str(1), cm_call_shadow(3));
    print("BOMB_OFF", cm_guarded_bomb(false));
    print("FN_NS", cm_same_name_ns(5), cm_retry_same_ns(5));
}}
"#
    );
    fs::write(&interp_cm, interp_src).expect("write reg_interp.cm");
    let interp_out = run_proto(&[path_str(&interp_cm)], scaled(120));
    assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
    let interp_stdout = text(&interp_out.stdout);
    assert!(interp_stdout.contains("SHR 0 64\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("SPARE 99100 77100 55100\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("TRUNC 33310 4404\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("SHADOW 11 11 79 89 3\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("BOMB_OFF 7\n"), "{interp_stdout}");
    assert!(interp_stdout.contains("FN_NS 82 12\n"), "{interp_stdout}");

    let host_c = dir.join("reg_host.c");
    let host_src = r#"#include "reg_lib.h"
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

int main(void) {
    for (int cyc = 0; cyc < 2; cyc++) {
        cm_runtime_init();
        uint64_t s40 = cm_u64_shr_1024(40);
        uint64_t s4 = cm_u64_shr_1024(4);
        int64_t sh = cm_spare_helper(99);
        int64_t si = cm_spare_inline(77);
        int64_t sl = cm_spare_loop(55);
        int64_t tr = cm_trunc_set(33);
        int64_t p3 = cm_push3_set(44);
        int64_t sp = cm_shadow_param(5);
        int64_t sloc = cm_shadow_local(5);
        int64_t ss0 = cm_shadow_str(0);
        int64_t ss1 = cm_shadow_str(1);
        int64_t cs = cm_call_shadow(3);
        int64_t gb = cm_guarded_bomb(false);
        int64_t fns = cm_same_name_ns(5);
        int64_t rns = cm_retry_same_ns(5);
        if (cyc == 0) {
            printf("SHR %" PRIu64 " %" PRIu64 "\n", s40, s4);
            printf("SPARE %" PRId64 " %" PRId64 " %" PRId64 "\n", sh, si, sl);
            printf("TRUNC %" PRId64 " %" PRId64 "\n", tr, p3);
            printf("SHADOW %" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n", sp, sloc, ss0, ss1, cs);
            printf("BOMB_OFF %" PRId64 "\n", gb);
            printf("FN_NS %" PRId64 " %" PRId64 "\n", fns, rns);
        }
        cm_runtime_shutdown();
    }
    return 0;
}
"#;
    fs::write(&host_c, host_src).expect("write reg_host.c");

    let cc_san = san_cc();
    for mode in ["mir", "ast"] {
        let clib_dir = dir.join(format!("clib_{mode}"));
        let mut emit_args = vec!["--emit-c-lib", path_str(&clib_dir), path_str(&lib_cm)];
        if mode == "mir" {
            emit_args.insert(0, "--from-mir");
        }
        let emit_out = run_proto(&emit_args, scaled(120));
        assert_eq!(emit_out.status.code(), Some(0), "{mode}:\n{}", report(&emit_out));

        let c_path = clib_dir.join("reg_lib.c");
        let bin_o2 = dir.join(format!("reg_o2_{mode}"));
        let mut cc_o2 = Command::new("cc");
        cc_o2.args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            path_str(&clib_dir),
            "-o",
            path_str(&bin_o2),
            path_str(&host_c),
            path_str(&c_path),
            "-lm",
        ]);
        let cc_o2_out = run_cmd(cc_o2, &format!("cc -O2 reg_lib ({mode})"), scaled(120));
        assert!(cc_o2_out.status.success(), "{mode}:\n{}", report(&cc_o2_out));

        let run_o2 = run_cmd(Command::new(&bin_o2), &format!("run reg_o2 ({mode})"), scaled(60));
        assert_eq!(run_o2.status.code(), Some(0), "{mode}:\n{}", report(&run_o2));
        assert_eq!(text(&run_o2.stdout), interp_stdout, "{mode} -O2 mismatch");

        let bin_san = dir.join(format!("reg_san_{mode}"));
        let mut cc_san_cmd = Command::new(&cc_san);
        cc_san_cmd.args([
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-fno-omit-frame-pointer",
            "-DRT_ARENA_GUARD",
            "-DRT_ARENA_GUARD_FORCE",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            path_str(&clib_dir),
            "-o",
            path_str(&bin_san),
            path_str(&host_c),
            path_str(&c_path),
            "-lm",
        ]);
        let cc_san_out = run_cmd(cc_san_cmd, &format!("cc san reg_lib ({mode})"), scaled(120));
        assert!(cc_san_out.status.success(), "{mode}:\n{}", report(&cc_san_out));

        let mut run_san_cmd = Command::new(&bin_san);
        run_san_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        let run_san = run_cmd(run_san_cmd, &format!("run reg_san ({mode})"), scaled(120));
        assert_eq!(run_san.status.code(), Some(0), "{mode}:\n{}", report(&run_san));
        check_no_sanitizer_findings(&text(&run_san.stderr));
        assert_eq!(text(&run_san.stdout), interp_stdout, "{mode} san mismatch");
    }

    let _ = fs::remove_dir_all(&dir);
}
