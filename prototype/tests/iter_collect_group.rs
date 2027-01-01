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
    let dir = repo_root().join("scratch").join("iter_collect_group").join(name);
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
fn partition_to_vec_and_rn_d5_2_exact_single_alloc() {
    let dir = scratch("partition_tovec");
    let src = r#"// modes: new
pub fn main() {
    let xs = [1, 2, 3, 4, 5, 6];
    let Pair { first, second } = xs.iter().partition(x => x % 2 == 0);
    let evens = first.iter().sum();
    let odds = second.iter().sum();

    let doubled = (0..5).map(x => x * 2).to_vec();
    let empty_exact = (5..5).map(x => x).to_vec();
    let filtered = (0..8).filter(x => x % 3 == 0).to_vec();
    let flat = [10, 0, 20, 30].iter().map(x => if x == 0 { None() } else { Some(x) }).flatten().to_vec();

    let sp = ["a", "bb", "ccc", "d"].iter().partition(s => len(s) > 1);

    print(evens);
    print(odds);
    print(doubled.len(), doubled[4]);
    print(empty_exact.len());
    print(filtered.len(), filtered[2]);
    print(flat.len(), flat[2]);
    print(sp.first.len(), sp.second.len());
}
"#;
    assert_parity(
        &dir,
        "partition_tovec",
        src,
        "12\n9\n5 8\n0\n3 6\n3 30\n2 2\n",
    );

    // RN-D5-2: Exact(N) to_vec emits single vec_fill (0 vec_push/grow), Exact(0) allocates 0
    let exact_src = r#"pub fn main() {
    let v = (0..100).map(x => x * 2).to_vec();
    let z = (3..3).map(x => x).to_vec();
    print(v.len(), v[99], z.len());
}
"#;
    let p = dir.join("exact_rn_d5_2.cm");
    fs::write(&p, exact_src).expect("write exact_rn_d5_2.cm");
    let c_emit = Command::new(BIN)
        .args(["--emit-c"])
        .arg(&p)
        .output()
        .expect("emit-c");
    assert!(c_emit.status.success(), "{}", String::from_utf8_lossy(&c_emit.stderr));
    let c_txt = String::from_utf8_lossy(&c_emit.stdout);
    let main_fn = c_txt.split("__body(void)").last().expect("__body(void)");
    let main_body = main_fn.split("int rt_step_dispatch").next().unwrap_or(main_fn);
    assert!(
        !main_body.contains("rt_vec_grow("),
        "RN-D5-2 Exact(N) to_vec should not emit rt_vec_grow:\n{main_body}"
    );

    let parse_stat = |text: &str, key: &str| -> u64 {
        let prefix = format!("{key}=");
        text.split_whitespace()
            .find_map(|tok| tok.strip_prefix(&prefix))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("missing `{key}=` in stats output:\n{text}"))
    };
    let baseline_p = dir.join("exact_rn_d5_2_base.cm");
    fs::write(&baseline_p, "pub fn main() { print(100, 198, 0); }\n").expect("write base");
    for extra in [vec!["--run-c"], vec!["--run-c", "--from-mir"]] {
        let base_out = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", "1")
            .env("CAIMAN_STATS", "1")
            .args(&extra)
            .arg(&baseline_p)
            .output()
            .expect("base stats");
        assert!(base_out.status.success(), "{}", String::from_utf8_lossy(&base_out.stderr));
        let exact_out = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", "1")
            .env("CAIMAN_STATS", "1")
            .args(&extra)
            .arg(&p)
            .output()
            .expect("exact stats");
        assert!(exact_out.status.success(), "{}", String::from_utf8_lossy(&exact_out.stderr));
        let base_txt = format!(
            "{}\n{}",
            String::from_utf8_lossy(&base_out.stdout),
            String::from_utf8_lossy(&base_out.stderr)
        );
        let exact_txt = format!(
            "{}\n{}",
            String::from_utf8_lossy(&exact_out.stdout),
            String::from_utf8_lossy(&exact_out.stderr)
        );
        let base_allocs = parse_stat(&base_txt, "allocs");
        let exact_allocs = parse_stat(&exact_txt, "allocs");
        let exact_grow = parse_stat(&exact_txt, "alloc_grow");
        let allocs_delta = exact_allocs.saturating_sub(base_allocs);
        assert_eq!(
            allocs_delta, 1,
            "RN-D5-2 ({extra:?}) expected 1 Vec alloc for Exact(100) and 0 for Exact(0), got base={base_allocs} exact={exact_allocs}\n{exact_txt}"
        );
        assert_eq!(exact_grow, 0, "RN-D5-2 ({extra:?}) expected alloc_grow == 0\n{exact_txt}");
    }
}

#[test]
fn group_by_count_by_index_by_to_map_parity() {
    let dir = scratch("maps");
    let src = r#"// modes: new
import std.data;

pub fn main() {
    let words = ["apple", "ant", "banana", "berry", "apricot", "cherry"];

    // 1. group_by with Str keys (flat CSR MapVec)
    let by_first = words.iter().group_by(w => bytes_get(bytes_from_str(w), 0));
    let a_key = bytes_get(bytes_from_str("apple"), 0);
    let b_key = bytes_get(bytes_from_str("banana"), 0);
    let z_key = bytes_get(bytes_from_str("zebra"), 0);
    let a_count = match by_first.get(a_key) {
        Some(vs) => vs.len(),
        None => -1,
    };
    let b_count = match by_first.get(b_key) {
        Some(vs) => vs.len(),
        None => -1,
    };
    let z_has = by_first.has(z_key);

    // 2. count_by with Str keys (Encode for Str)
    let tags = ["ok", "err", "ok", "ok", "warn", "err"];
    let counts = tags.iter().count_by(t => t);
    let ok_c = match counts.get("ok") { Some(n) => n, None => -1 };
    let err_c = match counts.get("err") { Some(n) => n, None => -1 };
    let warn_c = match counts.get("warn") { Some(n) => n, None => -1 };

    // 3. index_by (last wins on collision)
    let idx = ["k1", "k2", "k1_updated"].iter().index_by(s => widen(bytes_get(bytes_from_str(s), 0)) * 100 + widen(bytes_get(bytes_from_str(s), 1)));
    let k1_k = widen(bytes_get(bytes_from_str("k1"), 0)) * 100 + widen(bytes_get(bytes_from_str("k1"), 1));
    let k1_v = match idx.get(k1_k) { Some(s) => len(s), None => -1 };

    // 4. to_map from Iter2
    let m = ["x", "y", "z"].iter().zip([100, 200, 300].iter()).to_map();
    let y_v = match m.get("y") { Some(v) => v, None => -1 };
    let ks = m.keys().to_vec();
    var msum = 0;
    for (k, v) in m { msum = msum + len(k) + v; }

    // 5. Empty inputs
    let empty_words: Vec[Str] = [];
    let ec = empty_words.iter().count_by(w => w);
    let eg = empty_words.iter().group_by(w => w);

    print(by_first.len(), a_count, b_count, z_has);
    print(counts.len(), ok_c, err_c, warn_c);
    print(idx.len(), k1_v);
    print(m.len(), y_v, ks.len(), msum);
    print(ec.len(), eg.len());
}
"#;
    assert_parity(
        &dir,
        "maps",
        src,
        "3 3 2 false\n3 3 2 1\n2 10\n3 200 3 603\n0 0\n",
    );
}

#[test]
fn sort_by_and_sort_by_key_stability_parity() {
    let dir = scratch("sorting");
    let src = r#"// modes: new
struct Item {
    key: Int,
    tag: Int,
}

pub fn main() {
    // 1. sort_by descending
    let nums = [5, 1, 9, 3, 7, 2, 8, 4, 6, 0];
    let desc = nums.iter().sort_by((a, b) => if a > b { Ordering::Less } else if a < b { Ordering::Greater } else { Ordering::Equal });

    // 2. sort_by_key stability on > 16 elements with ties
    var items: Vec[Item] = [];
    var k = 0;
    while k < 20 {
        vec_push(items, Item { key: (20 - k) % 4, tag: k });
        k = k + 1;
    }
    let sorted = items.iter().sort_by_key(it => it.key);
    var stable = true;
    var j = 1;
    while j < sorted.len() {
        if sorted[j - 1].key > sorted[j].key { stable = false; }
        if sorted[j - 1].key == sorted[j].key && sorted[j - 1].tag > sorted[j].tag { stable = false; }
        j = j + 1;
    }

    // 3. Str sort_by_key (UTF-8 lexicographic) + empty + single
    let strs = ["pear", "apple", "apricot", "banana"];
    let ss = strs.iter().sort_by_key(s => s);
    let empty_v: Vec[Int] = [];
    let es = empty_v.iter().sort_by_key(x => x);
    let one = [42].iter().sort_by_key(x => x);

    print(desc[0], desc[9]);
    print(sorted.len(), stable);
    print(ss[0], ss[1], ss[2], ss[3]);
    print(es.len(), one.len(), one[0]);
}
"#;
    assert_parity(
        &dir,
        "sorting",
        src,
        "9 0\n20 true\napple apricot banana pear\n0 1 42\n",
    );
}

#[test]
fn reject_float_classified_keys_and_arena_escapes() {
    let dir = scratch("rejects");

    let float_gb = r#"pub fn main() {
    let xs = [1.5, 2.5];
    let _m = xs.iter().group_by(x => x);
}
"#;
    let out = run_check(&dir, "float_gb", float_gb);
    assert!(!out.status.success(), "Float key in group_by must be rejected");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error[E0601]"), "expected E0601 for Float group_by key:\n{err}");

    let float_sort = r#"pub fn main() {
    let xs = [1.5, 2.5];
    let _s = xs.iter().sort_by_key(x => x);
}
"#;
    let out = run_check(&dir, "float_sort", float_sort);
    assert!(!out.status.success(), "Float key in sort_by_key must be rejected");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error[E0601]"), "expected E0601 for Float sort_by_key key:\n{err}");

    let cls_key = r#"pub fn main() {
    let xs = [1, 2];
    let _m = xs.iter().count_by(x => classify(x));
}
"#;
    let out = run_check(&dir, "cls_key", cls_key);
    assert!(!out.status.success(), "Classified[T] key in count_by must be rejected");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("error[E0601]") || err.contains("error[E1401]"),
        "expected E0601/E1401 for Classified[T] count_by key:\n{err}"
    );

    let bad_arena_e0201 = r#"pub fn main() {
    let x = 5;
    let _v = (0..3).iter().collect_in(x);
}
"#;
    let out = run_check(&dir, "bad_arena_e0201", bad_arena_e0201);
    assert!(!out.status.success(), "non-arena arg to collect_in must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error[E0201]"), "expected E0201 for non-arena collect_in:\n{err}");

    let escape_e0205 = r#"pub fn main() {
    var out = [0];
    arena a {
        out = (0..3).iter().collect_in(a);
    }
    print(out.len());
}
"#;
    let out = run_check(&dir, "escape_e0205", escape_e0205);
    assert!(!out.status.success(), "Vec[T]@arena escaping arena must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("error[E0202]") || err.contains("error[E0205]"),
        "expected E0202/E0205 for Vec[T]@arena escape:\n{err}"
    );
}

#[test]
fn collect_in_arena_parity_budget_and_exact0() {
    let dir = scratch("collect_arena");
    let ok_src = r#"// modes: new
pub fn main() {
    let s1 = arena a budget 1024 {
        let v1 = (0..10).map(x => x * 3).collect_in(a);
        let v2 = (0..12).filter(x => x % 2 == 0).collect_in(a);
        v1[9] + v2.len() + v2[5]
    };
    let s2 = arena z budget 0 {
        let empty = (4..4).map(x => x + 1).collect_in(z);
        empty.len()
    };
    print(s1, s2);
}
"#;
    assert_parity(&dir, "collect_arena_ok", ok_src, "43 0\n");

    // Verify generated C uses rt_arena_alloc_raw / rt_arena_vec_grow and cap >= 0 drop guard (0 rt_alloc for Vec)
    let p = dir.join("collect_arena_ok.cm");
    let c_emit = Command::new(BIN)
        .args(["--emit-c"])
        .arg(&p)
        .output()
        .expect("emit-c");
    assert!(c_emit.status.success(), "{}", String::from_utf8_lossy(&c_emit.stderr));
    let c_txt = String::from_utf8_lossy(&c_emit.stdout);
    let main_fn = c_txt.split("__body(void)").last().expect("__body(void)");
    let main_body = main_fn.split("int rt_step_dispatch").next().unwrap_or(main_fn);
    assert!(main_body.contains("rt_arena_alloc_raw("), "expected rt_arena_alloc_raw in:\n{main_body}");
    assert!(main_body.contains("rt_arena_vec_grow("), "expected rt_arena_vec_grow in:\n{main_body}");
    assert!(main_body.contains(".cap >= 0"), "expected cap >= 0 drop guard in:\n{main_body}");

    // Budget overflow must fail cleanly across all 4 engines
    let over_src = r#"pub fn main() {
    arena a budget 64 {
        let v = (0..100).collect_in(a);
        print(v.len());
    }
}
"#;
    for args in [vec![], vec!["--run-mir"], vec!["--run-c"], vec!["--run-c", "--from-mir"]] {
        let out = run_mode(&dir, "collect_over", over_src, &args);
        assert!(!out.status.success(), "budget overflow must fail cleanly in {:?}", args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("arena budget exceeded"), "unexpected error in {:?}: {err}", args);
    }
}

#[test]
fn iter_collect_group_asan_ubsan_lsan_zero_leaks() {
    let dir = scratch("asan_lsan");
    let src = r#"// modes: new
import std.data;

pub fn main() {
    var total = 0;
    var r = 0;
    while r < 15 {
        let xs = ["alpha", "beta", "gamma", "alpha", "delta", "beta"];
        let p = xs.iter().partition(s => len(s) > 4);
        let gb = xs.iter().group_by(s => s);
        let cb = xs.iter().count_by(s => s);
        let ib = xs.iter().index_by(s => s);
        let tm = xs.iter().zip((0..6).iter()).to_map();
        let sr = xs.iter().sort_by_key(s => s);

        let a_sum = arena a {
            // Inline <= 4 KiB bump slab AND > 4 KiB overflow slab
            let small = (0..25).map(x => x + 1).collect_in(a);
            let big = (0..700).map(x => x).collect_in(a);
            let grow = (0..40).filter(x => x % 2 == 0).collect_in(a);
            small[24] + big[699] + grow.len()
        };

        let ac = match gb.get("alpha") { Some(v) => v.len(), None => 0 };
        let bc = match cb.get("beta") { Some(n) => n, None => 0 };
        let ic = match ib.get("gamma") { Some(s) => len(s), None => 0 };
        let tc = match tm.get("delta") { Some(v) => v, None => 0 };
        total = total + p.first.len() + ac + bc + ic + tc + len(sr[0]) + a_sum;
        r = r + 1;
    }
    print(total);
}
"#;
    let p = dir.join("collect_asan.cm");
    let c = dir.join("collect_asan.c");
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

    let bin = dir.join("collect_asan_bin");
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
