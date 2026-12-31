//! Lane 476: the audit log verifier and viewer fail closed on a segment file they cannot open (B-1504, lane 382v FINDING 1).
//! Before the lane `seg_exists` answered false on any open error, so a permission-denied LAST segment ended `result OK`
//! with one segment fewer (exit 0) and a denied first or middle segment printed `BAD bad_segment`. After the lane every
//! segment that exists but cannot be opened is `result UNUSABLE io_error`, exit 2; a missing segment keeps its meaning.
//! C only: the binaries are built once through `examples/apps/audit_log/build.sh` into `scratch/audit_476_test/bin`. The
//! tests run as the lane's user: `chmod 000` does not deny root, so as root each unreadable-case test prints `SKIP (root)`
//! and passes without checking anything (a run that shows `SKIP (root)` does not meet the lane's check C1).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// The log every case starts from: 101 operations, segments rolled at 400 bytes (63 segments, 187 entries, the last
/// segment holds one entry besides its header, so a verifier that drops it shows fewer entries).
const OPS: &str = "101";
const ROLL: &str = "400";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap()
}

fn work() -> PathBuf {
    root().join("scratch").join("audit_476_test")
}

struct Built {
    writer: PathBuf,
    verify: PathBuf,
    view: PathBuf,
    master: PathBuf,
}

fn run(bin: &Path, args: &[&str]) -> Run {
    let o = Command::new("timeout").arg("-k").arg("5").arg("120").arg(bin).args(args).output().unwrap();
    Run { code: o.status.code().unwrap_or(-1), out: format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)) }
}

struct Run {
    code: i32,
    out: String,
}

fn built() -> &'static Built {
    static B: OnceLock<Built> = OnceLock::new();
    B.get_or_init(|| {
        let out = work().join("bin");
        fs::create_dir_all(&out).unwrap();
        let o = Command::new("bash").arg(root().join("examples/apps/audit_log/build.sh")).env("PROTO", BIN).env("AUDIT_OUT", &out).output().unwrap();
        assert!(o.status.success(), "build.sh failed: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let master = work().join("master");
        let _ = fs::remove_dir_all(&master);
        fs::create_dir_all(&master).unwrap();
        let w = run(&out.join("writer-bin"), &[master.to_str().unwrap(), OPS, ROLL]);
        assert_eq!(w.code, 0, "writer-bin failed: {}", w.out);
        let b = Built { writer: out.join("writer-bin"), verify: out.join("verify-bin"), view: out.join("view-bin"), master };
        let segs = segments(&b.master);
        assert!(segs.len() >= 5, "at least 5 segments: {}", segs.len());
        let r = run(&b.verify, &[b.master.to_str().unwrap()]);
        assert_eq!(result_line(&r), "result OK", "the master log verifies: {}", r.out);
        assert!(field(&r, "entries") >= 100, "at least 100 entries: {}", r.out);
        assert!(fs::metadata(segs.last().unwrap()).unwrap().len() > 101, "the last segment holds an entry besides its header");
        b
    })
}

fn is_root() -> bool {
    let o = Command::new("id").arg("-u").output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim() == "0"
}

/// The segment files (`audit-NNNNNN.log`) of a log directory, in order.
fn segments(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| {
        let n = p.file_name().unwrap().to_string_lossy().to_string();
        n.starts_with("audit-") && n.ends_with(".log")
    }).collect();
    v.sort();
    v
}

/// A fresh copy of the master log under a case name.
fn fresh(name: &str) -> PathBuf {
    let b = built();
    let d = work().join("d").join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    for e in fs::read_dir(&b.master).unwrap() {
        let e = e.unwrap();
        fs::copy(e.path(), d.join(e.file_name())).unwrap();
    }
    d
}

/// Puts the modes back on drop, also when the test panics, so the scratch directory can be removed.
struct Restore(Vec<(PathBuf, u32)>);

impl Restore {
    fn deny(&mut self, p: &Path, denied: u32, normal: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(denied)).unwrap();
        self.0.push((p.to_path_buf(), normal));
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        for (p, m) in &self.0 {
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(*m));
        }
    }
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

fn verify(dir: &Path) -> Run {
    run(&built().verify, &[dir.to_str().unwrap()])
}

fn view(dir: &Path) -> Run {
    run(&built().view, &[dir.to_str().unwrap()])
}

/// An unreadable log: the verifier says `result UNUSABLE io_error` with exit 2 and the viewer lists nothing, says the same
/// (its first pass is the verifier's) and exits 2. Neither prints `result OK` nor an entry line.
fn assert_unusable(dir: &Path, what: &str) {
    let v = verify(dir);
    assert_eq!(v.code, 2, "{}: verify-bin exit code: {}", what, v.out);
    assert_eq!(result_line(&v), "result UNUSABLE io_error", "{}: verify-bin: {}", what, v.out);
    let w = view(dir);
    assert_eq!(w.code, 2, "{}: view-bin exit code: {}", what, w.out);
    assert!(w.out.contains("result UNUSABLE io_error") || w.out.contains("cannot read"), "{}: view-bin says the cause: {}", what, w.out);
    assert!(!w.out.contains("result OK"), "{}: view-bin must not say OK: {}", what, w.out);
    assert!(!w.out.lines().any(|l| l.starts_with("seq=")), "{}: view-bin must list no entry: {}", what, w.out);
}

// ---------- the four unreadable cases ----------

#[test]
fn last_segment_denied_is_unusable() {
    if is_root() {
        eprintln!("SKIP (root)");
        return;
    }
    let d = fresh("last_denied");
    let mut g = Restore(Vec::new());
    g.deny(segments(&d).last().unwrap(), 0o000, 0o600);
    assert_unusable(&d, "last segment denied");
}

#[test]
fn middle_segment_denied_is_unusable() {
    if is_root() {
        eprintln!("SKIP (root)");
        return;
    }
    let d = fresh("middle_denied");
    let mut g = Restore(Vec::new());
    let segs = segments(&d);
    g.deny(&segs[segs.len() / 2], 0o000, 0o600);
    assert_unusable(&d, "middle segment denied");
}

#[test]
fn first_segment_denied_is_unusable() {
    if is_root() {
        eprintln!("SKIP (root)");
        return;
    }
    let d = fresh("first_denied");
    let mut g = Restore(Vec::new());
    g.deny(&segments(&d)[0], 0o000, 0o600);
    assert_unusable(&d, "first segment denied");
}

#[test]
fn directory_without_execute_bit_is_unusable() {
    if is_root() {
        eprintln!("SKIP (root)");
        return;
    }
    let d = fresh("dir_noexec");
    let mut g = Restore(Vec::new());
    g.deny(&d, 0o600, 0o700);
    assert_unusable(&d, "directory without the execute bit");
}

/// A denied file within 8 names after the end of the log is not a silent end either (the look-ahead of the gap rule).
#[test]
fn denied_file_in_the_look_ahead_is_unusable() {
    if is_root() {
        eprintln!("SKIP (root)");
        return;
    }
    let d = fresh("lookahead_denied");
    let mut g = Restore(Vec::new());
    let segs = segments(&d);
    let n = segs.len();
    let beyond = d.join(format!("audit-{:06}.log", n + 3));
    fs::write(&beyond, b"x").unwrap();
    g.deny(&beyond, 0o000, 0o600);
    let v = verify(&d);
    assert_eq!(v.code, 2, "verify-bin exit code: {}", v.out);
    assert_eq!(result_line(&v), "result UNUSABLE io_error", "verify-bin: {}", v.out);
}

// ---------- the controls ----------

#[test]
fn intact_log_is_ok_with_all_entries() {
    let d = fresh("intact");
    let n = segments(&d).len() as i64;
    let v = verify(&d);
    assert_eq!(v.code, 0, "{}", v.out);
    assert_eq!(result_line(&v), "result OK");
    assert_eq!((field(&v, "segments"), field(&v, "files"), field(&v, "entries")), (n, n, 187), "{}", v.out);
    let w = view(&d);
    assert_eq!(w.code, 0, "{}", w.out);
    assert_eq!(result_line(&w), "result OK viewed=187", "{}", w.out);
}

/// A missing last segment is a shorter, valid log: the end of the log keeps its meaning.
#[test]
fn missing_last_segment_is_a_shorter_valid_log() {
    let d = fresh("last_missing");
    let n = segments(&d).len() as i64;
    fs::remove_file(segments(&d).last().unwrap()).unwrap();
    let v = verify(&d);
    assert_eq!(v.code, 0, "{}", v.out);
    assert_eq!(result_line(&v), "result OK");
    assert_eq!((field(&v, "segments"), field(&v, "entries")), (n - 1, 186), "{}", v.out);
}

/// One missing middle segment is a gap: the segment found after it is `bad_segment` (the gap rule is unchanged).
#[test]
fn one_missing_middle_segment_is_a_gap() {
    let d = fresh("gap");
    let segs = segments(&d);
    fs::remove_file(&segs[segs.len() / 2]).unwrap();
    let v = verify(&d);
    assert_eq!(v.code, 1, "{}", v.out);
    assert!(result_line(&v).starts_with("result BAD bad_segment"), "{}", v.out);
}

#[test]
fn writer_resume_on_denied_last_segment_names_io_cause() {
    if is_root() {
        eprintln!("SKIP (root)");
        return;
    }
    let d = fresh("writer_last_denied");
    let mut g = Restore(Vec::new());
    g.deny(segments(&d).last().unwrap(), 0o000, 0o600);
    let r = run(&built().writer, &[d.to_str().unwrap(), "5", ROLL]);
    assert_eq!(r.code, 3, "writer-bin exit code: {}", r.out);
    assert!(r.out.contains("io_error"), "expected io_error in writer refusal: {}", r.out);
    assert!(r.out.contains("permission denied"), "expected permission denied cause in writer refusal: {}", r.out);
    assert!(!r.out.contains("unknown_error"), "must not report unknown_error: {}", r.out);
    assert!(!r.out.contains("damaged"), "must not mislabel I/O failure as damaged: {}", r.out);
}
