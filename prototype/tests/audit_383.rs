//! Lane 383: the audit log reference application with SHA-256 (algorithm id 2), the migration read of placeholder logs,
//! in-doubt reconciliation, and the viewer with its CSV export (B-1111, B-1112). C only: the writer, the verifier and the viewer
//! read real files and hash with libcrypto. `sha_*` rows are check C2, `ops_*` rows are check C3, `compat_*` rows belong to C4.
//! The binaries are built once through `examples/apps/audit_log/build.sh` into `scratch/audit_383_test/`; the independent oracle
//! for every digest is `sha256sum` (coreutils). The log directories are plain files written here or by `writer-bin`. The
//! 100,000-step rule of DECISIONS 117.54 does not apply to this driver (no `.cm` test runs long).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// The commit the lane started from: `git show BASE:...` gives the verifier of lane 382 to compare output with.
const BASE: &str = "f061afc7";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap()
}

fn work() -> PathBuf {
    root().join("scratch").join("audit_383_test")
}

struct Built {
    writer: PathBuf,
    verify: PathBuf,
    view: PathBuf,
    base_verify: PathBuf,
}

fn cflags() -> Vec<String> {
    let o = Command::new("bash").arg("-c").arg(". tools/cflags.sh; printf '%s' \"$CAIMAN_CFLAGS\"").current_dir(root()).output().unwrap();
    String::from_utf8_lossy(&o.stdout).split_whitespace().map(|s| s.to_string()).collect()
}

fn built() -> &'static Built {
    static B: OnceLock<Built> = OnceLock::new();
    B.get_or_init(|| {
        let out = work().join("bin");
        fs::create_dir_all(&out).unwrap();
        let o = Command::new("bash").arg(root().join("examples/apps/audit_log/build.sh")).env("PROTO", BIN).env("AUDIT_OUT", &out).output().unwrap();
        assert!(o.status.success(), "build.sh failed: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let src = work().join("basesrc");
        fs::create_dir_all(&src).unwrap();
        for f in ["verify.cm", "audit_files.cm"] {
            let g = Command::new("git").args(["show", &format!("{}:examples/apps/audit_log/{}", BASE, f)]).current_dir(root()).output().unwrap();
            assert!(g.status.success(), "git show {}:{} failed: {}", BASE, f, String::from_utf8_lossy(&g.stderr));
            fs::write(src.join(f), &g.stdout).unwrap();
        }
        let c = out.join("base-verify.c");
        let e = Command::new(BIN).arg("--emit-c").arg(src.join("verify.cm")).arg("-o").arg(&c).current_dir(root()).output().unwrap();
        assert!(e.status.success(), "emit-c of the base verifier failed: {}{}", String::from_utf8_lossy(&e.stdout), String::from_utf8_lossy(&e.stderr));
        let bv = out.join("base-verify-bin");
        let cc = Command::new("cc").args(cflags()).arg("-Wall").arg("-o").arg(&bv).arg(&c).output().unwrap();
        assert!(cc.status.success(), "cc of the base verifier failed: {}", String::from_utf8_lossy(&cc.stderr));
        Built { writer: out.join("writer-bin"), verify: out.join("verify-bin"), view: out.join("view-bin"), base_verify: bv }
    })
}

struct Run {
    code: i32,
    out: String,
}

/// Runs a program with a limit of 120 s (a hung program is a failure, not a stuck test).
fn run(bin: &Path, args: &[&str]) -> Run {
    let o = Command::new("timeout").arg("-k").arg("5").arg("120").arg(bin).args(args).output().unwrap();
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

/// A `name=value` field of the line that starts with `prefix` (`log ` for the verifier).
fn field_of<'a>(r: &'a Run, prefix: &str, name: &str) -> &'a str {
    let line = r.out.lines().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no {:?} line in: {}", prefix, r.out));
    for w in line.split_whitespace() {
        if let Some(v) = w.strip_prefix(&format!("{}=", name)) {
            return v;
        }
    }
    panic!("no field {} in {}", name, line)
}

fn field(r: &Run, name: &str) -> i64 {
    field_of(r, "log ", name).parse().unwrap()
}

fn verify(dir: &Path, extra: &[&str]) -> Run {
    let mut a = vec![s(dir)];
    a.extend_from_slice(extra);
    run(&built().verify, &a)
}

fn writer(dir: &Path, args: &[&str]) -> Run {
    let mut a = vec![s(dir)];
    a.extend_from_slice(args);
    let r = run(&built().writer, &a);
    assert_eq!(r.code, 0, "writer-bin {:?} failed: {}", args, r.out);
    r
}

// ---------- reading the files ----------

fn segment_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("audit-")).collect();
    v.sort();
    v
}

/// The frames of a segment file: (offset of the frame, body bytes).
fn frames(path: &Path) -> Vec<(usize, Vec<u8>)> {
    let b = fs::read(path).unwrap();
    let mut pos = 0;
    let mut v = Vec::new();
    while pos + 8 <= b.len() {
        let n = u32::from_be_bytes(b[pos..pos + 4].try_into().unwrap()) as usize;
        if pos + 8 + n > b.len() {
            break;
        }
        v.push((pos, b[pos + 8..pos + 8 + n].to_vec()));
        pos += 8 + n;
    }
    v
}

fn algo_of_header(body: &[u8]) -> u16 {
    u16::from_be_bytes([body[11], body[12]])
}

fn label_len(body: &[u8]) -> usize {
    u16::from_be_bytes([body[66], body[67]]) as usize
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

/// sha256sum of `data`, as 64 hex characters.
fn sha256sum(data: &[u8]) -> String {
    let mut c = Command::new("sha256sum").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(data).unwrap();
    let o = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&o.stdout).split_whitespace().next().unwrap().to_string()
}

/// Every entry of the log in order: (segment index, body), headers left out.
fn entries(dir: &Path) -> Vec<(usize, Vec<u8>)> {
    let mut v = Vec::new();
    for (i, f) in segment_files(dir).iter().enumerate() {
        for (k, (_, body)) in frames(f).into_iter().enumerate() {
            if k > 0 {
                v.push((i, body));
            }
        }
    }
    v
}

/// (prev, covered bytes, stored hash) of an algorithm 2 entry body.
fn entry_parts(body: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let at = 68 + label_len(body);
    (body[at..at + 32].to_vec(), body[..at].to_vec(), body[at + 32..at + 64].to_vec())
}

fn is_hex64(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

// ---------- C2: B-1111, the real hash ----------

#[test]
fn sha_default_writer_writes_algorithm_2_with_the_formula_sizes() {
    let d = fresh("sha_default");
    writer(&d, &["200", "2000"]);
    let files = segment_files(&d);
    assert!(files.len() > 5, "several segments: {}", files.len());
    for f in &files {
        let fr = frames(f);
        let (_, h) = &fr[0];
        assert_eq!(h.len(), 93, "{:?}: header body 29 + 2 * 32", f);
        assert_eq!((h[11], h[12]), (0, 2), "{:?}: bytes 11 and 12 of the header body are 0 and 2", f);
        for (_, b) in &fr[1..] {
            assert_eq!(b[0], 2, "entry kind");
            assert_eq!(b.len(), 68 + label_len(b) + 64, "entry frame length is 68 + label + 2W");
        }
    }
    let r = verify(&d, &["--effects", s(&d.join("effects.bin"))]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(result_line(&r), "result OK");
    assert!(is_hex64(field_of(&r, "log ", "last_hash")), "last_hash is 64 hex characters: {}", r.out);
    assert_eq!(field(&r, "placeholder_segments"), 0);
    // the header-only shape of a fresh directory: a header frame of 8 + 93 bytes
    let d0 = fresh("sha_default_hdr");
    writer(&d0, &["0"]);
    assert_eq!(fs::metadata(d0.join("audit-000001.log")).unwrap().len(), 101);
}

#[test]
fn sha_stored_hashes_equal_sha256sum_of_prev_and_the_covered_bytes() {
    let d = fresh("sha_oracle");
    writer(&d, &["200", "2000"]);
    let all = entries(&d);
    let first = &all.first().unwrap().1;
    let last = &all.last().unwrap().1;
    for (name, body) in [("first", first), ("last", last)] {
        let (prev, covered, stored) = entry_parts(body);
        let mut input = prev.clone();
        input.extend_from_slice(&covered);
        let oracle = sha256sum(&input);
        println!("{} entry: stored {} sha256sum {}", name, hex(&stored), oracle);
        assert_eq!(hex(&stored), oracle, "{} entry", name);
    }
    assert_eq!(entry_parts(first).0, vec![0u8; 32], "the first entry chains from 32 zero bytes");
    // the header: SHA-256 of prev_last (32) followed by the 61 bytes before its hash
    let h = &frames(&segment_files(&d)[0])[0].1;
    let mut input = h[21..53].to_vec();
    input.extend_from_slice(&h[..61]);
    assert_eq!(hex(&h[61..93]), sha256sum(&input), "first header");
    // the verifier's last_hash is the last stored hash
    let r = verify(&d, &[]);
    assert_eq!(field_of(&r, "log ", "last_hash"), hex(&entry_parts(last).2));
}

#[test]
fn sha_flipping_every_byte_of_20_entries_is_bad_at_that_seq_or_bad_frame() {
    let d = fresh("sha_flip");
    writer(&d, &["200", "2000"]);
    let files = segment_files(&d);
    let total: usize = files.iter().map(|f| frames(f).len() - 1).sum();
    let stride = total / 20;
    let mut flipped = 0usize;
    let mut checked = 0usize;
    for pick in 0..20 {
        let want_idx = pick * stride + 1; // entry number (1-based seq) chosen by a fixed stride
        // find the segment and frame of seq == want_idx
        let mut seq = 0usize;
        'seg: for f in &files {
            for (off, body) in frames(f).iter().skip(1) {
                seq += 1;
                if seq == want_idx {
                    let mut bytes = fs::read(f).unwrap();
                    let flen = 8 + body.len();
                    for at in *off..*off + flen {
                        bytes[at] ^= 1;
                        fs::write(f, &bytes).unwrap();
                        let r = verify(&d, &[]);
                        bytes[at] ^= 1;
                        checked += 1;
                        assert_eq!(r.code, 1, "seq {} byte {}: exit status\n{}", want_idx, at - off, r.out);
                        let line = result_line(&r);
                        let in_frame_header = at - off < 8;
                        if in_frame_header {
                            assert_eq!(line, format!("result BAD bad_frame first_bad_seq={}", want_idx), "seq {} frame header byte {}", want_idx, at - off);
                        } else {
                            assert!(line.starts_with("result BAD ") && line.ends_with(&format!("first_bad_seq={}", want_idx)), "seq {} byte {}: {}", want_idx, at - off, line);
                        }
                        flipped += 1;
                    }
                    fs::write(f, &bytes).unwrap();
                    break 'seg;
                }
            }
        }
    }
    assert_eq!(flipped, checked);
    assert!(checked > 20 * 100, "all frame bytes of 20 entries: {}", checked);
    assert_eq!(verify(&d, &[]).code, 0, "the log is restored");
}

#[test]
fn sha_legacy_algorithm_1_log_needs_the_flag_and_migrates_at_the_next_roll() {
    let d = fresh("sha_legacy");
    writer(&d, &["60", "1200", "1", "1"]); // the test-only fifth argument forces the placeholder
    let n1 = segment_files(&d).len();
    assert!(n1 > 3);
    for f in segment_files(&d) {
        assert_eq!(algo_of_header(&frames(&f)[0].1), 1);
    }
    let r = verify(&d, &[]);
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(result_line(&r).starts_with("result REFUSED placeholder_hash_refused"), "{}", r.out);
    let r = verify(&d, &["--allow-placeholder"]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(field(&r, "placeholder_segments"), n1 as i64);
    assert!(field_of(&r, "log ", "last_hash").parse::<i64>().is_ok(), "an algorithm 1 head is a decimal Int: {}", r.out);
    // the default writer continues: the last id-1 segment stays id 1 until the roll, then id 2 follows
    writer(&d, &["60", "1200"]);
    let algos: Vec<u16> = segment_files(&d).iter().map(|f| algo_of_header(&frames(f)[0].1)).collect();
    println!("segment algorithms after the migration: {:?}", algos);
    let ones = algos.iter().filter(|&&a| a == 1).count();
    assert_eq!(ones, n1, "no new algorithm 1 segment");
    assert!(algos[..n1].iter().all(|&a| a == 1) && algos[n1..].iter().all(|&a| a == 2) && algos.len() > n1, "{:?}", algos);
    let first_id2 = &frames(&segment_files(&d)[n1])[0].1;
    let last_id1 = entries(&d).into_iter().filter(|(i, _)| *i == n1 - 1).last().unwrap().1;
    let old_head = &last_id1[last_id1.len() - 8..];
    assert_eq!(&first_id2[21..45], &[0u8; 24], "the previous-hash field is the old head zero-extended");
    assert_eq!(&first_id2[45..53], old_head);
    let r = verify(&d, &["--allow-placeholder"]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(result_line(&r), "result OK");
    assert_eq!(field(&r, "placeholder_segments"), ones as i64);
    assert!(is_hex64(field_of(&r, "log ", "last_hash")));
    let r = verify(&d, &[]);
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(result_line(&r).starts_with("result REFUSED placeholder_hash_refused"));
}

#[test]
fn sha_a_segment_of_the_wrong_algorithm_in_a_position_is_bad_segment() {
    let old = fresh("sha_order_old");
    writer(&old, &["60", "1200", "1", "1"]);
    let new = fresh("sha_order_new");
    writer(&new, &["60", "1200"]);
    assert!(segment_files(&old).len() > 2 && segment_files(&new).len() > 2);
    // an id-2 segment copied over the id-1 segment position
    let od = fresh("sha_order_a");
    for f in segment_files(&old) {
        fs::copy(&f, od.join(f.file_name().unwrap())).unwrap();
    }
    fs::copy(segment_files(&new)[1].clone(), od.join("audit-000002.log")).unwrap();
    let r = verify(&od, &["--allow-placeholder"]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(result_line(&r).starts_with("result BAD bad_segment"), "{}", r.out);
    // an id-1 segment copied over an id-2 log's segment 2 (a downgrade), with and without the flag
    let nd = fresh("sha_order_b");
    for f in segment_files(&new) {
        fs::copy(&f, nd.join(f.file_name().unwrap())).unwrap();
    }
    fs::copy(segment_files(&old)[1].clone(), nd.join("audit-000002.log")).unwrap();
    for extra in [vec!["--allow-placeholder"], vec![]] {
        let r = verify(&nd, &extra);
        assert_eq!(r.code, 1, "{:?}: {}", extra, r.out);
        assert!(result_line(&r).starts_with("result BAD bad_segment"), "{:?}: {}", extra, r.out);
    }
}

#[test]
fn sha_checkpoint_of_each_shape() {
    let d = fresh("sha_ck");
    writer(&d, &["80", "1500"]);
    let r = verify(&d, &[]);
    assert_eq!(r.code, 0, "{}", r.out);
    let seq = field(&r, "last_seq").to_string();
    let head = field_of(&r, "log ", "last_hash").to_string();
    assert!(is_hex64(&head));
    let ok = verify(&d, &["--checkpoint", &seq, &head]);
    assert_eq!(ok.code, 0, "{}", ok.out);
    assert_eq!(result_line(&ok), "result OK");
    // one hex digit changed
    let mut bad = head.clone().into_bytes();
    bad[10] = if bad[10] == b'0' { b'1' } else { b'0' };
    let bad = String::from_utf8(bad).unwrap();
    let r2 = verify(&d, &["--checkpoint", &seq, &bad]);
    assert_eq!(r2.code, 1, "{}", r2.out);
    assert!(result_line(&r2).starts_with("result BAD checkpoint_mismatch"), "{}", r2.out);
    // a decimal Int for an algorithm 2 head, and a wrong length of hex, are usage errors
    let r3 = verify(&d, &["--checkpoint", &seq, "12345"]);
    assert_eq!(r3.code, 2, "{}", r3.out);
    assert!(!r3.out.contains("result OK"));
    let r4 = verify(&d, &["--checkpoint", &seq, &head[..63]]);
    assert_eq!(r4.code, 2, "{}", r4.out);
    // a hex head for an algorithm 1 log is the same usage error
    let od = fresh("sha_ck_old");
    writer(&od, &["30", "1500", "1", "1"]);
    let ro = verify(&od, &["--allow-placeholder"]);
    let oseq = field(&ro, "last_seq").to_string();
    let r5 = verify(&od, &["--allow-placeholder", "--checkpoint", &oseq, &head]);
    assert_eq!(r5.code, 2, "{}", r5.out);
    let r6 = verify(&od, &["--allow-placeholder", "--checkpoint", &oseq, field_of(&ro, "log ", "last_hash")]);
    assert_eq!(r6.code, 0, "an algorithm 1 head stays a decimal Int: {}", r6.out);
    // a truncated tail: not detected without a checkpoint, detected with one
    let files = segment_files(&d);
    let last = files.last().unwrap();
    let fr = frames(last);
    assert!(fr.len() > 2, "the last segment holds entries");
    let cut_at = fr.last().unwrap().0;
    let bytes = fs::read(last).unwrap();
    fs::write(last, &bytes[..cut_at]).unwrap();
    let t = verify(&d, &[]);
    assert_eq!(t.code, 0, "a truncated tail is not detected without a checkpoint: {}", t.out);
    assert_eq!(field(&t, "last_seq") + 1, field(&r, "last_seq"));
    let t2 = verify(&d, &["--checkpoint", &seq, &head]);
    assert_eq!(t2.code, 1, "{}", t2.out);
    assert!(result_line(&t2).starts_with("result BAD truncated_against_checkpoint"), "{}", t2.out);
}

// ---------- C3: B-1112, reconcile, the viewer and the export ----------

/// The seqs of the in-doubt lines of a verifier run.
fn in_doubt_seqs(r: &Run) -> Vec<i64> {
    r.out.lines().filter(|l| l.starts_with("in_doubt ")).map(|l| l.trim_start_matches("in_doubt seq=").parse().unwrap()).collect()
}

fn effects_file(path: &Path, seqs: &[i64]) {
    let mut v = Vec::new();
    for q in seqs {
        v.extend_from_slice(&(*q as u64).to_be_bytes());
    }
    fs::write(path, v).unwrap();
}

/// All files of a directory with their bytes, for a "nothing was written" comparison.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = fs::read_dir(dir).unwrap().map(|e| {
        let e = e.unwrap();
        (e.file_name().to_string_lossy().to_string(), fs::read(e.path()).unwrap())
    }).collect();
    v.sort();
    v
}

fn reconcile(dir: &Path, effects: &Path, who: &str) -> Run {
    run(&built().writer, &[s(dir), "reconcile", s(effects), who])
}

/// Rows of the CSV export, split into fields.
fn csv_rows(path: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(path).unwrap().lines().map(|l| l.split(',').map(|x| x.to_string()).collect()).collect()
}

#[test]
fn ops_reconcile_six_in_doubt_intents() {
    let d = fresh("ops_six");
    writer(&d, &["10", "100000", "1", "2", "6"]); // the last 6 operations stop after their Intent and effect record
    let r = verify(&d, &[]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(field(&r, "in_doubt"), 6, "{}", r.out);
    let seqs = in_doubt_seqs(&r);
    assert_eq!(seqs.len(), 6);
    let eff = work().join("d").join("ops_six_effects.bin");
    effects_file(&eff, &seqs[..4]); // 4 of the 6 were performed
    let before = field(&r, "entries");
    let rc = reconcile(&d, &eff, "77");
    assert_eq!(rc.code, 0, "{}", rc.out);
    let lines: Vec<&str> = rc.out.lines().filter(|l| l.starts_with("reconciled seq=")).collect();
    assert_eq!(lines.len(), 6, "{}", rc.out);
    assert_eq!(lines.iter().filter(|l| l.ends_with("outcome=done")).count(), 4, "{}", rc.out);
    assert_eq!(lines.iter().filter(|l| l.ends_with("outcome=cancelled")).count(), 2, "{}", rc.out);
    assert!(rc.out.lines().any(|l| l == "reconciled 6"), "{}", rc.out);
    let v = verify(&d, &[]);
    assert_eq!(v.code, 0, "{}", v.out);
    assert_eq!(result_line(&v), "result OK");
    assert_eq!(field(&v, "in_doubt"), 0);
    assert_eq!(field(&v, "intents"), field(&v, "outcomes"));
    assert_eq!(field(&v, "entries"), before + 6);
    // the six new entries are ordinary Outcomes: action 9, link = the Intent's seq, principal 77, outcome 1 or 3, reason 4 or 5
    let csv = work().join("d").join("ops_six.csv");
    let w = run(&built().view, &[s(&d), "--from", &(before + 1).to_string(), "--csv", s(&csv)]);
    assert_eq!(w.code, 0, "{}", w.out);
    let rows = csv_rows(&csv);
    assert_eq!(rows.len(), 7, "header and 6 rows");
    for (i, row) in rows[1..].iter().enumerate() {
        let link: i64 = row[5].parse().unwrap();
        assert_eq!(link, seqs[i], "reconciled in seq order: {:?}", row);
        assert_eq!((row[2].as_str(), row[3].as_str()), ("77", "9"), "{:?}", row);
        let performed = i < 4;
        assert_eq!((row[6].as_str(), row[7].as_str()), if performed { ("1", "4") } else { ("3", "5") }, "{:?}", row);
        assert_eq!(row[9], if performed { hex(b"reconciled") } else { hex(b"cancelled") });
    }
    // idempotent: a second run finds none and writes nothing
    let snap = snapshot(&d);
    let again = reconcile(&d, &eff, "77");
    assert_eq!(again.code, 0, "{}", again.out);
    assert!(again.out.lines().any(|l| l == "reconciled 0"), "{}", again.out);
    assert!(!again.out.contains("reconciled seq="), "{}", again.out);
    assert!(snap == snapshot(&d), "the second reconcile changed a file");
}

#[test]
fn ops_reconcile_refusals_write_nothing() {
    let d = fresh("ops_refuse");
    writer(&d, &["10", "100000", "1", "2", "3"]);
    let v = verify(&d, &[]);
    let seqs = in_doubt_seqs(&v);
    let eff = work().join("d").join("ops_refuse_effects.bin");
    effects_file(&eff, &seqs);
    let snap = snapshot(&d);
    let r0 = reconcile(&d, &eff, "0");
    assert_ne!(r0.code, 0, "principal 0: {}", r0.out);
    let rm = reconcile(&d, &work().join("d").join("no_such_effects.bin"), "77");
    assert_ne!(rm.code, 0, "a missing effects file: {}", rm.out);
    let rn = reconcile(&d, &eff, "abc");
    assert_ne!(rn.code, 0, "{}", rn.out);
    assert!(snap == snapshot(&d), "a refused reconcile changed a file");
    // a mistyped directory is not a log with nothing in doubt
    let missing = work().join("d").join("ops_refuse_missing");
    let _ = fs::remove_dir_all(&missing);
    let rx = reconcile(&missing, &eff, "77");
    assert_eq!(rx.code, 2, "{}", rx.out);
    assert!(rx.out.contains("no audit log in") && !rx.out.contains("reconciled 0"), "{}", rx.out);
    assert!(!missing.exists());
    // a damaged log: one flipped byte in the first segment
    let f = segment_files(&d)[0].clone();
    let mut bytes = fs::read(&f).unwrap();
    bytes[120] ^= 1;
    fs::write(&f, &bytes).unwrap();
    let snap = snapshot(&d);
    let rd = reconcile(&d, &eff, "77");
    assert_eq!(rd.code, 3, "{}", rd.out);
    assert!(rd.out.contains("recovery refused"), "{}", rd.out);
    assert!(snap == snapshot(&d), "reconcile of a damaged log changed a file");
}

#[test]
fn ops_reconcile_1024_in_doubt_intents_and_the_1025th_is_refused() {
    let d = fresh("ops_1024");
    writer(&d, &["1024", "100000", "1", "2", "1024"]);
    let v = verify(&d, &[]);
    assert_eq!(v.code, 0, "{}", v.out);
    assert_eq!(field(&v, "in_doubt"), 1024, "{}", v.out);
    let eff = d.join("effects.bin");
    let rc = reconcile(&d, &eff, "5");
    assert_eq!(rc.code, 0, "{}", rc.out);
    assert!(rc.out.lines().any(|l| l == "reconciled 1024"), "{}", &rc.out[rc.out.len().saturating_sub(300)..]);
    let v2 = verify(&d, &[]);
    assert_eq!(v2.code, 0, "{}", v2.out);
    assert_eq!(field(&v2, "in_doubt"), 0);
    // 1,025 in doubt: the existing limit refuses the log (the scan fails), and reconcile writes nothing
    let e = fresh("ops_1025");
    writer(&e, &["1025", "100000", "1", "2", "1025"]);
    let snap = snapshot(&e);
    let rr = reconcile(&e, &e.join("effects.bin"), "5");
    assert_eq!(rr.code, 3, "{}", &rr.out[rr.out.len().saturating_sub(300)..]);
    assert!(rr.out.contains("in_doubt_table_full"), "{}", rr.out);
    assert!(snap == snapshot(&e));
    let vv = verify(&e, &[]);
    assert_eq!(vv.code, 1, "{}", vv.out);
    assert!(result_line(&vv).starts_with("result BAD in_doubt_table_full"), "{}", vv.out);
}

fn view(dir: &Path, extra: &[&str]) -> Run {
    let mut a = vec![s(dir)];
    a.extend_from_slice(extra);
    run(&built().view, &a)
}

fn entry_lines(r: &Run) -> Vec<&str> {
    r.out.lines().filter(|l| l.starts_with("seq=")).collect()
}

#[test]
fn ops_view_prints_entries_and_exports_csv() {
    let d = fresh("ops_view");
    writer(&d, &["54", "1500"]);
    let v = verify(&d, &[]);
    assert_eq!(field(&v, "entries"), 100, "{}", v.out);
    let r = view(&d, &[]);
    assert_eq!(r.code, 0, "{}", r.out);
    let lines = entry_lines(&r);
    assert_eq!(lines.len(), 100);
    for (i, l) in lines.iter().enumerate() {
        assert!(l.starts_with(&format!("seq={} ", i + 1)), "seq order: {}", l);
    }
    assert!(lines[0].contains("action=Intent") && lines[0].contains("label=withdraw"), "{}", lines[0]);
    let r2 = view(&d, &["--from", "40", "--count", "5"]);
    assert_eq!(r2.code, 0, "{}", r2.out);
    let seqs: Vec<String> = entry_lines(&r2).iter().map(|l| l.split_whitespace().next().unwrap().to_string()).collect();
    assert_eq!(seqs, ["seq=40", "seq=41", "seq=42", "seq=43", "seq=44"]);
    // the export
    let csv = work().join("d").join("ops_view.csv");
    let _ = fs::remove_file(&csv);
    let r3 = view(&d, &["--csv", s(&csv)]);
    assert_eq!(r3.code, 0, "{}", r3.out);
    let text = fs::read_to_string(&csv).unwrap();
    assert_eq!(text.lines().count(), 101, "wc -l is 101");
    assert!(text.ends_with('\n') && !text.contains('\r'));
    let rows = csv_rows(&csv);
    assert_eq!(rows[0].join(","), "seq,time_utc,principal,action,object,link,outcome,reason,input_digest,label_hex,hash");
    // every hash column equals the stored hash of the log, in order
    let all = entries(&d);
    assert_eq!(all.len(), 100);
    for (i, (_, body)) in all.iter().enumerate() {
        assert_eq!(rows[i + 1][10], hex(&entry_parts(body).2), "row {}", i + 1);
        assert_eq!(rows[i + 1][0], (i + 1).to_string());
    }
    // the recomputed last one, and the row of seq 3 against the bytes of the log
    let (prev, covered, _) = entry_parts(&all[99].1);
    let mut input = prev;
    input.extend_from_slice(&covered);
    assert_eq!(rows[100][10], sha256sum(&input));
    let b3 = &all[2].1;
    let u64_at = |o: usize| u64::from_be_bytes(b3[o..o + 8].try_into().unwrap()).to_string();
    let want3 = vec![u64_at(1), u64_at(9), u64_at(17), (b3[25] as u64).to_string(), u64_at(26), u64_at(34), u64_at(42), u64_at(50), u64_at(58),
        hex(&b3[68..68 + label_len(b3)]), hex(&entry_parts(b3).2)];
    println!("row 3: {}", rows[3].join(","));
    assert_eq!(rows[3], want3);
    // a flipped byte: the viewer refuses with the verifier's verdict and leaves no CSV
    let f = segment_files(&d)[1].clone();
    let mut bytes = fs::read(&f).unwrap();
    bytes[60] ^= 1;
    fs::write(&f, &bytes).unwrap();
    let bad_csv = work().join("d").join("ops_view_bad.csv");
    let _ = fs::remove_file(&bad_csv);
    let rb = view(&d, &["--csv", s(&bad_csv)]);
    assert_eq!(rb.code, 1, "{}", rb.out);
    assert!(result_line(&rb).starts_with("result BAD "), "{}", rb.out);
    assert!(entry_lines(&rb).is_empty(), "no entry is shown for a log that does not verify");
    assert!(!bad_csv.exists(), "no CSV for a damaged log");
}

#[test]
fn ops_view_csv_of_an_algorithm_1_log_and_of_a_mixed_log_has_decimal_and_hex_hashes() {
    // pure algorithm 1 (needs the flag): the hash column is the stored 8-byte hash in decimal
    let d = fresh("ops_view_id1");
    writer(&d, &["30", "100000", "1", "1"]);
    let csv = work().join("d").join("ops_view_id1.csv");
    let _ = fs::remove_file(&csv);
    let r = view(&d, &["--allow-placeholder", "--csv", s(&csv)]);
    assert_eq!(r.code, 0, "{}", r.out);
    let rows = csv_rows(&csv);
    let all = entries(&d);
    assert_eq!(rows.len(), all.len() + 1);
    for (i, (_, body)) in all.iter().enumerate() {
        let stored = u64::from_be_bytes(body[body.len() - 8..].try_into().unwrap());
        assert_eq!(rows[i + 1][10], stored.to_string(), "row {}", i + 1);
        assert_eq!(rows[i + 1].len(), 11);
    }
    // the refusal without the flag leaves no CSV
    let csv2 = work().join("d").join("ops_view_id1_refused.csv");
    let _ = fs::remove_file(&csv2);
    let r2 = view(&d, &["--csv", s(&csv2)]);
    assert_eq!(r2.code, 2, "{}", r2.out);
    assert!(!csv2.exists());
    // a mixed log: decimal for the algorithm 1 segments, 64 hex characters after the migration
    writer(&d, &["30", "100000"]);
    let before = all.len();
    let mixed = work().join("d").join("ops_view_mixed.csv");
    let _ = fs::remove_file(&mixed);
    // the default writer continued the last algorithm 1 segment (no roll at 100000 bytes): force a roll with a small limit
    writer(&d, &["30", "300"]);
    let r3 = view(&d, &["--allow-placeholder", "--csv", s(&mixed)]);
    assert_eq!(r3.code, 0, "{}", r3.out);
    let rows = csv_rows(&mixed);
    assert!(rows.len() > before + 1);
    assert!(rows[1..=before].iter().all(|r| r[10].parse::<u64>().is_ok()), "algorithm 1 rows are decimal");
    assert!(rows[before + 1..].iter().any(|r| is_hex64(&r[10])), "algorithm 2 rows are 64 hex characters");
    let total = field(&verify(&d, &["--allow-placeholder"]), "entries") as usize;
    assert_eq!(rows.len(), total + 1);
}

/// `peak_live_bytes` of one run with `CAIMAN_STATS_JSON`.
fn peak_live(bin: &Path, args: &[&str], tag: &str) -> i64 {
    let json = work().join("d").join(format!("{}.json", tag));
    let _ = fs::remove_file(&json);
    let o = Command::new("timeout").arg("-k").arg("5").arg("300").arg(bin).args(args).env("CAIMAN_STATS_JSON", &json).output().unwrap();
    assert!(o.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&o.stdout));
    let t = fs::read_to_string(&json).unwrap();
    let k = t.find("\"peak_live_bytes\"").unwrap_or_else(|| panic!("no peak_live_bytes in {}", t));
    t[k..].split(|c: char| c == ':').nth(1).unwrap().split(|c: char| c == ',' || c == '}').next().unwrap().trim().parse().unwrap()
}

#[test]
fn ops_view_csv_memory_does_not_grow_with_the_log() {
    // Logs on a tmpfs when there is one (an fsync per Intent on a disk makes 50,000 operations slow); the memory figure does
    // not depend on where the files are.
    let base = if Path::new("/dev/shm").is_dir() { PathBuf::from("/dev/shm").join("audit_383_mem") } else { work().join("mem") };
    let _ = fs::remove_dir_all(&base);
    let small = base.join("small");
    let big = base.join("big");
    fs::create_dir_all(&small).unwrap();
    fs::create_dir_all(&big).unwrap();
    writer(&small, &["540", "20000"]);
    writer(&big, &["54000", "100000"]);
    let vs = verify(&small, &[]);
    let vb = verify(&big, &[]);
    println!("entries: small {} big {}", field(&vs, "entries"), field(&vb, "entries"));
    assert!(field(&vs, "entries") >= 1000 && field(&vs, "entries") < 1100, "{}", vs.out);
    assert!(field(&vb, "entries") >= 100_000, "{}", vb.out);
    let cs = base.join("small.csv");
    let cb = base.join("big.csv");
    let ps = peak_live(&built().view, &[s(&small), "--csv", s(&cs)], "mem_small");
    let pb = peak_live(&built().view, &[s(&big), "--csv", s(&cb)], "mem_big");
    println!("peak_live_bytes: {} entries {} ; {} entries {}", field(&vs, "entries"), ps, field(&vb, "entries"), pb);
    assert!(pb as f64 <= ps as f64 * 1.10 + 4096.0, "peak_live_bytes grew: {} -> {}", ps, pb);
    assert_eq!(fs::read_to_string(&cb).unwrap().lines().count() as i64, field(&vb, "entries") + 1);
    let _ = fs::remove_dir_all(&base);
}

// ---------- C4: nothing else changes ----------

#[test]
fn compat_algorithm_1_verifier_output_equals_the_base_but_for_the_new_field() {
    let d = fresh("compat_out");
    writer(&d, &["70", "1000", "1", "1"]);
    let eff = d.join("effects.bin");
    let new = run(&built().verify, &[s(&d), "--allow-placeholder", "--effects", s(&eff)]);
    let base = run(&built().base_verify, &[s(&d), "--allow-placeholder", "--effects", s(&eff)]);
    assert_eq!((new.code, base.code), (0, 0), "{}{}", new.out, base.out);
    let stripped: String = new.out.lines().map(|l| {
        l.split(' ').filter(|w| !w.starts_with("placeholder_segments=")).collect::<Vec<_>>().join(" ")
    }).collect::<Vec<_>>().join("\n");
    assert_eq!(stripped.trim_end(), base.out.trim_end(), "new output (placeholder_segments removed) differs from the base verifier's");
    assert!(new.out.contains(&format!("placeholder_segments={}", segment_files(&d).len())));
    // damaged: the same verdict line and code
    let f = segment_files(&d)[2].clone();
    let mut bytes = fs::read(&f).unwrap();
    bytes[70] ^= 1;
    fs::write(&f, &bytes).unwrap();
    let n2 = run(&built().verify, &[s(&d), "--allow-placeholder"]);
    let b2 = run(&built().base_verify, &[s(&d), "--allow-placeholder"]);
    assert_eq!((n2.code, result_line(&n2)), (b2.code, result_line(&b2)));
}

#[test]
fn sha_hmac_keyed_checkpoint_verifies_and_rejects_tampered_and_unkeyed() {
    let d = fresh("hmac_ckpt");
    let key_path = work().join("d").join("hmac_key.bin");
    fs::write(&key_path, b"operator-hmac-secret-key-32bytes").unwrap();
    let bad_key_path = work().join("d").join("hmac_key_wrong.bin");
    fs::write(&bad_key_path, b"different-hmac-secret-key-32byte").unwrap();

    // Writer emits keyed checkpoint `checkpoint seq=N hash=H tag=T`.
    let w = writer(&d, &["25", "600", "1", "2", "0", "--hmac-key", s(&key_path)]);
    let seq = field_of(&w, "checkpoint ", "seq").to_string();
    let hash = field_of(&w, "checkpoint ", "hash").to_string();
    let tag = field_of(&w, "checkpoint ", "tag").to_string();
    assert!(is_hex64(&hash) && is_hex64(&tag), "{}", w.out);

    // Valid keyed verification passes.
    let ok = verify(&d, &["--checkpoint", &seq, &hash, "--checkpoint-tag", &tag, "--hmac-key", s(&key_path)]);
    assert_eq!(ok.code, 0, "{}", ok.out);
    assert_eq!(result_line(&ok), "result OK");

    // Unkeyed checkpoint with --hmac-key enabled is refused.
    let unkeyed = verify(&d, &["--checkpoint", &seq, &hash, "--hmac-key", s(&key_path)]);
    assert_eq!(unkeyed.code, 2, "{}", unkeyed.out);
    assert!(result_line(&unkeyed).starts_with("result REFUSED unkeyed_checkpoint"), "{}", unkeyed.out);

    // Tampered tag is rejected.
    let mut bad_tag = tag.clone().into_bytes();
    bad_tag[0] = if bad_tag[0] == b'a' { b'b' } else { b'a' };
    let bad_tag = String::from_utf8(bad_tag).unwrap();
    let r_bad_tag = verify(&d, &["--checkpoint", &seq, &hash, "--checkpoint-tag", &bad_tag, "--hmac-key", s(&key_path)]);
    assert_eq!(r_bad_tag.code, 1, "{}", r_bad_tag.out);
    assert!(result_line(&r_bad_tag).starts_with("result BAD checkpoint_tag_mismatch"), "{}", r_bad_tag.out);

    // Wrong operator key is rejected.
    let r_wrong_key = verify(&d, &["--checkpoint", &seq, &hash, "--checkpoint-tag", &tag, "--hmac-key", s(&bad_key_path)]);
    assert_eq!(r_wrong_key.code, 1, "{}", r_wrong_key.out);
    assert!(result_line(&r_wrong_key).starts_with("result BAD checkpoint_tag_mismatch"), "{}", r_wrong_key.out);

    // Migration log (algorithm 1 -> algorithm 2) with keyed checkpoint closes B-1572.
    let dm = fresh("hmac_mig");
    writer(&dm, &["10", "100000", "1", "1"]);
    let wm = writer(&dm, &["10", "300", "1", "2", "0", "--hmac-key", s(&key_path)]);
    let mseq = field_of(&wm, "checkpoint ", "seq").to_string();
    let mhash = field_of(&wm, "checkpoint ", "hash").to_string();
    let mtag = field_of(&wm, "checkpoint ", "tag").to_string();
    let mok = verify(&dm, &["--allow-placeholder", "--checkpoint", &mseq, &mhash, "--checkpoint-tag", &mtag, "--hmac-key", s(&key_path)]);
    assert_eq!(mok.code, 0, "{}", mok.out);
    assert_eq!(result_line(&mok), "result OK");
    let munkeyed = verify(&dm, &["--allow-placeholder", "--checkpoint", &mseq, &mhash, "--hmac-key", s(&key_path)]);
    assert_eq!(munkeyed.code, 2, "{}", munkeyed.out);
}

#[test]
fn ops_trim_accepts_mid_chain_only_with_flag_and_prints_first_seq() {
    let d = fresh("trim_mid");
    writer(&d, &["40", "600"]);
    let files = segment_files(&d);
    assert!(files.len() >= 4, "need >= 4 segments to trim prefix: {}", files.len());

    // Read expected first_seq from segment 3's header (bytes 53..61 of body).
    let seg3_hdr = &frames(&files[2])[0].1;
    let want_first_seq = u64::from_be_bytes(seg3_hdr[53..61].try_into().unwrap()) as i64;
    assert!(want_first_seq > 1, "segment 3 must start mid-chain: {}", want_first_seq);

    // Delete segments 1 and 2 so the log starts mid-chain at audit-000003.log.
    fs::remove_file(&files[0]).unwrap();
    fs::remove_file(&files[1]).unwrap();

    // Without --trim, verify refuses with non-zero status.
    let refused = verify(&d, &[]);
    assert_ne!(refused.code, 0, "mid-chain log must be refused without --trim: {}", refused.out);
    assert!(result_line(&refused).starts_with("result BAD bad_segment"), "{}", refused.out);

    // With --trim, verify accepts and prints first_seq=<N>.
    let ok = verify(&d, &["--trim"]);
    assert_eq!(ok.code, 0, "mid-chain log must verify with --trim: {}", ok.out);
    assert_eq!(result_line(&ok), "result OK");
    assert_eq!(field(&ok, "first_seq"), want_first_seq, "{}", ok.out);
    assert_eq!(field(&ok, "segments"), (files.len() - 2) as i64);

    // Tampering a remaining segment or introducing a gap is still caught in --trim mode.
    fs::remove_file(&files[3]).unwrap();
    let gap = verify(&d, &["--trim"]);
    assert_eq!(gap.code, 1, "gap after trim start must fail: {}", gap.out);
    assert!(result_line(&gap).starts_with("result BAD bad_segment"), "{}", gap.out);
}

#[test]
fn ops_view_detects_mid_run_file_modification_between_passes() {
    use std::io::{BufRead, BufReader, Read};

    let d = fresh("view_toctou");
    // ~1,670 entries across ~180 segments produce ~160 KiB of stdout, exceeding the 64 KiB pipe buffer.
    writer(&d, &["900", "600"]);
    let files = segment_files(&d);
    assert!(files.len() >= 100, "need >= 100 segments: {}", files.len());
    let target_seg = &files[files.len() - 2];
    let target_hdr = &frames(target_seg)[0].1;
    let target_first_seq = u64::from_be_bytes(target_hdr[53..61].try_into().unwrap()) as usize;

    let mut child = Command::new(&built().view)
        .args([s(&d)])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Waiting for the first stdout line proves pass 1 finished and pass 2 has begun printing segment 1.
    // Stopping reads after line 1 holds view-bin on stdout pipe backpressure before it reaches the tail segments.
    let mut rd = BufReader::new(child.stdout.take().unwrap());
    let mut first_line = String::new();
    let nread = rd.read_line(&mut first_line).unwrap();
    assert!(nread > 0 && first_line.starts_with("seq=1 "), "expected seq=1 first line, got: {:?}", first_line);

    let mut seg = fs::read(target_seg).unwrap();
    assert!(seg.len() > 170);
    seg[101 + 8 + 60] ^= 1;
    fs::write(target_seg, &seg).unwrap();

    let mut rest = String::new();
    rd.read_to_string(&mut rest).unwrap();
    let mut err_text = String::new();
    if let Some(mut se) = child.stderr.take() {
        se.read_to_string(&mut err_text).ok();
    }
    let status = child.wait().unwrap();
    let combined = format!("{}{}{}", first_line, rest, err_text);
    let r = Run { code: status.code().unwrap_or(-1), out: combined };
    assert_eq!(r.code, 1, "mid-run tampered segment must fail pass 2 with exit 1: {}", r.out);
    assert!(result_line(&r).starts_with("result BAD bad_hash"), "expected BAD bad_hash, got: {}", r.out);
    assert!(!r.out.contains("result OK"), "tampered view must never print result OK: {}", r.out);
    assert!(!r.out.contains(&format!("seq={} ", target_first_seq)), "tampered segment entry must not be printed: {}", r.out);
}
