use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REPORTS: &[&str] = &[
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repo root").to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let dir = repo_root().join("scratch").join("iter_fusion").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn run_mode(dir: &Path, stem: &str, src: &str, args: &[&str]) -> std::process::Output {
    let p = dir.join(format!("{stem}.cm"));
    fs::write(&p, src).expect("write .cm");
    Command::new(BIN).args(args).arg(&p).output().expect("run caiman-proto")
}

fn run_check(dir: &Path, stem: &str, src: &str) -> std::process::Output {
    run_mode(dir, stem, src, &[])
}

fn assert_parity(dir: &Path, stem: &str, src: &str, want: &str) {
    for (label, args) in [
        ("interp", vec![]),
        ("mir", vec!["--run-mir"]),
        ("c", vec!["--run-c"]),
        ("c-mir", vec!["--run-c", "--from-mir"]),
    ] {
        let out = run_mode(dir, stem, src, &args);
        assert!(
            out.status.success(),
            "{stem} ({label}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let got = String::from_utf8_lossy(&out.stdout);
        assert_eq!(got, want, "{stem} ({label}) stdout mismatch");
    }
}

fn cc_bin() -> PathBuf {
    let macos_cc = repo_root().join("tools/macos/bin/cc");
    if cfg!(target_os = "macos") && macos_cc.exists() {
        macos_cc
    } else {
        PathBuf::from("gcc")
    }
}

#[test]
fn for_loops_and_ranges_parity() {
    let dir = scratch("for_ranges");
    let src = r#"// modes: new
trait IntSeq {
    fn len(borrow self): Int;
    fn at(borrow self, i: Int): Int;
}

struct Grid {
    w: Int,
    h: Int,
}

impl IntSeq for Grid {
    fn len(borrow self): Int { self.w * self.h }
    fn at(borrow self, i: Int): Int { (i / self.w) * 10 + (i % self.w) }
}

pub fn main() {
    // 1. Half-open range a..b and empty range
    var s = 0;
    for x in 3..8 { s = s + x; }
    for _ in 5..5 { s = s + 999; }
    for (i, x) in 10..13 { s = s + i * 100 + x; }

    // 2. Vec + Slice + break/continue + (i, x)
    let xs = [4, 7, 2, 9, 5];
    var vsum = 0;
    for (i, x) in xs {
        if i == 1 { continue; }
        if i == 4 { break; }
        vsum = vsum + i * 10 + x;
    }
    let sv = slice(xs, 1, 3);
    var ssum = 0;
    for x in sv { ssum = ssum + x; }

    // 3. Bytes
    let bs = bytes_from_str("ABC");
    var bsum = 0;
    for (i, b) in bs { bsum = bsum + i + b; }

    // 4. Option & Result as 0-or-1 iterables
    let o1: Option[Int] = Some(11);
    let o2: Option[Int] = None();
    let r1: Result[IoError, Int] = Ok(13);
    let r2: Result[IoError, Int] = Err(IoError::Failed);
    var opt_sum = 0;
    for x in o1 { opt_sum = opt_sum + x; }
    for x in o2 { opt_sum = opt_sum + x; }
    for x in r1 { opt_sum = opt_sum + x; }
    for x in r2 { opt_sum = opt_sum + x; }

    // 5. Custom Seq[Int]
    let g = Grid { w: 2, h: 2 };
    var gsum = 0;
    for (i, v) in g { gsum = gsum + i + v; }

    print(s);
    print(vsum);
    print(ssum);
    print(bsum);
    print(opt_sum);
    print(gsum);
}
"#;
    // s: (3+4+5+6+7)=25 + (0+10)+(100+11)+(200+12)=333 => 358
    // vsum: (0+4) + (20+2) + (30+9) = 65
    // ssum: 7+2+9 = 18
    // bsum: (0+65)+(1+66)+(2+67) = 201
    // opt_sum: 11+13 = 24
    // gsum: (0+0)+(1+1)+(2+10)+(3+11) = 28
    assert_parity(&dir, "for_ranges", src, "358\n65\n18\n201\n24\n28\n");
}

#[test]
fn all_17_lazy_adapters_and_iter2_parity() {
    let dir = scratch("adapters17");
    let src = r#"// modes: new
pub fn main() {
    let xs = [1, 2, 3, 4, 5, 6, 7, 8];

    // map + filter + filter_map + take + skip + step_by + inspect
    var log_sum = 0;
    let r1 = xs.iter()
        .skip(1)
        .take(6)
        .step_by(2)
        .inspect(x => { log_sum = log_sum + x; })
        .filter(x => x > 2)
        .map(x => x * 10)
        .filter_map(x => if x >= 40 { Some(x + 1) } else { None() })
        .sum();

    // take_while + skip_while + scan
    let r2 = (1..10)
        .skip_while(x => x < 3)
        .take_while(x => x <= 6)
        .scan(100, (st, x) => {
            st = st + x;
            Some(st)
        })
        .sum();

    // flat_map + flatten + chain
    let r3 = (0..6)
        .map(x => if x == 0 { None() } else { Some(x) })
        .flatten()
        .chain((10..12).map(x => x))
        .sum();
    let r4 = [1, 3].iter().flat_map(x => x..(x + 2)).sum();

    // enumerate + zip (Iter2)
    let ys = [100, 200, 300];
    let r5 = xs.iter().enumerate().filter((i, x) => i < 4).map((i, x) => i * 10 + x).sum();
    let r6 = [1, 2, 3, 4].iter().zip(ys.iter()).map((a, b) => a + b).sum();

    // chunks + windows
    var chunk_acc = 0;
    for ch in xs.chunks(3) {
        var part = 0;
        for v in ch { part = part + v; }
        chunk_acc = chunk_acc * 100 + part;
    }
    var win_acc = 0;
    for w in [1, 2, 3, 4].windows(2) {
        win_acc = win_acc + w[0] * 10 + w[1];
    }
    var win_empty = 0;
    for w in [1, 2].windows(5) { win_empty = win_empty + w.len(); }

    // chunks on Bytes
    let bs = bytes_from_str("abcd");
    var b_chunks = 0;
    for c in bs.chunks(2) { b_chunks = b_chunks + c.len(); }

    print(log_sum);
    print(r1);
    print(r2);
    print(r3);
    print(r4);
    print(r5);
    print(r6);
    print(chunk_acc);
    print(win_acc);
    print(win_empty);
    print(b_chunks);
}
"#;
    // log_sum: skip(1)->[2..=7], step_by(2)->2,4,6 => 12
    // r1: >2 => 4,6 -> 40,60 -> 41+61 = 102
    // r2: [3,4,5,6] -> scan(100): 103, 107, 112, 118 => sum = 440
    // r3: 1+2+3+4+5 + 10+11 = 36
    // r4: [1,2,3,4] => 10
    // r5: (0+1)+(10+2)+(20+3)+(30+4) = 70
    // r6: (1+100)+(2+200)+(3+300) = 606
    // chunk_acc: [1,2,3]=6, [4,5,6]=15, [7,8]=15 => 61515
    // win_acc: 12 + 23 + 34 = 69
    // win_empty: 0
    // b_chunks: 4
    assert_parity(&dir, "adapters17", src, "12\n102\n440\n36\n10\n70\n606\n61515\n69\n0\n4\n");
}

#[test]
fn consumers_and_fallible_try_fold_ctx_parity() {
    let dir = scratch("consumers_try");
    let src = r#"// modes: new
import std.ctx.ctx;

struct AppErr {
    msg: Str,
}
impl Error for AppErr {
    code: "APP",
    retryable: false,
    personal: false,
}
impl Convert[CtxErr, AppErr] for CtxErr {
    fn convert(self): AppErr {
        AppErr { msg: "ctx" }
    }
}

fn check_pos(x: Int): Result[AppErr, Int] {
    if x < 0 { Err(AppErr { msg: "neg" }) } else { Ok(x) }
}

fn busy_ctx(ctx: borrow Context): Result[AppErr, Int] with Clock {
    (0..1000000).iter().try_fold_ctx(0, ctx, (c, acc, x) => Ok(acc + x))
}

pub fn main() with Clock {
    let xs = [4, 1, 9, 2, 7];
    let c = xs.iter().filter(x => x > 2).count();
    let p = [2, 3, 4].iter().product();
    let mn = xs.iter().min();
    let mx = xs.iter().max();
    let mnk = ["alpha", "z", "mid"].iter().min_by_key(s => len(s));
    let mxk = ["alpha", "z", "mid"].iter().max_by_key(s => len(s));
    let fd = xs.iter().find(x => x > 5);
    let fm = xs.iter().find_map(x => if x > 8 { Some(x * 2) } else { None() });
    let has_big = xs.iter().any(x => x == 9);
    let all_pos = xs.iter().all(x => x > 0);
    let pos = xs.iter().position(x => x == 2);

    let f_ok = [1, 2, 3].iter().try_fold(10, (acc, x) => {
        let v = check_pos(x)?;
        Ok(acc + v)
    });
    let f_err = [1, -5, 3].iter().try_fold(10, (acc, x) => {
        let v = check_pos(x)?;
        Ok(acc + v)
    });
    let red_ok = [3, 4, 5].iter().try_reduce((a, b) => Ok(a + b));
    var fe_sum = 0;
    let fe_res = [2, 4, -1, 8].iter().try_for_each(x => {
        let v = check_pos(x)?;
        fe_sum = fe_sum + v;
        Ok({})
    });

    // Empty reduce/min/max -> None
    let empty_vec: Vec[Int] = [];
    let emn = empty_vec.iter().min();

    // Cancellation via try_fold_ctx + Convert[CtxErr, AppErr]
    let bg = ctx_background();
    let cancelled = match ctx_with_cancel(bg) {
        Ok(sc) => {
            cancel_scope_trigger(sc);
            let r = busy_ctx(cancel_scope_ctx(sc));
            discard cancel_scope_close(sc);
            r
        }
        Err(_) => Err(AppErr { msg: "bad" }),
    };

    print(c);
    print(p);
    print(mn);
    print(mx);
    print(mnk);
    print(mxk);
    print(fd);
    print(fm);
    print(has_big);
    print(all_pos);
    print(pos);
    print(match f_ok { Ok(v) => v, Err(_) => -1 });
    print(match f_err { Ok(v) => v, Err(e) => { let _ = e.msg; -99 } });
    print(red_ok);
    print(match fe_res { Ok(_) => 0, Err(_) => fe_sum });
    print(emn);
    print(match cancelled { Ok(_) => "ok", Err(e) => e.msg });
}
"#;
    let want = "3\n24\nSome(1)\nSome(9)\nSome(z)\nSome(alpha)\nSome(9)\nSome(18)\ntrue\ntrue\nSome(3)\n16\n-99\nOk(Some(12))\n6\nNone\nctx\n";
    assert_parity(&dir, "consumers_try", src, want);

    // Also verify deadline expiry (--seed 1 virtual clock & native C clock) returns Err(AppErr)
    let dl_src = r#"// modes: new
import std.ctx.ctx;
struct AppErr { msg: Str }
impl Error for AppErr { code: "APP", retryable: false, personal: false }
impl Convert[CtxErr, AppErr] for CtxErr { fn convert(self): AppErr { AppErr { msg: "deadline" } } }
fn run_dl(): Result[AppErr, Int] with Clock {
    let bg = ctx_background();
    match ctx_timeout(bg, 0) {
        Ok(sc) => {
            let r = (0..100000).iter().try_fold_ctx(0, scope_ctx(sc), (c, acc, x) => Ok(acc + x));
            discard deadline_scope_close(sc);
            r
        }
        Err(_) => Err(AppErr { msg: "bad" }),
    }
}
pub fn main() with Clock {
    print(match run_dl() { Ok(_) => "ok", Err(e) => e.msg });
}
"#;
    for args in [vec!["--seed", "1"], vec!["--run-mir", "--seed", "1"], vec!["--run-c"], vec!["--run-c", "--from-mir"]] {
        let out = run_mode(&dir, "consumers_dl", dl_src, &args);
        assert!(out.status.success(), "{:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        let s = String::from_utf8_lossy(&out.stdout);
        if args.contains(&"--run-c") {
            assert_eq!(s, "deadline\n", "{:?}", args);
        } else {
            assert!(s.contains("prints: deadline\n"), "{:?}: {s}", args);
        }
    }
}

#[test]
fn static_errors_e1417_e0118_e0104_and_trap_bounds() {
    let dir = scratch("errors");

    // E1417: unconsumed iterator pipeline
    let e1417 = r#"pub fn main() {
    let xs = [1, 2, 3];
    let _it = xs.iter().map(x => x + 1);
}
"#;
    let out = run_check(&dir, "e1417", e1417);
    assert!(!out.status.success(), "unconsumed Iter must fail with E1417");
    assert!(String::from_utf8_lossy(&out.stderr).contains("E1417"), "{}", String::from_utf8_lossy(&out.stderr));

    // E0118: mutating Vec while iterated by `for`
    let e0118 = r#"pub fn main() {
    var xs = [1, 2, 3];
    for x in xs {
        vec_push(xs, x);
    }
}
"#;
    let out = run_check(&dir, "e0118_for", e0118);
    assert!(!out.status.success(), "mutating Vec inside for must fail E0118");
    assert!(String::from_utf8_lossy(&out.stderr).contains("E0118"), "{}", String::from_utf8_lossy(&out.stderr));

    // step_by(0) and chunks(0) trap at runtime cleanly
    let bad_step = r#"pub fn main() { print((0..5).step_by(0).count()); }"#;
    for args in [vec![], vec!["--run-mir"], vec!["--run-c"], vec!["--run-c", "--from-mir"]] {
        let out = run_mode(&dir, "bad_step", bad_step, &args);
        assert!(!out.status.success(), "step_by(0) must trap in {:?}", args);
    }
    let bad_chunk = r#"pub fn main() {
    let xs = [1, 2, 3];
    for c in xs.chunks(0) { print(c.len()); }
}
"#;
    for args in [vec![], vec!["--run-mir"], vec!["--run-c"], vec!["--run-c", "--from-mir"]] {
        let out = run_mode(&dir, "bad_chunk", bad_chunk, &args);
        assert!(!out.status.success(), "chunks(0) must trap in {:?}", args);
    }
}

#[test]
fn pv1_bounds_check_elimination_and_rn_d5_1_zero_intermediate_allocs() {
    let dir = scratch("pv1_rnd5");
    let src = r#"pub fn main() {
    let xs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    let total = xs.iter()
        .map(x => x * 3)
        .filter(x => x % 2 == 0)
        .take(4)
        .fold(0, (a, b) => a + b);
    let bs = bytes_from_str("hello");
    var bsum = 0;
    for b in bs { bsum = bsum + b; }
    print(total + bsum);
}
"#;
    let p = dir.join("pv1.cm");
    fs::write(&p, src).expect("write pv1.cm");

    // 1. Check MIR-O1 eliminates Check::Bounds inside fused Vec/Bytes loops
    let opt_mir = Command::new(BIN)
        .env("CAIMAN_MIR_OPT", "1")
        .args(["--emit-mir"])
        .arg(&p)
        .output()
        .expect("emit-mir");
    assert!(opt_mir.status.success(), "{}", String::from_utf8_lossy(&opt_mir.stderr));
    let mir_txt = String::from_utf8_lossy(&opt_mir.stdout);
    let main_body = mir_txt.split("fn main(").nth(1).expect("fn main in MIR dump");
    let main_end = main_body.find("\nfn ").unwrap_or(main_body.len());
    let main_mir = &main_body[..main_end];
    assert!(
        !main_mir.contains("check bounds"),
        "PV-1 should eliminate Check::Bounds in fused Vec/Bytes loops:\n{main_mir}"
    );

    // 2. Check emitted C with CAIMAN_MIR_OPT=1 contains zero rt_vec_oob inside main
    let c_out = Command::new(BIN)
        .env("CAIMAN_MIR_OPT", "1")
        .args(["--emit-c", "--from-mir"])
        .arg(&p)
        .output()
        .expect("emit-c from mir");
    assert!(c_out.status.success(), "{}", String::from_utf8_lossy(&c_out.stderr));
    let c_txt = String::from_utf8_lossy(&c_out.stdout);
    let c_main_tail = c_txt.split("__main__body(void)").last().expect("__main__body");
    let c_main = c_main_tail.split("scratch_iter_fusion_").next().unwrap_or(c_main_tail);
    assert!(
        !c_main.contains("rt_vec_oob("),
        "PV-1 should eliminate rt_vec_oob in fused loop:\n{c_main}"
    );

    // 3. RN-D5-1: zero intermediate allocations in fused range pipeline (--emit-allocs)
    let fused_range = r#"pub fn main() {
    let s = (0..10000)
        .map(x => x * 3)
        .filter(x => x % 2 == 0)
        .take(500)
        .fold(0, (a, b) => a + b);
    print(s);
}
"#;
    let rp = dir.join("fused_range.cm");
    fs::write(&rp, fused_range).expect("write fused_range.cm");
    let allocs = Command::new(BIN)
        .args(["--emit-allocs"])
        .arg(&rp)
        .output()
        .expect("emit-allocs");
    assert!(allocs.status.success(), "{}", String::from_utf8_lossy(&allocs.stderr));
    let alloc_out = String::from_utf8_lossy(&allocs.stdout);
    let non_frame_sites: Vec<&str> = alloc_out
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#') && !l.contains(" frame "))
        .collect();
    assert!(
        non_frame_sites.is_empty(),
        "RN-D5-1 expected zero intermediate allocations:\n{alloc_out}"
    );

    // Compare C -O2 emitted binary & runtime for fused pipeline vs handwritten while loop
    let baseline_src = r#"pub fn main() {
    var i = 0;
    var taken = 0;
    var acc = 0;
    while i < 10000 && taken < 500 {
        let v = i * 3;
        if v % 2 == 0 {
            acc = acc + v;
            taken = taken + 1;
        }
        i = i + 1;
    }
    print(acc);
}
"#;
    assert_parity(&dir, "fused_range", fused_range, "748500\n");
    assert_parity(&dir, "hand_range", baseline_src, "748500\n");

    // 4. RN-D5-1 4-stage Vec[Int] pipeline (M=1,000,000, R=200): Check::Bounds eliminated in MIR/C, <= 1.02x at -O2 -ffp-contract=off
    let vec_pipe_src = r#"pub fn main() {
    var xs: Vec[Int] = [];
    var k = 0;
    while k < 1000000 {
        vec_push(xs, k);
        k = k + 1;
    }
    var acc = 0;
    var r = 0;
    while r < 200 {
        acc = acc + xs.iter().filter(x => (x % 3) != 0).enumerate().map((idx, x) => idx + x * 2).fold(0, (a, v) => a + v);
        r = r + 1;
    }
    print(acc);
}
"#;
    let vec_hand_src = r#"pub fn main() {
    var xs: Vec[Int] = [];
    var k = 0;
    while k < 1000000 {
        vec_push(xs, k);
        k = k + 1;
    }
    var acc = 0;
    var r = 0;
    while r < 200 {
        var i = 0;
        let n = vec_len(xs);
        var idx = 0;
        var sum = 0;
        while i < n {
            let x = xs[i];
            if (x % 3) != 0 {
                let v = idx + x * 2;
                sum = sum + v;
                idx = idx + 1;
            }
            i = i + 1;
        }
        acc = acc + sum;
        r = r + 1;
    }
    print(acc);
}
"#;
    let vp_p = dir.join("vec_pipe.cm");
    let vh_p = dir.join("vec_hand.cm");
    fs::write(&vp_p, vec_pipe_src).expect("write vec_pipe.cm");
    fs::write(&vh_p, vec_hand_src).expect("write vec_hand.cm");

    let vp_mir = Command::new(BIN)
        .env("CAIMAN_MIR_OPT", "1")
        .args(["--emit-mir"])
        .arg(&vp_p)
        .output()
        .expect("emit-mir vec_pipe");
    assert!(vp_mir.status.success(), "{}", String::from_utf8_lossy(&vp_mir.stderr));
    let vp_mir_txt = String::from_utf8_lossy(&vp_mir.stdout);
    let vp_main = vp_mir_txt.split("fn main(").nth(1).expect("fn main in vec_pipe MIR");
    let vp_main_end = vp_main.find("\nfn ").unwrap_or(vp_main.len());
    assert!(
        !vp_main[..vp_main_end].contains("check bounds"),
        "PV-1 should eliminate Check::Bounds in 4-stage Vec pipeline:\n{}",
        &vp_main[..vp_main_end]
    );

    let vp_c = dir.join("vec_pipe.c");
    let vh_c = dir.join("vec_hand.c");
    for (src_p, c_p) in [(&vp_p, &vp_c), (&vh_p, &vh_c)] {
        let emit = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", "1")
            .args(["--emit-c", "--from-mir"])
            .arg(src_p)
            .arg("-o")
            .arg(c_p)
            .output()
            .expect("emit-c from mir");
        assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    }
    let vp_c_txt = fs::read_to_string(&vp_c).expect("read vec_pipe.c");
    let vp_c_main = vp_c_txt.split("__main__body(void)").last().expect("__main__body");
    let vp_c_main = vp_c_main.split("scratch_iter_fusion_").next().unwrap_or(vp_c_main);
    assert!(
        !vp_c_main.contains("rt_vec_oob("),
        "PV-1 should eliminate rt_vec_oob in 4-stage Vec pipeline C:\n{vp_c_main}"
    );

    let vp_bin = dir.join("vec_pipe_bin");
    let vh_bin = dir.join("vec_hand_bin");
    for (c_p, bin_p) in [(&vp_c, &vp_bin), (&vh_c, &vh_bin)] {
        let cc = Command::new(cc_bin())
            .args(["-O2", "-ffp-contract=off", "-o"])
            .arg(bin_p)
            .arg(c_p)
            .arg("-lm")
            .output()
            .expect("compile C -O2 -ffp-contract=off");
        assert!(cc.status.success(), "cc failed: {}", String::from_utf8_lossy(&cc.stderr));
    }
    // Warmup + best-of-7 alternating timing check (<= 1.02x vs hand-written while loop)
    for b in [&vp_bin, &vh_bin] {
        let out = Command::new(b).output().expect("warmup");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "177777355555800\n");
    }
    let mut best_fused = std::time::Duration::MAX;
    let mut best_hand = std::time::Duration::MAX;
    for _ in 0..7 {
        let t0 = std::time::Instant::now();
        let o1 = Command::new(&vp_bin).output().expect("run fused");
        let d1 = t0.elapsed();
        assert!(o1.status.success());
        if d1 < best_fused {
            best_fused = d1;
        }
        let t1 = std::time::Instant::now();
        let o2 = Command::new(&vh_bin).output().expect("run hand");
        let d2 = t1.elapsed();
        assert!(o2.status.success());
        if d2 < best_hand {
            best_hand = d2;
        }
    }
    let ratio = best_fused.as_secs_f64() / best_hand.as_secs_f64();
    assert!(
        ratio <= 1.02,
        "RN-D5-1 4-stage Vec pipeline ratio {ratio:.4}x > 1.02x (fused={best_fused:?}, hand={best_hand:?})"
    );
}

#[test]
fn iter_fusion_asan_ubsan_lsan_zero_leaks() {
    let dir = scratch("asan_lsan");
    let src = r#"// modes: new
import std.ctx.ctx;

struct Boom { msg: Str }
impl Error for Boom {
    code: "BOOM",
    retryable: false,
    personal: false,
}
impl Convert[CtxErr, Boom] for CtxErr {
    fn convert(self): Boom { Boom { msg: "cancelled" } }
}

pub fn main() with Clock {
    let words = ["alpha", "beta", "gamma", "delta", "epsilon"];
    var total = 0;
    var round = 0;
    while round < 20 {
        let acc = words.iter()
            .enumerate()
            .filter((i, s) => i != 1)
            .flat_map((i, s) => [s, "sep"].iter())
            .take(5)
            .fold(0, (a, s) => a + len(s));
        var chunk_len = 0;
        for c in words.chunks(2) {
            chunk_len = chunk_len + c.len();
        }
        let tf = words.iter().try_fold(0, (a, s) => {
            if len(s) > 6 { Err(Boom { msg: s }) } else { Ok(a + len(s)) }
        });
        let bg = ctx_background();
        let cx = match ctx_with_cancel(bg) {
            Ok(sc) => {
                cancel_scope_trigger(sc);
                let r = (0..50000).iter().try_fold_ctx(0, cancel_scope_ctx(sc), (c, a, x) => Ok(a + x));
                discard cancel_scope_close(sc);
                r
            }
            Err(_) => Err(Boom { msg: "bad" }),
        };
        total = total + acc + chunk_len + (match tf { Ok(v) => v, Err(_) => 1 }) + (match cx { Ok(v) => v, Err(_) => 2 });
        round = round + 1;
    }
    print(total);
}
"#;
    let p = dir.join("iter_asan.cm");
    let c = dir.join("iter_asan.c");
    fs::write(&p, src).expect("write source");

    let interp = Command::new(BIN).arg(&p).output().expect("run interp");
    assert!(interp.status.success(), "{}", String::from_utf8_lossy(&interp.stderr));

    let emit = Command::new(BIN)
        .args(["--emit-c"])
        .arg(&p)
        .arg("-o")
        .arg(&c)
        .output()
        .expect("emit-c");
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));

    let bin = dir.join("iter_asan_bin");
    let cc = Command::new(cc_bin())
        .args([
            "-O2",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-o",
        ])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("compile C with sanitizers");
    assert!(cc.status.success(), "cc failed: {}", String::from_utf8_lossy(&cc.stderr));

    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run sanitized binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for pat in REPORTS {
        assert!(!stderr.contains(pat), "sanitizer failure {pat}:\n{stderr}");
    }
    assert!(out.status.success(), "binary failed:\n{stderr}");
    assert_eq!(out.stdout, interp.stdout);
}
