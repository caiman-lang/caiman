//! B-2546 + B-2547 End-to-End CSR + Binary Min-Heap Dijkstra Verification:
//! 1. `--lint-deny` (`strict = true`) hygiene on both `inline_main.cm` (`Suspend` coroutine `main` with `stdin_read`
//!    followed inline by CSR Dijkstra query loop) and `manual_helper.cm` (manually factored `solve_queries` helper).
//! 2. Exact route-digest stdout parity across AST interpreter, MIR interpreter (`CAIMAN_MIR_OPT=1`), AST C, and
//!    MIR C (`--from-mir` `CAIMAN_MIR_OPT=1` + `CAIMAN_PROOF_CHECK=1` under `-fsanitize=address,undefined` +
//!    `ASAN_OPTIONS=detect_leaks=1` + `CAIMAN_STATS=1` `live=0`), plus verifying `__cm_outline_` auto-outlining in C.
//! 3. Interleaved `-O2` release benchmark comparing `inline_main.cm` (`--from-mir`, `CAIMAN_MIR_OPT=1`) against
//!    `manual_helper.cm` (`--from-mir`, `CAIMAN_MIR_OPT=1`) on 2,000 CSR Dijkstra queries (`ratio <= 1.05`).

mod common;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch(tag: &str) -> PathBuf {
    common::private_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/dijkstra_csr_perf"),
        tag,
    )
}

#[cfg(target_os = "macos")]
fn cc_cmd() -> Command {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let shim = manifest.join("../tools/macos/bin/cc");
    let clang_from_env = std::env::var_os("CAIMAN_MACOS_CLANG").map(PathBuf::from);
    let brew_arm = Path::new("/opt/homebrew/opt/llvm/bin/clang");
    let brew_intel = Path::new("/usr/local/opt/llvm/bin/clang");
    if shim.is_file() && (clang_from_env.as_deref().is_some_and(|p| p.is_file()) || brew_arm.is_file()) {
        return Command::new(shim);
    }
    let inc = manifest.join("../tools/macos/include");
    for cand in clang_from_env.into_iter().chain([brew_arm.to_path_buf(), brew_intel.to_path_buf()]) {
        if cand.is_file() {
            let mut cmd = Command::new(cand);
            if inc.is_dir() {
                cmd.arg("-I").arg(&inc);
            }
            return cmd;
        }
    }
    Command::new("gcc")
}

#[cfg(not(target_os = "macos"))]
fn cc_cmd() -> Command {
    Command::new("gcc")
}

const PKG_TOML: &str = "\
package = \"dijkstra_csr\"
layer = 4
depends = []
exposes = [\"*\"]

[limits]
strict = true
";

const CSR_DIJKSTRA_HELPERS: &str = "\
fn parse_queries(buf: borrow Bytes, n: Int, fallback: Int): Int {
    let lim = if n <= bytes_len(buf) { n } else { bytes_len(buf) };
    var i = 0;
    var acc = 0;
    var digits = 0;
    while i < lim {
        let ch = widen(bytes_get(buf, i));
        if ch >= 48 {
            if ch <= 57 {
                acc = acc * 10 + (ch - 48);
                digits = digits + 1;
            }
        }
        i = i + 1;
    }
    if digits > 0 && acc > 0 { acc } else { fallback }
}

fn fill_road_csr(head: var Vec[Int], edges: var Vec[Int]) {
    let hlen = vec_len(head);
    if hlen < 513 {
        return {};
    }
    let elen = vec_len(edges);
    if elen < 2048 {
        return {};
    }
    var u = 0;
    while u < 512 {
        let base = u * 4;
        head[u] = base;
        let w0 = ((u * 13 + 7) & 63) + 1;
        let w1 = ((u * 29 + 11) & 127) + 5;
        let w2 = ((u * 53 + 19) & 255) + 12;
        let w3 = ((u * 97 + 31) & 255) + 20;
        edges[base] = (w0 << 10) | ((u + 1) & 511);
        edges[base + 1] = (w1 << 10) | ((u + 7) & 511);
        edges[base + 2] = (w2 << 10) | ((u + 37) & 511);
        edges[base + 3] = (w3 << 10) | ((u * 5 + 83) & 511);
        u = u + 1;
    }
    head[512] = 2048;
}

fn heap_push(heap: var Vec[Int], hsize: var Int, entry: Int) {
    let hlen = vec_len(heap);
    if hsize < 0 {
        return {};
    }
    let next_sz = hsize + 1;
    if next_sz >= hlen {
        return {};
    }
    hsize = next_sz;
    var cur = next_sz;
    while cur > 1 {
        let p = cur >> 1;
        let pv = heap[p];
        if pv <= entry {
            break;
        }
        heap[cur] = pv;
        cur = p;
    }
    heap[cur] = entry;
}

fn pick_child(heap: borrow Vec[Int], left: Int, new_sz: Int): Int {
    let hlen = vec_len(heap);
    if left <= 0 {
        return left;
    }
    if new_sz >= hlen {
        return left;
    }
    let right = left + 1;
    if right <= new_sz {
        if heap[right] < heap[left] {
            return right;
        }
    }
    left
}

fn heap_pop(heap: var Vec[Int], hsize: var Int): Int {
    let hlen = vec_len(heap);
    if hsize <= 0 {
        return 0 - 1;
    }
    if hsize >= hlen {
        return 0 - 1;
    }
    let top = heap[1];
    let last = heap[hsize];
    let new_sz = hsize - 1;
    hsize = new_sz;
    if new_sz <= 0 {
        return top;
    }
    var cur = 1;
    while cur <= new_sz {
        let left = cur << 1;
        if left > new_sz {
            break;
        }
        let child = pick_child(heap, left, new_sz);
        let cv = heap[child];
        if last <= cv {
            break;
        }
        heap[cur] = cv;
        cur = child;
    }
    if cur <= new_sz {
        heap[cur] = last;
    }
    top
}

fn relax_node(
    head: borrow Vec[Int],
    edges: borrow Vec[Int],
    dist: var Vec[Int],
    heap: var Vec[Int],
    hsize: var Int,
    top: Int
) {
    let dlen = vec_len(dist);
    if dlen < 512 {
        return {};
    }
    let hlen = vec_len(head);
    if hlen < 513 {
        return {};
    }
    let d = top >> 20;
    let u = top & 511;
    if d != dist[u] {
        return {};
    }
    let m = vec_len(edges);
    let s0 = head[u];
    let s1 = head[u + 1];
    let start = if s0 >= 0 { s0 } else { 0 };
    let stop = if s1 <= m { s1 } else { m };
    var ei = start;
    while ei < stop {
        let packed = edges[ei];
        let to = packed & 511;
        let w = (packed >> 10) & 1023;
        let nd = d + w;
        if nd < dist[to] {
            dist[to] = nd;
            heap_push(heap, hsize, (nd << 20) | to);
        }
        ei = ei + 1;
    }
}
";

fn inline_main_source() -> String {
    format!(
        "{CSR_DIJKSTRA_HELPERS}
pub fn main() with Disk, Suspend {{
    var sbuf = bytes_new(32);
    let qcount = match stdin_read(sbuf, 0, 32) {{
        Ok(n) => parse_queries(sbuf, n, 25),
        Err(_) => 25,
    }};
    var head = vec_fill(513, 0);
    var edges = vec_fill(2048, 0);
    fill_road_csr(head, edges);
    var dist = vec_fill(512, 1000000000);
    var heap = vec_fill(4097, 0);
    var qi = 0;
    var digest = 0;
    while qi < qcount {{
        var vi = 0;
        while vi < 512 {{
            dist[vi] = 1000000000;
            vi = vi + 1;
        }}
        let src = (qi * 37) & 511;
        let dst = (qi * 73 + 211) & 511;
        dist[src] = 0;
        var hsize = 0;
        heap_push(heap, hsize, src);
        while hsize > 0 {{
            let top = heap_pop(heap, hsize);
            if top >= 0 {{
                relax_node(head, edges, dist, heap, hsize, top);
            }}
        }}
        digest = ((digest * 1103515245) + dist[dst] + qi) & 2147483647;
        qi = qi + 1;
    }}
    print(digest);
}}
"
    )
}

fn manual_helper_source() -> String {
    format!(
        "{CSR_DIJKSTRA_HELPERS}
fn solve_queries(
    head: borrow Vec[Int],
    edges: borrow Vec[Int],
    dist: var Vec[Int],
    heap: var Vec[Int],
    qcount: Int
): Int {{
    if vec_len(dist) < 512 {{
        return 0;
    }}
    var qi = 0;
    var digest = 0;
    while qi < qcount {{
        var vi = 0;
        while vi < 512 {{
            dist[vi] = 1000000000;
            vi = vi + 1;
        }}
        let src = (qi * 37) & 511;
        let dst = (qi * 73 + 211) & 511;
        dist[src] = 0;
        var hsize = 0;
        heap_push(heap, hsize, src);
        while hsize > 0 {{
            let top = heap_pop(heap, hsize);
            if top >= 0 {{
                relax_node(head, edges, dist, heap, hsize, top);
            }}
        }}
        digest = ((digest * 1103515245) + dist[dst] + qi) & 2147483647;
        qi = qi + 1;
    }}
    digest
}}

pub fn main() with Disk, Suspend {{
    var sbuf = bytes_new(32);
    let qcount = match stdin_read(sbuf, 0, 32) {{
        Ok(n) => parse_queries(sbuf, n, 25),
        Err(_) => 25,
    }};
    var head = vec_fill(513, 0);
    var edges = vec_fill(2048, 0);
    fill_road_csr(head, edges);
    var dist = vec_fill(512, 1000000000);
    var heap = vec_fill(4097, 0);
    let digest = solve_queries(head, edges, dist, heap, qcount);
    print(digest);
}}
"
    )
}

fn write_pkg(root: &Path, sub: &str, main_src: &str) -> PathBuf {
    let pkg_dir = root.join(sub);
    fs::create_dir_all(&pkg_dir).expect("create package dir");
    fs::write(pkg_dir.join("caiman.toml"), PKG_TOML).expect("write caiman.toml");
    let main_cm = pkg_dir.join("main.cm");
    fs::write(&main_cm, main_src).expect("write main.cm");
    main_cm
}

fn run_proto(cwd: &Path, args: &[&str], envs: &[(&str, &str)], label: &str) -> (i32, String, String) {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(cwd)
        .args(args)
        .env_remove("CAIMAN_MIR_OPT")
        .env_remove("CAIMAN_PROOF_CHECK")
        .env_remove("CAIMAN_OPS")
        .env_remove("CAIMAN_STATS");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = common::output_within(&mut cmd, common::scaled(180), label).expect("run caiman-proto");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_bin_with_stdin(bin: &Path, stdin_bytes: &[u8], envs: &[(&str, &str)], label: &str) -> (i32, String, String, u128) {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let t0 = Instant::now();
    let mut child = common::spawn_locked(&mut cmd).unwrap_or_else(|e| panic!("{label}: spawn failed: {e}"));
    if let Some(mut sin) = child.stdin.take() {
        sin.write_all(stdin_bytes).expect("write stdin");
    }
    let mut out = child.stdout.take().expect("stdout");
    let mut err = child.stderr.take().expect("stderr");
    let t_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let t_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let limit = common::scaled(180);
    let status = loop {
        match child.try_wait().expect("wait") {
            Some(s) => break s,
            None if t0.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("TIMEOUT: {label} exceeded {:?}", limit);
            }
            None => std::thread::sleep(std::time::Duration::from_millis(2)),
        }
    };
    let elapsed_ns = t0.elapsed().as_nanos();
    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned();
    (status.code().unwrap_or(-1), stdout, stderr, elapsed_ns)
}

#[test]
fn dijkstra_csr_parity_lint_deny_and_sanitizers() {
    let dir = scratch("parity");
    let inline_cm = write_pkg(&dir, "inline_pkg", &inline_main_source());
    let manual_cm = write_pkg(&dir, "manual_pkg", &manual_helper_source());
    let inline_dir = inline_cm.parent().unwrap();
    let manual_dir = manual_cm.parent().unwrap();

    // 1. `--lint-deny` (`strict = true`) passes with 0 warnings and 0 errors on both packages.
    for (label, pdir, cm) in [("inline", inline_dir, &inline_cm), ("manual", manual_dir, &manual_cm)] {
        let c_lint = dir.join(format!("lint_{label}.c"));
        let (rc, _, err) = run_proto(
            pdir,
            &["--emit-c", "--lint-deny", cm.to_str().unwrap(), "-o", c_lint.to_str().unwrap()],
            &[],
            &format!("{label} --emit-c --lint-deny"),
        );
        assert_eq!(rc, 0, "{label}: --emit-c --lint-deny failed:\n{err}");
        assert!(
            !err.contains("warning[") && !err.contains("error["),
            "{label}: unexpected lint warning/error:\n{err}"
        );
    }

    // 2. AST interpreter & MIR interpreter (CAIMAN_MIR_OPT=1, CAIMAN_OPS=1) parity on 25 queries.
    let (rc_ast, out_ast, err_ast) = run_proto(
        inline_dir,
        &[inline_cm.to_str().unwrap()],
        &[("CAIMAN_OPS", "1")],
        "inline ast interp",
    );
    assert_eq!(rc_ast, 0, "AST interp failed:\n{err_ast}");
    let (rc_mir, out_mir, err_mir) = run_proto(
        inline_dir,
        &["--run-mir", inline_cm.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_OPS", "1")],
        "inline mir1 interp",
    );
    assert_eq!(rc_mir, 0, "MIR-O1 interp failed:\n{err_mir}");
    assert_eq!(out_ast, out_mir, "MIR-O1 stdout digest differs from AST interp");
    assert_eq!(err_ast, err_mir, "MIR-O1 CAIMAN_OPS differs from AST interp");

    let (rc_man_ast, out_man_ast, err_man_ast) = run_proto(
        manual_dir,
        &[manual_cm.to_str().unwrap()],
        &[],
        "manual ast interp",
    );
    assert_eq!(rc_man_ast, 0, "manual AST interp failed:\n{err_man_ast}");
    assert_eq!(out_ast, out_man_ast, "inline vs manual route digest mismatch");

    // 3. Emit AST C and MIR-O1 C (`CAIMAN_PROOF_CHECK=1`), verify `__cm_outline_` auto-outlining in MIR-O1 C,
    //    and run both under ASan+UBSan+LSan + CAIMAN_STATS=1 with "25\n" on stdin.
    let c_ast = dir.join("inline_ast.c");
    let c_mir_plain = dir.join("inline_mir1.c");
    let c_mir_proof = dir.join("inline_mir1_proof.c");

    let (rc, _, err) = run_proto(
        inline_dir,
        &["--emit-c", inline_cm.to_str().unwrap(), "-o", c_ast.to_str().unwrap()],
        &[],
        "emit inline ast C",
    );
    assert_eq!(rc, 0, "emit inline ast C failed:\n{err}");

    let (rc, _, err) = run_proto(
        inline_dir,
        &["--emit-c", "--from-mir", inline_cm.to_str().unwrap(), "-o", c_mir_plain.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1")],
        "emit inline mir1 C",
    );
    assert_eq!(rc, 0, "emit inline mir1 C failed:\n{err}");

    let (rc, _, err) = run_proto(
        inline_dir,
        &["--emit-c", "--from-mir", inline_cm.to_str().unwrap(), "-o", c_mir_proof.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_PROOF_CHECK", "1")],
        "emit inline mir1 proof C",
    );
    assert_eq!(rc, 0, "emit inline mir1 proof C failed:\n{err}");

    let mir_c_text = fs::read_to_string(&c_mir_plain).expect("read inline mir1 C");
    assert!(
        mir_c_text.contains("__cm_outline_"),
        "expected outline_nonsuspending_hot_loops to emit `__cm_outline_` stack-frame helper in C"
    );

    let parse_stats_triple = |stderr: &str, tag: &str| -> (usize, usize, usize) {
        let stats_line = stderr
            .lines()
            .find(|l| l.starts_with("stats:"))
            .unwrap_or_else(|| panic!("{tag}: missing stats: line:\n{stderr}"));
        let field = |k: &str| -> usize {
            stats_line
                .split_whitespace()
                .find_map(|w| w.strip_prefix(&format!("{k}=")))
                .unwrap_or_else(|| panic!("{tag}: missing {k}= in {stats_line}"))
                .parse()
                .expect("numeric stat")
        };
        (field("allocs"), field("frees"), field("live"))
    };

    let mut ast_stats_triple = None;
    for (tag, c_path) in [
        ("inline_ast_c", &c_ast),
        ("inline_mir1_proof_c", &c_mir_proof),
    ] {
        let bin = dir.join(tag);
        let mut cc = cc_cmd();
        cc.args([
            "-O1",
            "-fsanitize=address,undefined",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Werror",
            "-o",
        ])
        .arg(&bin)
        .arg(c_path)
        .arg("-lm");
        let built = common::output_within(&mut cc, common::scaled(180), &format!("cc {tag}")).expect("cc");
        assert!(
            built.status.success(),
            "cc failed for {tag}:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let (code, stdout, stderr, _) = run_bin_with_stdin(
            &bin,
            b"25\n",
            &[("ASAN_OPTIONS", "detect_leaks=1"), ("CAIMAN_STATS", "1")],
            tag,
        );
        if let Some(setup_err) = common::sanitizer_setup_error(&stderr) {
            let _ = fs::remove_file(&bin);
            panic!("{tag}: {setup_err}");
        }
        assert_eq!(code, 0, "{tag} exited {code}:\n{stderr}");
        assert!(
            !stderr.contains("AddressSanitizer")
                && !stderr.contains("LeakSanitizer")
                && !stderr.contains("UndefinedBehaviorSanitizer")
                && !stderr.contains("rt_unsound"),
            "{tag}: sanitizer or rt_unsound report:\n{stderr}"
        );
        let triple = parse_stats_triple(&stderr, tag);
        // Also run 5 queries to verify zero per-query allocation or live-block growth.
        let (code5, _, stderr5, _) = run_bin_with_stdin(
            &bin,
            b"5\n",
            &[("ASAN_OPTIONS", "detect_leaks=1"), ("CAIMAN_STATS", "1")],
            tag,
        );
        let _ = fs::remove_file(&bin);
        assert_eq!(code5, 0, "{tag} (5 queries) exited {code5}:\n{stderr5}");
        let triple5 = parse_stats_triple(&stderr5, tag);
        assert_eq!(
            triple, triple5,
            "{tag}: per-query allocation or live-block growth between 5 and 25 queries"
        );
        match ast_stats_triple {
            None => ast_stats_triple = Some(triple),
            Some(want) => assert_eq!(
                triple, want,
                "{tag}: CAIMAN_STATS (allocs, frees, live) mismatch vs inline_ast_c"
            ),
        }
        assert_eq!(stdout, out_ast, "{tag} route digest mismatch vs AST interpreter");
    }
}

#[test]
fn dijkstra_csr_auto_outlined_perf_parity() {
    let dir = scratch("perf");
    let inline_cm = write_pkg(&dir, "inline_perf_pkg", &inline_main_source());
    let manual_cm = write_pkg(&dir, "manual_perf_pkg", &manual_helper_source());

    let c_inline = dir.join("inline_opt.c");
    let c_manual = dir.join("manual_opt.c");

    for (label, cm, c_out) in [
        ("inline", &inline_cm, &c_inline),
        ("manual", &manual_cm, &c_manual),
    ] {
        let (rc, _, err) = run_proto(
            cm.parent().unwrap(),
            &["--emit-c", "--from-mir", cm.to_str().unwrap(), "-o", c_out.to_str().unwrap()],
            &[("CAIMAN_MIR_OPT", "1")],
            &format!("emit -O2 C {label}"),
        );
        assert_eq!(rc, 0, "emit C failed for {label}:\n{err}");
    }

    let bin_inline = dir.join("inline_o2");
    let bin_manual = dir.join("manual_o2");
    for (label, c_path, bin_path) in [
        ("inline_o2", &c_inline, &bin_inline),
        ("manual_o2", &c_manual, &bin_manual),
    ] {
        let mut cc = cc_cmd();
        cc.args(["-O2", "-Wall", "-Werror", "-o"])
            .arg(bin_path)
            .arg(c_path)
            .arg("-lm");
        let built = common::output_within(&mut cc, common::scaled(180), &format!("cc -O2 {label}")).expect("cc -O2");
        assert!(
            built.status.success(),
            "cc -O2 failed for {label}:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
    }

    // Warmup pair (2,000 CSR Dijkstra queries via stdin) and verify exact route-digest agreement.
    let (rc_i0, out_i0, err_i0, _) = run_bin_with_stdin(&bin_inline, b"2000\n", &[], "warmup inline");
    let (rc_m0, out_m0, err_m0, _) = run_bin_with_stdin(&bin_manual, b"2000\n", &[], "warmup manual");
    assert_eq!((rc_i0, rc_m0), (0, 0), "warmup failed: {err_i0} / {err_m0}");
    assert_eq!(out_i0, out_m0, "2000-query route digest mismatch: inline={out_i0:?}, manual={out_m0:?}");

    // 7 interleaved paired trials (alternating order AB / BA to cancel drift on shared hosts).
    let mut ratios: Vec<f64> = Vec::with_capacity(7);
    for trial in 0..7usize {
        let (ns_inline, ns_manual) = if trial % 2 == 0 {
            let (ci, oi, _, ti) = run_bin_with_stdin(&bin_inline, b"2000\n", &[], "trial inline");
            let (cm, om, _, tm) = run_bin_with_stdin(&bin_manual, b"2000\n", &[], "trial manual");
            assert_eq!((ci, cm), (0, 0));
            assert_eq!(oi, out_i0);
            assert_eq!(om, out_m0);
            (ti, tm)
        } else {
            let (cm, om, _, tm) = run_bin_with_stdin(&bin_manual, b"2000\n", &[], "trial manual");
            let (ci, oi, _, ti) = run_bin_with_stdin(&bin_inline, b"2000\n", &[], "trial inline");
            assert_eq!((ci, cm), (0, 0));
            assert_eq!(oi, out_i0);
            assert_eq!(om, out_m0);
            (ti, tm)
        };
        ratios.push((ns_inline as f64) / (ns_manual.max(1) as f64));
    }
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_ratio = ratios[ratios.len() / 2];
    let _ = fs::remove_file(&bin_inline);
    let _ = fs::remove_file(&bin_manual);

    assert!(
        median_ratio <= 1.05,
        "auto-outlined inline_main / manual_helper median ratio {:.4} exceeded 1.05 (all paired ratios: {:?})",
        median_ratio,
        ratios
    );
}

#[test]
fn dijkstra_csr_outlined_direct_vec_and_bytes_mutators() {
    let dir = scratch("direct_mutators");
    let src = "\
pub fn main() with Suspend {
    yield();
    var v = vec_fill(2, 0);
    var b = bytes_new(8);
    var grow_b = bytes_with_cap(2);
    var i = 0;
    while i < 8 {
        vec_push(v, (i + 1) * 10);
        bytes_set(b, i, 65);
        bytes_push_be(grow_b, 2, 100 + i);
        i = i + 1;
    }
    var j = 0;
    while j < 3 {
        vec_swap(v, j, 9 - j);
        discard vec_pop(v);
        bytes_put_be(b, j * 2, 2, 515 + j);
        j = j + 1;
    }
    bytes_truncate(grow_b, 10);
    yield();
    let summary = vec_len(v) + v[0] + v[6] + widen(bytes_get(b, 0)) + widen(bytes_get(b, 1)) + bytes_len(grow_b);
    var c = 0;
    while c < 1 {
        vec_clear(v);
        bytes_clear(grow_b);
        c = c + 1;
    }
    print(summary, vec_len(v), bytes_len(grow_b));
}
";
    let cm = write_pkg(&dir, "direct_mut_pkg", src);
    let pkg_dir = cm.parent().unwrap();

    let (rc_lint, _, err_lint) = run_proto(
        pkg_dir,
        &["--emit-c", "--lint-deny", cm.to_str().unwrap()],
        &[],
        "lint-deny direct mutators",
    );
    assert_eq!(rc_lint, 0, "--lint-deny failed:\n{err_lint}");

    let (rc_ast, out_ast, err_ast) = run_proto(
        pkg_dir,
        &[cm.to_str().unwrap()],
        &[("CAIMAN_OPS", "1")],
        "ast direct mutators",
    );
    assert_eq!(rc_ast, 0, "ast interp failed:\n{err_ast}");
    let (rc_mir, out_mir, err_mir) = run_proto(
        pkg_dir,
        &["--run-mir", cm.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_OPS", "1")],
        "mir-o1 direct mutators",
    );
    assert_eq!(rc_mir, 0, "mir-o1 interp failed:\n{err_mir}");
    assert_eq!(out_ast, out_mir, "stdout mismatch ast vs mir-o1");
    assert_eq!(err_ast, err_mir, "CAIMAN_OPS mismatch ast vs mir-o1");

    let c_ast = dir.join("direct_mut_ast.c");
    let c_mir = dir.join("direct_mut_mir1.c");
    let (rc_ea, _, err_ea) = run_proto(
        pkg_dir,
        &["--emit-c", cm.to_str().unwrap(), "-o", c_ast.to_str().unwrap()],
        &[],
        "emit ast direct mutators",
    );
    assert_eq!(rc_ea, 0, "emit ast C failed:\n{err_ea}");
    let (rc_em, _, err_em) = run_proto(
        pkg_dir,
        &["--emit-c", "--from-mir", cm.to_str().unwrap(), "-o", c_mir.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_PROOF_CHECK", "1")],
        "emit mir1 direct mutators",
    );
    assert_eq!(rc_em, 0, "emit mir1 C failed:\n{err_em}");

    let mir_c_text = fs::read_to_string(&c_mir).expect("read mir1 C");
    assert!(
        mir_c_text.contains("__cm_outline_"),
        "expected direct mutator loops inside Suspend main to be outlined"
    );

    let mut ast_triple = None;
    for (tag, c_path) in [("direct_ast", &c_ast), ("direct_mir1", &c_mir)] {
        let bin = dir.join(tag);
        let mut cc = cc_cmd();
        cc.args([
            "-O2",
            "-fsanitize=address,undefined",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Werror",
            "-o",
        ])
        .arg(&bin)
        .arg(c_path)
        .arg("-lm");
        let built = common::output_within(&mut cc, common::scaled(180), &format!("cc {tag}")).expect("cc");
        assert!(
            built.status.success(),
            "cc failed for {tag}:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let (code, stdout, stderr, _) = run_bin_with_stdin(
            &bin,
            b"",
            &[("ASAN_OPTIONS", "detect_leaks=1"), ("CAIMAN_STATS", "1")],
            tag,
        );
        let _ = fs::remove_file(&bin);
        if let Some(setup_err) = common::sanitizer_setup_error(&stderr) {
            panic!("{tag}: {setup_err}");
        }
        assert_eq!(code, 0, "{tag} exited {code}:\n{stderr}");
        assert!(
            !stderr.contains("AddressSanitizer")
                && !stderr.contains("LeakSanitizer")
                && !stderr.contains("UndefinedBehaviorSanitizer")
                && !stderr.contains("rt_unsound"),
            "{tag}: sanitizer or rt_unsound report:\n{stderr}"
        );
        assert_eq!(stdout, out_ast, "{tag} stdout mismatch");
        let stats_line = stderr
            .lines()
            .find(|l| l.starts_with("stats:"))
            .unwrap_or_else(|| panic!("{tag}: missing stats line:\n{stderr}"));
        let field = |k: &str| -> usize {
            stats_line
                .split_whitespace()
                .find_map(|w| w.strip_prefix(&format!("{k}=")))
                .unwrap()
                .parse()
                .unwrap()
        };
        let triple = (field("allocs"), field("frees"), field("live"));
        match ast_triple {
            None => ast_triple = Some(triple),
            Some(want) => assert_eq!(triple, want, "{tag} stats mismatch vs ast"),
        }
    }
}
