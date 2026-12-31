//! Lane 339: std/mlscore.cm against a plain Python reference scorer, on the interpreter and in C.
//!
//! The fixtures are in `tests/ml_339/`: `gen_models.py` (Python standard library only, seed 339) wrote `models/` (100 models with their rows and the
//! reference outputs); `malformed/` and `malformed.tsv` are hand-written. `driver_core.cm` and `bounds.cm` are the Caiman programs. The interpreter has
//! no host file reads, so on the interpreter the test appends to the driver a `main` that holds the file text as string literals; the C build appends
//! a `main` that reads the same files with `io_file_read_path`. Generated files go to `scratch/ml_339/` (git-ignored) and are removed by each test.
//!
//! Checks: `parity` (C1), `f32` (C2), `malformed` (C3), `score` and `fma_record` (C4), `fixtures_are_current` (the committed files are what the generator writes).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const T32: f64 = 3.4028235677973366e38;
const REL: f64 = 2.2e-15;
const SAN: [&str; 4] = ["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"];

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixtures() -> PathBuf {
    proto().join("tests/ml_339")
}

fn scratch(sub: &str) -> PathBuf {
    let d = proto().join("../scratch/ml_339").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("scratch dir");
    d.canonicalize().expect("canonical scratch dir")
}

fn python(args: &[&str]) -> String {
    let o = Command::new("python3").arg("-I").args(args).output().expect("python3 (standard library only) is needed");
    assert!(o.status.success(), "python3 {:?} failed: {}", args, String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn text_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with("warning[") && !l.starts_with("help:")).collect::<Vec<_>>().join("\n") + "\n"
}

/// The driver (every function, no `main`) followed by `main_src`, written to `dir/name.cm`.
fn compose(dir: &Path, name: &str, core: &str, main_src: &str) -> PathBuf {
    let src = dir.join(format!("{name}.cm"));
    fs::write(&src, format!("{core}\n{main_src}\n")).expect("write program");
    src
}

fn core_text() -> String {
    fs::read_to_string(fixtures().join("driver_core.cm")).expect("driver_core.cm")
}

fn file_main() -> &'static str {
    "pub fn main() with Disk {\n    let mode = arg(0);\n    if mode == \"scoreall\" {\n        scoreall(arg(1));\n    }\n    if mode == \"checkall\" {\n        checkall(arg(1));\n    }\n    if mode == \"check1\" {\n        check1(arg(1));\n    }\n    if mode == \"f32\" {\n        f32all(arg(1));\n    }\n}\n"
}

/// A Caiman expression of type Bytes that holds `data`: a string literal for printable text, a list of byte values otherwise.
fn embed(data: &[u8]) -> String {
    let plain = data.iter().all(|&c| c == b'\n' || ((0x20..0x7f).contains(&c) && c != b'"' && c != b'\\' && c != b'{' && c != b'}'));
    if plain {
        let s: String = data.iter().map(|&c| if c == b'\n' { "\\n".to_string() } else { (c as char).to_string() }).collect();
        format!("bytes_from_str(\"{s}\")")
    } else {
        let v: Vec<String> = data.iter().map(|c| c.to_string()).collect();
        format!("bytes_of([{}])", v.join(", "))
    }
}

fn emit_c(src: &Path, c: &Path) {
    let o = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(c).output().expect("run --emit-c");
    assert!(o.status.success(), "--emit-c {} failed: {}{}", src.display(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

fn gcc(c: &Path, bin: &Path, flags: &[&str]) {
    let o = Command::new("gcc").args(flags).arg("-o").arg(bin).arg(c).arg("-lm").output().expect("run gcc");
    assert!(o.status.success(), "gcc {:?} failed: {}", flags, String::from_utf8_lossy(&o.stderr));
}

fn build_c(src: &Path, flags: &[&str]) -> PathBuf {
    let c = src.with_extension("c");
    let bin = src.with_extension("");
    emit_c(src, &c);
    let mut f: Vec<&str> = flags.to_vec();
    if !f.contains(&"-Wall") {
        f.extend(["-Wall", "-Werror"]);
    }
    gcc(&c, &bin, &f);
    bin
}

/// Runs a built program; a sanitizer report or a non-zero exit is a failure. Returns stdout.
fn run_c(bin: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let o = Command::new("timeout").arg("1200").arg(bin).args(args).env("ASAN_OPTIONS", "detect_leaks=1").envs(env.iter().copied()).output().expect("run program");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:") && !err.contains("LeakSanitizer"), "sanitizer report: {err}");
    assert_eq!(o.status.code(), Some(0), "exit status of {}: {:?}\n{}", bin.display(), o.status.code(), err);
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn run_interp(src: &Path, args: &[&str]) -> String {
    let o = Command::new(BIN).arg(src).args(args).output().expect("run interpreter");
    assert_eq!(o.status.code(), Some(0), "interpreter exit of {}: {}{}", src.display(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    text_of(&o)
}

/// Runs `jobs` (each returns an output string) on `n` threads; results in job order.
fn parallel<F: Fn(usize) -> String + Sync>(count: usize, n: usize, job: F) -> Vec<String> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= count {
                    break;
                }
                let r = job(i);
                out.lock().unwrap().push((i, r));
            });
        }
    });
    let mut v = out.into_inner().unwrap();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|x| x.1).collect()
}

fn num(t: &str) -> f64 {
    t.parse::<f64>().unwrap_or_else(|_| panic!("not a number: {t}"))
}

struct Row {
    status: i64,
    vals: Vec<f64>,
}

type Scored = Vec<(String, Vec<Row>)>;

/// `M name`, then `R i status` and the 2K values of a row with status 0 (K margins, then K outputs).
fn parse_scored(out: &str, k_of: &HashMap<String, usize>) -> Scored {
    let mut res: Scored = Vec::new();
    for l in out.lines() {
        if let Some(name) = l.strip_prefix("M ") {
            res.push((name.to_string(), Vec::new()));
        } else if let Some(r) = l.strip_prefix("R ") {
            let p: Vec<&str> = r.split(' ').collect();
            res.last_mut().expect("a model").1.push(Row { status: p[1].parse().unwrap(), vals: Vec::new() });
        } else if l.starts_with("ERR") {
            panic!("driver reported: {l}");
        } else if !l.is_empty() {
            res.last_mut().expect("a model").1.last_mut().expect("a row").vals.push(num(l));
        }
    }
    for (name, rows) in &res {
        for r in rows {
            let want = if r.status == 0 { 2 * k_of[name] } else { 0 };
            assert_eq!(r.vals.len(), want, "{name}: wrong number of values in a row");
        }
    }
    res
}

fn parse_expected(dir: &Path, name: &str) -> Vec<Row> {
    fs::read_to_string(dir.join(format!("{name}.expected"))).unwrap().lines().map(|l| {
        let p: Vec<&str> = l.split(' ').collect();
        Row { status: p[0].parse().unwrap(), vals: p[1..].iter().map(|t| num(t)).collect() }
    }).collect()
}

fn index_of(dir: &Path) -> Vec<(String, String, usize)> {
    fs::read_to_string(dir.join("index.txt")).unwrap().lines().map(|l| {
        let p: Vec<&str> = l.split(' ').collect();
        (p[0].to_string(), p[2].to_string(), p[4].parse().unwrap())
    }).collect()
}

#[derive(Default)]
struct Stats {
    models: usize,
    rows: usize,
    compared: usize,
    mismatches: usize,
    worst_rel: f64,
    worst_at: String,
}

fn rel_err(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs().max(f64::MIN_POSITIVE)
}

/// Margins (and the outputs of an identity link) must be equal bit for bit; sigmoid and softmax outputs within 2.2e-15 relative.
fn compare(scored: &Scored, dir: &Path) -> Stats {
    let idx = index_of(dir);
    let mut st = Stats::default();
    assert_eq!(scored.len(), idx.len(), "model count");
    for ((name, rows), (iname, link, k)) in scored.iter().zip(idx.iter()) {
        assert_eq!(name, iname);
        let want = parse_expected(dir, name);
        assert_eq!(rows.len(), want.len(), "{name}: row count");
        st.models += 1;
        for (i, (g, w)) in rows.iter().zip(want.iter()).enumerate() {
            st.rows += 1;
            st.compared += 1;
            if g.status != w.status {
                st.mismatches += 1;
                eprintln!("{name} row {i}: status {} against {}", g.status, w.status);
                continue;
            }
            for j in 0..g.vals.len() {
                st.compared += 1;
                let (a, b) = (g.vals[j], w.vals[j]);
                let is_margin = j < *k;
                let exact = is_margin || link == "identity";
                if exact {
                    if a.to_bits() != b.to_bits() {
                        st.mismatches += 1;
                        eprintln!("{name} row {i} value {j}: {a:e} against {b:e} ({} link, bit-equal required)", link);
                    }
                } else {
                    let r = rel_err(a, b);
                    if r > st.worst_rel {
                        st.worst_rel = r;
                        st.worst_at = format!("{name} row {i} output {}", j - k);
                    }
                    if r > REL {
                        st.mismatches += 1;
                        eprintln!("{name} row {i} output {}: {a:e} against {b:e}, relative {r:e}", j - k);
                    }
                }
            }
        }
    }
    st
}

fn k_map(dir: &Path) -> HashMap<String, usize> {
    index_of(dir).into_iter().map(|(n, _, k)| (n, k)).collect()
}

/// The embedded interpreter run over `dir/index.txt` models: one program per model, on `threads` threads, outputs joined in index order.
fn interp_scoreall(dir: &Path, work: &Path, threads: usize) -> String {
    let core = core_text();
    let idx = index_of(dir);
    let outs = parallel(idx.len(), threads, |i| {
        let name = &idx[i].0;
        let model = fs::read(dir.join(format!("{name}.model"))).unwrap();
        let rows = fs::read(dir.join(format!("{name}.rows"))).unwrap();
        let m = format!("pub fn main() {{\n    score_text(\"{name}\", {}, {});\n}}\n", embed(&model), embed(&rows));
        let src = compose(work, &format!("interp_{name}"), &core, &m);
        let r = run_interp(&src, &[]);
        let _ = fs::remove_file(&src);
        r
    });
    outs.concat()
}

fn c_driver(work: &Path, flags: &[&str]) -> PathBuf {
    let src = compose(work, "driver_c", &core_text(), file_main());
    build_c(&src, flags)
}

#[test]
fn parity() {
    let dir = fixtures().join("models");
    let work = scratch("parity");
    let k = k_map(&dir);
    let idx = index_of(&dir);
    let kinds: Vec<String> = fs::read_to_string(dir.join("index.txt")).unwrap().lines().map(|l| l.to_string()).collect();
    let linear = kinds.iter().filter(|l| l.split(' ').nth(1) == Some("linear")).count();
    let f32m = kinds.iter().filter(|l| l.ends_with(" f32")).count();
    assert_eq!((idx.len(), linear, idx.len() - linear, f32m), (100, 40, 60, 15), "the fixture mix");
    // C with sanitizers (-O0), then C at -O2, then the embedded interpreter runs
    let bin = c_driver(&work, &SAN);
    let c_out = run_c(&bin, &["scoreall", dir.to_str().unwrap()], &[]);
    let i_out = interp_scoreall(&dir, &work, 3);
    assert!(c_out == i_out, "interpreter and C outputs differ");
    println!("cmp: interpreter and C outputs are byte-equal ({} bytes, {} lines)", c_out.len(), c_out.lines().count());
    let st = compare(&parse_scored(&c_out, &k), &dir);
    println!("models {} rows {} values compared {} mismatches {}; worst relative error of a sigmoid or softmax output {:e} ({})", st.models, st.rows, st.compared, st.mismatches, st.worst_rel, st.worst_at);
    assert_eq!((st.models, st.rows), (100, 5000));
    assert_eq!(st.mismatches, 0);
    let _ = fs::remove_dir_all(&work);
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "fixtures are committed from glibc libm; macOS libm differs by 1 ulp in gauss/pow/exp, so regeneration is not byte-identical")]
fn fixtures_are_current() {
    let work = scratch("current");
    python(&[fixtures().join("gen_models.py").to_str().unwrap(), "models", work.to_str().unwrap()]);
    let committed = fixtures().join("models");
    let mut n = 0;
    for e in fs::read_dir(&work).unwrap() {
        let e = e.unwrap();
        assert_eq!(fs::read(e.path()).unwrap(), fs::read(committed.join(e.file_name())).unwrap(), "{:?} differs from the committed file", e.file_name());
        n += 1;
    }
    assert_eq!(n, fs::read_dir(&committed).unwrap().count(), "same number of files");
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn f32() {
    let work = scratch("f32");
    let n: usize = python(&[fixtures().join("gen_models.py").to_str().unwrap(), "f32", work.to_str().unwrap()]).trim().parse().unwrap();
    assert!(n >= 20000, "{n} cases");
    let inputs = fs::read(work.join("f32_in.txt")).unwrap();
    let want: Vec<f64> = fs::read_to_string(work.join("f32_out.txt")).unwrap().lines().map(num).collect();
    let xs: Vec<f64> = fs::read_to_string(work.join("f32_in.txt")).unwrap().lines().map(num).collect();
    assert_eq!(xs.len(), n);
    let bin = c_driver(&work, &SAN);
    let c_out = run_c(&bin, &["f32", work.join("f32_in.txt").to_str().unwrap()], &[]);
    let main_i = format!("pub fn main() {{\n    f32_text({});\n}}\n", embed(&inputs));
    let src = compose(&work, "interp_f32", &core_text(), &main_i);
    let i_out = run_interp(&src, &[]);
    assert!(c_out == i_out, "interpreter and C outputs differ");
    let got: Vec<f64> = c_out.lines().map(num).collect();
    assert_eq!(got.len(), n);
    let (mut normal, mut normal_diff, mut outside, mut outside_diff) = (0, 0, 0, 0);
    for i in 0..n {
        let a = xs[i].abs();
        let in_normal = a >= 2f64.powi(-126) && a < T32;
        let same = got[i] == want[i] || (got[i].is_nan() && want[i].is_nan());
        if in_normal {
            normal += 1;
            if !same {
                normal_diff += 1;
                eprintln!("normal range: {:e} -> {:e}, reference {:e}", xs[i], got[i], want[i]);
            }
        } else {
            outside += 1;
            if !same {
                outside_diff += 1;
                eprintln!("outside the normal range: {:e} -> {:e}, reference {:e}", xs[i], got[i], want[i]);
            }
        }
    }
    println!("ml_f32_round: {n} inputs; normal range {normal} with {normal_diff} differences; outside it {outside} with {outside_diff} differences (stated rule: NaN stays, |x| >= 2^128 - 2^103 is infinite, below 2^-126 the grid is 2^-149); interpreter and C byte-equal");
    assert_eq!(normal_diff, 0);
    assert_eq!(outside_diff, 0);
    // 1,000 rows through a compare f32 tree model, routed as the reference does; a feature at or above 2^128 - 2^103 is status 3
    let route = work.join("route");
    let rk = k_map(&route);
    let rbin = c_driver(&work, &SAN);
    let r_out = run_c(&rbin, &["scoreall", route.to_str().unwrap()], &[]);
    let r_i = interp_scoreall(&route, &work, 1);
    assert!(r_out == r_i, "interpreter and C route outputs differ");
    let st = compare(&parse_scored(&r_out, &rk), &route);
    let s3 = parse_expected(&route, "route").iter().filter(|r| r.status == 3).count();
    println!("f32 routing: models {} rows {} mismatches {} (rows with status 3, a feature at or above 2^128 - 2^103: {s3})", st.models, st.rows, st.mismatches);
    assert_eq!((st.rows, st.mismatches), (1000, 0));
    assert!(s3 > 0);
    let _ = fs::remove_dir_all(&work);
}

fn write_list(dir: &Path, paths: &[PathBuf]) -> PathBuf {
    let l = dir.join("list.txt");
    fs::write(&l, paths.iter().map(|p| format!("{}\n", p.display())).collect::<String>()).unwrap();
    l
}

/// `C path line class` lines into a map keyed by the file name.
fn parse_checks(out: &str) -> HashMap<String, (i64, String)> {
    let mut m = HashMap::new();
    for l in out.lines() {
        if l.starts_with("ERR") {
            panic!("driver reported: {l}");
        }
        if let Some(r) = l.strip_prefix("C ") {
            let p: Vec<&str> = r.split(' ').collect();
            let name = Path::new(p[0]).file_name().unwrap().to_string_lossy().to_string();
            m.insert(name, (p[1].parse().unwrap(), p[2].to_string()));
        }
    }
    m
}

fn chain_text(head: &str, trees: &[usize]) -> String {
    let mut t = String::from(head);
    t += &format!("trees {}\n", trees.len());
    for &n in trees {
        t += &format!("tree 0 nodes {n}\n");
        for i in 0..n - 1 {
            t += &format!("n {i} split 0 lt 0.5 {} {} l\n", i + 1, i + 1);
        }
        t += &format!("n {} leaf 1\n", n - 1);
    }
    t + "end\n"
}

const TREE_HEAD: &str = "caiman-model 1\nkind trees\nfeatures 1\noutputs 1\nlink identity\nbase 0\n";

fn peak_live(bin: &Path, args: &[&str], dir: &Path, tag: &str) -> u64 {
    let j = dir.join(format!("{tag}.json"));
    let _ = run_c(bin, args, &[("CAIMAN_STATS_JSON", j.to_str().unwrap())]);
    let t = fs::read_to_string(&j).expect("stats json");
    let r = t.split("\"peak_live_bytes\":").nth(1).expect("peak_live_bytes");
    r.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

#[test]
fn malformed() {
    let work = scratch("malformed");
    let corpus = fixtures().join("malformed");
    let table: Vec<(String, String, i64)> = fs::read_to_string(fixtures().join("malformed.tsv")).unwrap().lines().map(|l| {
        let p: Vec<&str> = l.split('\t').collect();
        (p[0].to_string(), p[1].to_string(), p[2].parse().unwrap())
    }).collect();
    assert!(table.len() >= 60, "{} hand-written files", table.len());
    // generated files: the limits exactly, and one over
    let gen = work.join("gen");
    fs::create_dir_all(&gen).unwrap();
    let pad = |n: usize| format!("#{}", "x".repeat(n - 1));
    let small = "caiman-model 1\n{PAD}\nkind trees\nfeatures 1\noutputs 1\nlink identity\nbase 0\ntrees 1\ntree 0 nodes 1\nn 0 leaf 1\nend\n";
    let mut expect: Vec<(String, String, i64)> = Vec::new();
    let mut add = |name: &str, text: String, class: &str, line: i64| {
        fs::write(gen.join(name), text).unwrap();
        expect.push((name.to_string(), class.to_string(), line));
    };
    add("gen_line_4194304.model", small.replace("{PAD}", &pad(4194304)), "Ok", 0);
    add("gen_line_4194305.model", small.replace("{PAD}", &pad(4194305)), "Limit", 2);
    add("gen_nodes_1048576.model", chain_text(TREE_HEAD, &[1048575, 1]), "Ok", 0);
    add("gen_nodes_1048577.model", chain_text(TREE_HEAD, &[1048576, 1]), "Limit", 6 + 1 + 1 + 1048576 + 1);
    add("gen_features_65536.model", format!("caiman-model 1\nkind linear\nfeatures 65536\noutputs 1\nlink identity\nweights\nw 0 {}\nbias 0\nend\n", "0 ".repeat(65536).trim_end()), "Ok", 0);
    add("gen_outputs_1024.model", format!("caiman-model 1\nkind linear\nfeatures 1\noutputs 1024\nlink identity\nweights\n{}bias {}\nend\n", (0..1024).map(|o| format!("w {o} 1\n")).collect::<String>(), "0 ".repeat(1024).trim_end()), "Ok", 0);
    add("gen_trees_65536.model", format!("caiman-model 1\nkind trees\nfeatures 1\noutputs 1\nlink identity\nbase 0\ntrees 65536\n{}end\n", "tree 0 nodes 1\nn 0 leaf 1\n".repeat(65536)), "Ok", 0);
    // lane 421 (B-1157): a linear header with features x outputs above 2^24 is Limit at the `outputs` line (line 4); the header-only files at or below
    // 2^24 end after the link line, a later fault (Syntax at line 6, the line after the last); a trees header has no weights, so the rule does not apply
    for (name, kind, f, k, link, class, line) in [
        ("gen_product_16384x1024.model", "linear", 16384, 1024, "identity", "Syntax", 6),
        ("gen_product_65536x256.model", "linear", 65536, 256, "identity", "Syntax", 6),
        ("gen_product_16385x1024.model", "linear", 16385, 1024, "identity", "Limit", 4),
        ("gen_product_65536x257.model", "linear", 65536, 257, "identity", "Limit", 4),
        ("gen_product_65536x1024.model", "linear", 65536, 1024, "identity", "Limit", 4),
        ("gen_product_65536x1025.model", "linear", 65536, 1025, "identity", "Limit", 4),
        ("gen_product_sigmoid_16385x1024.model", "linear", 16385, 1024, "sigmoid", "Limit", 4),
        ("gen_product_softmax_16385x1024.model", "linear", 16385, 1024, "softmax", "Limit", 4),
        ("gen_product_softmax_65536x257.model", "linear", 65536, 257, "softmax", "Limit", 4),
        ("gen_product_softmax_65536x1024.model", "linear", 65536, 1024, "softmax", "Limit", 4),
        ("gen_product_trees_65536x1024.model", "trees", 65536, 1024, "identity", "Syntax", 6),
    ] {
        add(name, format!("caiman-model 1\nkind {kind}\nfeatures {f}\noutputs {k}\nlink {link}\n"), class, line);
    }
    // B-1158: valid UTF-8 in `#` comments (2/3/4-byte) is Ok; non-ASCII outside comments, invalid UTF-8 in comments, and binary headers are Syntax
    add("gen_utf8_comment_ok.model", "caiman-model 1 # café\nkind linear\n# 日本語 🚀\nfeatures 1\noutputs 1\nlink identity\nweights\nw 0 1\nbias 0\nend # fin\n".to_string(), "Ok", 0);
    add("gen_utf8_outside_comment.model", "caiman-model 1\nkind linear\ncafé\nfeatures 1\noutputs 1\nlink identity\n".to_string(), "Syntax", 3);
    for (name, raw, class, line) in [
        ("gen_utf8_comment_cont_byte.model", b"caiman-model 1\n# \x80\nkind linear\n".as_slice(), "Syntax", 2),
        ("gen_utf8_comment_overlong.model", b"caiman-model 1\n# \xc0\xaf\nkind linear\n".as_slice(), "Syntax", 2),
        ("gen_utf8_comment_surrogate.model", b"caiman-model 1\n# \xed\xa0\x80\nkind linear\n".as_slice(), "Syntax", 2),
        ("gen_utf8_comment_above_10ffff.model", b"caiman-model 1\n# \xf4\x90\x80\x80\nkind linear\n".as_slice(), "Syntax", 2),
        ("gen_utf8_comment_truncated_eol.model", b"caiman-model 1\n# \xe2\x82\nkind linear\n".as_slice(), "Syntax", 2),
        ("gen_binary_header_png.model", b"\x89PNG\r\n\x1a\n".as_slice(), "Syntax", 1),
    ] {
        fs::write(gen.join(name), raw).unwrap();
        expect.push((name.to_string(), class.to_string(), line));
    }
    // every prefix of a small valid model, and 300 byte changes of it: none may stop the program
    let valid = fs::read(corpus.join("../models/m041.model")).unwrap();
    let valid: Vec<u8> = valid.into_iter().take(900).collect();
    let mut fuzz: Vec<PathBuf> = Vec::new();
    for n in 0..valid.len().min(450) {
        let p = gen.join(format!("fuzz_prefix_{n:04}.model"));
        fs::write(&p, &valid[..n]).unwrap();
        fuzz.push(p);
    }
    let mut s: u64 = 339;
    for i in 0..300 {
        let mut v = valid.clone();
        for _ in 0..1 + i % 3 {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let at = (s >> 33) as usize % v.len();
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            v[at] = (s >> 33) as u8;
        }
        let p = gen.join(format!("fuzz_byte_{i:03}.model"));
        fs::write(&p, v).unwrap();
        fuzz.push(p);
    }
    let mut paths: Vec<PathBuf> = table.iter().map(|t| corpus.join(&t.0)).collect();
    paths.extend(expect.iter().map(|e| gen.join(&e.0)));
    let n_fixed = paths.len();
    paths.extend(fuzz.iter().cloned());
    let list = write_list(&work, &paths);
    let bin = c_driver(&work, &SAN);
    let c_out = run_c(&bin, &["checkall", list.to_str().unwrap()], &[]);
    let got = parse_checks(&c_out);
    assert_eq!(got.len(), paths.len(), "one answer per file (no input stopped the program)");
    let mut bad = 0;
    for (f, class, line) in table.iter().chain(expect.iter()) {
        let (l, c) = &got[f];
        if c != class || l != line {
            bad += 1;
            eprintln!("{f}: expected {class} at line {line}, got {c} at line {l}");
        }
    }
    let mut classes: HashMap<String, usize> = HashMap::new();
    for (_, c, _) in &table {
        *classes.entry(c.clone()).or_insert(0) += 1;
    }
    println!("hand-written files {} ({:?}), generated limit files {}, byte-change and prefix files {}; wrong answers {bad}; C runs under gcc -O0 -fsanitize=undefined,address, detect_leaks=1: 0 reports", table.len(), classes, expect.len(), fuzz.len());
    assert_eq!(bad, 0);
    assert_eq!(n_fixed, table.len() + expect.len());
    // the interpreter answers the hand-written files the same way
    let core = core_text();
    let mut m = String::from("pub fn main() {\n");
    for (f, _, _) in &table {
        m += &format!("    check_text(\"{f}\", {});\n", embed(&fs::read(corpus.join(f)).unwrap()));
    }
    m += "}\n";
    let src = compose(&work, "interp_check", &core, &m);
    let i_out = run_interp(&src, &[]);
    let i_got = parse_checks(&i_out);
    for (f, _, _) in &table {
        assert_eq!(i_got[f], got[f], "{f}: interpreter and C differ");
    }
    println!("interpreter and C give the same answer for all {} hand-written files", table.len());
    // a header that declares more than the file holds costs only the lines present
    let body = |declared: &str| {
        let mut t = format!("caiman-model 1\nkind trees\nfeatures 1\noutputs 1\nlink identity\nbase 0\ntrees 1\ntree 0 nodes {declared}\n");
        for i in 0..91 {
            t += &format!("n {i} split 0 lt 0.5 {} {} l\n", i + 1, i + 1);
        }
        t + "n 91 leaf 1\nend\n"
    };
    let fast = proto().join("../scratch/ml_339/peak_bin");
    let _ = fs::remove_dir_all(&fast);
    fs::create_dir_all(&fast).unwrap();
    let rel = build_c(&compose(&fast, "driver_o2", &core_text(), file_main()), &["-O2"]);
    let mut peaks = Vec::new();
    for (tag, declared) in [("truthful", "92"), ("liar_1e12", "1000000000000"), ("liar_1e6", "1000000")] {
        let p = fast.join(format!("{tag}.model"));
        fs::write(&p, body(declared)).unwrap();
        let peak = peak_live(&rel, &["check1", p.to_str().unwrap()], &fast, tag);
        println!("peak_live_bytes {tag}: {peak}");
        peaks.push(peak);
    }
    assert!(peaks[0].abs_diff(peaks[1]) <= 4096, "1e12 header differs by {}", peaks[0].abs_diff(peaks[1]));
    assert!(peaks[0].abs_diff(peaks[2]) <= 4096, "1e6 header differs by {}", peaks[0].abs_diff(peaks[2]));
    let _ = fs::remove_dir_all(&fast);
    let _ = fs::remove_dir_all(&work);
}

fn lines_of(out: &str) -> HashMap<String, Vec<String>> {
    out.lines().filter(|l| !l.is_empty()).map(|l| {
        let mut p = l.split(' ');
        (p.next().unwrap().to_string(), p.map(|s| s.to_string()).collect())
    }).collect()
}

#[test]
fn score() {
    let work = scratch("score");
    let src = fs::read_to_string(fixtures().join("bounds.cm")).unwrap();
    let prog = work.join("bounds.cm");
    fs::write(&prog, &src).unwrap();
    let bin = build_c(&prog, &SAN);
    let mut c_all = String::new();
    let mut i_all = String::new();
    for mode in ["basic", "softmax", "chain", "rows"] {
        c_all += &run_c(&bin, &[mode], &[]);
        i_all += &run_interp(&prog, &[mode]);
    }
    assert!(c_all == i_all, "interpreter and C outputs differ\n--- C\n{c_all}\n--- interpreter\n{i_all}");
    println!("{c_all}");
    let m = lines_of(&c_all);
    assert_eq!(m["wrong_count"], ["1", "0"]);
    assert_eq!(m["nan"], ["2", "0"]);
    assert_eq!(m["inf"], ["2", "0"]);
    assert_eq!(m["overflow"], ["4", "0"]);
    assert_eq!(m["overflow_class"], ["-1"]);
    assert_eq!(m["ok"][..2], ["0", "1"]);
    assert_eq!(num(&m["one_leaf"][0]), 0.4375);
    assert_eq!(m["softmax_len"], ["1000"]);
    assert!((num(&m["softmax_sum"][0]) - 1.0).abs() <= 4.4e-16 * 1000.0, "softmax sum {}", m["softmax_sum"][0]);
    assert_eq!(num(&m["chain_value"][0]), 0.5);
    assert_eq!(num(&m["chain_value_right"][0]), 0.5);
    assert_eq!(m["chain_nodes"], ["100000"]);
    assert!(c_all.lines().filter(|l| l.starts_with("rows_status")).all(|l| l.ends_with("differences 0")), "ml_score_rows differs from ml_score");
    assert_eq!(m["same_row_differing_calls"], ["0"]);
    // no allocation per call after the first: the peak live bytes of 1,000 and of 100,000 calls
    let rel = build_c(&{ let p = work.join("bounds_o2.cm"); fs::write(&p, &src).unwrap(); p }, &["-O2"]);
    let p1 = peak_live(&rel, &["loop", "1000"], &work, "loop_1000");
    let p2 = peak_live(&rel, &["loop", "100000"], &work, "loop_100000");
    println!("peak_live_bytes: 1,000 calls {p1}, 100,000 calls {p2}");
    assert!(p1.abs_diff(p2) <= 4096);
    let _ = fs::remove_dir_all(&work);
}

fn count_fused(asm: &str) -> usize {
    asm.lines().filter(|l| { let l = l.trim_start(); l.starts_with("vfmadd") || l.starts_with("vfmsub") || l.starts_with("vfnmadd") || l.starts_with("vfnmsub") || l.starts_with("fmadd") || l.starts_with("fmsub") || l.starts_with("fnmadd") || l.starts_with("fnmsub") }).count()
}

/// A record for B-1012, not a requirement: fused multiply-add instructions in the C build at the default flags and with -march=native -ffp-contract=fast,
/// and how many outputs of the parity run then differ from the reference.
#[test]
fn fma_record() {
    let dir = fixtures().join("models");
    let work = scratch("fma");
    let k = k_map(&dir);
    let src = compose(&work, "driver_fma", &core_text(), file_main());
    let c = src.with_extension("c");
    emit_c(&src, &c);
    let n: usize = python(&[fixtures().join("gen_models.py").to_str().unwrap(), "f32", work.join("f32").to_str().unwrap()]).trim().parse().unwrap();
    let want: Vec<f64> = fs::read_to_string(work.join("f32/f32_out.txt")).unwrap().lines().map(num).collect();
    let mut report = Vec::new();
    for (label, flags) in [("default flags (-O2)", vec!["-O2"]), ("-O2 -march=native -ffp-contract=fast", vec!["-O2", "-march=native", "-ffp-contract=fast"])] {
        let mut sflags = flags.clone();
        sflags.extend(["-S", "-o", "/dev/stdout"]);
        let o = Command::new("gcc").args(&sflags).arg(&c).output().expect("gcc -S");
        assert!(o.status.success(), "gcc -S failed");
        let fused = count_fused(&String::from_utf8_lossy(&o.stdout));
        let bin = work.join(format!("fma_{}", report.len()));
        gcc(&c, &bin, &flags);
        let out = run_c(&bin, &["scoreall", dir.to_str().unwrap()], &[]);
        let st = compare(&parse_scored(&out, &k), &dir);
        let rounded: Vec<f64> = run_c(&bin, &["f32", work.join("f32/f32_in.txt").to_str().unwrap()], &[]).lines().map(num).collect();
        let r_diff = rounded.iter().zip(want.iter()).filter(|(a, b)| !(a == b || (a.is_nan() && b.is_nan()))).count();
        assert_eq!((rounded.len(), r_diff), (n, 0), "ml_f32_round must not change under fusing");
        report.push(format!("{label}: {fused} fused instructions in the whole program; {} of {} compared values differ from the reference; ml_f32_round: {r_diff} of {n} inputs differ from struct.pack('f')", st.mismatches, st.compared));
        if report.len() == 1 {
            assert_eq!(st.mismatches, 0);
        }
    }
    println!("FMA record for B-1012 (a record, not a requirement):\n{}", report.join("\n"));
    let _ = fs::remove_dir_all(&work);
}
