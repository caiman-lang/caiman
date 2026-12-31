//! Lane 382: the audit log reference application, C only (the writer and the verifier read real files).
//! B-1162: `verify-bin` refuses a log in which it verified no entry (`result REFUSED empty_log`, exit 2) unless
//! `--allow-empty` is given. B-1110: the writer takes a fourth argument, the number of concurrent callers; each caller
//! has its own reply channel, and the log proves that every caller got its own seq (`in_doubt=0`, intents = outcomes).
//! The binaries are built once through `examples/apps/audit_log/build.sh` into `scratch/audit_382_test/`; the log
//! directories are plain files written here or by `writer-bin`. The 100,000-step rule of DECISIONS 117.54 does not apply
//! to this driver (no `.cm` test runs long).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// The commit the lane started from: `git show BASE:...` gives the single-caller writer to compare bytes with.
const BASE: &str = "1a4c2263";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap()
}

fn work() -> PathBuf {
    root().join("scratch").join("audit_382_test")
}

struct Built {
    writer: PathBuf,
    verify: PathBuf,
    base_writer: PathBuf,
}

fn cflags() -> Vec<String> {
    let o = Command::new("bash")
        .arg("-c")
        .arg(". tools/cflags.sh; printf '%s' \"$CAIMAN_CFLAGS\"")
        .current_dir(root())
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).split_whitespace().map(|s| s.to_string()).collect()
}

/// Builds the lane's writer and verifier through build.sh, and the writer of the base commit from `git show`.
fn built() -> &'static Built {
    static B: OnceLock<Built> = OnceLock::new();
    B.get_or_init(|| {
        let out = work().join("bin");
        fs::create_dir_all(&out).unwrap();
        let o = Command::new("bash")
            .arg(root().join("examples/apps/audit_log/build.sh"))
            .env("PROTO", BIN)
            .env("AUDIT_OUT", &out)
            .output()
            .unwrap();
        assert!(o.status.success(), "build.sh failed: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let src = work().join("basesrc");
        fs::create_dir_all(&src).unwrap();
        for f in ["main.cm", "audit_files.cm"] {
            let g = Command::new("git").args(["show", &format!("{}:examples/apps/audit_log/{}", BASE, f)]).current_dir(root()).output().unwrap();
            assert!(g.status.success(), "git show {}:{} failed: {}", BASE, f, String::from_utf8_lossy(&g.stderr));
            fs::write(src.join(f), &g.stdout).unwrap();
        }
        let c = out.join("base-writer.c");
        let e = Command::new(BIN).arg("--emit-c").arg(src.join("main.cm")).arg("-o").arg(&c).current_dir(root()).output().unwrap();
        assert!(e.status.success(), "emit-c of the base writer failed: {}{}", String::from_utf8_lossy(&e.stdout), String::from_utf8_lossy(&e.stderr));
        let bw = out.join("base-writer-bin");
        let cc = Command::new("cc").args(cflags()).arg("-Wall").arg("-o").arg(&bw).arg(&c).output().unwrap();
        assert!(cc.status.success(), "cc of the base writer failed: {}", String::from_utf8_lossy(&cc.stderr));
        Built { writer: out.join("writer-bin"), verify: out.join("verify-bin"), base_writer: bw }
    })
}

struct Run {
    code: i32,
    out: String,
}

/// Runs a program with a limit of 60 s (a hung writer is a failure, not a stuck test).
fn run(bin: &Path, args: &[&str]) -> Run {
    let o = Command::new("timeout").arg("-k").arg("5").arg("60").arg(bin).args(args).output().unwrap();
    Run { code: o.status.code().unwrap_or(-1), out: format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)) }
}

fn fresh(name: &str) -> PathBuf {
    let d = work().join("d").join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn result_line(r: &Run) -> String {
    r.out.lines().filter(|l| l.starts_with("result ")).last().unwrap_or("no result line").to_string()
}

fn field(r: &Run, name: &str) -> i64 {
    let line = r.out.lines().find(|l| l.starts_with("log ")).unwrap_or_else(|| panic!("no log line in: {}", r.out));
    for w in line.split_whitespace() {
        if let Some(v) = w.strip_prefix(&format!("{}=", name)) {
            return v.parse().unwrap();
        }
    }
    panic!("no field {} in {}", name, line)
}

fn verify(dir: &Path, extra: &[&str]) -> Run {
    let mut a = vec![s(dir), "--allow-placeholder"];
    a.extend_from_slice(extra);
    run(&built().verify, &a)
}

/// The three real empty shapes of B-1162 inside an existing readable directory (missing/unreadable/non-dir are refused
/// even with `--allow-empty` per B-1509).
fn empty_shapes(tag: &str) -> Vec<(&'static str, PathBuf)> {
    let empty = fresh(&format!("{}_empty", tag));
    let zero = fresh(&format!("{}_zero", tag));
    fs::write(zero.join("audit-000001.log"), b"").unwrap();
    let hdr = fresh(&format!("{}_hdr", tag));
    let w = run(&built().writer, &[s(&hdr), "0"]);
    assert_eq!(w.code, 0, "writer-bin DIR 0 failed: {}", w.out);
    assert_eq!(fs::metadata(hdr.join("audit-000001.log")).unwrap().len(), 101, "a header-only segment is 101 bytes (algorithm 2, lane 383; 53 for the placeholder)");
    vec![("empty", empty), ("zero_byte", zero), ("header_only", hdr)]
}

#[test]
fn verify_empty_log_is_refused() {
    for (name, dir) in empty_shapes("refuse") {
        let r = verify(&dir, &[]);
        assert_eq!(r.code, 2, "{}: exit status\n{}", name, r.out);
        assert!(result_line(&r).starts_with("result REFUSED empty_log"), "{}: {}", name, r.out);
        assert!(!r.out.contains("the directory is missing"), "{}: {}", name, r.out);
        assert_eq!(field(&r, "entries"), 0, "{}", name);
        assert!(!r.out.contains("result OK"), "{}: {}", name, r.out);
    }
}

#[test]
fn verify_allow_empty_accepts_an_empty_log() {
    for (name, dir) in empty_shapes("allow") {
        let r = verify(&dir, &["--allow-empty"]);
        assert_eq!(r.code, 0, "{}: exit status\n{}", name, r.out);
        assert_eq!(result_line(&r), "result OK", "{}", name);
        assert_eq!(field(&r, "entries"), 0, "{}", name);
    }
}

#[test]
fn verify_checkpoint_on_an_empty_log_is_bad_with_or_without_allow_empty() {
    for (name, dir) in empty_shapes("ck") {
        for extra in [vec!["--checkpoint", "5", "1"], vec!["--allow-empty", "--checkpoint", "5", "1"]] {
            let r = verify(&dir, &extra);
            assert_eq!(r.code, 1, "{} {:?}: exit status\n{}", name, extra, r.out);
            assert!(result_line(&r).starts_with("result BAD truncated_against_checkpoint"), "{} {:?}: {}", name, extra, r.out);
        }
    }
}

#[test]
fn verify_log_with_entries_is_ok_without_allow_empty() {
    let dir = fresh("entries");
    let w = run(&built().writer, &[s(&dir), "100"]);
    assert_eq!(w.code, 0, "{}", w.out);
    let r = verify(&dir, &["--effects", s(&dir.join("effects.bin"))]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(result_line(&r), "result OK");
    assert!(field(&r, "entries") > 100, "{}", r.out);
    assert_eq!(field(&r, "in_doubt"), 0);
    // a crash state: the next segment file exists but holds no complete header (here: zero bytes)
    let n = fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("audit-")).count();
    fs::write(dir.join(format!("audit-{:06}.log", n + 1)), b"").unwrap();
    let r2 = verify(&dir, &[]);
    assert_eq!(r2.code, 0, "headerless last file: {}", r2.out);
    assert_eq!(result_line(&r2), "result OK");
    assert_eq!(field(&r2, "entries"), field(&r, "entries"));
    assert_eq!(field(&r2, "files"), n as i64 + 1);
}

#[test]
fn verify_a_regular_file_instead_of_a_directory_does_not_say_ok() {
    let d = fresh("notadir");
    let f = d.join("afile");
    fs::write(&f, b"x").unwrap();
    for extra in [&[][..], &["--allow-empty"][..]] {
        let r = verify(&f, extra);
        assert_eq!(r.code, 2, "{:?}: {}", extra, r.out);
        assert!(result_line(&r).starts_with("result REFUSED not_a_directory"), "{:?}: {}", extra, r.out);
        assert!(!r.out.contains("empty_log"), "{:?}: {}", extra, r.out);
        assert!(!r.out.contains("result OK"), "{:?}: {}", extra, r.out);
    }
}

#[test]
fn verify_missing_and_unreadable_dir_are_refused_even_with_allow_empty() {
    use std::os::unix::fs::PermissionsExt;

    struct PermsRestore(Vec<(PathBuf, u32)>);
    impl Drop for PermsRestore {
        fn drop(&mut self) {
            for (p, mode) in &self.0 {
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(*mode));
            }
        }
    }

    let missing = work().join("d").join("b1509_missing_dir");
    let _ = fs::remove_dir_all(&missing);
    for extra in [&[][..], &["--allow-empty"][..]] {
        let r = verify(&missing, extra);
        assert_eq!(r.code, 2, "missing {:?}: {}", extra, r.out);
        assert!(result_line(&r).starts_with("result REFUSED missing_dir"), "missing {:?}: {}", extra, r.out);
        assert!(!r.out.contains("empty_log"), "missing {:?}: {}", extra, r.out);
        assert!(!r.out.contains("result OK"), "missing {:?}: {}", extra, r.out);
    }

    let is_root = Command::new("id").arg("-u").output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0").unwrap_or(false);
    if !is_root {
        let mut restore = PermsRestore(Vec::new());
        for (name, mode) in [("unreadable_000", 0o000u32), ("unreadable_111", 0o111u32)] {
            let d = fresh(name);
            fs::set_permissions(&d, fs::Permissions::from_mode(mode)).unwrap();
            restore.0.push((d.clone(), 0o700));
            for extra in [&[][..], &["--allow-empty"][..]] {
                let r = verify(&d, extra);
                assert_eq!(r.code, 2, "{} {:?}: {}", name, extra, r.out);
                assert!(result_line(&r).starts_with("result REFUSED unreadable_dir"), "{} {:?}: {}", name, extra, r.out);
                assert!(!r.out.contains("empty_log"), "{} {:?}: {}", name, extra, r.out);
                assert!(!r.out.contains("result OK"), "{} {:?}: {}", name, extra, r.out);
            }
        }
    }
}

// ---------- B-1110: one reply channel per caller ----------

fn dir_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

#[test]
fn callers_one_caller_matches_the_base_writer_byte_for_byte() {
    let b = built();
    for (tag, args) in [("a", vec!["50"]), ("b", vec!["80", "600"]), ("c", vec!["20", "8192", "1"])] {
        let d_new = fresh(&format!("one_new_{}", tag));
        let d_base = fresh(&format!("one_base_{}", tag));
        // lane 383: the writer defaults to SHA-256 now; the fifth argument (test only) forces the placeholder the base writes
        let a_new = vec![s(&d_new), args[0], args.get(1).copied().unwrap_or("8192"), args.get(2).copied().unwrap_or("1"), "1"];
        let mut a_base = vec![s(&d_base)];
        a_base.extend(args.iter().take(2).copied());
        let rn = run(&b.writer, &a_new);
        let rb = run(&b.base_writer, &a_base);
        assert_eq!((rn.code, rb.code), (0, 0), "{} {}", rn.out, rb.out);
        // the output names the directory in no line; compare it whole
        assert_eq!(rn.out, rb.out, "writer output differs for {:?}", args);
        assert_eq!(dir_files(&d_new), dir_files(&d_base), "file names differ for {:?}", args);
        for f in dir_files(&d_new) {
            assert_eq!(fs::read(d_new.join(&f)).unwrap(), fs::read(d_base.join(&f)).unwrap(), "{} differs for {:?}", f, args);
        }
    }
}

/// k in first..first+total has a plain Read entry when k % 7 == 3; the others are Intent + Outcome.
fn intents_for(first: i64, total: i64) -> i64 {
    (first..first + total).filter(|k| k % 7 != 3).count() as i64
}

#[test]
fn callers_each_gets_its_own_seq() {
    let b = built();
    for callers in [2i64, 4, 8] {
        for roll in ["8192", "500"] {
            let d = fresh(&format!("many_{}_{}", callers, roll));
            let ops = 50;
            let w = run(&b.writer, &[s(&d), &ops.to_string(), roll, &callers.to_string()]);
            assert_eq!(w.code, 0, "{} callers roll {}: {}", callers, roll, w.out);
            let done = w.out.lines().filter(|l| l.starts_with("done ")).count() as i64;
            assert_eq!(done, callers, "one done line per caller: {}", w.out);
            let r = verify(&d, &["--effects", s(&d.join("effects.bin"))]);
            assert_eq!(r.code, 0, "{} callers roll {}: {}", callers, roll, r.out);
            assert_eq!(result_line(&r), "result OK");
            assert_eq!(field(&r, "in_doubt"), 0, "{} callers roll {}: a crossed reply leaves an Intent in doubt\n{}", callers, roll, r.out);
            let want = intents_for(1, callers * ops);
            assert_eq!(field(&r, "intents"), want, "{} callers roll {}", callers, roll);
            assert_eq!(field(&r, "outcomes"), want, "{} callers roll {}", callers, roll);
            assert_eq!(field(&r, "entries"), callers * ops + want, "{} callers roll {}", callers, roll);
            if roll == "500" {
                assert!(field(&r, "segments") > 1, "a roll of 500 bytes makes several segments");
            }
        }
    }
}

#[test]
fn callers_resume_on_an_existing_log_with_several_callers() {
    let b = built();
    let d = fresh("resume");
    let w1 = run(&b.writer, &[s(&d), "30", "600"]);
    assert_eq!(w1.code, 0, "{}", w1.out);
    let w2 = run(&b.writer, &[s(&d), "40", "600", "4"]);
    assert_eq!(w2.code, 0, "{}", w2.out);
    let r = verify(&d, &["--effects", s(&d.join("effects.bin"))]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(field(&r, "in_doubt"), 0, "{}", r.out);
    assert_eq!(field(&r, "intents"), field(&r, "outcomes"));
    // the second run's k values start at next_seq, one more than the entries of the first run
    let i1 = intents_for(1, 30);
    let first2 = 1 + 30 + i1;
    assert_eq!(field(&r, "entries"), 30 + i1 + 160 + intents_for(first2, 160));
}

#[test]
fn callers_reply_channel_capacity_pins_drain_vs_three_request_pipelining_deadlock() {
    // B-1505: main.cm uses `channel(2, Block)` per caller and drains `recv(rep)` on every `ask`.
    // Verify main.cm enforces that rule and pin the runtime capacity-2 single-writer deadlock behavior.
    let main_src = fs::read_to_string(root().join("examples/apps/audit_log/sha/main.cm")).unwrap();
    assert!(main_src.contains("let rep = channel(2, Block);"), "expected capacity-2 Block reply channel in sha/main.cm");
    assert!(main_src.contains("discard send(reg, rep.clone());\n    discard send(req, d);\n    mx_unlock(mx);\n    recv(rep)"), "expected synchronous recv(rep) drain in ask()");

    let src = work().join("b1505_capacity_probe.cm");
    fs::write(&src, r#"
fn writer_loop(req: Channel[Int], reg: Channel[Channel[Int]], done: Channel[Int]) with Suspend {
    var seq = 1;
    var running = true;
    while running {
        let rep = recv(reg);
        let m = recv(req);
        if m == 0 {
            running = false;
        } else {
            discard send(rep, seq);
            seq = seq + 1;
        }
    }
    discard send(done, 0);
}

pub fn main() with Suspend, Spawn {
    let req = channel(16, Block);
    let reg: Channel[Channel[Int]] = channel(16, Block);
    let done = channel(1, Block);
    spawn writer_loop(req.clone(), reg.clone(), done.clone());
    let rep = channel(2, Block);
    if arg(0) == "pipeline3" {
        // Sending 3 requests without draining replies fills rep (cap 2) and blocks writer_loop on the 3rd reply;
        // waiting on done then deadlocks because writer_loop is blocked on rep.
        discard send(reg, rep.clone());
        discard send(req, 1);
        discard send(reg, rep.clone());
        discard send(req, 2);
        discard send(reg, rep.clone());
        discard send(req, 3);
        discard send(reg, channel(1, Block));
        discard send(req, 0);
        discard recv(done);
        print("unexpected_no_deadlock");
    } else {
        // Draining each reply before the next request completes cleanly for >= 3 requests.
        var i = 1;
        while i <= 4 {
            discard send(reg, rep.clone());
            discard send(req, i);
            discard recv(rep);
            i = i + 1;
        }
        discard send(reg, channel(1, Block));
        discard send(req, 0);
        discard recv(done);
        print("drained_ok");
    }
}
"#).unwrap();
    let out = work().join("bin");
    fs::create_dir_all(&out).unwrap();
    let c = out.join("b1505_capacity_probe.c");
    let e = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).current_dir(root()).output().unwrap();
    assert!(e.status.success(), "emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    let bin = out.join("b1505_capacity_probe-bin");
    let cc = Command::new("cc").args(cflags()).arg("-Wall").arg("-o").arg(&bin).arg(&c).output().unwrap();
    assert!(cc.status.success(), "cc failed: {}", String::from_utf8_lossy(&cc.stderr));

    let ok_run = run(&bin, &["drain"]);
    assert_eq!(ok_run.code, 0, "drained run failed: {}", ok_run.out);
    assert!(ok_run.out.contains("drained_ok"), "{}", ok_run.out);

    let dead_run = run(&bin, &["pipeline3"]);
    assert_eq!(dead_run.code, 1, "pipelining >= 3 requests must deadlock with rc=1: {}", dead_run.out);
    assert!(dead_run.out.contains("deadlock: every unfinished riverflow is blocked"), "{}", dead_run.out);
}

#[test]
fn verify_header_plus_torn_first_frame_is_refused_without_allow_empty() {
    let dir = fresh("torn_first_frame");
    let w = run(&built().writer, &[s(&dir), "1"]);
    assert_eq!(w.code, 0, "writer-bin DIR 1 failed: {}", w.out);
    let seg1 = dir.join("audit-000001.log");
    let full = fs::read(&seg1).unwrap();
    assert!(full.len() > 121, "expected header (101B) + at least one entry frame, got {}", full.len());

    // Both torn shapes after the 101-byte segment header: partial body (121B) and partial frame header (105B).
    for cut in [121usize, 105usize] {
        fs::write(&seg1, &full[..cut]).unwrap();
        let r = verify(&dir, &[]);
        assert_eq!(r.code, 2, "torn first frame cut={} (0 entries) must be refused: {}", cut, r.out);
        assert!(result_line(&r).starts_with("result REFUSED empty_log"), "cut={}: {}", cut, r.out);
        assert_eq!(field(&r, "entries"), 0, "cut={}", cut);
        assert_eq!(field(&r, "torn_tail"), 1, "cut={}", cut);

        let ok = verify(&dir, &["--allow-empty"]);
        assert_eq!(ok.code, 0, "torn first frame cut={} with --allow-empty: {}", cut, ok.out);
        assert_eq!(result_line(&ok), "result OK", "cut={}", cut);
        assert_eq!(field(&ok, "entries"), 0, "cut={}", cut);
        assert_eq!(field(&ok, "torn_tail"), 1, "cut={}", cut);
    }
}

#[test]
fn verify_permission_denied_segment_is_unusable_in_audit_382() {
    use std::os::unix::fs::PermissionsExt;

    let is_root = Command::new("id").arg("-u").output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0").unwrap_or(false);
    if is_root {
        eprintln!("SKIP (root)");
        return;
    }
    struct PermsRestore(Vec<(PathBuf, u32)>);
    impl Drop for PermsRestore {
        fn drop(&mut self) {
            for (p, mode) in &self.0 {
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(*mode));
            }
        }
    }

    let dir = fresh("seg_denied_382");
    let w = run(&built().writer, &[s(&dir), "40", "600"]);
    assert_eq!(w.code, 0, "{}", w.out);
    let mut segs: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("audit-"))
        .collect();
    segs.sort();
    assert!(segs.len() >= 2, "expected multiple segments: {}", segs.len());

    let last_seg = segs.last().unwrap().clone();
    let mut restore = PermsRestore(vec![(last_seg.clone(), 0o600)]);
    fs::set_permissions(&last_seg, fs::Permissions::from_mode(0o000)).unwrap();
    for extra in [&[][..], &["--allow-empty"][..]] {
        let r = verify(&dir, extra);
        assert_eq!(r.code, 2, "last segment denied {:?}: {}", extra, r.out);
        assert_eq!(result_line(&r), "result UNUSABLE io_error", "last segment denied {:?}: {}", extra, r.out);
        assert!(!r.out.contains("result OK"), "{}", r.out);
    }
    fs::set_permissions(&last_seg, fs::Permissions::from_mode(0o600)).unwrap();
    restore.0.clear();
}

#[test]
fn callers_non_reading_caller_deadlocks_on_third_request_against_audit_writer() {
    let probe_dir = work().join("b1510_non_reading_probe");
    let _ = fs::remove_dir_all(&probe_dir);
    fs::create_dir_all(&probe_dir).unwrap();
    for f in ["caiman.toml", "audit_sha.cm", "audit_files.cm"] {
        fs::copy(root().join("examples/apps/audit_log/sha").join(f), probe_dir.join(f)).unwrap();
    }
    let main_src = fs::read_to_string(root().join("examples/apps/audit_log/sha/main.cm")).unwrap();
    let needle = "    recv(rep)\n}";
    assert!(main_src.contains(needle), "expected recv(rep) in sha/main.cm ask()");
    // Replace ask() with a non-reading ask that posts the request without draining rep.
    let patched = main_src.replacen(
        "fn ask(req: Channel[Bytes], reg: Channel[Channel[Int]], mx: Channel[Int], rep: Channel[Int], d: Bytes): Int with Suspend {\n    mx_lock(mx);\n    discard send(reg, rep.clone());\n    discard send(req, d);\n    mx_unlock(mx);\n    recv(rep)\n}",
        "fn ask(req: Channel[Bytes], reg: Channel[Channel[Int]], mx: Channel[Int], rep: Channel[Int], d: Bytes): Int with Suspend {\n    mx_lock(mx);\n    discard send(reg, rep.clone());\n    discard send(req, d);\n    mx_unlock(mx);\n    0\n}",
        1,
    );
    assert_ne!(patched, main_src, "failed to patch ask() in probe copy of main.cm");
    let patched_main = probe_dir.join("main.cm");
    fs::write(&patched_main, patched).unwrap();

    let out = work().join("bin");
    fs::create_dir_all(&out).unwrap();
    let c = out.join("b1510_non_reading_probe.c");
    let e = Command::new(BIN).arg("--emit-c").arg(&patched_main).arg("-o").arg(&c).current_dir(root()).output().unwrap();
    assert!(e.status.success(), "emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    let bin = out.join("b1510_non_reading_probe-bin");
    let cc = Command::new("cc")
        .args(cflags())
        .arg("-Wall")
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg(root().join("std/crypto/cm_crypto.c"))
        .args(["-lcrypto", "-lm"])
        .output()
        .unwrap();
    assert!(cc.status.success(), "cc failed: {}", String::from_utf8_lossy(&cc.stderr));

    // 2 uncollected requests fit in the caller's capacity-2 Block reply channel.
    let d2 = fresh("b1510_nr_2");
    let r2 = run(&bin, &[s(&d2), "2", "8192", "1", "2", "2"]);
    assert_eq!(r2.code, 0, "2 uncollected requests should succeed: {}", r2.out);
    let v2 = verify(&d2, &[]);
    assert_eq!(v2.code, 0, "{}", v2.out);
    assert_eq!(result_line(&v2), "result OK");

    // 3 uncollected requests fill the capacity-2 reply channel and deadlock the audit task.
    let d3 = fresh("b1510_nr_3");
    let r3 = run(&bin, &[s(&d3), "3", "8192", "1", "2", "3"]);
    assert_eq!(r3.code, 1, "3 uncollected requests must deadlock with rc=1: {}", r3.out);
    assert!(r3.out.contains("deadlock: every unfinished riverflow is blocked"), "{}", r3.out);
}
