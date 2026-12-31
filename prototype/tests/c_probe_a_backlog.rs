//! Probes for A2.3.5 compiler-audit backlog items (`B-1352`, `B-1751`, `B-2100`).
//! Each probe checks output parity across all three engines (interpreter, `--run-mir`, and `--emit-c` via C),
//! ASan/UBSan/LSan cleanliness at `-O0` and `-O2` with `-DRT_FRAME_POISON`, and flat `live` heap blocks across `n=200`/`400`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = [
    "ERROR: AddressSanitizer",
    "ERROR: LeakSanitizer",
    "runtime error:",
    "SUMMARY: UndefinedBehaviorSanitizer",
];

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join("caiman_c_probe_a_backlog")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create probe scratch dir");
    dir
}

fn live_blocks(stats_stderr: &str) -> usize {
    let line = stats_stderr
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("missing stats line in:\n{stats_stderr}"));
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("live="))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("missing live= in stats line: {line}"))
}

fn run_engine_raw(flag: Option<&str>, src: &Path) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(BIN);
    if let Some(f) = flag {
        cmd.arg(f);
    }
    cmd.arg(src);
    let out = cmd.output().expect("run caiman-proto");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run_engine(flag: Option<&str>, src: &Path) -> String {
    let mut cmd = Command::new(BIN);
    if let Some(f) = flag {
        cmd.arg(f);
    }
    cmd.arg(src);
    let out = cmd.output().expect("run caiman-proto");
    assert!(
        out.status.success(),
        "caiman-proto ({:?}) failed for {}:\n{}",
        flag,
        src.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn run_c_release(dir: &Path, tag: &str, src: &Path) -> (String, usize) {
    let c = dir.join(format!("{tag}.c"));
    let bin = dir.join(format!("{tag}_rel"));
    let emit = Command::new(BIN)
        .arg("--emit-c")
        .arg(src)
        .arg("-o")
        .arg(&c)
        .output()
        .expect("run --emit-c");
    assert!(
        emit.status.success(),
        "--emit-c failed:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let cc = Command::new("gcc")
        .args(["-O2", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("compile C release");
    assert!(
        cc.status.success(),
        "gcc -O2 -Wall -Werror failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let run = Command::new(&bin)
        .env("CAIMAN_STATS", "1")
        .output()
        .expect("run compiled C binary");
    assert!(
        run.status.success(),
        "C binary exited non-zero:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    let live = live_blocks(&String::from_utf8_lossy(&run.stderr));
    (stdout, live)
}

fn check_sanitized(dir: &Path, tag: &str, c: &Path, opt: &str, expected_stdout: &str) {
    let bin = dir.join(format!("{tag}_san_{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([
            opt,
            "-g",
            "-DRT_FRAME_POISON",
            "-Wall",
            "-Werror",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-o",
        ])
        .arg(&bin)
        .arg(c)
        .arg("-lm")
        .output()
        .expect("compile sanitized C binary");
    assert!(
        cc.status.success(),
        "gcc {opt} sanitizer build failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let run = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run sanitized C binary");
    let stderr = String::from_utf8_lossy(&run.stderr).to_string();
    let hits: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(
        hits.is_empty() && run.status.success(),
        "{tag} {opt} sanitizer/exit failure (status={:?}, hits={hits:?}):\n{}",
        run.status.code(),
        &stderr[..stderr.len().min(2000)]
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        expected_stdout,
        "{tag} {opt} stdout mismatch vs interpreter"
    );
}

fn probe_all_engines_and_stats(name: &str, src_template: &str, expected_at_200: &str) {
    assert!(
        src_template.contains(COUNT_LINE),
        "{name} template must contain `{COUNT_LINE}`"
    );
    let dir = scratch(name);
    let mut lives = Vec::new();
    for &n in &[200usize, 400usize] {
        let prog = dir.join(format!("{name}_{n}.cm"));
        fs::write(&prog, src_template.replace(COUNT_LINE, &format!("let n = {n};")))
            .expect("write probe program");
        let out_interp = run_engine(None, &prog);
        let out_mir = run_engine(Some("--run-mir"), &prog);
        let (out_c, live) = run_c_release(&dir, &format!("{name}_{n}"), &prog);
        if n == 200 {
            assert_eq!(out_interp.trim(), expected_at_200.trim(), "{name} interp n=200 output");
        }
        assert_eq!(out_mir, out_interp, "{name} --run-mir parity at n={n}");
        assert_eq!(out_c, out_interp, "{name} --run-c parity at n={n}");
        let c_file = dir.join(format!("{name}_{n}.c"));
        for opt in ["-O0", "-O2"] {
            check_sanitized(&dir, &format!("{name}_{n}"), &c_file, opt, &out_interp);
        }
        lives.push(live);
    }
    assert_eq!(
        lives[0], lives[1],
        "{name}: live blocks grew between n=200 ({}) and n=400 ({})",
        lives[0], lives[1]
    );
}

#[test]
fn b1352_dyn_and_generic_borrow_args_over_node_fields() {
    let src = r#"unique type Chunk { buf: Bytes, more: Result[ConvertError, Bytes], next: Option[Chunk] }
sealed trait Reader {
    fn read_res(borrow self, r: borrow Result[ConvertError, Bytes]): Int;
    fn read_bytes(borrow self, b: borrow Bytes): Int;
}
unique type UReader { tag: Bytes, base: Int }
struct SReader { base: Int }
impl Reader for UReader {
    fn read_res(borrow self, r: borrow Result[ConvertError, Bytes]): Int { self.base + bytes_len(self.tag) }
    fn read_bytes(borrow self, b: borrow Bytes): Int { self.base + bytes_len(self.tag) + bytes_len(b) }
}
impl Reader for SReader {
    fn read_res(borrow self, r: borrow Result[ConvertError, Bytes]): Int { self.base + 7 }
    fn read_bytes(borrow self, b: borrow Bytes): Int { self.base + bytes_len(b) }
}
fn mkc(k: Int): Chunk { Chunk { buf: bytes_new(k), more: Ok(bytes_new(k + 1)), next: None } }
fn take_res(r: Result[ConvertError, Bytes]): Int { match r { Ok(b) => bytes_len(b), Err(_) => 0 } }
fn gen_res[T](t: T, r: borrow Result[ConvertError, Bytes]): Int { 11 }
fn gen_bytes[T](t: T, b: borrow Bytes): Int { bytes_len(b) + 13 }

pub fn main() {
    let n = 200;
    var acc = 0;
    var i = 0;
    while i < n {
        let du: unique dyn Reader = UReader { tag: bytes_new(2), base: 10 };
        let ds: dyn Reader = SReader { base: 20 };
        let c1 = mkc(3);
        let c2 = mkc(4);
        let flag = i % 2 == 0;
        let a1 = du.read_res({ c1.more });
        let a2 = ds.read_res(if flag { c1.more } else { Err(ConvertError::Short) });
        let a3 = du.read_res(match i % 2 { 0 => c2.more, _ => Err(ConvertError::Short) });
        let a4 = ds.read_res({ let local = mkc(2); local.more });
        let a5 = ds.read_bytes({ c1.buf });
        let a6 = du.read_bytes(if flag { c1.buf } else { c2.buf });
        let a7 = ds.read_bytes(match i % 2 { 0 => c2.buf, _ => c1.buf });
        let a8 = gen_res(1, { c1.more });
        let a9 = gen_res("k", if flag { c1.more } else { Err(ConvertError::Short) });
        let a10 = gen_res(true, match i % 2 { 0 => c2.more, _ => Err(ConvertError::Short) });
        let a11 = gen_res(2, { let local = mkc(2); local.more });
        let a12 = gen_bytes(1, { c1.buf });
        let a13 = gen_bytes("b", if flag { c1.buf } else { c2.buf });
        let a14 = gen_bytes(false, match i % 2 { 0 => c2.buf, _ => c1.buf });
        acc = acc + a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9 + a10 + a11 + a12 + a13 + a14 + take_res(c1.more) + take_res(c2.more);
        i = i + 1;
    }
    print(acc);
}
"#;
    probe_all_engines_and_stats("b1352", src, "48400");
}

#[test]
fn b1751_closed_resource_borrow_source() {
    let ok_src = r#"enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn view_doc(d: borrow Doc): borrow[d] Doc { d }
fn doc_fd(d: borrow Doc): Int { d.fd }
pub fn main() {
    let n = 200;
    var i = 0;
    var acc = 0;
    while i < n {
        let d = Doc { fd: 10 };
        let b = view_doc(d);
        let y = match i % 2 { 0 => b, _ => view_doc(d) };
        acc = acc + doc_fd(y);
        discard d.close();
        i = i + 1;
    }
    print(acc);
}
"#;
    probe_all_engines_and_stats("b1751_res_ok", ok_src, "2000");

    let dir = scratch("b1751_res_refusals");
    let after_close = r#"enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn view_doc(d: borrow Doc): borrow[d] Doc { d }
fn doc_fd(d: borrow Doc): Int { d.fd }
pub fn main() {
    let d = Doc { fd: 10 };
    let y = match true { true => view_doc(d), false => view_doc(d) };
    discard d.close();
    print(doc_fd(y));
}
"#;
    let p_after = dir.join("after_close.cm");
    fs::write(&p_after, after_close).expect("write after_close.cm");
    for flag in [None, Some("--run-mir"), Some("--emit-c")] {
        let (code, _, stderr) = run_engine_raw(flag, &p_after);
        assert_eq!(code, Some(1), "expected E0118 refusal for {flag:?}");
        assert!(stderr.contains("E0118"), "expected E0118 for {flag:?}, got:\n{stderr}");
    }

    let closed_before = r#"enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn view_doc(d: borrow Doc): borrow[d] Doc { d }
fn doc_fd(d: borrow Doc): Int { d.fd }
pub fn main() {
    let d = Doc { fd: 10 };
    discard d.close();
    let y = match true { true => view_doc(d), false => view_doc(d) };
    print(doc_fd(y));
}
"#;
    let p_before = dir.join("closed_before.cm");
    fs::write(&p_before, closed_before).expect("write closed_before.cm");
    for flag in [None, Some("--run-mir"), Some("--emit-c")] {
        let (code, _, stderr) = run_engine_raw(flag, &p_before);
        assert_eq!(code, Some(1), "expected E0107 refusal for {flag:?}");
        assert!(stderr.contains("E0107"), "expected E0107 for {flag:?}, got:\n{stderr}");
    }
}

#[test]
fn b1751_channel_end_borrow_source() {
    let ok_src = r#"fn view_tx(t: borrow Sender[Int]): borrow[t] Sender[Int] { t }
fn view_rx(r: borrow Receiver[Int]): borrow[r] Receiver[Int] { r }
fn check_tx(t: borrow Sender[Int]): Int { 1 }
fn check_rx(r: borrow Receiver[Int]): Int { 2 }
pub fn main() with Suspend {
    let n = 200;
    let (tx, rx) = channel(1, Block);
    var i = 0;
    var acc = 0;
    while i < n {
        let b1 = view_tx(tx);
        let y1 = match i % 2 { 0 => b1, _ => view_tx(tx) };
        let y2 = match i % 2 { 0 => view_rx(rx), _ => view_rx(rx) };
        acc = acc + check_tx(y1) + check_rx(y2);
        discard send(tx, i);
        acc = acc + recv(rx);
        i = i + 1;
    }
    print(acc);
}
"#;
    probe_all_engines_and_stats("b1751_chan_ok", ok_src, "20500");

    // Probe finding (B-2335, lent-or-owned gap): consuming `tx` while `y` borrows it through a `match`
    // is NOT refused with E0118 on any engine (unlike `resource type` above). Recorded across all three engines.
    let dir = scratch("b1751_chan_after_move");
    let after_move = r#"fn view_tx(t: borrow Sender[Int]): borrow[t] Sender[Int] { t }
fn eat_tx(t: Sender[Int]) { }
pub fn main() with Suspend {
    let (tx, rx) = channel(1, Block);
    let y = match true { true => view_tx(tx), false => view_tx(tx) };
    eat_tx(tx);
    discard send(y, 42);
    print(recv(rx));
}
"#;
    let p_move = dir.join("chan_after_move.cm");
    fs::write(&p_move, after_move).expect("write chan_after_move.cm");
    let out_i = run_engine(None, &p_move);
    let out_m = run_engine(Some("--run-mir"), &p_move);
    let (out_c, live_c) = run_c_release(&dir, "chan_after_move", &p_move);
    assert_eq!(out_i.trim(), "42");
    assert_eq!(out_m, out_i);
    assert_eq!(out_c, out_i);
    // B-473: LetPair channels are refcounted and freed once their holders drop (6 base blocks).
    assert_eq!(live_c, 6);
    let c_file = dir.join("chan_after_move.c");
    for opt in ["-O0", "-O2"] {
        check_sanitized(&dir, "chan_after_move", &c_file, opt, &out_i);
    }
}

#[test]
fn b1751_cell_get_yielded_through_match() {
    let ok_src = r#"fn peek(p: borrow Bytes): Int { bytes_len(p) + widen(bytes_get(p, 0)) }
unique type R2 { buf: Bytes, k: Int }
fn size(r: borrow R2): Int { peek(r.buf) + r.k }
unique type Slot3 { d: Cell[R2]@, v: Cell[Int]@ }
pub fn main() {
    let n = 200;
    var i = 0;
    var acc = 0;
    arena a {
        let s1 = Slot3.new_in(a);
        let s2 = Slot3.new_in(a);
        s1.d.set(R2 { buf: bytes_from_str("abc"), k: 1 });
        s2.d.set(R2 { buf: bytes_from_str("wxyz"), k: 2 });
        s1.v.set(5);
        s2.v.set(7);
        while i < n {
            let s_direct = size(match i % 2 { 0 => s1.d.get(), _ => s2.d.get() });
            let pv = match i % 2 { 0 => s1.v.get(), _ => s2.v.get() };
            acc = acc + s_direct + pv;
            i = i + 1;
        }
    }
    print(acc);
}
"#;
    probe_all_engines_and_stats("b1751_cell_ok", ok_src, "23800");

    let dir = scratch("b1751_cell_match_let");
    let let_unannotated_bad = r#"fn peek(p: borrow Bytes): Int { bytes_len(p) + widen(bytes_get(p, 0)) }
unique type R2 { buf: Bytes, k: Int }
fn size(r: borrow R2): Int { peek(r.buf) + r.k }
unique type Slot3 { d: Cell[R2]@ }
pub fn main() {
    arena a {
        let s1 = Slot3.new_in(a);
        let s2 = Slot3.new_in(a);
        s1.d.set(R2 { buf: bytes_from_str("abc"), k: 1 });
        s2.d.set(R2 { buf: bytes_from_str("wxyz"), k: 2 });
        let g2 = s2.d.get();
        let picked = match true { true => s1.d.get(), false => g2 };
        print(size(picked));
    }
}
"#;
    let p_two = dir.join("cell_unannotated_bad.cm");
    fs::write(&p_two, let_unannotated_bad).expect("write cell_unannotated_bad.cm");
    for flag in [None, Some("--run-mir"), Some("--emit-c")] {
        let (code, _, stderr) = run_engine_raw(flag, &p_two);
        assert_eq!(code, Some(1), "expected E0110 refusal for {flag:?}");
        assert!(stderr.contains("E0110"), "expected E0110 for {flag:?}, got:\n{stderr}");
    }

    // Probe finding (B-2336, engine divergence / B-212): same slot on both arms (`g1` vs `s1.d.get()`)
    // passes interp and C (`101`) while `--run-mir` rejects in MIR verifier (`exit 3`, B-212).
    let let_same_slot = r#"fn peek(p: borrow Bytes): Int { bytes_len(p) + widen(bytes_get(p, 0)) }
unique type R2 { buf: Bytes, k: Int }
fn size(r: borrow R2): Int { peek(r.buf) + r.k }
unique type Slot3 { d: Cell[R2]@ }
pub fn main() {
    arena a {
        let s1 = Slot3.new_in(a);
        s1.d.set(R2 { buf: bytes_from_str("abc"), k: 1 });
        let g1: borrow R2 = s1.d.get();
        let picked = match true { true => g1, false => s1.d.get() };
        print(size(picked));
    }
}
"#;
    let p_same = dir.join("cell_same_slot.cm");
    fs::write(&p_same, let_same_slot).expect("write cell_same_slot.cm");
    let out_i = run_engine(None, &p_same);
    assert_eq!(out_i.trim(), "101");
    let (mir_code, _, mir_err) = run_engine_raw(Some("--run-mir"), &p_same);
    assert_eq!(mir_code, Some(3), "expected MIR verifier exit 3, got:\n{mir_err}");
    assert!(mir_err.contains("B-212"), "expected B-212 diagnostic, got:\n{mir_err}");
    let (out_c, _) = run_c_release(&dir, "cell_same_slot", &p_same);
    assert_eq!(out_c, out_i);
}

#[test]
fn b2100_uncounted_late_option_int_cond_return_tail_try() {
    let late_src = r#"fn seti(o: var Option[Int], i: Int): Int { o = Some(i * 3); i }
fn si(a: Option[Int], k: Int): Int { match a { Some(v) => v + k, None => k } }
fn chk(k: Int): Result[IoError, Int] { if k % 4 == 3 { Err(IoError::NotFound) } else { Ok(k) } }

fn in_cond(m: Int): Int {
    let owned_guard = bytes_new(4);
    var o = None;
    var acc = bytes_len(owned_guard);
    if si(o, seti(o, m)) > 5 {
        acc = acc + si(o, 1);
    } else {
        acc = acc + si(o, 2);
    }
    var j = 0;
    while j < 2 && si(o, seti(o, m + j)) >= 0 {
        acc = acc + 1;
        j = j + 1;
    }
    acc + si(o, 0)
}

fn in_return_and_tail(m: Int): Int {
    let owned_guard = bytes_new(3);
    var o = None;
    if m % 3 == 0 {
        return si(o, seti(o, m)) + bytes_len(owned_guard);
    }
    let _x = si(o, 1);
    si(o, seti(o, m + 1)) + bytes_len(owned_guard)
}

fn in_try_stmt(m: Int): Result[IoError, Int] {
    let owned_guard = bytes_new(5);
    var o = None;
    var j = 0;
    var t = bytes_len(owned_guard);
    while j < 4 {
        t = t + si(o, seti(o, chk(m + j)?));
        j = j + 1;
    }
    Ok(t)
}

pub fn main() {
    let n = 200;
    var i = 0;
    var sum = 0;
    while i < n {
        sum = sum + in_cond(i);
        sum = sum + in_return_and_tail(i);
        sum = sum + match in_try_stmt(i) { Ok(v) => v, Err(_) => 7 };
        i = i + 1;
    }
    print(sum);
}
"#;
    // Compute expected sum directly via typed twin (`var o: Option[Int] = None`) and verify full parity + stats.
    let typed_src = late_src.replace("var o = None;", "var o: Option[Int] = None;");
    let dir = scratch("b2100_typed_twin");
    let typed_prog = dir.join("typed_200.cm");
    fs::write(&typed_prog, &typed_src).expect("write typed_200.cm");
    let typed_out = run_engine(None, &typed_prog);
    assert_eq!(run_engine(Some("--run-mir"), &typed_prog), typed_out);
    let (typed_c, typed_live) = run_c_release(&dir, "typed_200", &typed_prog);
    assert_eq!(typed_c, typed_out);
    assert_eq!(typed_live, 6);

    probe_all_engines_and_stats("b2100_late", late_src, &typed_out);
}
