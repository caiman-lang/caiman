//! Integration suite for defunctionalized escaping closures (`Fn$<hash>`) and `std/par`:
//! - `Fn$<hash>` defunctionalization (`0` C function pointers, `Send` derived from captures,
//!   once-closure `E0102`, `RN-6 <= 1.20x`, `RN-7 <= 64` variants and `<= 64 B` payload).
//! - `par_map`, `par_filter`, `par_fold`, `par_reduce` (`E0301` impure, `E0403` non-`Send`,
//!   `E0112` mutable capture, inline fast path `N <= 1024` or `CAIMAN_PAR_THREADS=1`).
//! - `RN-D5-3` (`0` `float_bits` difference across `CAIMAN_PAR_THREADS` in `{1, 2, 4, 8}` and `200` `--seed` schedules).
//! - `par_map_io` and `par_map_io_retry` over `std/syncx` `ErrGroup` + `std/ctx` (`max_concurrency`,
//!   input index preservation, sibling cancel + `on_unwind` drain on first `Err`, `E0408` idempotency).
//! - Parity across `interp`, `--run-mir`, `--run-c`, and `--run-c --from-mir`, plus ASan+UBSan+LSan `0` leaks.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{label}: {msg}\n{}", report(out));
    }
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`\n{}", report(out));
    }
}

fn parse_stat(out: &Output, key: &str, label: &str) -> u64 {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    let pat = format!(" {key}=");
    line.split(&pat)
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: missing `{key}` in stats line: {line}"))
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/par_pkg"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_pkg_with_deps(dir: &Path, deps: &str, main_cm: &str) {
    fs::write(
        dir.join("caiman.toml"),
        format!("package = \"par_pkg_test\"\nlayer = 4\ndepends = [{deps}]\n"),
    )
    .expect("write caiman.toml");
    fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn write_pkg(dir: &Path, main_cm: &str) {
    write_pkg_with_deps(dir, "\"std\", \"ctx\", \"syncx\", \"par\"", main_cm);
}

fn write_standalone(dir: &Path, main_cm: &str) {
    write_pkg_with_deps(dir, "", main_cm);
}

fn run_bin(args: &[&str], dir: &Path, env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_all_engines(dir: &Path, want_stdout: &str, max_live: u64, envs: &[(&str, &str)]) {
    let interp = run_bin(&["main.cm"], dir, envs, 120);
    assert!(interp.status.success(), "interp failed:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), want_stdout, "interp stdout mismatch:\n{}", report(&interp));

    let mir = run_bin(&["--run-mir", "main.cm"], dir, envs, 120);
    assert!(mir.status.success(), "--run-mir failed:\n{}", report(&mir));
    assert_eq!(text(&mir.stdout), want_stdout, "--run-mir stdout mismatch:\n{}", report(&mir));

    for (mode, args) in [
        ("run-c", vec!["--run-c", "main.cm"]),
        ("run-c-mir", vec!["--run-c", "--from-mir", "main.cm"]),
    ] {
        for (tag, cflags, san) in [("o2", O2_FLAGS, false), ("san", SAN_FLAGS, true)] {
            let label = format!("{mode}-{tag}");
            let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
            let mut all_envs = Vec::from(envs);
            all_envs.push(("CAIMAN_CFLAGS", cflags));
            all_envs.push(("CAIMAN_STATS", "1"));
            all_envs.push(("CAIMAN_LINT", "deny"));
            if san {
                all_envs.push(("ASAN_OPTIONS", "detect_leaks=1"));
            }
            let out = run_bin(&args, dir, &all_envs, 240);
            if san {
                no_findings(&out, &label);
            }
            assert!(out.status.success(), "{label} failed:\n{}", report(&out));
            assert_eq!(text(&out.stdout), want_stdout, "{label} stdout mismatch:\n{}", report(&out));
            let live = parse_stat(&out, "live", &label);
            assert!(live <= max_live, "{label}: leaked live blocks {live} > {max_live}\n{}", report(&out));
        }
    }
}

fn assert_compile_fail_with(label: &str, standalone: bool, main_cm: &str, want_code: &str) {
    let dir = scratch(label);
    if standalone {
        write_standalone(&dir, main_cm);
    } else {
        write_pkg(&dir, main_cm);
    }
    let out = run_bin(&["main.cm"], &dir, &[], 60);
    assert!(!out.status.success(), "{label}: expected compile failure {want_code}\n{}", report(&out));
    let combined = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(
        combined.contains(want_code),
        "{label}: expected error code `{want_code}` in output:\n{}",
        report(&out)
    );
}

fn assert_compile_fail(label: &str, main_cm: &str, want_code: &str) {
    assert_compile_fail_with(label, false, main_cm, want_code);
}

fn assert_standalone_compile_fail(label: &str, main_cm: &str, want_code: &str) {
    assert_compile_fail_with(label, true, main_cm, want_code);
}

fn generated_c_section(c_src: &str) -> &str {
    let marker = "__attribute__((visibility(\"default\"))) int main(int argc, char** argv);\n#endif";
    if let Some(pos) = c_src.find(marker) {
        &c_src[pos + marker.len()..]
    } else if let Some(pos) = c_src.find("#line 1 \"caiman_generated.c\"") {
        &c_src[pos..]
    } else {
        c_src
    }
}

fn count_c_fn_ptrs(c_src: &str) -> usize {
    generated_c_section(c_src)
        .lines()
        .filter(|line| {
            let t = line.trim();
            !t.starts_with("//") && !t.starts_with("/*") && !t.starts_with('*')
        })
        .filter(|line| line.contains("(*"))
        .count()
}

#[test]
fn t1_defunctionalization_zero_fn_ptrs_send_once_closures_and_rn7() {
    let dir = scratch("defun_core");
    write_standalone(
        &dir,
        r#"
struct FnBox {
    step: fn(Int): Int,
}

fn apply_boxed(b: borrow FnBox, x: Int): Int {
    let f = b.step;
    f(x)
}

fn make_adder(k: Int, mul: Int): fn(Int): Int {
    if mul == 1 {
        x => x + k
    } else {
        x => x * mul + k
    }
}

fn worker_call(f: fn(Int): Int, x: Int, out: Channel[Int]) with Suspend {
    discard send(out, f(x));
}

pub fn main() with Spawn, Suspend {
    let f1 = make_adder(10, 1);
    let f2 = make_adder(5, 3);
    let b1 = FnBox { step: f1 };
    let b2 = FnBox { step: f2 };
    let ch: Channel[Int] = channel(4, Block);
    discard spawn worker_call(f1, 7, ch.clone());
    discard spawn worker_call(f2, 7, ch.clone());
    let s = recv(ch) + recv(ch);
    print(apply_boxed(b1, 4), apply_boxed(b2, 4), s);
}
"#,
    );

    run_all_engines(&dir, "14 17 43\n", 16, &[]);

    // Verify 0 C function pointers and RN-7 bounds (<= 64 variants, <= 64 B capture payload) in emitted C.
    for (tag, out_file, args) in [
        ("c", "out.c", vec!["--emit-c", "main.cm", "-o", "out.c"]),
        ("mir-c", "out_mir.c", vec!["--from-mir", "--emit-c", "main.cm", "-o", "out_mir.c"]),
    ] {
        let out = run_bin(&args, &dir, &[], 60);
        assert!(out.status.success(), "{tag} emit failed:\n{}", report(&out));
        let path = dir.join(out_file);
        let c_src = fs::read_to_string(&path).expect("read emitted C");
        assert_eq!(count_c_fn_ptrs(&c_src), 0, "{tag}: unexpected C function pointer in emitted C");
        let gen_src = generated_c_section(&c_src);
        assert!(
            gen_src.contains("S_Fn_") && gen_src.contains("cm__Fn_"),
            "{tag}: expected defunctionalized `S_Fn_` tagged enum and `cm__Fn_` dispatch in emitted C"
        );
        // RN-7: verify synthesized S_Fn_ tagged enums have <= 64 variants and <= 64 B capture fields.
        let mut max_variants = 0usize;
        for line in gen_src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("typedef struct S_Fn_") {
                let variants = trimmed.matches("} v").count();
                if variants > max_variants {
                    max_variants = variants;
                }
                for seg in trimmed.split("struct {").skip(1) {
                    if let Some(fields_str) = seg.split('}').next() {
                        let fields = fields_str.split(';').filter(|s| !s.trim().is_empty()).count();
                        assert!(fields * 8 <= 64, "{tag}: RN-7 capture payload exceeded 64B ({fields} fields)");
                    }
                }
            }
        }
        assert!(max_variants >= 2 && max_variants <= 64, "{tag}: RN-7 variants out of bounds ({max_variants})");
    }

    // Once-closure (`unique` capture) called twice -> E0102.
    assert_standalone_compile_fail(
        "once_closure_e0102",
        r#"
pub fn main() {
    let buf = bytes_from_str("abc");
    let f: fn(): Int = () => bytes_len(buf);
    print(f(), f());
}
"#,
        "E0102",
    );

    // Non-Send capture (`dyn Shape`) escaping into `spawn` -> E0403.
    assert_standalone_compile_fail(
        "nonsend_capture_e0403",
        r#"
sealed trait Shape { fn area(borrow self): Int; }
struct Boxed { side: Int }
impl Shape for Boxed { fn area(borrow self): Int { self.side } }
fn run_cb(f: fn(): Int) { discard f(); }
pub fn main() with Spawn {
    let d: dyn Shape = Boxed { side: 42 };
    let f: fn(): Int = () => d.area();
    discard spawn run_cb(f);
}
"#,
        "E0403",
    );

    // Mutable `var` capture in escaping closure -> E0112.
    assert_standalone_compile_fail(
        "var_escape_e0112",
        r#"
pub fn main() {
    var x = 1;
    let f: fn(): Int = () => { x = x + 1; x };
    print(f());
}
"#,
        "E0112",
    );
}

#[test]
fn t2_par_pure_map_filter_fold_reduce_inline_and_compile_errors() {
    let dir = scratch("par_pure");
    write_pkg(
        &dir,
        r#"
import std.par.par;

fn make_seq(n: Int): Vec[Int] {
    var xs: Vec[Int] = vec_new();
    var i = 0;
    while i < n {
        vec_push(xs, (i % 17) + 1);
        i = i + 1;
    }
    xs
}

pub fn main() with Spawn, Suspend {
    let empty: Vec[Int] = vec_new();
    let single = make_seq(1);
    let small = make_seq(400);
    let big = make_seq(2500);

    let m_empty = par_map(empty, x => x + 1);
    let m_single = par_map(single, x => x * 10);
    let m_small = par_map(small, x => x * 2);
    let f_big = par_filter(big, x => x % 2 == 0);
    let r_empty = par_reduce(empty, (a, b) => a + b);
    let r_big = par_reduce(big, (a, b) => a + b);
    let fold_big = par_fold(big, () => 0, (acc, x) => acc + x, (a, b) => a + b);

    var expect_big = 0;
    var i = 0;
    while i < 2500 {
        expect_big = expect_big + ((i % 17) + 1);
        i = i + 1;
    }
    let big_ok = match r_big { Some(v) => v == expect_big, None => false };
    print(
        vec_len(m_empty) == 0,
        m_single[0] == 10,
        vec_len(m_small) == 400 && m_small[5] == 12,
        vec_len(f_big) > 0 && vec_len(f_big) < 2500,
        r_empty is None,
        big_ok && fold_big == expect_big
    );
}
"#,
    );

    run_all_engines(&dir, "true true true true true true\n", 16, &[("CAIMAN_PAR_THREADS", "4")]);
    run_all_engines(&dir, "true true true true true true\n", 16, &[("CAIMAN_PAR_THREADS", "1")]);

    // Verify inline fast path (`0` spawned frames) when CAIMAN_PAR_THREADS=1 even for N = 2500.
    {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let out = run_bin(
            &["--run-c", "main.cm"],
            &dir,
            &[("CAIMAN_PAR_THREADS", "1"), ("CAIMAN_STATS", "1"), ("CAIMAN_CFLAGS", O2_FLAGS)],
            120,
        );
        assert!(out.status.success(), "inline check failed:\n{}", report(&out));
        assert_eq!(parse_stat(&out, "frames_spawn", "inline-1"), 0);
    }

    // Verify inline fast path (`0` spawned frames) when N <= 1024 even with CAIMAN_PAR_THREADS=8.
    let small_dir = scratch("par_inline_small");
    write_pkg(
        &small_dir,
        r#"
import std.par.par;
pub fn main() with Spawn, Suspend {
    var xs: Vec[Int] = vec_new();
    var i = 0;
    while i < 1024 { vec_push(xs, i); i = i + 1; }
    let ys = par_map(xs, x => x + 1);
    let s = par_fold(ys, () => 0, (a, x) => a + x, (a, b) => a + b);
    print(s == 1024 * 1025 / 2);
}
"#,
    );
    {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let out = run_bin(
            &["--run-c", "main.cm"],
            &small_dir,
            &[("CAIMAN_PAR_THREADS", "8"), ("CAIMAN_STATS", "1"), ("CAIMAN_CFLAGS", O2_FLAGS)],
            120,
        );
        assert!(out.status.success(), "small inline failed:\n{}", report(&out));
        assert_eq!(text(&out.stdout), "true\n");
        assert_eq!(parse_stat(&out, "frames_spawn", "inline-small"), 0);
    }

    // Impure callback on par_map -> E0301.
    assert_compile_fail(
        "par_map_impure_e0301",
        r#"
import std.par.par;
pub fn main() with Spawn, Suspend, Clock {
    var xs: Vec[Int] = vec_new();
    vec_push(xs, 1);
    let ys = par_map(xs, x => x + monotonic_ms());
    print(vec_len(ys));
}
"#,
        "E0301",
    );

    // Impure callback on par_fold -> E0301.
    assert_compile_fail(
        "par_fold_impure_e0301",
        r#"
import std.par.par;
pub fn main() with Spawn, Suspend, Net {
    var xs: Vec[Int] = vec_new();
    vec_push(xs, 1);
    let tot = par_fold(xs, () => 0, (acc, x) => { net_call(); acc + x }, (a, b) => a + b);
    print(tot);
}
"#,
        "E0301",
    );

    // Non-Send capture (`dyn Shape`) in par_map -> E0403.
    assert_compile_fail(
        "par_map_nonsend_e0403",
        r#"
import std.par.par;
sealed trait Shape { fn area(borrow self): Int; }
struct Boxed { side: Int }
impl Shape for Boxed { fn area(borrow self): Int { self.side } }
pub fn main() with Spawn, Suspend {
    var xs: Vec[Int] = vec_new();
    vec_push(xs, 1);
    let d: dyn Shape = Boxed { side: 5 };
    let ys = par_map(xs, x => x + d.area());
    print(vec_len(ys));
}
"#,
        "E0403",
    );
}

#[test]
fn t3_par_deterministic_float_bits_across_threads_and_200_seeds_rn_d5_3() {
    let dir = scratch("par_float_det");
    write_pkg(
        &dir,
        r#"
import std.par.par;

pub fn main() with Spawn, Suspend {
    var xs: Vec[Float] = vec_new();
    var i = 0;
    while i < 4500 {
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        let v = sign * (float(i) * 0.123456789012345 - 250.0) + 1e-9 / float((i % 7) + 1);
        vec_push(xs, v);
        i = i + 1;
    }
    let red = match par_reduce(xs, (a, b) => a + b) {
        Some(v) => v,
        None => 0.0,
    };
    let fld = par_fold(xs, () => 0.0, (acc, x) => acc + x * 1.0000001, (a, b) => a + b);
    print(float_bits(red), float_bits(fld));
}
"#,
    );

    // Baseline float_bits at W = 1 under C (-O2 -ffp-contract=off).
    let baseline = {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let out = run_bin(
            &["--run-c", "main.cm"],
            &dir,
            &[("CAIMAN_PAR_THREADS", "1"), ("CAIMAN_CFLAGS", O2_FLAGS)],
            120,
        );
        assert!(out.status.success(), "W=1 baseline failed:\n{}", report(&out));
        text(&out.stdout)
    };
    assert!(!baseline.trim().is_empty(), "empty float_bits output");

    // RN-D5-3a: W in {1, 2, 4, 8} across C, C-from-MIR, MIR-exec, and interpreter.
    for w in ["1", "2", "4", "8"] {
        let envs = [("CAIMAN_PAR_THREADS", w)];
        let i_out = run_bin(&["main.cm"], &dir, &envs, 120);
        assert!(i_out.status.success(), "interp W={w} failed:\n{}", report(&i_out));
        assert_eq!(text(&i_out.stdout), baseline, "interp W={w} float_bits drifted");

        let m_out = run_bin(&["--run-mir", "main.cm"], &dir, &envs, 120);
        assert!(m_out.status.success(), "mir W={w} failed:\n{}", report(&m_out));
        assert_eq!(text(&m_out.stdout), baseline, "mir W={w} float_bits drifted");

        for args in [vec!["--run-c", "main.cm"], vec!["--run-c", "--from-mir", "main.cm"]] {
            let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
            let c_out = run_bin(&args, &dir, &[("CAIMAN_PAR_THREADS", w), ("CAIMAN_CFLAGS", O2_FLAGS)], 120);
            assert!(c_out.status.success(), "C W={w} failed:\n{}", report(&c_out));
            assert_eq!(text(&c_out.stdout), baseline, "C ({:?}) W={w} float_bits drifted", args);
        }
    }

    // RN-D5-3b: 200 --seed schedules at W = 4.
    for seed in 1..=200 {
        let seed_s = seed.to_string();
        let out = run_bin(
            &["--seed", &seed_s, "main.cm"],
            &dir,
            &[("CAIMAN_PAR_THREADS", "4")],
            60,
        );
        assert!(out.status.success(), "seed {seed} failed:\n{}", report(&out));
        assert!(
            text(&out.stdout).contains(baseline.trim()),
            "seed {seed} float_bits drifted from `{}`:\n{}",
            baseline.trim(),
            report(&out)
        );
    }
}

#[test]
fn t4_par_map_io_bounded_order_cancel_and_unwind_leaks() {
    let dir = scratch("par_io");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.par.par;

enum JobErr {
    Failed(Int),
    Ctx(SyncxErr),
}
impl Error for JobErr { code: "E_JOB", retryable: true, personal: false }
impl Convert[SyncxErr, JobErr] for SyncxErr {
    fn convert(self): JobErr { JobErr::Ctx(self) }
}

resource type CleanupFlag closes JobErr {
    cleaned: Channel[Int],
    on_unwind(self) deadline 16 {
        let CleanupFlag { cleaned } = self;
        discard send(cleaned, 1);
    }
}

fn close_flag(own f: CleanupFlag) with Suspend {
    let CleanupFlag { cleaned } = f;
    discard send(cleaned, 1);
}

fn test_order_cap(ctx: borrow Context, items: borrow Vec[Int]): Bool with Spawn, Suspend, Clock {
    let cur_ch: Channel[Int] = channel(1, Block); discard send(cur_ch, 0);
    let max_ch: Channel[Int] = channel(1, Block); discard send(max_ch, 0);
    let ok_res: Result[JobErr, Vec[Int]] = par_map_io(ctx, 3, items, (gctx, x) => {
        discard ctx_check(gctx);
        let c = recv(cur_ch) + 1;
        let mx = recv(max_ch);
        discard send(max_ch, if c > mx { c } else { mx });
        discard send(cur_ch, c);
        var y = 0;
        let spins = 12 - x;
        while y < spins { yield(); y = y + 1; }
        let c2 = recv(cur_ch) - 1;
        discard send(cur_ch, c2);
        Ok(x * 100 + 7)
    });
    let order_ok = match ok_res {
        Ok(out) => {
            var good = vec_len(out) == 12;
            var j = 0;
            while j < 12 {
                if out[j] != j * 100 + 7 { good = false; }
                j = j + 1;
            }
            good
        },
        Err(_) => false,
    };
    let cap_ok = recv(max_ch) <= 3 && recv(cur_ch) == 0;
    order_ok && cap_ok
}

fn test_cancel_drain(ctx: borrow Context, items: borrow Vec[Int]): Bool with Spawn, Suspend, Clock {
    let started: Channel[Int] = channel(16, Block);
    let cleaned: Channel[Int] = channel(16, Block);
    let stall: Channel[Int] = channel(1, Block);
    let fail_res = par_map_io(ctx, 4, items, (gctx, x) => {
        let flag = CleanupFlag { cleaned: cleaned.clone() };
        discard send(started, 1);
        if x == 2 {
            close_flag(flag);
            Err(JobErr::Failed(2))
        } else {
            select {
                _ <- recv(stall) => {},
                _ <- ctx_done(gctx) => {},
            }
            close_flag(flag);
            Ok(x)
        }
    });
    var s_cnt = 0;
    while try_recv(started) is Some(_) { s_cnt = s_cnt + 1; }
    var c_cnt = 0;
    while try_recv(cleaned) is Some(_) { c_cnt = c_cnt + 1; }
    fail_res is Err(JobErr::Failed(2)) && s_cnt > 0 && c_cnt == s_cnt
}

pub fn main() with Spawn, Suspend, Clock {
    let ctx = ctx_background();
    var items: Vec[Int] = vec_new();
    var i = 0;
    while i < 12 {
        vec_push(items, i);
        i = i + 1;
    }
    let ok1 = test_order_cap(ctx, items);
    let ok2 = test_cancel_drain(ctx, items);
    let bad_cfg = par_map_io(ctx, 0, items, (_c, x) => Ok(x));
    let bad_ok = bad_cfg is Err(JobErr::Ctx(_));
    print(ok1, ok2, bad_ok);
}
"#,
    );

    run_all_engines(&dir, "true true true\n", 16, &[]);
}

#[test]
fn t5_par_map_io_retry_idempotent_e0408_and_recovery() {
    let dir = scratch("par_io_retry");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.par.par;

enum NetErr {
    Transient,
    Fatal,
    Ctx(SyncxErr),
}
impl Error for NetErr { code: "E_NET", retryable: true, personal: false }
impl Convert[SyncxErr, NetErr] for SyncxErr {
    fn convert(self): NetErr { NetErr::Ctx(self) }
}

idempotent fn fetch_item(gctx: Context, x: Int, fail_on: Int): Result[NetErr, Int] {
    discard gctx;
    if x == fail_on {
        Err(NetErr::Transient)
    } else {
        Ok(x * 10)
    }
}

pub fn main() with Spawn, Suspend, Clock, Rand {
    let ctx = ctx_background();
    var items: Vec[Int] = vec_new();
    var i = 0;
    while i < 6 { vec_push(items, i); i = i + 1; }
    let policy = RetryPolicy { max_attempts: 3, initial_backoff_ms: 4, max_backoff_ms: 8 };

    let res_ok = par_map_io_retry(ctx, 2, policy, items, (gctx, x) => fetch_item(gctx, x, -1));
    let ok = match res_ok {
        Ok(out) => vec_len(out) == 6 && out[0] == 0 && out[3] == 30 && out[5] == 50,
        Err(_) => false,
    };

    let t0 = monotonic_ms();
    let res_retry = par_map_io_retry(ctx, 2, policy, items, (gctx, x) => fetch_item(gctx, x, 3));
    let elapsed = monotonic_ms() - t0;
    let retry_ok = res_retry is Err(NetErr::Transient) && elapsed >= 8;

    let bad_policy = RetryPolicy { max_attempts: 0, initial_backoff_ms: 1, max_backoff_ms: 4 };
    let bad = par_map_io_retry(ctx, 2, bad_policy, items, (gctx, x) => { discard gctx; Ok(x) });
    print(ok, retry_ok, bad is Err(NetErr::Ctx(_)));
}
"#,
    );

    run_all_engines(&dir, "true true true\n", 16, &[]);

    // Non-idempotent callback in par_map_io_retry -> E0408.
    assert_compile_fail(
        "par_io_retry_non_idempotent_e0408",
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.par.par;

enum AppErr { Ctx(SyncxErr) }
impl Error for AppErr { code: "E_APP", retryable: true, personal: false }
impl Convert[SyncxErr, AppErr] for SyncxErr {
    fn convert(self): AppErr { AppErr::Ctx(self) }
}

pub fn main() with Spawn, Suspend, Clock, Rand {
    let ctx = ctx_background();
    var items: Vec[Int] = vec_new();
    vec_push(items, 1);
    let policy = RetryPolicy { max_attempts: 3, initial_backoff_ms: 1, max_backoff_ms: 2 };
    let r = par_map_io_retry(ctx, 2, policy, items, (_c, x) => Ok(x + monotonic_ms()));
    print(r is Ok(_));
}
"#,
        "E0408",
    );
}

#[test]
fn t6_closure_rn6_dispatch_smoke_and_sanitized_no_leaks() {
    let dir = scratch("rn6_defun");
    write_standalone(
        &dir,
        r#"
fn pick(kind: Int, k: Int): fn(Int): Int {
    if kind == 0 {
        x => (x * x + k) % 1000003
    } else {
        x => (k + x * x) % 1000003
    }
}

pub fn main() {
    var total = 0;
    var pass = 0;
    while pass < 4 {
        let f = pick(pass % 2, pass);
        var j = 0;
        var s = 0;
        while j < 5000 {
            let x = j * 7 + 1;
            if x % 3 != 0 {
                s = s + f(x);
            }
            j = j + 1;
        }
        total = total + s;
        pass = pass + 1;
    }
    print(total);
}
"#,
    );

    // Deterministic output across all engines + sanitized zero-leak check.
    let out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(out.status.success(), "interp failed:\n{}", report(&out));
    let expected = text(&out.stdout);
    assert!(!expected.trim().is_empty());
    run_all_engines(&dir, &expected, 16, &[]);

    // RN-6: measure defunctionalized closure dispatch vs direct loop in release C (-O2 -ffp-contract=off).
    let bench_defun_dir = scratch("rn6_bench_defun");
    write_standalone(
        &bench_defun_dir,
        r#"
fn pick(kind: Int, k: Int): fn(Int): Int {
    if kind == 0 {
        x => {
            let a = x * 13 + k;
            let b = (x + 7) * 17 + k;
            (a * 31 + b * 29) + (a - b) * (x + 3)
        }
    } else {
        x => {
            let a = k + x * 17;
            let b = k + (x + 5) * 19;
            (a * 29 + b * 31) + (a - b) * (x + 5)
        }
    }
}
pub fn main() {
    var acc = 0;
    var p = 0;
    while p < 4000 {
        let f0 = pick(0, p);
        let f1 = pick(1, p);
        var j = 0;
        while j < 30000 {
            let f = if j % 2 == 0 { f0 } else { f1 };
            acc = acc + f(j);
            j = j + 1;
        }
        p = p + 1;
    }
    print(acc);
}
"#,
    );
    let bench_loop_dir = scratch("rn6_bench_loop");
    write_standalone(
        &bench_loop_dir,
        r#"
pub fn main() {
    var acc = 0;
    var p = 0;
    while p < 4000 {
        var j = 0;
        while j < 30000 {
            let kind = if j % 2 == 0 { 0 } else { 1 };
            if kind == 0 {
                let a = j * 13 + p;
                let b = (j + 7) * 17 + p;
                acc = acc + ((a * 31 + b * 29) + (a - b) * (j + 3));
            } else {
                let a = p + j * 17;
                let b = p + (j + 5) * 19;
                acc = acc + ((a * 29 + b * 31) + (a - b) * (j + 5));
            }
            j = j + 1;
        }
        p = p + 1;
    }
    print(acc);
}
"#,
    );

    let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let c_defun = bench_defun_dir.join("defun.c");
    let bin_defun = bench_defun_dir.join("defun_bin");
    let c_loop = bench_loop_dir.join("loop.c");
    let bin_loop = bench_loop_dir.join("loop_bin");
    let e1 = run_bin(&["--from-mir", "--emit-c", "main.cm", "-o", c_defun.to_str().unwrap()], &bench_defun_dir, &[], 60);
    let e2 = run_bin(&["--from-mir", "--emit-c", "main.cm", "-o", c_loop.to_str().unwrap()], &bench_loop_dir, &[], 60);
    assert!(e1.status.success(), "emit defun failed:\n{}", report(&e1));
    assert!(e2.status.success(), "emit loop failed:\n{}", report(&e2));

    let cc = repo_root().join("tools/macos/bin/cc");
    let cc_cmd = if cc.exists() { cc.to_str().unwrap().to_string() } else { "cc".to_string() };
    let rt_inc = repo_root().join("runtime");
    for (c_p, b_p) in [(&c_defun, &bin_defun), (&c_loop, &bin_loop)] {
        let st = Command::new(&cc_cmd)
            .args(["-O2", "-ffp-contract=off", "-I", rt_inc.to_str().unwrap(), c_p.to_str().unwrap(), "-o", b_p.to_str().unwrap(), "-lpthread", "-lm"])
            .output()
            .expect("compile rn6 bench");
        assert!(st.status.success(), "compile failed:\n{}", report(&st));
    }
    let time_one = |bin: &Path| -> (u128, String) {
        let t0 = std::time::Instant::now();
        let o = Command::new(bin).output().expect("run rn6 bin");
        let dt = t0.elapsed().as_nanos();
        assert!(o.status.success());
        (dt, text(&o.stdout))
    };
    let (ns_w_d, out_d) = time_one(&bin_defun);
    let (ns_w_l, out_l) = time_one(&bin_loop);
    let _ = (ns_w_d, ns_w_l);
    assert_eq!(out_d, out_l, "RN-6 output mismatch");
    let mut ns_defun = u128::MAX;
    let mut ns_loop = u128::MAX;
    for _ in 0..5 {
        let (dt_d, _) = time_one(&bin_defun);
        let (dt_l, _) = time_one(&bin_loop);
        if dt_d < ns_defun { ns_defun = dt_d; }
        if dt_l < ns_loop { ns_loop = dt_l; }
    }
    let ratio = ns_defun as f64 / ns_loop.max(1) as f64;
    eprintln!("RN-6 timing: defun={}ms loop={}ms ratio={:.3}x", ns_defun / 1_000_000, ns_loop / 1_000_000, ratio);
    assert!(ratio <= 1.20, "RN-6 ratio {ratio:.3}x > 1.20x");
}
