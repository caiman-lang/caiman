//! E2E tests for `@export`, `--emit-lib`, and `--emit-c-lib` (`B-2389`, lane 184).
//! Covers library builds without `fn main()`, `--from-mir` and AST parity, `std/mlscore` scoring from
//! host C (ASan+UBSan+LSan and `-O2 -ffp-contract=off`), Python `ctypes`, static archives (`.a` via `ar rcs`),
//! `var Bytes` bounded copy-out + `RT_BYTES_ARENA_CHK`, symbol visibility/collision avoidance, and runtime stops.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run_proto(args: &[&str], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_cmd(mut cmd: Command, what: &str, limit: Duration) -> Output {
    output_within(&mut cmd, limit, what).unwrap_or_else(|e| panic!("{e}"))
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

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo_root().join("scratch").join("export_c_lib").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn write_file(path: &Path, contents: &str) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)
            .unwrap_or_else(|e| panic!("cannot create {}: {e}", p.display()));
    }
    std::fs::write(path, contents)
        .unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("UTF-8 path")
}

/// Returns the host C compiler used for sanitizer tests (Homebrew LLVM clang via `tools/macos/bin/cc`
/// on macOS so LeakSanitizer is supported, else `cc`).
fn san_cc() -> PathBuf {
    if cfg!(target_os = "macos") {
        let p = repo_root().join("tools/macos/bin/cc");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cc")
}

/// Pure-Caiman library source importing `std.mlscore`, exposing scalars, `Float`, `borrow Bytes`,
/// `borrow Str`, `var Bytes`, and `Unit` result, with NO `fn main()`.
const MLSCORE_LIB_CM: &str = r#"import std.mlscore;

@export(symbol: "cm_add_mul")
pub fn add_mul(a: Int, b: Float): Float {
    float(a) * 1.5 + b
}

@export(symbol: "cm_score_linear")
pub fn score_linear(model_txt: borrow Bytes, feat_be: borrow Bytes, n_feat: Int): Float {
    let r = ml_parse(model_txt);
    match r {
        Ok(m) => {
            var x: Vec[Float] = [];
            var i = 0;
            while i < n_feat {
                let bits = widen(bytes_get_i64(feat_be, i * 8));
                vec_push(x, float_from_bits(bits));
                i = i + 1;
            }
            ml_score1(m, x)
        }
        Err(_) => 0.0 / 0.0,
    }
}

@export(symbol: "cm_str_bytes_mix")
pub fn str_bytes_mix(tag: borrow Str, raw: borrow Bytes): Int {
    let n = len(tag);
    let m = bytes_len(raw);
    if m > 0 {
        n * 100 + widen(bytes_get(raw, 0)) + m
    } else {
        n * 100
    }
}

@export(symbol: "cm_fill_bytes")
pub fn fill_bytes(dst: var Bytes, fill_byte: Int, count: Int): Int {
    var i = 0;
    while i < count {
        bytes_push_be(dst, 1, fill_byte);
        i = i + 1;
    }
    bytes_len(dst)
}

@export(symbol: "cm_touch_unit")
pub fn touch_unit(dst: var Bytes, v: Int) {
    if bytes_len(dst) > 0 {
        bytes_put_be(dst, 0, 1, v);
    }
}

@export(symbol: "cm_sum_i64")
pub fn sum_i64(values: borrow Bytes, n: Int): Int {
    var acc = 0;
    var i = 0;
    while i < n {
        acc = acc + widen(bytes_get_i64(values, i * 8));
        i = i + 1;
    }
    acc
}
"#;

#[test]
fn emit_lib_and_emit_c_lib_without_main_and_error_without_exports() {
    let dir = fresh_dir("cli_modes");
    let lib_cm = dir.join("kernels.cm");
    write_file(&lib_cm, MLSCORE_LIB_CM);

    // 1. --emit-lib (AST and --from-mir, in both argument positions)
    for (sub, args) in [
        ("ast", vec!["--emit-lib", path_str(&lib_cm), "--out-dir"]),
        ("mir_before", vec!["--from-mir", "--emit-lib", path_str(&lib_cm), "--out-dir"]),
        ("mir_after", vec!["--emit-lib", "--from-mir", path_str(&lib_cm), "--out-dir"]),
    ] {
        let out_dir = dir.join(format!("lib_{sub}"));
        let mut full = args;
        full.push(path_str(&out_dir));
        let out = run_proto(&full, scaled(180));
        assert_eq!(out.status.code(), Some(0), "{sub}:\n{}", report(&out));
        assert!(out_dir.join("kernels.c").exists(), "{sub}: missing kernels.c");
        assert!(out_dir.join("kernels.h").exists(), "{sub}: missing kernels.h");
        assert!(out_dir.join("libkernels.so").exists(), "{sub}: missing libkernels.so");

        let h = std::fs::read_to_string(out_dir.join("kernels.h")).unwrap();
        assert!(h.contains("#ifndef KERNELS_H") && h.contains("#define KERNELS_H"), "{h}");
        assert!(h.contains("void cm_runtime_init(void);"), "{h}");
        assert!(h.contains("void cm_runtime_shutdown(void);"), "{h}");
        assert!(h.contains("double cm_add_mul(int64_t a, double b);"), "{h}");
        assert!(h.contains("double cm_score_linear(const uint8_t* model_txt, size_t model_txt_n, const uint8_t* feat_be, size_t feat_be_n, int64_t n_feat);"), "{h}");
        assert!(h.contains("int64_t cm_str_bytes_mix(const char* tag, size_t tag_n, const uint8_t* raw, size_t raw_n);"), "{h}");
        assert!(h.contains("int64_t cm_fill_bytes(uint8_t* dst, size_t dst_n, int64_t fill_byte, int64_t count);"), "{h}");
        assert!(h.contains("void cm_touch_unit(uint8_t* dst, size_t dst_n, int64_t v);"), "{h}");

        let c = std::fs::read_to_string(out_dir.join("kernels.c")).unwrap();
        assert!(!c.contains("\nint main("), "{sub}: library C must not define main()");
        assert!(c.contains("CM_EXPORT_VIS"), "{sub}: missing CM_EXPORT_VIS");
        assert!(c.contains("__cm_impl_"), "{sub}: missing __cm_impl_ disambiguation");

        // Symbol visibility check: exported symbols only, no `main`, no `__cm_impl_*`.
        let so_path = out_dir.join("libkernels.so");
        let nm_args: &[&str] = if cfg!(target_os = "macos") {
            &["-gU", path_str(&so_path)]
        } else {
            &["-D", "--defined-only", path_str(&so_path)]
        };
        let mut nm_cmd = Command::new("nm");
        nm_cmd.args(nm_args);
        let nm = run_cmd(nm_cmd, "nm", scaled(30));
        assert!(nm.status.success(), "{}", report(&nm));
        let syms = text(&nm.stdout);
        for want in ["cm_runtime_init", "cm_runtime_shutdown", "cm_add_mul", "cm_score_linear", "cm_str_bytes_mix", "cm_fill_bytes", "cm_touch_unit", "cm_sum_i64"] {
            assert!(syms.contains(want), "missing exported symbol {want} in:\n{syms}");
        }
        assert!(!syms.contains("__cm_impl_"), "internal symbol leaked in dynsym:\n{syms}");
        assert!(!syms.lines().any(|l| l.ends_with(" main") || l.ends_with(" _main")), "main leaked:\n{syms}");
    }

    // 2. --emit-c-lib <out_dir> <file.cm> and <file.cm> --out-dir <out_dir>
    let c_dir_1 = dir.join("clib_pos");
    let out1 = run_proto(
        &["--from-mir", "--emit-c-lib", path_str(&c_dir_1), path_str(&lib_cm)],
        scaled(120),
    );
    assert_eq!(out1.status.code(), Some(0), "{}", report(&out1));
    assert!(c_dir_1.join("kernels.c").exists() && c_dir_1.join("kernels.h").exists());
    assert!(!c_dir_1.join("libkernels.so").exists());

    let c_dir_2 = dir.join("clib_flag");
    let out2 = run_proto(
        &["--emit-c-lib", "--from-mir", path_str(&lib_cm), "--out-dir", path_str(&c_dir_2)],
        scaled(120),
    );
    assert_eq!(out2.status.code(), Some(0), "{}", report(&out2));
    assert_eq!(
        std::fs::read_to_string(c_dir_1.join("kernels.c")).unwrap(),
        std::fs::read_to_string(c_dir_2.join("kernels.c")).unwrap(),
    );

    // 3. Error naming file when no @export exists
    let no_exp = dir.join("no_exports.cm");
    write_file(&no_exp, "pub fn main() { print(1); }\n");
    for args in [
        vec!["--emit-lib", path_str(&no_exp), "--out-dir", path_str(&dir)],
        vec!["--emit-c-lib", path_str(&dir), path_str(&no_exp)],
        vec!["--from-mir", "--emit-c-lib", path_str(&dir), path_str(&no_exp)],
    ] {
        let bad = run_proto(&args, scaled(60));
        assert_eq!(bad.status.code(), Some(1), "{}", report(&bad));
        assert!(text(&bad.stderr).contains("no_exports.cm"), "{}", report(&bad));
    }
}

#[test]
fn dual_use_file_with_foreign_main_prunes_to_pure_exports_under_from_mir() {
    let dir = fresh_dir("dual_use_prune");
    let pkg = dir.join("pkg");
    write_file(
        &pkg.join("caiman.toml"),
        "package = \"dual\"\nlayer = 2\n[foreign.Libm]\nlink = \"m\"\nheader = \"math.h\"\n",
    );
    let cm = pkg.join("dual.cm");
    write_file(
        &cm,
        r#"@foreign(lib: Libm, reason: "pure")
fn cos(x: Float): Float with Foreign[Libm] { 1.0 }

fn unused_foreign_helper(x: Float): Float with Foreign[Libm] {
    cos(x)
}

@export(symbol: "cm_pure_poly")
pub fn pure_poly(x: Float): Float {
    x * x + 2.0 * x + 1.0
}

fn main() with Foreign[Libm] {
    print(unused_foreign_helper(0.0), pure_poly(3.0));
}
"#,
    );

    let out_dir = dir.join("out");
    let out = run_proto(&["--from-mir", "--emit-lib", path_str(&cm), "--out-dir", path_str(&out_dir)], scaled(120));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let c = std::fs::read_to_string(out_dir.join("dual.c")).unwrap();
    assert!(!c.contains("unused_foreign_helper"), "unreached helper was not pruned");
    assert!(!c.contains("\nint main("), "main must not be emitted in library mode");
    assert!(c.contains("cm_pure_poly"));
}

#[test]
fn symbol_collision_avoidance_when_export_matches_mangled_name() {
    let dir = fresh_dir("collision");
    let cm = dir.join("cm.cm");
    // Module stem is `cm`, function name is `add`, so default mangle_names would produce `cm__add`.
    // Exporting with symbol `"cm__add"` must NOT collide with internal C function name.
    write_file(
        &cm,
        "@export(symbol: \"cm__add\")\npub fn add(x: Int, y: Int): Int { x + y }\n",
    );
    let out_dir = dir.join("out");
    let out = run_proto(&["--from-mir", "--emit-lib", path_str(&cm), "--out-dir", path_str(&out_dir)], scaled(120));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
}

#[test]
fn host_c_asan_lsan_and_o2_fp_pin_plus_static_archive_and_interp_parity() {
    let dir = fresh_dir("host_c_and_archive");
    let lib_cm = dir.join("scorer.cm");
    write_file(&lib_cm, MLSCORE_LIB_CM);

    // Also create a dual-use Caiman script importing the same functions to get exact interpreter reference values.
    let interp_cm = dir.join("interp_ref.cm");
    write_file(
        &interp_cm,
        &format!(
            "{}\npub fn main() {{\n\
                let model = bytes_from_str(\"caiman-model 1\\nkind linear\\nfeatures 2\\noutputs 1\\nlink identity\\nweights\\nw 0 1.5 -2.25\\nbias 0.5\\nend\\n\");\n\
                var feat = bytes_new(16);\n\
                bytes_put_be(feat, 0, 8, float_bits(3.0));\n\
                bytes_put_be(feat, 8, 8, float_bits(-1.25));\n\
                let s = score_linear(model, feat, 2);\n\
                print(float_bits(add_mul(7, -0.25)));\n\
                print(float_bits(s));\n\
                print(str_bytes_mix(\"abc\", bytes_from_str(\"Z!\")));\n\
                var out = bytes_new(0);\n\
                print(fill_bytes(out, 0x41, 4), bytes_len(out));\n\
            }}\n",
            MLSCORE_LIB_CM.replace("@export(symbol: ", "// ")
                .lines()
                .filter(|l| !l.starts_with("// \""))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    let interp_out = run_proto(&[path_str(&interp_cm)], scaled(60));
    assert_eq!(interp_out.status.code(), Some(0), "{}", report(&interp_out));
    let interp_text = text(&interp_out.stdout);
    let interp_lines: Vec<&str> = interp_text.lines().collect();
    assert_eq!(interp_lines.len(), 4, "{}", report(&interp_out));
    let want_add_mul_bits: i64 = interp_lines[0].parse().unwrap();
    let want_score_bits: i64 = interp_lines[1].parse().unwrap();
    let want_mix: i64 = interp_lines[2].parse().unwrap();

    // Emit both AST and --from-mir C libraries and test both in host C (ASan+UBSan+LSan, -O2 -ffp-contract=off, and static .a).
    let host_c = dir.join("host.c");
    write_file(
        &host_c,
        &format!(
            r#"#include "scorer.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <assert.h>

static uint64_t fbits(double x) {{
    uint64_t u;
    memcpy(&u, &x, sizeof u);
    return u;
}}

static void put_be64(uint8_t* p, uint64_t u) {{
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)(u >> (8 * (7 - i)));
}}

int main(void) {{
    // Idempotent init
    cm_runtime_init();
    cm_runtime_init();

    double am = cm_add_mul(7, -0.25);
    assert((int64_t)fbits(am) == {want_add_mul_bits}LL);

    const char* model = "caiman-model 1\nkind linear\nfeatures 2\noutputs 1\nlink identity\nweights\nw 0 1.5 -2.25\nbias 0.5\nend\n";
    uint8_t feat[16];
    put_be64(feat, fbits(3.0));
    put_be64(feat + 8, fbits(-1.25));
    double sc = cm_score_linear((const uint8_t*)model, strlen(model), feat, sizeof feat, 2);
    assert(sc == sc);
    assert((int64_t)fbits(sc) == {want_score_bits}LL);

    int64_t mix = cm_str_bytes_mix("abc", 3, (const uint8_t*)"Z!", 2);
    assert(mix == {want_mix}LL);
    assert(cm_str_bytes_mix("", 0, NULL, 0) == 0);

    // var Bytes bounded copy-out:
    // Case A: caller buffer (4 bytes) smaller than what Caiman appends (4 + 6 = 10 bytes) -> bounded to 4 bytes, returns 10
    uint8_t small_buf[4] = {{ 0x10, 0x20, 0x30, 0x40 }};
    int64_t new_len = cm_fill_bytes(small_buf, 4, 0x41, 6);
    assert(new_len == 10);
    assert(small_buf[0] == 0x10 && small_buf[1] == 0x20 && small_buf[2] == 0x30 && small_buf[3] == 0x40);

    // Case B: empty buffer (0) with count=4 -> grows inside Caiman to 4, caller cap is 0 -> no OOB write
    assert(cm_fill_bytes(NULL, 0, 0x41, 4) == 4);

    // Case C: var Bytes in-place mutation (Unit return)
    uint8_t mut_buf[3] = {{ 1, 2, 3 }};
    cm_touch_unit(mut_buf, 3, 99);
    assert(mut_buf[0] == 99 && mut_buf[1] == 2 && mut_buf[2] == 3);

    // Case D: large buffer (1 MiB) sum_i64
    size_t n_elems = 131072; // 131072 * 8 = 1 MiB
    uint8_t* big = (uint8_t*)malloc(n_elems * 8);
    assert(big != NULL);
    int64_t expected_sum = 0;
    for (size_t i = 0; i < n_elems; i++) {{
        int64_t v = (int64_t)(i % 97) - 40;
        put_be64(big + i * 8, (uint64_t)v);
        expected_sum += v;
    }}
    assert(cm_sum_i64(big, n_elems * 8, (int64_t)n_elems) == expected_sum);
    free(big);

    // Shutdown + re-init + shutdown (0 leaks under LSan)
    cm_runtime_shutdown();
    cm_runtime_shutdown();
    cm_runtime_init();
    assert((int64_t)fbits(cm_add_mul(7, -0.25)) == {want_add_mul_bits}LL);
    cm_runtime_shutdown();

    printf("HOST_OK\n");
    return 0;
}}
"#,
        ),
    );

    let cc_san = san_cc();
    for mode in ["mir", "ast"] {
        let c_dir = dir.join(format!("clib_{mode}"));
        let mut emit_args = vec!["--emit-c-lib", path_str(&c_dir), path_str(&lib_cm)];
        if mode == "mir" {
            emit_args.insert(0, "--from-mir");
        }
        let emit_out = run_proto(&emit_args, scaled(120));
        assert_eq!(emit_out.status.code(), Some(0), "{mode}:\n{}", report(&emit_out));

        // 1) Sanitized host binary (ASan + UBSan + LSan + RT_ARENA_GUARD_FORCE)
        let san_bin = dir.join(format!("host_san_{mode}"));
        let mut cc_cmd = Command::new(&cc_san);
        cc_cmd.args([
            "-std=c11",
            "-O0",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-omit-frame-pointer",
            "-DRT_ARENA_GUARD_FORCE",
            "-ffp-contract=off",
            "-I",
            path_str(&c_dir),
            "-o",
            path_str(&san_bin),
            path_str(&host_c),
            path_str(&c_dir.join("scorer.c")),
            "-lm",
        ]);
        let cc_out = run_cmd(cc_cmd, "cc san", scaled(120));
        assert!(cc_out.status.success(), "{mode}:\n{}", report(&cc_out));
        let mut run_san_cmd = Command::new(&san_bin);
        run_san_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        let run_san = run_cmd(run_san_cmd, "run san", scaled(120));
        assert_eq!(run_san.status.code(), Some(0), "{mode}:\n{}", report(&run_san));
        assert_eq!(text(&run_san.stdout).trim(), "HOST_OK", "{mode}:\n{}", report(&run_san));
        let err = text(&run_san.stderr);
        for bad in ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"] {
            assert!(!err.contains(bad), "{mode} sanitizer hit {bad}:\n{}", report(&run_san));
        }

        // 2) Release -O2 -ffp-contract=off static archive `.a` via `ar rcs`
        let obj = dir.join(format!("scorer_{mode}.o"));
        let archive = dir.join(format!("libscorer_{mode}.a"));
        let rel_bin = dir.join(format!("host_rel_{mode}"));
        let mut compile_o_cmd = Command::new("cc");
        compile_o_cmd.args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-fvisibility=hidden",
            "-c",
            path_str(&c_dir.join("scorer.c")),
            "-o",
            path_str(&obj),
        ]);
        let compile_o = run_cmd(compile_o_cmd, "cc -c", scaled(120));
        assert!(compile_o.status.success(), "{mode}:\n{}", report(&compile_o));
        let mut ar_cmd = Command::new("ar");
        ar_cmd.args(["rcs", path_str(&archive), path_str(&obj)]);
        let ar_out = run_cmd(ar_cmd, "ar rcs", scaled(60));
        assert!(ar_out.status.success(), "{mode}:\n{}", report(&ar_out));
        let mut link_a_cmd = Command::new("cc");
        link_a_cmd.args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-I",
            path_str(&c_dir),
            "-o",
            path_str(&rel_bin),
            path_str(&host_c),
            path_str(&archive),
            "-lm",
        ]);
        let link_a = run_cmd(link_a_cmd, "link .a", scaled(120));
        assert!(link_a.status.success(), "{mode}:\n{}", report(&link_a));
        let run_rel = run_cmd(Command::new(&rel_bin), "run .a", scaled(60));
        assert_eq!(run_rel.status.code(), Some(0), "{mode}:\n{}", report(&run_rel));
        assert_eq!(text(&run_rel.stdout).trim(), "HOST_OK", "{mode}:\n{}", report(&run_rel));
    }
}

#[test]
fn python_ctypes_calls_emitted_shared_library() {
    let dir = fresh_dir("python_ctypes");
    let cm = dir.join("pykernels.cm");
    write_file(&cm, MLSCORE_LIB_CM);

    let out = run_proto(
        &["--from-mir", "--emit-lib", path_str(&cm), "--out-dir", path_str(&dir)],
        scaled(180),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));

    let so = dir.join("libpykernels.so");
    let py = dir.join("drive.py");
    write_file(
        &py,
        r#"import ctypes, struct, sys

lib = ctypes.CDLL(sys.argv[1])
lib.cm_runtime_init.argtypes = []
lib.cm_runtime_init.restype = None
lib.cm_runtime_shutdown.argtypes = []
lib.cm_runtime_shutdown.restype = None

lib.cm_add_mul.argtypes = [ctypes.c_int64, ctypes.c_double]
lib.cm_add_mul.restype = ctypes.c_double

lib.cm_score_linear.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int64]
lib.cm_score_linear.restype = ctypes.c_double

lib.cm_str_bytes_mix.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_size_t]
lib.cm_str_bytes_mix.restype = ctypes.c_int64

lib.cm_touch_unit.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int64]
lib.cm_touch_unit.restype = None

lib.cm_sum_i64.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int64]
lib.cm_sum_i64.restype = ctypes.c_int64

lib.cm_runtime_init()
lib.cm_runtime_init()

assert lib.cm_add_mul(4, 1.25) == 4 * 1.5 + 1.25

model = b"caiman-model 1\nkind linear\nfeatures 2\noutputs 1\nlink identity\nweights\nw 0 2.0 -0.5\nbias 1.0\nend\n"
feat = struct.pack(">dd", 3.0, 4.0)
assert lib.cm_score_linear(model, len(model), feat, len(feat), 2) == 5.0

assert lib.cm_str_bytes_mix(b"hi", 2, b"A", 1) == 2 * 100 + ord("A") + 1

buf = ctypes.create_string_buffer(b"\x01\x02\x03", 3)
lib.cm_touch_unit(buf, 3, 77)
assert buf.raw == bytes([77, 2, 3])

vals = struct.pack(">4q", 5, 6, 7, 8)
assert lib.cm_sum_i64(vals, len(vals), 4) == 26
assert lib.cm_sum_i64(b"", 0, 0) == 0

lib.cm_runtime_shutdown()
print("PY_OK")
"#,
    );
    let mut py_cmd = Command::new("python3");
    py_cmd.args([path_str(&py), path_str(&so)]);
    let py_out = run_cmd(py_cmd, "python3 ctypes", scaled(60));
    assert_eq!(py_out.status.code(), Some(0), "{}", report(&py_out));
    assert_eq!(text(&py_out.stdout).trim(), "PY_OK", "{}", report(&py_out));
}

#[test]
fn runtime_stop_inside_export_exits_1_with_stderr_message() {
    let dir = fresh_dir("runtime_stops");
    let cm = dir.join("stops.cm");
    write_file(
        &cm,
        r#"@export(symbol: "cm_oob")
pub fn oob(b: borrow Bytes, idx: Int): Int {
    widen(bytes_get(b, idx))
}

@export(symbol: "cm_take_str")
pub fn take_str(s: borrow Str): Int {
    len(s)
}
"#,
    );
    let out = run_proto(
        &["--from-mir", "--emit-c-lib", path_str(&dir), path_str(&cm)],
        scaled(120),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));

    let host_c = dir.join("stop_host.c");
    write_file(
        &host_c,
        r#"#include "stops.h"
#include <string.h>
#include <stdint.h>

int main(int argc, char** argv) {
    cm_runtime_init();
    if (argc < 2) return 2;
    if (strcmp(argv[1], "oversize") == 0) {
        uint8_t dummy = 0;
        cm_oob(&dummy, ((size_t)1 << 28) + 1, 0);
    } else if (strcmp(argv[1], "null_nonzero") == 0) {
        cm_oob(NULL, 4, 0);
    } else if (strcmp(argv[1], "bad_utf8") == 0) {
        const char bad[2] = { (char)0xff, (char)0xfe };
        cm_take_str(bad, 2);
    } else if (strcmp(argv[1], "oob") == 0) {
        uint8_t buf[2] = { 1, 2 };
        cm_oob(buf, 2, 5);
    }
    cm_runtime_shutdown();
    return 0;
}
"#,
    );
    let bin = dir.join("stop_host");
    let mut cc_cmd = Command::new("cc");
    cc_cmd.args([
        "-std=c11",
        "-O2",
        "-ffp-contract=off",
        "-I",
        path_str(&dir),
        "-o",
        path_str(&bin),
        path_str(&host_c),
        path_str(&dir.join("stops.c")),
        "-lm",
    ]);
    let cc_out = run_cmd(cc_cmd, "cc stop_host", scaled(120));
    assert!(cc_out.status.success(), "{}", report(&cc_out));

    for (arg, needle) in [
        ("oversize", "bytes size out of range"),
        ("null_nonzero", "null pointer"),
        ("bad_utf8", "UTF-8"),
        ("oob", "bytes index out of range"),
    ] {
        let mut r_cmd = Command::new(&bin);
        r_cmd.arg(arg);
        let r = run_cmd(r_cmd, arg, scaled(30));
        assert_eq!(r.status.code(), Some(1), "{arg}:\n{}", report(&r));
        assert!(
            text(&r.stderr).contains(needle),
            "{arg}: expected `{needle}` in stderr:\n{}",
            report(&r)
        );
    }
}

#[test]
fn emit_c_lib_vec_fill_zero_compiles_both_ast_and_mir() {
    let cm_src = r#"@export(symbol: "cm_zero_vec_sum")
pub fn zero_vec_sum(n: Int): Int {
    var vi = vec_fill(n, 0);
    var vf = vec_fill(n, 0.0);
    if n > 0 {
        vi[0] = 7;
        vf[0] = 2.0;
    }
    vec_len(vi) + vec_len(vf) + (if n > 0 { vi[0] + to_int(vf[0]) } else { 0 })
}
"#;
    let host_c = r#"#include <assert.h>
#include <stdint.h>
#include "zfill.h"

int main(void) {
    cm_runtime_init();
    assert(cm_zero_vec_sum(0) == 0);
    assert(cm_zero_vec_sum(16) == 41);
    cm_runtime_shutdown();
    return 0;
}
"#;
    for (tag, from_mir) in [("ast", false), ("mir", true)] {
        let dir = fresh_dir(&format!("vec_fill_zero_{tag}"));
        let cm_path = dir.join("zfill.cm");
        let host_path = dir.join("host.c");
        write_file(&cm_path, cm_src);
        write_file(&host_path, host_c);

        let mut args = vec![];
        if from_mir {
            args.push("--from-mir");
        }
        args.push("--emit-c-lib");
        args.push(path_str(&dir));
        args.push(path_str(&cm_path));
        let emit = run_proto(&args, scaled(120));
        assert!(emit.status.success(), "{tag} emit:\n{}", report(&emit));

        let bin = dir.join("host");
        let mut cc_cmd = Command::new(san_cc());
        cc_cmd.args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined,address",
            "-I",
            path_str(&dir),
            "-o",
            path_str(&bin),
            path_str(&host_path),
            path_str(&dir.join("zfill.c")),
            "-lm",
        ]);
        let cc_out = run_cmd(cc_cmd, &format!("cc {tag}"), scaled(120));
        assert!(cc_out.status.success(), "{tag} cc:\n{}", report(&cc_out));

        let mut r_cmd = Command::new(&bin);
        r_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        let run_out = run_cmd(r_cmd, &format!("run {tag}"), scaled(30));
        assert!(
            run_out.status.success(),
            "{tag} run:\n{}",
            report(&run_out)
        );
    }
}
