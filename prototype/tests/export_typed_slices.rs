//! E2E tests for Stage F1.5 zero-copy typed numeric slices (`borrow`/`var Slice[Float|Int]`)
//! across `@export` (`B-2486`, `docs/spec/STD_EXPORT_C_LIB.md`).
//!
//! Covers:
//! 1. Dual-engine parity across interpreter, `--run-mir`, `--run-c`, `--from-mir --run-c`,
//!    and freestanding C11 libraries (`--from-mir --emit-c-lib`, AST `--emit-c-lib`, `--emit-lib`).
//! 2. Compile-fail negative matrix (`E0105`, `E1505`, `E0203`, `E0113`, `E0101`, `E0112`, `E1401`, `E0118`).
//! 3. Runtime safety (`(NULL, 0)`, null non-empty, oversize, negative/OOB read/write/swap),
//!    zero-allocation proof (`rt_stat_get` deltas + `CAIMAN_STATS=1`), and 10,000-iteration
//!    ASan+UBSan+LSan (`detect_leaks=1`) harness on both `--from-mir` and AST backends.
//! 4. Release `-O2 -ffp-contract=off` latency benchmarks (`< 0.50 us/call` for 24fx10 L3 GBDT + linear,
//!    `< 5.0 us/call` for 16fx10 2-block Wide & Deep residual scorer with caller `var Slice[Float]` scratch)
//!    with 0 heap allocations and bit-exact `float_bits` parity against the Caiman interpreter.

mod common;

use common::{output_within, sanitizer_setup_error, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// Strict C11 warning flags used across all emitted library `.c` files, generated `<stem>.h` headers,
/// and handwritten C11 drivers (zero `-Wno-*` waivers).
const EMITTED_C_WARN_FLAGS: &[&str] = &["-Wall", "-Wextra", "-Werror"];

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
    let dir = repo_root()
        .join("scratch")
        .join("export_typed_slices")
        .join(name);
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

fn assert_no_san_findings(context: &str, out: &Output) {
    let err = text(&out.stderr);
    if let Some(msg) = sanitizer_setup_error(&err) {
        panic!("{context}: {msg}\n{}", report(out));
    }
    for bad in [
        "AddressSanitizer",
        "LeakSanitizer",
        "runtime error:",
        "UndefinedBehaviorSanitizer",
    ] {
        assert!(
            !err.contains(bad),
            "{context}: sanitizer hit `{bad}`:\n{}",
            report(out)
        );
    }
}

/// Compiles a freestanding emitted library `.c` (or stats-probe wrapper `#include`ing it) into an object
/// file and a handwritten C11 driver with strict `-std=c11 -O2 -ffp-contract=off -Wall -Wextra -Werror`
/// (zero waivers on `<stem>.h` and the driver), then links the executable.
fn build_o2_c11(
    lib_c: &Path,
    include_dir: &Path,
    driver_c: &Path,
    out_bin: &Path,
    work_dir: &Path,
    tag: &str,
) {
    let lib_obj = work_dir.join(format!("{tag}_lib.o"));
    let drv_obj = work_dir.join(format!("{tag}_drv.o"));

    let mut cc_lib = Command::new("cc");
    cc_lib
        .args([
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-fvisibility=hidden",
        ])
        .args(EMITTED_C_WARN_FLAGS)
        .args([
            "-I",
            path_str(include_dir),
            "-c",
            path_str(lib_c),
            "-o",
            path_str(&lib_obj),
        ]);
    let lib_out = run_cmd(cc_lib, &format!("cc -O2 lib ({tag})"), scaled(180));
    assert!(lib_out.status.success(), "{tag} lib:\n{}", report(&lib_out));

    let mut cc_drv = Command::new("cc");
    cc_drv.args([
        "-std=c11",
        "-O2",
        "-ffp-contract=off",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-I",
        path_str(include_dir),
        "-c",
        path_str(driver_c),
        "-o",
        path_str(&drv_obj),
    ]);
    let drv_out = run_cmd(cc_drv, &format!("cc -O2 driver ({tag})"), scaled(120));
    assert!(drv_out.status.success(), "{tag} driver:\n{}", report(&drv_out));

    let mut link = Command::new("cc");
    link.args([
        "-std=c11",
        "-O2",
        "-ffp-contract=off",
        "-o",
        path_str(out_bin),
        path_str(&drv_obj),
        path_str(&lib_obj),
        "-lm",
    ]);
    let link_out = run_cmd(link, &format!("link -O2 ({tag})"), scaled(120));
    assert!(link_out.status.success(), "{tag} link:\n{}", report(&link_out));
}

/// Compiles with exact Gate 4 ASan+UBSan flags (`-std=c11 -O0 -g -ffp-contract=off
/// -fsanitize=address,undefined -fno-sanitize-recover=undefined -Wall -Wextra -Werror
/// -fno-omit-frame-pointer`), enforcing zero warning waivers on `<stem>.h` and the handwritten C11 driver.
fn build_san_c11(
    cc_san: &Path,
    lib_c: &Path,
    include_dir: &Path,
    driver_c: &Path,
    out_bin: &Path,
    work_dir: &Path,
    tag: &str,
) {
    let lib_obj = work_dir.join(format!("{tag}_lib_san.o"));
    let drv_obj = work_dir.join(format!("{tag}_drv_san.o"));

    let mut cc_lib = Command::new(cc_san);
    cc_lib
        .args([
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-fno-omit-frame-pointer",
        ])
        .args(EMITTED_C_WARN_FLAGS)
        .args([
            "-I",
            path_str(include_dir),
            "-c",
            path_str(lib_c),
            "-o",
            path_str(&lib_obj),
        ]);
    let lib_out = run_cmd(cc_lib, &format!("cc san lib ({tag})"), scaled(180));
    assert!(lib_out.status.success(), "{tag} san lib:\n{}", report(&lib_out));

    let mut cc_drv = Command::new(cc_san);
    cc_drv.args([
        "-std=c11",
        "-O0",
        "-g",
        "-ffp-contract=off",
        "-fsanitize=address,undefined",
        "-fno-sanitize-recover=undefined",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-fno-omit-frame-pointer",
        "-I",
        path_str(include_dir),
        "-c",
        path_str(driver_c),
        "-o",
        path_str(&drv_obj),
    ]);
    let drv_out = run_cmd(cc_drv, &format!("cc san driver ({tag})"), scaled(120));
    assert!(drv_out.status.success(), "{tag} san driver:\n{}", report(&drv_out));

    let mut link = Command::new(cc_san);
    link.args([
        "-std=c11",
        "-O0",
        "-g",
        "-ffp-contract=off",
        "-fsanitize=address,undefined",
        "-fno-sanitize-recover=undefined",
        "-fno-omit-frame-pointer",
        "-o",
        path_str(out_bin),
        path_str(&drv_obj),
        path_str(&lib_obj),
        "-lm",
    ]);
    let link_out = run_cmd(link, &format!("link san ({tag})"), scaled(120));
    assert!(link_out.status.success(), "{tag} san link:\n{}", report(&link_out));
}

// ============================================================================
// 1. Dual-engine parity across interpreter, --run-mir, --run-c, --from-mir --run-c,
//    and freestanding C11 libraries (--from-mir and AST)
// ============================================================================

const PARITY_DUAL_CM: &str = r#"fn helper_sum_f64(xs: borrow Slice[Float]): Float {
    var acc = 0.0;
    var i = 0;
    let n = vec_len(xs);
    while i < n {
        acc = acc + xs[i];
        i = i + 1;
    }
    acc
}

fn helper_weighted_vec_f64(xs: borrow Vec[Float], w: Float): Float {
    var acc = 0.0;
    var i = 0;
    let n = vec_len(xs);
    while i < n {
        acc = acc + xs[i] * w;
        i = i + 1;
    }
    acc
}

fn helper_scale_and_swap_f64(dst: var Slice[Float], scale: Float) {
    let n = vec_len(dst);
    var i = 0;
    while i < n {
        dst[i] = dst[i] * scale + 0.25;
        i = i + 1;
    }
    if n >= 2 {
        vec_swap(dst, 0, n - 1);
    }
}

fn helper_hash_vec_i64(xs: borrow Vec[Int]): Int {
    var acc = 17;
    var i = 0;
    let n = vec_len(xs);
    while i < n {
        acc = acc * 31 + xs[i];
        i = i + 1;
    }
    acc
}

fn helper_shift_and_swap_i64(dst: var Slice[Int], delta: Int) {
    let n = vec_len(dst);
    var i = 0;
    while i < n {
        dst[i] = dst[i] + delta + i;
        i = i + 1;
    }
    if n >= 2 {
        vec_swap(dst, 0, n - 1);
    }
}

@export(symbol: "cm_dot_and_forward_f64")
pub fn dot_and_forward_f64(a: borrow Slice[Float], b: borrow Slice[Float]): Float {
    let na = vec_len(a);
    let nb = vec_len(b);
    let n = if na < nb { na } else { nb };
    var dot = 0.0;
    var i = 0;
    while i < n {
        dot = dot + a[i] * b[i];
        i = i + 1;
    }
    dot + helper_sum_f64(a) * 0.5 + helper_weighted_vec_f64(b, 0.25)
}

@export(symbol: "cm_transform_f64")
pub fn transform_f64(src: borrow Slice[Float], dst: var Slice[Float], scale: Float): Float {
    let ns = vec_len(src);
    let nd = vec_len(dst);
    let n = if ns < nd { ns } else { nd };
    var i = 0;
    while i < n {
        dst[i] = src[i] + float(i) * 0.5;
        i = i + 1;
    }
    helper_scale_and_swap_f64(dst, scale);
    var sum = 0.0;
    var j = 0;
    while j < nd {
        sum = sum + dst[j];
        j = j + 1;
    }
    sum
}

@export(symbol: "cm_reduce_i64")
pub fn reduce_i64(xs: borrow Slice[Int], weights: borrow Slice[Int]): Int {
    let nx = vec_len(xs);
    let nw = vec_len(weights);
    let n = if nx < nw { nx } else { nw };
    var acc = 0;
    var i = 0;
    while i < n {
        acc = acc + xs[i] * weights[i];
        i = i + 1;
    }
    acc + helper_hash_vec_i64(xs)
}

@export(symbol: "cm_mutate_i64_unit")
pub fn mutate_i64_unit(dst: var Slice[Int], delta: Int) {
    helper_shift_and_swap_i64(dst, delta);
}

@export(symbol: "cm_mixed_unit")
pub fn mixed_unit(
    xf: borrow Slice[Float],
    outf: var Slice[Float],
    xi: borrow Slice[Int],
    outi: var Slice[Int]
) {
    let n1 = if vec_len(xf) < vec_len(outf) { vec_len(xf) } else { vec_len(outf) };
    let n2 = if vec_len(xi) < vec_len(outi) { vec_len(xi) } else { vec_len(outi) };
    let n = if n1 < n2 { n1 } else { n2 };
    var i = 0;
    while i < n {
        outf[i] = xf[i] + float(xi[i]) * 0.125;
        outi[i] = xi[i] * 3 + to_int(xf[i]);
        i = i + 1;
    }
    if n >= 2 {
        vec_swap(outf, 0, n - 1);
        vec_swap(outi, 0, n - 1);
    }
}

pub fn main() {
    let a: Vec[Float] = [1.5, -2.25, 3.75, 0.5];
    let b: Vec[Float] = [2.0, 4.0, -1.5, 0.25];
    let dot_res = dot_and_forward_f64(a, b);
    print(float_bits(dot_res));

    var outf: Vec[Float] = [0.0, 0.0, 0.0, 0.0];
    let tr_res = transform_f64(a, outf, 1.5);
    print(float_bits(tr_res));
    print(float_bits(outf[0]), float_bits(outf[1]), float_bits(outf[2]), float_bits(outf[3]));

    let xi: Vec[Int] = [10, -3, 7, 42];
    let wi: Vec[Int] = [2, 5, -4, 3];
    let red_res = reduce_i64(xi, wi);
    print(red_res);

    var outi: Vec[Int] = [100, 200, 300, 400];
    mutate_i64_unit(outi, 11);
    print(outi[0], outi[1], outi[2], outi[3]);

    var mixf: Vec[Float] = [0.0, 0.0, 0.0, 0.0];
    var mixi: Vec[Int] = [0, 0, 0, 0];
    mixed_unit(a, mixf, xi, mixi);
    print(float_bits(mixf[0]), float_bits(mixf[1]), float_bits(mixf[2]), float_bits(mixf[3]));
    print(mixi[0], mixi[1], mixi[2], mixi[3]);

    // Empty slices across all 4 forms
    var ef1: Vec[Float] = vec_new();
    var ef2: Vec[Float] = vec_new();
    var ei1: Vec[Int] = vec_new();
    var ei2: Vec[Int] = vec_new();
    print(float_bits(dot_and_forward_f64(ef1, ef2)));
    print(float_bits(transform_f64(ef1, ef2, 2.0)));
    print(reduce_i64(ei1, ei2));
    mutate_i64_unit(ei2, 5);
    mixed_unit(ef1, ef2, ei1, ei2);
    print(vec_len(ef2), vec_len(ei2));
}
"#;

#[test]
fn dual_engine_parity_across_interp_mir_c_and_c11_lib() {
    let dir = fresh_dir("parity");
    let cm = dir.join("parity.cm");
    write_file(&cm, PARITY_DUAL_CM);

    // 1. Run all 4 Caiman execution modes and assert bit-identical stdout.
    let interp = run_proto(&[path_str(&cm)], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let want = text(&interp.stdout);
    assert_eq!(want.lines().count(), 11, "unexpected parity output:\n{want}");

    for (label, args) in [
        ("run-mir", vec!["--run-mir", path_str(&cm)]),
        ("run-c-ast", vec!["--run-c", path_str(&cm)]),
        ("run-c-mir", vec!["--from-mir", "--run-c", path_str(&cm)]),
    ] {
        let out = run_proto(&args, scaled(180));
        assert_eq!(out.status.code(), Some(0), "{label}:\n{}", report(&out));
        assert_eq!(
            text(&out.stdout),
            want,
            "{label} diverged from interpreter:\n{}",
            report(&out)
        );
    }

    // 2. Verify `--from-mir --emit-lib` produces `.h` with exact Stage F1.5 C11 prototypes
    //    and a shared library without `int main(`.
    let emit_lib_dir = dir.join("emit_lib_mir");
    let lib_out = run_proto(
        &[
            "--from-mir",
            "--emit-lib",
            path_str(&cm),
            "--out-dir",
            path_str(&emit_lib_dir),
        ],
        scaled(180),
    );
    assert_eq!(lib_out.status.code(), Some(0), "emit-lib:\n{}", report(&lib_out));
    assert!(emit_lib_dir.join("parity.c").exists());
    assert!(emit_lib_dir.join("parity.h").exists());
    assert!(emit_lib_dir.join("libparity.so").exists());

    let header = std::fs::read_to_string(emit_lib_dir.join("parity.h")).unwrap();
    for proto in [
        "void cm_runtime_init(void);",
        "void cm_runtime_shutdown(void);",
        "double cm_dot_and_forward_f64(const double* a, size_t a_n, const double* b, size_t b_n);",
        "double cm_transform_f64(const double* src, size_t src_n, double* dst, size_t dst_n, double scale);",
        "int64_t cm_reduce_i64(const int64_t* xs, size_t xs_n, const int64_t* weights, size_t weights_n);",
        "void cm_mutate_i64_unit(int64_t* dst, size_t dst_n, int64_t delta);",
        "void cm_mixed_unit(const double* xf, size_t xf_n, double* outf, size_t outf_n, const int64_t* xi, size_t xi_n, int64_t* outi, size_t outi_n);",
    ] {
        assert!(
            header.contains(proto),
            "missing prototype `{proto}` in parity.h:\n{header}"
        );
    }
    let emitted_c = std::fs::read_to_string(emit_lib_dir.join("parity.c")).unwrap();
    assert!(!emitted_c.contains("\nint main("), "library C must not define main()");

    // 3. Emit both `--from-mir --emit-c-lib` and AST `--emit-c-lib`, link with a standalone C11
    //    driver (`-std=c11 -O2 -ffp-contract=off -Wall -Wextra -Werror`), and assert bit-exact parity.
    let driver_c = dir.join("parity_driver.c");
    write_file(
        &driver_c,
        r#"#include "parity.h"
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static int64_t fbits(double x) {
    if (x != x) return (int64_t)UINT64_C(0x7ff8000000000000);
    uint64_t u = 0;
    memcpy(&u, &x, sizeof u);
    return (int64_t)u;
}

int main(void) {
    cm_runtime_init();

    const double a[4] = { 1.5, -2.25, 3.75, 0.5 };
    const double b[4] = { 2.0, 4.0, -1.5, 0.25 };
    double dot_res = cm_dot_and_forward_f64(a, 4, b, 4);
    printf("%" PRId64 "\n", fbits(dot_res));

    double outf[4] = { 0.0, 0.0, 0.0, 0.0 };
    double tr_res = cm_transform_f64(a, 4, outf, 4, 1.5);
    printf("%" PRId64 "\n", fbits(tr_res));
    printf("%" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n",
           fbits(outf[0]), fbits(outf[1]), fbits(outf[2]), fbits(outf[3]));

    const int64_t xi[4] = { 10, -3, 7, 42 };
    const int64_t wi[4] = { 2, 5, -4, 3 };
    int64_t red_res = cm_reduce_i64(xi, 4, wi, 4);
    printf("%" PRId64 "\n", red_res);

    int64_t outi[4] = { 100, 200, 300, 400 };
    cm_mutate_i64_unit(outi, 4, 11);
    printf("%" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n",
           outi[0], outi[1], outi[2], outi[3]);

    double mixf[4] = { 0.0, 0.0, 0.0, 0.0 };
    int64_t mixi[4] = { 0, 0, 0, 0 };
    cm_mixed_unit(a, 4, mixf, 4, xi, 4, mixi, 4);
    printf("%" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n",
           fbits(mixf[0]), fbits(mixf[1]), fbits(mixf[2]), fbits(mixf[3]));
    printf("%" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n",
           mixi[0], mixi[1], mixi[2], mixi[3]);

    printf("%" PRId64 "\n", fbits(cm_dot_and_forward_f64(NULL, 0, NULL, 0)));
    printf("%" PRId64 "\n", fbits(cm_transform_f64(NULL, 0, NULL, 0, 2.0)));
    printf("%" PRId64 "\n", cm_reduce_i64(NULL, 0, NULL, 0));
    cm_mutate_i64_unit(NULL, 0, 5);
    cm_mixed_unit(NULL, 0, NULL, 0, NULL, 0, NULL, 0);
    printf("0 0\n");

    cm_runtime_shutdown();
    return 0;
}
"#,
    );

    for mode in ["mir", "ast"] {
        let c_dir = dir.join(format!("clib_{mode}"));
        let mut emit_args = vec!["--emit-c-lib", path_str(&c_dir), path_str(&cm)];
        if mode == "mir" {
            emit_args.insert(0, "--from-mir");
        }
        let emit = run_proto(&emit_args, scaled(180));
        assert_eq!(emit.status.code(), Some(0), "emit-c-lib {mode}:\n{}", report(&emit));

        let bin = dir.join(format!("parity_c11_{mode}"));
        build_o2_c11(
            &c_dir.join("parity.c"),
            &c_dir,
            &driver_c,
            &bin,
            &dir,
            &format!("parity_{mode}"),
        );
        let run = run_cmd(Command::new(&bin), &format!("run parity_c11_{mode}"), scaled(60));
        assert_eq!(run.status.code(), Some(0), "{mode}:\n{}", report(&run));
        assert_eq!(
            text(&run.stdout),
            want,
            "freestanding C11 ({mode}) diverged from Caiman interpreter:\n{}",
            report(&run)
        );
    }
}

// ============================================================================
// 2. Compile-fail negative suite covering all Stage F1.5 static rules
// ============================================================================

#[test]
fn compile_fail_negative_typed_slice_rules() {
    let dir = fresh_dir("compile_fail");

    let cases: &[(&str, &str, &str, Option<&str>)] = &[
        (
            "struct_field_slice_float",
            "struct Bad { s: Slice[Float] }\npub fn main() { }\n",
            "E0105",
            None,
        ),
        (
            "vec_of_slice_float",
            "pub fn f(v: Vec[Slice[Float]]) { }\npub fn main() { }\n",
            "E0105",
            None,
        ),
        (
            "option_of_slice_int",
            "pub fn f(o: Option[Slice[Int]]) { }\npub fn main() { }\n",
            "E0105",
            None,
        ),
        (
            "export_return_slice_float",
            "@export(symbol: \"cm_r\")\npub fn f(x: borrow Slice[Float]): Slice[Float] { x }\npub fn main() { }\n",
            "E1505",
            None,
        ),
        (
            "export_return_slice_str",
            "@export(symbol: \"cm_r\")\npub fn f(): Slice[Str] { let v: Vec[Str] = vec_new(); v }\npub fn main() { }\n",
            "E1505",
            None,
        ),
        (
            "export_param_borrow_slice_str",
            "@export(symbol: \"cm_p\")\npub fn f(x: borrow Slice[Str]): Int { vec_len(x) }\npub fn main() { }\n",
            "E1505",
            None,
        ),
        (
            "export_param_bare_slice_float",
            "@export(symbol: \"cm_p\")\npub fn f(x: Slice[Float]): Int { vec_len(x) }\npub fn main() { }\n",
            "E1505",
            None,
        ),
        (
            "export_param_arena_slice_float",
            "@export(symbol: \"cm_a\")\npub fn f(x: borrow Slice[Float]@a): Int { vec_len(x) }\npub fn main() { }\n",
            "E0203",
            Some("E1505"),
        ),
        (
            "vec_push_var_slice_float",
            "@export(symbol: \"cm_push\")\npub fn f(s: var Slice[Float]) { vec_push(s, 1.0); }\npub fn main() { }\n",
            "E0113",
            None,
        ),
        (
            "vec_pop_var_slice_int",
            "@export(symbol: \"cm_pop\")\npub fn f(s: var Slice[Int]): Int { match vec_pop(s) { Some(v) => v, None => 0 } }\npub fn main() { }\n",
            "E0113",
            None,
        ),
        (
            "vec_clear_var_slice_float",
            "@export(symbol: \"cm_clr\")\npub fn f(s: var Slice[Float]) { vec_clear(s); }\npub fn main() { }\n",
            "E0113",
            None,
        ),
        (
            "mutate_borrow_slice_float",
            "@export(symbol: \"cm_mut_b\")\npub fn f(s: borrow Slice[Float]) { s[0] = 1.0; }\npub fn main() { }\n",
            "E0101",
            None,
        ),
        (
            "swap_borrow_slice_int",
            "@export(symbol: \"cm_swap_b\")\npub fn f(s: borrow Slice[Int]) { vec_swap(s, 0, 1); }\npub fn main() { }\n",
            "E0113",
            None,
        ),
        (
            "reassign_var_slice_float",
            "@export(symbol: \"cm_reasgn\")\npub fn f(s: var Slice[Float]) { s = [1.0, 2.0]; }\npub fn main() { }\n",
            "E0112",
            None,
        ),
        (
            "coerce_var_slice_to_var_vec",
            "fn grow(v: var Vec[Float]) { vec_push(v, 1.0); }\n@export(symbol: \"cm_coerce\")\npub fn f(s: var Slice[Float]) { grow(s); }\npub fn main() { }\n",
            "E1401",
            None,
        ),
        (
            "alias_borrow_and_var_slice",
            "@export(symbol: \"cm_alias\")\npub fn pair(a: borrow Slice[Float], b: var Slice[Float]): Float { b[0] = a[0] + 1.0; b[0] }\npub fn main() { var v: Vec[Float] = [1.0, 2.0]; print(pair(v, v)); }\n",
            "E0118",
            None,
        ),
    ];

    for &(name, src, want_code, forbid_code) in cases {
        let cm = dir.join(format!("{name}.cm"));
        write_file(&cm, src);
        let out = run_proto(&[path_str(&cm)], scaled(60));
        assert!(
            !out.status.success(),
            "case `{name}` unexpectedly compiled:\n{}",
            report(&out)
        );
        let err = text(&out.stderr);
        let needle = format!("[{want_code}]");
        assert!(
            err.contains(&needle),
            "case `{name}`: expected `{needle}` on stderr:\n{}",
            report(&out)
        );
        if let Some(forbid) = forbid_code {
            let bad = format!("[{forbid}]");
            assert!(
                !err.contains(&bad),
                "case `{name}`: must NOT report `{bad}` alongside `{needle}`:\n{}",
                report(&out)
            );
        }
    }
}

// ============================================================================
// 3. Runtime safety, zero-alloc proof & ASan+UBSan+LSan 10,000-call harness
// ============================================================================

const SAFETY_LIB_CM: &str = r#"@export(symbol: "cm_sum_f64")
pub fn sum_f64(xs: borrow Slice[Float]): Float {
    var acc = 0.0;
    var i = 0;
    let n = vec_len(xs);
    while i < n {
        acc = acc + xs[i];
        i = i + 1;
    }
    acc
}

@export(symbol: "cm_fill_f64")
pub fn fill_f64(dst: var Slice[Float], src: borrow Slice[Float], bias: Float): Float {
    let nd = vec_len(dst);
    let ns = vec_len(src);
    let n = if nd < ns { nd } else { ns };
    var acc = 0.0;
    var i = 0;
    while i < n {
        let v = src[i] * 1.25 + bias;
        dst[i] = v;
        acc = acc + v;
        i = i + 1;
    }
    if n >= 2 {
        vec_swap(dst, 0, n - 1);
    }
    acc
}

@export(symbol: "cm_sum_i64")
pub fn sum_i64(xs: borrow Slice[Int]): Int {
    var acc = 0;
    var i = 0;
    let n = vec_len(xs);
    while i < n {
        acc = acc + xs[i];
        i = i + 1;
    }
    acc
}

@export(symbol: "cm_bump_i64")
pub fn bump_i64(dst: var Slice[Int], src: borrow Slice[Int], k: Int): Int {
    let nd = vec_len(dst);
    let ns = vec_len(src);
    let n = if nd < ns { nd } else { ns };
    var acc = 0;
    var i = 0;
    while i < n {
        let v = src[i] + k + i;
        dst[i] = v;
        acc = acc + v;
        i = i + 1;
    }
    if n >= 2 {
        vec_swap(dst, 0, n - 1);
    }
    acc
}

@export(symbol: "cm_at_f64")
pub fn at_f64(xs: borrow Slice[Float], idx: Int): Float {
    xs[idx]
}

@export(symbol: "cm_set_f64")
pub fn set_f64(dst: var Slice[Float], idx: Int, v: Float) {
    dst[idx] = v;
}

@export(symbol: "cm_at_i64")
pub fn at_i64(xs: borrow Slice[Int], idx: Int): Int {
    xs[idx]
}

@export(symbol: "cm_set_i64")
pub fn set_i64(dst: var Slice[Int], idx: Int, v: Int) {
    dst[idx] = v;
}

@export(symbol: "cm_swap_i64")
pub fn swap_i64(dst: var Slice[Int], i: Int, j: Int) {
    vec_swap(dst, i, j);
}
"#;

#[test]
fn runtime_safety_null_oob_and_10k_asan_ubsan_lsan_zero_alloc() {
    let dir = fresh_dir("runtime_safety");
    let lib_cm = dir.join("safety.cm");
    write_file(&lib_cm, SAFETY_LIB_CM);

    let driver_10k_c = dir.join("safety_10k_driver.c");
    write_file(
        &driver_10k_c,
        r#"#include "safety.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

extern int64_t cm_probe_stat_get(int64_t idx);
extern void cm_probe_stats_report(void);

int main(void) {
    /* Idempotent runtime init */
    cm_runtime_init();
    cm_runtime_init();

    /* Snapshot runtime counters AFTER cm_runtime_init() (which allocates rt_tasks[0] once). */
    const int64_t allocs0     = cm_probe_stat_get(0);
    const int64_t frees0      = cm_probe_stat_get(1);
    const int64_t live0       = cm_probe_stat_get(2);
    const int64_t bytes_new0  = cm_probe_stat_get(3);
    const int64_t peak0       = cm_probe_stat_get(4);
    const int64_t copied0     = cm_probe_stat_get(5);
    const int64_t zeroed0     = cm_probe_stat_get(6);
    const int64_t copy_user0  = cm_probe_stat_get(7);
    const int64_t alloc_blk0  = cm_probe_stat_get(12);
    const int64_t alloc_byt0  = cm_probe_stat_get(13);
    const int64_t alloc_grow0 = cm_probe_stat_get(15);
    const int64_t alloc_frm0  = cm_probe_stat_get(16);

    /* 1. Empty (NULL, 0) and (non-NULL, 0) on all 4 typed slice forms */
    assert(cm_sum_f64(NULL, 0) == 0.0);
    assert(cm_fill_f64(NULL, 0, NULL, 0, 1.5) == 0.0);
    assert(cm_sum_i64(NULL, 0) == 0);
    assert(cm_bump_i64(NULL, 0, NULL, 0, 7) == 0);

    double stack_in[8] = { 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0 };
    double stack_out[8] = { 0.0 };
    int64_t istack_in[8] = { 10, 20, 30, 40, 50, 60, 70, 80 };
    int64_t istack_out[8] = { 0 };

    assert(cm_sum_f64(stack_in, 0) == 0.0);
    assert(cm_fill_f64(stack_out, 0, stack_in, 8, 1.0) == 0.0);
    assert(cm_fill_f64(stack_out, 8, NULL, 0, 1.0) == 0.0);
    assert(cm_sum_i64(istack_in, 0) == 0);
    assert(cm_bump_i64(istack_out, 0, istack_in, 8, 3) == 0);
    assert(cm_bump_i64(istack_out, 8, NULL, 0, 3) == 0);

    double* heap_in = (double*)malloc(sizeof(double) * 16);
    double* heap_out = (double*)malloc(sizeof(double) * 16);
    int64_t* iheap_in = (int64_t*)malloc(sizeof(int64_t) * 16);
    int64_t* iheap_out = (int64_t*)malloc(sizeof(int64_t) * 16);
    assert(heap_in != NULL && heap_out != NULL && iheap_in != NULL && iheap_out != NULL);
    for (int i = 0; i < 16; i++) {
        heap_in[i] = (double)(i + 1) * 0.5;
        heap_out[i] = 0.0;
        iheap_in[i] = (int64_t)(i * 3 - 5);
        iheap_out[i] = 0;
    }

    /* 2. 10,000+ repeated calls across stack and malloc'd buffers (40,000 @export calls) */
    for (int iter = 0; iter < 10000; iter++) {
        if ((iter & 1) == 0) {
            double sf = cm_sum_f64(stack_in, 8);
            assert(sf == 36.0);
            double ff = cm_fill_f64(stack_out, 8, stack_in, 8, 0.5);
            assert(ff == 49.0);
            /* Endpoints swapped in place directly inside caller's stack_out */
            assert(stack_out[0] == 8.0 * 1.25 + 0.5);
            assert(stack_out[7] == 1.0 * 1.25 + 0.5);

            int64_t si = cm_sum_i64(istack_in, 8);
            assert(si == 360);
            int64_t bi = cm_bump_i64(istack_out, 8, istack_in, 8, 2);
            assert(bi == 360 + 16 + 28);
            assert(istack_out[0] == 80 + 2 + 7);
            assert(istack_out[7] == 10 + 2 + 0);
        } else {
            double sf = cm_sum_f64(heap_in, 16);
            assert(sf == 68.0);
            double ff = cm_fill_f64(heap_out, 16, heap_in, 16, 0.25);
            assert(ff == 68.0 * 1.25 + 4.0);
            assert(heap_out[0] == 8.0 * 1.25 + 0.25);
            assert(heap_out[15] == 0.5 * 1.25 + 0.25);

            int64_t si = cm_sum_i64(iheap_in, 16);
            assert(si == 280);
            int64_t bi = cm_bump_i64(iheap_out, 16, iheap_in, 16, 4);
            assert(bi == 280 + 64 + 120);
            assert(iheap_out[0] == iheap_in[15] + 4 + 15);
            assert(iheap_out[15] == iheap_in[0] + 4 + 0);
        }
    }

    /* 3. Prove strictly 0 heap allocations, 0 bytes allocated, 0 copies, and alloc_grow == 0 */
    assert(cm_probe_stat_get(0)  - allocs0     == 0);
    assert(cm_probe_stat_get(1)  - frees0      == 0);
    assert(cm_probe_stat_get(2)  - live0       == 0);
    assert(cm_probe_stat_get(3)  - bytes_new0  == 0);
    assert(cm_probe_stat_get(4)  - peak0       == 0);
    assert(cm_probe_stat_get(5)  - copied0     == 0);
    assert(cm_probe_stat_get(6)  - zeroed0     == 0);
    assert(cm_probe_stat_get(7)  - copy_user0  == 0);
    assert(cm_probe_stat_get(12) - alloc_blk0  == 0);
    assert(cm_probe_stat_get(13) - alloc_byt0  == 0);
    assert(cm_probe_stat_get(15) - alloc_grow0 == 0);
    assert(cm_probe_stat_get(16) - alloc_frm0  == 0);
    cm_probe_stats_report();

    /* 4. Idempotent shutdown, re-init, call, shutdown (0 leaks under LSan) */
    cm_runtime_shutdown();
    cm_runtime_shutdown();
    cm_runtime_init();
    assert(cm_sum_f64(stack_in, 8) == 36.0);
    cm_runtime_shutdown();

    free(heap_in);
    free(heap_out);
    free(iheap_in);
    free(iheap_out);

    printf("SAFETY_10K_OK\n");
    return 0;
}
"#,
    );

    let stop_driver_c = dir.join("safety_stop_driver.c");
    write_file(
        &stop_driver_c,
        r#"#include "safety.h"
#include <stdint.h>
#include <string.h>

int main(int argc, char** argv) {
    cm_runtime_init();
    if (argc < 2) return 2;

    double fbuf[4] = { 1.0, 2.0, 3.0, 4.0 };
    int64_t ibuf[4] = { 10, 20, 30, 40 };

    if (strcmp(argv[1], "null_borrow_f64") == 0) {
        (void)cm_sum_f64(NULL, 4);
    } else if (strcmp(argv[1], "null_var_f64") == 0) {
        (void)cm_fill_f64(NULL, 4, fbuf, 4, 0.0);
    } else if (strcmp(argv[1], "null_borrow_i64") == 0) {
        (void)cm_sum_i64(NULL, 4);
    } else if (strcmp(argv[1], "null_var_i64") == 0) {
        (void)cm_bump_i64(NULL, 4, ibuf, 4, 1);
    } else if (strcmp(argv[1], "oversize_f64") == 0) {
        (void)cm_sum_f64(fbuf, (SIZE_MAX / sizeof(double)) + (size_t)1);
    } else if (strcmp(argv[1], "oversize_i64") == 0) {
        (void)cm_sum_i64(ibuf, (SIZE_MAX / sizeof(int64_t)) + (size_t)1);
    } else if (strcmp(argv[1], "neg_idx_f64") == 0) {
        (void)cm_at_f64(fbuf, 4, -1);
    } else if (strcmp(argv[1], "oob_idx_f64") == 0) {
        (void)cm_at_f64(fbuf, 4, 4);
    } else if (strcmp(argv[1], "oob_write_f64") == 0) {
        cm_set_f64(fbuf, 4, 4, 1.0);
    } else if (strcmp(argv[1], "oob_write_neg_i64") == 0) {
        cm_set_i64(ibuf, 4, -1, 99);
    } else if (strcmp(argv[1], "oob_swap_i64") == 0) {
        cm_swap_i64(ibuf, 4, 0, 4);
    } else {
        cm_runtime_shutdown();
        return 3;
    }

    cm_runtime_shutdown();
    return 0;
}
"#,
    );

    let cc_san = san_cc();
    for mode in ["mir", "ast"] {
        let c_dir = dir.join(format!("clib_{mode}"));
        let mut emit_args = vec!["--emit-c-lib", path_str(&c_dir), path_str(&lib_cm)];
        if mode == "mir" {
            emit_args.insert(0, "--from-mir");
        }
        let emit = run_proto(&emit_args, scaled(180));
        assert_eq!(emit.status.code(), Some(0), "emit-c-lib {mode}:\n{}", report(&emit));

        // Part A: 10,000-iteration ASan+UBSan+LSan + zero-alloc stats proof
        let probe_c = dir.join(format!("safety_probe_{mode}.c"));
        write_file(
            &probe_c,
            "#include \"safety.c\"\n\
             int64_t cm_probe_stat_get(int64_t idx);\n\
             void cm_probe_stats_report(void);\n\
             CM_EXPORT_VIS int64_t cm_probe_stat_get(int64_t idx) { return rt_stat_get(idx); }\n\
             CM_EXPORT_VIS void cm_probe_stats_report(void) { rt_stats_report(rt_stats_on); }\n",
        );
        let bin_10k = dir.join(format!("safety_10k_san_{mode}"));
        build_san_c11(
            &cc_san,
            &probe_c,
            &c_dir,
            &driver_10k_c,
            &bin_10k,
            &dir,
            &format!("safety_10k_{mode}"),
        );

        let mut run_10k_cmd = Command::new(&bin_10k);
        run_10k_cmd
            .env("ASAN_OPTIONS", "detect_leaks=1")
            .env("CAIMAN_STATS", "1");
        let run_10k = run_cmd(run_10k_cmd, &format!("run safety_10k_san_{mode}"), scaled(120));
        assert_eq!(run_10k.status.code(), Some(0), "{mode}:\n{}", report(&run_10k));
        assert_no_san_findings(&format!("safety_10k_{mode}"), &run_10k);
        assert_eq!(
            text(&run_10k.stdout).trim(),
            "SAFETY_10K_OK",
            "{mode}:\n{}",
            report(&run_10k)
        );
        let err_10k = text(&run_10k.stderr);
        let stats_line = err_10k
            .lines()
            .find(|l| l.starts_with("stats:"))
            .unwrap_or_else(|| panic!("{mode}: missing CAIMAN_STATS=1 line:\n{}", report(&run_10k)));
        assert!(
            stats_line.contains("bytes_copied=0") && stats_line.contains("alloc_grow=0"),
            "{mode}: expected zero copies and zero growth in stats line:\n{stats_line}"
        );

        // Part B: Unmodified freestanding `safety.c` clean runtime stops under ASan+UBSan
        let bin_stop = dir.join(format!("safety_stop_san_{mode}"));
        build_san_c11(
            &cc_san,
            &c_dir.join("safety.c"),
            &c_dir,
            &stop_driver_c,
            &bin_stop,
            &dir,
            &format!("safety_stop_{mode}"),
        );

        for (arg, needle) in [
            ("null_borrow_f64", "null pointer"),
            ("null_var_f64", "null pointer"),
            ("null_borrow_i64", "null pointer"),
            ("null_var_i64", "null pointer"),
            ("oversize_f64", "slice size out of range"),
            ("oversize_i64", "slice size out of range"),
            ("neg_idx_f64", "index out of range"),
            ("oob_idx_f64", "index out of range"),
            ("oob_write_f64", "index out of range"),
            ("oob_write_neg_i64", "index out of range"),
            ("oob_swap_i64", "index out of range"),
        ] {
            let mut scmd = Command::new(&bin_stop);
            // rt_fail_s calls rt_exit(1) directly before freeing its stack rt_buf error message;
            // disable LSan on intentional abort paths while keeping full ASan+UBSan active.
            scmd.arg(arg).env("ASAN_OPTIONS", "detect_leaks=0");
            let sout = run_cmd(scmd, &format!("stop {mode} {arg}"), scaled(30));
            assert_eq!(
                sout.status.code(),
                Some(1),
                "{mode}/{arg}: expected exit code 1:\n{}",
                report(&sout)
            );
            let serr = text(&sout.stderr);
            for bad in [
                "AddressSanitizer",
                "UndefinedBehaviorSanitizer",
                "runtime error:",
            ] {
                assert!(
                    !serr.contains(bad),
                    "{mode}/{arg}: sanitizer error `{bad}` before clean stop:\n{}",
                    report(&sout)
                );
            }
            assert!(
                serr.contains(needle),
                "{mode}/{arg}: expected `{needle}` on stderr:\n{}",
                report(&sout)
            );
        }
    }
}

// ============================================================================
// 4. Release -O2 sub-microsecond GBDT (24fx10) & Wide & Deep (16fx10) benchmarks
// ============================================================================

const BENCH_KERNELS_CM: &str = r#"@export(symbol: "cm_gbdt_score_24x10")
pub fn gbdt_score_24x10(
    feats: borrow Slice[Float],
    tree_feat: borrow Slice[Int],
    tree_thresh: borrow Slice[Float],
    tree_left: borrow Slice[Int],
    tree_right: borrow Slice[Int],
    linear_w: borrow Slice[Float],
    n_cands: Int,
    n_trees: Int,
    scores_out: var Slice[Float]
) {
    let bias = linear_w[24];
    let lw0 = linear_w[0];   let lw1 = linear_w[1];   let lw2 = linear_w[2];   let lw3 = linear_w[3];
    let lw4 = linear_w[4];   let lw5 = linear_w[5];   let lw6 = linear_w[6];   let lw7 = linear_w[7];
    let lw8 = linear_w[8];   let lw9 = linear_w[9];   let lw10 = linear_w[10]; let lw11 = linear_w[11];
    let lw12 = linear_w[12]; let lw13 = linear_w[13]; let lw14 = linear_w[14]; let lw15 = linear_w[15];
    let lw16 = linear_w[16]; let lw17 = linear_w[17]; let lw18 = linear_w[18]; let lw19 = linear_w[19];
    let lw20 = linear_w[20]; let lw21 = linear_w[21]; let lw22 = linear_w[22]; let lw23 = linear_w[23];
    var c = 0;
    var base = 0;
    while c < n_cands {
        let a0 = (feats[base] * lw0 + feats[wrapping_add(base, 1)] * lw1)
               + (feats[wrapping_add(base, 2)] * lw2 + feats[wrapping_add(base, 3)] * lw3);
        let a1 = (feats[wrapping_add(base, 4)] * lw4 + feats[wrapping_add(base, 5)] * lw5)
               + (feats[wrapping_add(base, 6)] * lw6 + feats[wrapping_add(base, 7)] * lw7);
        let a2 = (feats[wrapping_add(base, 8)] * lw8 + feats[wrapping_add(base, 9)] * lw9)
               + (feats[wrapping_add(base, 10)] * lw10 + feats[wrapping_add(base, 11)] * lw11);
        let a3 = (feats[wrapping_add(base, 12)] * lw12 + feats[wrapping_add(base, 13)] * lw13)
               + (feats[wrapping_add(base, 14)] * lw14 + feats[wrapping_add(base, 15)] * lw15);
        let a4 = (feats[wrapping_add(base, 16)] * lw16 + feats[wrapping_add(base, 17)] * lw17)
               + (feats[wrapping_add(base, 18)] * lw18 + feats[wrapping_add(base, 19)] * lw19);
        let a5 = (feats[wrapping_add(base, 20)] * lw20 + feats[wrapping_add(base, 21)] * lw21)
               + (feats[wrapping_add(base, 22)] * lw22 + feats[wrapping_add(base, 23)] * lw23);
        var score = bias + ((a0 + a1) + (a2 + a3)) + (a4 + a5);
        var t = 0;
        var t_off = 0;
        while t < n_trees {
            var node = t_off;
            node = if feats[wrapping_add(base, tree_feat[node])] <= tree_thresh[node] { tree_left[node] } else { tree_right[node] };
            node = if feats[wrapping_add(base, tree_feat[node])] <= tree_thresh[node] { tree_left[node] } else { tree_right[node] };
            node = if feats[wrapping_add(base, tree_feat[node])] <= tree_thresh[node] { tree_left[node] } else { tree_right[node] };
            score = score + tree_thresh[node];
            t_off = wrapping_add(t_off, 15);
            t = wrapping_add(t, 1);
        }
        scores_out[c] = score;
        base = wrapping_add(base, 24);
        c = wrapping_add(c, 1);
    }
}

@export(symbol: "cm_wide_deep_score_16x10")
pub fn wide_deep_score_16x10(
    feats: borrow Slice[Float],
    w: borrow Slice[Float],
    scratch: var Slice[Float],
    scores_out: var Slice[Float],
    n_cands: Int
) {
    let wide_b = w[16];
    let deep_b = w[577];
    var c = 0;
    var base = 0;
    while c < n_cands {
        let x0 = feats[base];                   let x1 = feats[wrapping_add(base, 1)];
        let x2 = feats[wrapping_add(base, 2)];  let x3 = feats[wrapping_add(base, 3)];
        let x4 = feats[wrapping_add(base, 4)];  let x5 = feats[wrapping_add(base, 5)];
        let x6 = feats[wrapping_add(base, 6)];  let x7 = feats[wrapping_add(base, 7)];
        let x8 = feats[wrapping_add(base, 8)];  let x9 = feats[wrapping_add(base, 9)];
        let x10 = feats[wrapping_add(base, 10)]; let x11 = feats[wrapping_add(base, 11)];
        let x12 = feats[wrapping_add(base, 12)]; let x13 = feats[wrapping_add(base, 13)];
        let x14 = feats[wrapping_add(base, 14)]; let x15 = feats[wrapping_add(base, 15)];

        let w0 = (x0 * w[0] + x1 * w[1]) + (x2 * w[2] + x3 * w[3]);
        let w1 = (x4 * w[4] + x5 * w[5]) + (x6 * w[6] + x7 * w[7]);
        let w2 = (x8 * w[8] + x9 * w[9]) + (x10 * w[10] + x11 * w[11]);
        let w3 = (x12 * w[12] + x13 * w[13]) + (x14 * w[14] + x15 * w[15]);
        let wide = wide_b + ((w0 + w1) + (w2 + w3));

        // Residual MLP block 1 (16 -> 16, ReLU + input skip) into scratch[0..16]
        var j1 = 0;
        var row1 = 17;
        while j1 < 16 {
            let p0 = (x0 * w[row1] + x1 * w[wrapping_add(row1, 1)])
                   + (x2 * w[wrapping_add(row1, 2)] + x3 * w[wrapping_add(row1, 3)]);
            let p1 = (x4 * w[wrapping_add(row1, 4)] + x5 * w[wrapping_add(row1, 5)])
                   + (x6 * w[wrapping_add(row1, 6)] + x7 * w[wrapping_add(row1, 7)]);
            let p2 = (x8 * w[wrapping_add(row1, 8)] + x9 * w[wrapping_add(row1, 9)])
                   + (x10 * w[wrapping_add(row1, 10)] + x11 * w[wrapping_add(row1, 11)]);
            let p3 = (x12 * w[wrapping_add(row1, 12)] + x13 * w[wrapping_add(row1, 13)])
                   + (x14 * w[wrapping_add(row1, 14)] + x15 * w[wrapping_add(row1, 15)]);
            let z = w[wrapping_add(273, j1)] + ((p0 + p1) + (p2 + p3));
            let act = if z > 0.0 { z } else { 0.0 };
            scratch[j1] = act + feats[wrapping_add(base, j1)];
            row1 = wrapping_add(row1, 16);
            j1 = wrapping_add(j1, 1);
        }

        let h0 = scratch[0];   let h1 = scratch[1];   let h2 = scratch[2];   let h3 = scratch[3];
        let h4 = scratch[4];   let h5 = scratch[5];   let h6 = scratch[6];   let h7 = scratch[7];
        let h8 = scratch[8];   let h9 = scratch[9];   let h10 = scratch[10]; let h11 = scratch[11];
        let h12 = scratch[12]; let h13 = scratch[13]; let h14 = scratch[14]; let h15 = scratch[15];

        // Residual MLP block 2 (16 -> 16, ReLU + block-1 skip) into scratch[16..32]
        var j2 = 0;
        var row2 = 289;
        while j2 < 16 {
            let p0 = (h0 * w[row2] + h1 * w[wrapping_add(row2, 1)])
                   + (h2 * w[wrapping_add(row2, 2)] + h3 * w[wrapping_add(row2, 3)]);
            let p1 = (h4 * w[wrapping_add(row2, 4)] + h5 * w[wrapping_add(row2, 5)])
                   + (h6 * w[wrapping_add(row2, 6)] + h7 * w[wrapping_add(row2, 7)]);
            let p2 = (h8 * w[wrapping_add(row2, 8)] + h9 * w[wrapping_add(row2, 9)])
                   + (h10 * w[wrapping_add(row2, 10)] + h11 * w[wrapping_add(row2, 11)]);
            let p3 = (h12 * w[wrapping_add(row2, 12)] + h13 * w[wrapping_add(row2, 13)])
                   + (h14 * w[wrapping_add(row2, 14)] + h15 * w[wrapping_add(row2, 15)]);
            let z = w[wrapping_add(545, j2)] + ((p0 + p1) + (p2 + p3));
            let act = if z > 0.0 { z } else { 0.0 };
            scratch[wrapping_add(16, j2)] = act + scratch[j2];
            row2 = wrapping_add(row2, 16);
            j2 = wrapping_add(j2, 1);
        }

        // Deep output head + Wide & Deep combine
        let d0 = (scratch[16] * w[561] + scratch[17] * w[562]) + (scratch[18] * w[563] + scratch[19] * w[564]);
        let d1 = (scratch[20] * w[565] + scratch[21] * w[566]) + (scratch[22] * w[567] + scratch[23] * w[568]);
        let d2 = (scratch[24] * w[569] + scratch[25] * w[570]) + (scratch[26] * w[571] + scratch[27] * w[572]);
        let d3 = (scratch[28] * w[573] + scratch[29] * w[574]) + (scratch[30] * w[575] + scratch[31] * w[576]);
        let deep = deep_b + ((d0 + d1) + (d2 + d3));
        scores_out[c] = wide + deep;
        base = wrapping_add(base, 16);
        c = wrapping_add(c, 1);
    }
}
"#;

const BENCH_INTERP_MAIN_CM: &str = r#"
pub fn main() {
    var feats24: Vec[Float] = vec_fill(240, 0.0);
    var i = 0;
    while i < 240 {
        feats24[i] = float((i % 13) - 6) * 0.125;
        i = i + 1;
    }
    var lw: Vec[Float] = vec_fill(25, 0.0);
    i = 0;
    while i < 25 {
        lw[i] = float((i % 7) - 3) * 0.0625;
        i = i + 1;
    }
    var tf: Vec[Int] = vec_fill(120, -1);
    var tl: Vec[Int] = vec_fill(120, 0);
    var tr: Vec[Int] = vec_fill(120, 0);
    var tt: Vec[Float] = vec_fill(120, 0.0);
    var t = 0;
    while t < 8 {
        let b = t * 15;
        var n = 0;
        while n < 7 {
            tf[b + n] = (t * 7 + n) % 24;
            tt[b + n] = float((n % 5) - 2) * 0.125;
            tl[b + n] = b + 2 * n + 1;
            tr[b + n] = b + 2 * n + 2;
            n = n + 1;
        }
        n = 7;
        while n < 15 {
            tf[b + n] = -1;
            tl[b + n] = 0;
            tr[b + n] = 0;
            tt[b + n] = float(((n + t) % 9) - 4) * 0.03125;
            n = n + 1;
        }
        t = t + 1;
    }

    var gbdt_out: Vec[Float] = vec_fill(10, 0.0);
    gbdt_score_24x10(feats24, tf, tt, tl, tr, lw, 10, 8, gbdt_out);
    var c = 0;
    while c < 10 {
        print("GBDT", c, float_bits(gbdt_out[c]));
        c = c + 1;
    }

    var feats16: Vec[Float] = vec_fill(160, 0.0);
    i = 0;
    while i < 160 {
        feats16[i] = float((i % 13) - 6) * 0.125;
        i = i + 1;
    }
    var w: Vec[Float] = vec_fill(578, 0.0);
    i = 0;
    while i < 578 {
        w[i] = float((i % 11) - 5) * 0.03125;
        i = i + 1;
    }
    var scratch: Vec[Float] = vec_fill(32, 0.0);
    var wd_out: Vec[Float] = vec_fill(10, 0.0);
    wide_deep_score_16x10(feats16, w, scratch, wd_out, 10);
    c = 0;
    while c < 10 {
        print("WD", c, float_bits(wd_out[c]));
        c = c + 1;
    }
}
"#;

fn parse_metric(line: &str, key: &str) -> f64 {
    let prefix = format!("{key}=");
    line.split_whitespace()
        .find_map(|tok| tok.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing `{prefix}` in `{line}`"))
        .parse::<f64>()
        .unwrap_or_else(|e| panic!("bad float for `{key}` in `{line}`: {e}"))
}

#[test]
fn release_o2_latency_gbdt_24fx10_and_wide_deep_16fx10_zero_alloc() {
    let dir = fresh_dir("bench_o2");

    // 1. Interpreter bit-exact reference
    let interp_cm = dir.join("bench_interp.cm");
    write_file(&interp_cm, &format!("{BENCH_KERNELS_CM}\n{BENCH_INTERP_MAIN_CM}"));
    let interp_out = run_proto(&[path_str(&interp_cm)], scaled(120));
    assert_eq!(
        interp_out.status.code(),
        Some(0),
        "interp bench ref:\n{}",
        report(&interp_out)
    );
    let want_bits = text(&interp_out.stdout);
    assert_eq!(want_bits.lines().count(), 20, "unexpected ref:\n{want_bits}");

    // 2. Emit `--from-mir --emit-c-lib` for the library-only file (no `main`)
    let lib_cm = dir.join("bench_kernels.cm");
    write_file(&lib_cm, BENCH_KERNELS_CM);
    let clib_dir = dir.join("clib_mir");
    let emit = run_proto(
        &[
            "--from-mir",
            "--emit-c-lib",
            path_str(&clib_dir),
            path_str(&lib_cm),
        ],
        scaled(180),
    );
    assert_eq!(emit.status.code(), Some(0), "emit-c-lib:\n{}", report(&emit));

    let probe_c = dir.join("bench_probe.c");
    write_file(
        &probe_c,
        "#include \"bench_kernels.c\"\n\
         int64_t cm_probe_stat_get(int64_t idx);\n\
         CM_EXPORT_VIS int64_t cm_probe_stat_get(int64_t idx) { return rt_stat_get(idx); }\n",
    );

    let driver_c = dir.join("bench_driver.c");
    write_file(
        &driver_c,
        r#"#define _POSIX_C_SOURCE 200809L
#include "bench_kernels.h"
#include <assert.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

extern int64_t cm_probe_stat_get(int64_t idx);

static int64_t fbits(double x) {
    if (x != x) return (int64_t)UINT64_C(0x7ff8000000000000);
    uint64_t u = 0;
    memcpy(&u, &x, sizeof u);
    return (int64_t)u;
}

static int cmp_double(const void* a, const void* b) {
    double da = *(const double*)a;
    double db = *(const double*)b;
    return (da > db) - (da < db);
}

int main(void) {
    cm_runtime_init();

    double feats24[240];
    for (int i = 0; i < 240; i++) feats24[i] = (double)((i % 13) - 6) * 0.125;
    double lw[25];
    for (int i = 0; i < 25; i++) lw[i] = (double)((i % 7) - 3) * 0.0625;

    int64_t tf[120], tl[120], tr[120];
    double tt[120];
    for (int t = 0; t < 8; t++) {
        int b = t * 15;
        for (int n = 0; n < 7; n++) {
            tf[b + n] = (int64_t)((t * 7 + n) % 24);
            tt[b + n] = (double)((n % 5) - 2) * 0.125;
            tl[b + n] = (int64_t)(b + 2 * n + 1);
            tr[b + n] = (int64_t)(b + 2 * n + 2);
        }
        for (int n = 7; n < 15; n++) {
            tf[b + n] = -1;
            tl[b + n] = 0;
            tr[b + n] = 0;
            tt[b + n] = (double)(((n + t) % 9) - 4) * 0.03125;
        }
    }

    double feats16[160];
    for (int i = 0; i < 160; i++) feats16[i] = (double)((i % 13) - 6) * 0.125;
    double w[578];
    for (int i = 0; i < 578; i++) w[i] = (double)((i % 11) - 5) * 0.03125;
    double scratch[32];
    memset(scratch, 0, sizeof scratch);
    double gbdt_out[10];
    double wd_out[10];
    memset(gbdt_out, 0, sizeof gbdt_out);
    memset(wd_out, 0, sizeof wd_out);

    const int64_t allocs0 = cm_probe_stat_get(0);
    const int64_t frees0  = cm_probe_stat_get(1);
    const int64_t live0   = cm_probe_stat_get(2);
    const int64_t copied0 = cm_probe_stat_get(5);
    const int64_t grow0   = cm_probe_stat_get(15);

    /* Bit-exact single-shot parity outputs */
    cm_gbdt_score_24x10(feats24, 240, tf, 120, tt, 120, tl, 120, tr, 120, lw, 25, 10, 8, gbdt_out, 10);
    for (int c = 0; c < 10; c++) {
        printf("GBDT %d %" PRId64 "\n", c, fbits(gbdt_out[c]));
    }
    cm_wide_deep_score_16x10(feats16, 160, w, 578, scratch, 32, wd_out, 10, 10);
    for (int c = 0; c < 10; c++) {
        printf("WD %d %" PRId64 "\n", c, fbits(wd_out[c]));
    }

    volatile double sink = 0.0;
    struct timespec t0, t1;

    /* Kernel A: 24-feature x 10-candidate L3 GBDT + linear (warmup + 5 x 50,000 iters) */
    for (int i = 0; i < 5000; i++) {
        cm_gbdt_score_24x10(feats24, 240, tf, 120, tt, 120, tl, 120, tr, 120, lw, 25, 10, 8, gbdt_out, 10);
        sink += gbdt_out[i % 10];
    }
    double gbdt_batches[5];
    const int GBDT_ITERS = 50000;
    for (int b = 0; b < 5; b++) {
        clock_gettime(CLOCK_MONOTONIC, &t0);
        for (int i = 0; i < GBDT_ITERS; i++) {
            cm_gbdt_score_24x10(feats24, 240, tf, 120, tt, 120, tl, 120, tr, 120, lw, 25, 10, 8, gbdt_out, 10);
            sink += gbdt_out[i % 10];
        }
        clock_gettime(CLOCK_MONOTONIC, &t1);
        double ns = (double)(t1.tv_sec - t0.tv_sec) * 1e9 + (double)(t1.tv_nsec - t0.tv_nsec);
        gbdt_batches[b] = (ns / 1000.0) / (double)GBDT_ITERS;
    }
    qsort(gbdt_batches, 5, sizeof(double), cmp_double);

    /* Kernel B: 16-feature x 10-candidate 2-block Wide & Deep residual + caller scratch (warmup + 5 x 20,000 iters) */
    for (int i = 0; i < 2000; i++) {
        cm_wide_deep_score_16x10(feats16, 160, w, 578, scratch, 32, wd_out, 10, 10);
        sink += wd_out[i % 10];
    }
    double wd_batches[5];
    const int WD_ITERS = 20000;
    for (int b = 0; b < 5; b++) {
        clock_gettime(CLOCK_MONOTONIC, &t0);
        for (int i = 0; i < WD_ITERS; i++) {
            cm_wide_deep_score_16x10(feats16, 160, w, 578, scratch, 32, wd_out, 10, 10);
            sink += wd_out[i % 10];
        }
        clock_gettime(CLOCK_MONOTONIC, &t1);
        double ns = (double)(t1.tv_sec - t0.tv_sec) * 1e9 + (double)(t1.tv_nsec - t0.tv_nsec);
        wd_batches[b] = (ns / 1000.0) / (double)WD_ITERS;
    }
    qsort(wd_batches, 5, sizeof(double), cmp_double);

    /* Verify 0 heap allocations, 0 frees, 0 live delta, 0 bytes copied, 0 growth across all 357,002 calls */
    assert(cm_probe_stat_get(0)  - allocs0 == 0);
    assert(cm_probe_stat_get(1)  - frees0  == 0);
    assert(cm_probe_stat_get(2)  - live0   == 0);
    assert(cm_probe_stat_get(5)  - copied0 == 0);
    assert(cm_probe_stat_get(15) - grow0   == 0);

    fprintf(stderr,
            "BENCH_GBDT_BEST_US=%.4f BENCH_GBDT_MED_US=%.4f BENCH_WD_BEST_US=%.4f BENCH_WD_MED_US=%.4f SINK=%.6f\n",
            gbdt_batches[0], gbdt_batches[2], wd_batches[0], wd_batches[2], (double)sink);

    cm_runtime_shutdown();
    return 0;
}
"#,
    );

    let bin = dir.join("bench_o2");
    build_o2_c11(&probe_c, &clib_dir, &driver_c, &bin, &dir, "bench_o2");

    let run = run_cmd(Command::new(&bin), "run bench_o2", scaled(120));
    assert_eq!(run.status.code(), Some(0), "bench_o2:\n{}", report(&run));
    assert_eq!(
        text(&run.stdout),
        want_bits,
        "release -O2 C11 benchmark kernels diverged from Caiman interpreter:\n{}",
        report(&run)
    );

    let err = text(&run.stderr);
    let metrics_line = err
        .lines()
        .find(|l| l.starts_with("BENCH_GBDT_BEST_US="))
        .unwrap_or_else(|| panic!("missing benchmark metrics line:\n{}", report(&run)));
    let gbdt_best_us = parse_metric(metrics_line, "BENCH_GBDT_BEST_US");
    let gbdt_med_us = parse_metric(metrics_line, "BENCH_GBDT_MED_US");
    let wd_best_us = parse_metric(metrics_line, "BENCH_WD_BEST_US");
    let wd_med_us = parse_metric(metrics_line, "BENCH_WD_MED_US");

    eprintln!(
        "export_typed_slices -O2 -ffp-contract=off: GBDT 24fx10 best={gbdt_best_us:.4}us med={gbdt_med_us:.4}us | Wide&Deep 16fx10 best={wd_best_us:.4}us med={wd_med_us:.4}us"
    );
    assert!(
        gbdt_best_us < 0.50,
        "GBDT 24fx10 release latency {gbdt_best_us:.4} us/call >= 0.50 us/call (med={gbdt_med_us:.4} us)"
    );
    assert!(
        wd_best_us < 5.0,
        "Wide & Deep 16fx10 release latency {wd_best_us:.4} us/call >= 5.0 us/call (med={wd_med_us:.4} us)"
    );
}

#[test]
fn wrapper_param_shadow_and_c11_cpp_keyword_sanitization() {
    let dir = fresh_dir("param_sanitization");
    let lib_cm = dir.join("shadow_kw.cm");
    write_file(
        &lib_cm,
        r#"@export(symbol: "cm_shadow_init")
pub fn shadow_init(cm_runtime_initialized: borrow Slice[Int], idx: Int): Int {
    cm_runtime_initialized[idx]
}

@export(symbol: "cm_prefix_and_underscore_params")
pub fn prefix_and_underscore_params(
    _: borrow Slice[Float],
    rt: borrow Slice[Float],
    _cm: var Slice[Int],
    char8_t: Int,
    char16_t: borrow Slice[Float],
    char32_t: var Slice[Int]
): Float {
    if vec_len(_cm) > 0 && vec_len(char32_t) > 0 {
        _cm[0] = char8_t;
        char32_t[0] = char8_t + 1;
    }
    if vec_len(rt) > 0 && vec_len(char16_t) > 0 {
        rt[0] + char16_t[0]
    } else {
        0.0
    }
}

@export(symbol: "cm_keywords_and_typedefs")
pub fn keywords_and_typedefs(
    V1: borrow Slice[Float],
    rt_fail_s: var Slice[Float],
    SIZE_MAX: borrow Slice[Int],
    INT64_MAX: var Slice[Int],
    restrict: borrow Slice[Float],
    register: borrow Slice[Int],
    sizeof: var Slice[Float],
    typedef: borrow Slice[Int],
    class: var Slice[Float],
    new: borrow Slice[Int],
    int64_t: Int,
    NULL: Float
): Float {
    if vec_len(rt_fail_s) > 0 && vec_len(V1) > 0 && vec_len(restrict) > 0 {
        rt_fail_s[0] = V1[0] + restrict[0] + NULL;
    }
    if vec_len(INT64_MAX) > 0 && vec_len(SIZE_MAX) > 0 && vec_len(register) > 0 && vec_len(typedef) > 0 && vec_len(new) > 0 {
        INT64_MAX[0] = SIZE_MAX[0] + register[0] + typedef[0] + new[0] + int64_t;
    }
    if vec_len(sizeof) > 0 && vec_len(class) > 0 && vec_len(rt_fail_s) > 0 {
        sizeof[0] = rt_fail_s[0];
        class[0] = rt_fail_s[0] * 2.0;
    }
    if vec_len(rt_fail_s) > 0 { rt_fail_s[0] } else { 0.0 }
}
"#,
    );

    let driver_c = dir.join("shadow_driver.c");
    write_file(
        &driver_c,
        r#"#include "shadow_kw.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

int main(int argc, char** argv) {
    /* Deliberately call BEFORE explicit cm_runtime_init() to verify lazy init is never shadowed! */
    int64_t vals[2] = { 101, 202 };
    if (argc >= 2 && strcmp(argv[1], "oob_lazy") == 0) {
        return (int)cm_shadow_init(vals, 2, 99);
    }
    assert(cm_shadow_init(vals, 2, 0) == 101);
    assert(cm_shadow_init(vals, 2, 1) == 202);

    double rt_arr[1] = { 3.25 };
    double c16_arr[1] = { 0.75 };
    int64_t cm_arr[1] = { 0 };
    int64_t c32_arr[1] = { 0 };
    double pref_r = cm_prefix_and_underscore_params(NULL, 0, rt_arr, 1, cm_arr, 1, 55, c16_arr, 1, c32_arr, 1);
    assert(pref_r == 4.0);
    assert(cm_arr[0] == 55);
    assert(c32_arr[0] == 56);

    double v1[1] = { 1.25 };
    double out_f[1] = { 0.0 };
    int64_t sm[1] = { 10 };
    int64_t out_i[1] = { 0 };
    double rst[1] = { 2.5 };
    int64_t reg[1] = { 20 };
    double sz[1] = { 0.0 };
    int64_t td[1] = { 30 };
    double cls[1] = { 0.0 };
    int64_t nw[1] = { 40 };

    double r = cm_keywords_and_typedefs(
        v1, 1,
        out_f, 1,
        sm, 1,
        out_i, 1,
        rst, 1,
        reg, 1,
        sz, 1,
        td, 1,
        cls, 1,
        nw, 1,
        7,
        0.25
    );
    assert(r == 4.0);
    assert(out_f[0] == 4.0);
    assert(sz[0] == 4.0);
    assert(cls[0] == 8.0);
    assert(out_i[0] == 107);

    cm_runtime_shutdown();
    printf("SHADOW_KW_OK\n");
    return 0;
}
"#,
    );

    let cc_san = san_cc();

    for (mode, extra) in [("mir", vec!["--from-mir"]), ("ast", vec![])] {
        let clib_dir = dir.join(format!("clib_{mode}"));
        let mut args = extra;
        args.extend(["--emit-c-lib", path_str(&clib_dir), path_str(&lib_cm)]);
        let emit = run_proto(&args, scaled(120));
        assert_eq!(emit.status.code(), Some(0), "{mode}:\n{}", report(&emit));

        let h_path = clib_dir.join("shadow_kw.h");
        let c_path = clib_dir.join("shadow_kw.c");

        // Header alone must pass strict C11 syntax check (-Wall -Wextra -Werror -Wpedantic)
        let mut h_chk = Command::new(&cc_san);
        h_chk.args([
            "-std=c11",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-Wpedantic",
            "-fsyntax-only",
            "-x",
            "c",
            path_str(&h_path),
        ]);
        let h_out = run_cmd(h_chk, "c11 header syntax", scaled(60));
        assert!(h_out.status.success(), "{mode} header C11:\n{}", report(&h_out));

        // Also check C++17 extern "C" header compatibility when c++ / g++ / clang++ is present
        if let Ok(cxx_probe) = Command::new("c++").arg("--version").output() {
            if cxx_probe.status.success() {
                let cxx_tu = clib_dir.join("cxx_check.cpp");
                write_file(&cxx_tu, "#include \"shadow_kw.h\"\nint main() { return 0; }\n");
                let mut cxx_cmd = Command::new("c++");
                cxx_cmd.args([
                    "-std=c++17",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-I",
                    path_str(&clib_dir),
                    "-fsyntax-only",
                    path_str(&cxx_tu),
                ]);
                let cxx_out = run_cmd(cxx_cmd, "c++17 header syntax", scaled(60));
                assert!(cxx_out.status.success(), "{mode} header C++17:\n{}", report(&cxx_out));
            }
        }

        // Compile sanitized binary under ASan+UBSan+LSan + -Werror
        let lib_obj = clib_dir.join("shadow_kw.o");
        let mut cc_lib = Command::new(&cc_san);
        cc_lib.args([
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-fno-omit-frame-pointer",
        ]);
        cc_lib.args(EMITTED_C_WARN_FLAGS);
        cc_lib.args(["-c", path_str(&c_path), "-o", path_str(&lib_obj)]);
        let cc_lib_out = run_cmd(cc_lib, "cc shadow_kw.c", scaled(120));
        assert!(cc_lib_out.status.success(), "{mode} lib compile:\n{}", report(&cc_lib_out));

        let drv_obj = clib_dir.join("shadow_driver.o");
        let mut cc_drv = Command::new(&cc_san);
        cc_drv.args([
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
            "-I",
            path_str(&clib_dir),
            "-c",
            path_str(&driver_c),
            "-o",
            path_str(&drv_obj),
        ]);
        let cc_drv_out = run_cmd(cc_drv, "cc shadow_driver.c", scaled(120));
        assert!(cc_drv_out.status.success(), "{mode} driver compile:\n{}", report(&cc_drv_out));

        let bin = clib_dir.join("shadow_bin");
        let mut link = Command::new(&cc_san);
        link.args([
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-o",
            path_str(&bin),
            path_str(&drv_obj),
            path_str(&lib_obj),
            "-lm",
        ]);
        let link_out = run_cmd(link, "link shadow_bin", scaled(120));
        assert!(link_out.status.success(), "{mode} link:\n{}", report(&link_out));

        // 1) Normal run (0 leaks, 0 UB)
        let mut run_ok = Command::new(&bin);
        run_ok.env("ASAN_OPTIONS", "detect_leaks=1");
        let ok_out = run_cmd(run_ok, "run shadow_bin", scaled(60));
        assert_eq!(ok_out.status.code(), Some(0), "{mode}:\n{}", report(&ok_out));
        assert_eq!(text(&ok_out.stdout).trim(), "SHADOW_KW_OK", "{mode}:\n{}", report(&ok_out));
        for bad in ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"] {
            assert!(!text(&ok_out.stderr).contains(bad), "{mode} sanitizer hit {bad}:\n{}", report(&ok_out));
        }

        // 2) Lazy-init OOB stop when parameter is named `cm_runtime_initialized` (must exit 1 cleanly, NOT UBSan null-deref!)
        let mut run_oob = Command::new(&bin);
        run_oob.arg("oob_lazy");
        run_oob.env("ASAN_OPTIONS", "detect_leaks=1");
        let oob_out = run_cmd(run_oob, "run shadow_bin oob_lazy", scaled(60));
        assert_eq!(oob_out.status.code(), Some(1), "{mode} oob_lazy:\n{}", report(&oob_out));
        let oob_err = text(&oob_out.stderr);
        assert!(oob_err.contains("index out of range"), "{mode} oob_lazy stderr:\n{}", report(&oob_out));
        for bad in ["AddressSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"] {
            assert!(!oob_err.contains(bad), "{mode} oob_lazy sanitizer hit {bad}:\n{}", report(&oob_out));
        }
    }
}
