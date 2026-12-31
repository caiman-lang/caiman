//! Lane 347 (B-987 second part), check C4: examples/apps/stream_recover (std/streamstore.cm) in the C backend.
//!   `order_*`      the system call order of one run under `strace` (sink sync, temporary file write and sync, rename onto the
//!                  slot, state directory sync, per snapshot; a directory sync after sink.log is created, before the first snapshot).
//!   `repair_*`     a run under gcc -O0 with `-fsanitize=undefined,address` and detect_leaks=1 (0 reports), a recovery after the
//!                  newest slot is lost, a truncated sink (repaired), a corrupted slot (falls back), a corrupt sink (exit 4), an
//!                  edited input (exit 6), a pending tail above the bound (exit 3), a lock held by another process (exit 7).
//!   `mem_*`        the allocation counters of a run plus one recovery are equal at 10^5 and 10^6 events.
//! Generated files go to `scratch/stream_347/` and are removed by the test that made them. The kill trials are the script
//! examples/apps/stream_recover/kill_trials.sh (check C3). Without cargo set CAIMAN_PROTO_BIN and run from the repository root.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

fn bin() -> String {
    match option_env!("CARGO_BIN_EXE_caiman-proto") {
        Some(b) => b.to_string(),
        None => std::env::var("CAIMAN_PROTO_BIN").expect("set CAIMAN_PROTO_BIN to the caiman-proto binary"),
    }
}

fn root() -> PathBuf {
    match option_env!("CARGO_MANIFEST_DIR") {
        Some(d) => PathBuf::from(d).join(".."),
        None => std::env::current_dir().unwrap(),
    }
}

fn scratch() -> PathBuf {
    let d = root().join("scratch/stream_347");
    fs::create_dir_all(&d).expect("scratch");
    d
}

fn app() -> PathBuf {
    root().join("examples/apps/stream_recover/main.cm")
}

fn gen_py() -> PathBuf {
    root().join("prototype/tests/stream_346/gen_events.py")
}

static ASAN: Mutex<Option<PathBuf>> = Mutex::new(None);
static PLAIN: Mutex<Option<PathBuf>> = Mutex::new(None);

fn build(slot: &Mutex<Option<PathBuf>>, name: &str, flags: &[&str]) -> PathBuf {
    let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = g.as_ref() {
        return p.clone();
    }
    let dir = scratch();
    let (c, exe) = (dir.join(format!("{}.c", name)), dir.join(name));
    let emit = Command::new(bin()).arg("--emit-c").arg(app()).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc").args(flags).args(["-Wall", "-o"]).arg(&exe).arg(&c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    *g = Some(exe.clone());
    exe
}

/// gcc -O0 with UBSan and ASan (the sanitizer build).
fn asan() -> PathBuf {
    build(&ASAN, "stream_recover_asan", &["-O0", "-fsanitize=undefined,address"])
}

/// gcc -O0 without sanitizers (the build `strace` watches, so the trace holds only the program's own calls).
fn plain() -> PathBuf {
    build(&PLAIN, "stream_recover_plain", &["-O0"])
}

fn gen(name: &str, args: &[&str]) -> PathBuf {
    let out = scratch().join(name);
    let o = Command::new("python3").arg("-I").arg(gen_py()).arg(&out).args(args).output().expect("python3");
    assert!(o.status.success(), "gen_events.py failed: {}", String::from_utf8_lossy(&o.stderr));
    out
}

fn fresh_dir(name: &str) -> PathBuf {
    let d = scratch().join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn run_part_with_cap(exe: &Path, input: &Path, dir: &Path, part: u64, every: u64, chunk: u64, cap: Option<u64>, stats: Option<&Path>) -> Output {
    let mut cmd = Command::new(exe);
    cmd.arg("run").arg(input).arg(dir).args([&part.to_string(), &every.to_string(), &chunk.to_string()]);
    if let Some(c) = cap {
        cmd.arg(c.to_string());
    }
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    if let Some(s) = stats {
        let _ = fs::remove_file(s);
        cmd.env("CAIMAN_STATS_JSON", s);
    }
    cmd.output().expect("run the C build")
}

fn run_part_with(exe: &Path, input: &Path, dir: &Path, part: u64, every: u64, stats: Option<&Path>) -> Output {
    run_part_with_cap(exe, input, dir, part, every, 65536, None, stats)
}

fn run_with(exe: &Path, input: &Path, dir: &Path, every: u64, stats: Option<&Path>) -> Output {
    run_part_with(exe, input, dir, 0, every, stats)
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn no_sanitizer_report(o: &Output) {
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:") && !err.contains("LeakSanitizer"), "sanitizer report: {}", err);
}

fn line_with(out: &str, prefix: &str) -> String {
    out.lines().filter(|l| l.starts_with(prefix)).last().unwrap_or_else(|| panic!("no `{}` line in:\n{}", prefix, out)).to_string()
}

fn crc_line(out: &str) -> String {
    line_with(out, "state crc32c=")
}

fn records(out: &str) -> u64 {
    let l = line_with(out, "records ");
    l["records ".len()..].split_whitespace().next().unwrap().parse().unwrap()
}

// ---------- order: strace ----------

#[derive(Debug, Clone)]
struct Call {
    name: String,
    args: String,
    ret: i64,
}

/// One parsed line of an `strace -f` file: `PID name(args) = ret ...`.
fn parse_trace(path: &Path) -> Vec<Call> {
    let text = fs::read_to_string(path).expect("the trace");
    let mut v = Vec::new();
    for line in text.lines() {
        let rest = match line.split_once(' ') {
            Some((pid, r)) if pid.chars().all(|c| c.is_ascii_digit()) => r,
            _ => line,
        };
        let open = match rest.find('(') {
            Some(i) => i,
            None => continue,
        };
        let name = &rest[..open];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let eq = match rest.rfind(" = ") {
            Some(i) => i,
            None => continue, // a call that did not return (exit) or a signal line
        };
        let head = rest[..eq].trim_end();
        if !head.ends_with(')') {
            continue;
        }
        let ret = rest[eq + 3..].split_whitespace().next().unwrap_or("-1").parse::<i64>().unwrap_or(-1);
        v.push(Call { name: name.to_string(), args: head[open + 1..head.len() - 1].to_string(), ret });
    }
    v
}

fn quoted(args: &str, nth: usize) -> String {
    args.split('"').nth(1 + 2 * nth).unwrap_or("").to_string()
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "needs strace (Linux syscall order)")]
fn order_each_snapshot_syncs_the_sink_then_writes_and_syncs_the_temporary_file_renames_and_syncs_the_directory() {
    if Command::new("strace").arg("-V").output().is_err() {
        eprintln!("SKIPPED order_each_snapshot_syncs...: strace is not installed, the order check cannot run");
        return;
    }
    let input = gen("order.txt", &["--seed", "5", "--n", "5000"]);
    let dir = fresh_dir("order_state");
    let trace = scratch().join("order.trace");
    let o = Command::new("strace")
        .args(["-f", "-e", "trace=openat,write,fdatasync,fsync,rename,renameat,renameat2,ftruncate", "-o"])
        .arg(&trace)
        .arg(plain())
        .arg("run")
        .arg(&input)
        .arg(&dir)
        .args(["0", "1000", "65536"])
        .output()
        .expect("strace");
    assert_eq!(o.status.code(), Some(0), "the traced run: {}", String::from_utf8_lossy(&o.stderr));
    let calls = parse_trace(&trace);
    let dirs = dir.to_string_lossy().to_string();
    let is_sync = |c: &Call| c.name == "fsync" || c.name == "fdatasync";
    let fd_of = |c: &Call| c.args.trim().split(|ch: char| !ch.is_ascii_digit()).next().unwrap_or("").parse::<i64>().unwrap_or(-2);

    // the sink: opened with O_CREAT|O_APPEND; the state directory: opened read-only by dir_sync (and by dir_lock)
    let sink_open = calls.iter().position(|c| c.name == "openat" && quoted(&c.args, 0).ends_with("/sink.log") && c.args.contains("O_CREAT")).expect("sink.log created");
    let sink_fd = calls[sink_open].ret;
    // directory sync after the creation of sink.log and before the first temporary file
    let first_tmp = calls.iter().position(|c| c.name == "openat" && quoted(&c.args, 0).ends_with(".tmp")).expect("a temporary file");
    let mut dir_fds: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
    let mut synced_dir_after_create = false;
    for (i, c) in calls.iter().enumerate() {
        if c.name == "openat" && c.ret >= 0 {
            let p = quoted(&c.args, 0);
            if p == dirs || p == format!("{}/", dirs) {
                dir_fds.insert(c.ret, p);
            } else {
                dir_fds.remove(&c.ret);
            }
        }
        if is_sync(c) && dir_fds.contains_key(&fd_of(c)) && i > sink_open && i < first_tmp {
            synced_dir_after_create = true;
        }
    }
    assert!(synced_dir_after_create, "no directory sync between the creation of sink.log and the first temporary file");

    // each rename of a temporary file onto a slot
    let renames: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| (c.name == "rename" || c.name == "renameat" || c.name == "renameat2") && quoted(&c.args, 0).ends_with(".tmp") && quoted(&c.args, 1).contains("/snapshot."))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(renames.len(), 6, "5 periodic snapshots (every 1000 lines of 5000) plus the final one; trace {:?}", renames);
    let mut prev_end = 0usize;
    for (k, &r) in renames.iter().enumerate() {
        let tmp_name = quoted(&calls[r].args, 0);
        let open = (0..r).rev().find(|&i| calls[i].name == "openat" && quoted(&calls[i].args, 0) == tmp_name).expect("tmp open before the rename");
        let tmp_fd = calls[open].ret;
        // the sink sync: after the previous snapshot finished, before the temporary file was opened
        let sink_syncs: Vec<usize> = (prev_end..open).filter(|&i| is_sync(&calls[i]) && fd_of(&calls[i]) == sink_fd).collect();
        assert_eq!(sink_syncs.len(), 1, "snapshot {}: one sink sync before the temporary file (found {})", k + 1, sink_syncs.len());
        let writes: Vec<usize> = (open..r).filter(|&i| calls[i].name == "write" && fd_of(&calls[i]) == tmp_fd).collect();
        let tmp_syncs: Vec<usize> = (open..r).filter(|&i| is_sync(&calls[i]) && fd_of(&calls[i]) == tmp_fd).collect();
        assert!(!writes.is_empty(), "snapshot {}: the temporary file is written", k + 1);
        assert_eq!(tmp_syncs.len(), 1, "snapshot {}: the temporary file is synced once", k + 1);
        assert!(*writes.last().unwrap() < tmp_syncs[0], "snapshot {}: the last write comes before the sync of the temporary file", k + 1);
        // the directory sync: an open of the state directory then a sync of that descriptor, after the rename
        let dopen = (r + 1..calls.len()).find(|&i| calls[i].name == "openat" && { let p = quoted(&calls[i].args, 0); p == dirs || p == format!("{}/", dirs) }).expect("directory open after the rename");
        let dfd = calls[dopen].ret;
        let dsync = (dopen + 1..calls.len()).find(|&i| is_sync(&calls[i]) && fd_of(&calls[i]) == dfd).expect("directory sync after the rename");
        let next_tmp = (r + 1..calls.len()).find(|&i| calls[i].name == "openat" && quoted(&calls[i].args, 0).ends_with(".tmp"));
        if let Some(n) = next_tmp {
            assert!(dsync < n, "snapshot {}: the directory sync comes before the next snapshot's temporary file", k + 1);
        }
        eprintln!(
            "snapshot {}: sink sync {} (call {}), temp open {}, writes to the temp file {}, temp sync {}, rename {} ({} -> {}), directory sync {}",
            k + 1, sink_syncs.len(), sink_syncs[0], open, writes.len(), tmp_syncs.len(), r,
            Path::new(&tmp_name).file_name().unwrap().to_string_lossy(), Path::new(&quoted(&calls[r].args, 1)).file_name().unwrap().to_string_lossy(), dsync
        );
        assert!(sink_syncs[0] < open && open < writes[0] && tmp_syncs[0] < r && r < dopen && dopen < dsync);
        prev_end = dsync + 1;
    }
    assert!(first_tmp > sink_open);
    let _ = fs::remove_file(&input);
    let _ = fs::remove_dir_all(&dir);
}

// ---------- sanitizers, repair and refusal ----------

fn copy_dir(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

/// Which slot file holds the larger generation (the frame's generation slot is at byte 24 of the file).
fn newest_slot(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    for n in ["snapshot.0", "snapshot.1"] {
        let p = dir.join(n);
        if let Ok(b) = fs::read(&p) {
            if b.len() > 32 {
                let g = u64::from_be_bytes(b[24..32].try_into().unwrap());
                if best.as_ref().map_or(true, |(bg, _)| g > *bg) {
                    best = Some((g, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

#[test]
fn repair_full_run_recovery_truncated_sink_corrupted_slot_and_the_refusals_under_sanitizers() {
    let input = gen("repair.txt", &["--seed", "7", "--n", "20000", "--churn", "0.02"]);
    let dir = fresh_dir("repair_state");
    // a full run, then the same run again: recovery from the final snapshot has nothing to replay
    let a = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&a);
    assert_eq!(a.status.code(), Some(0), "full run: {}", String::from_utf8_lossy(&a.stderr));
    let (ref_crc, ref_n) = (crc_line(&text(&a)), records(&text(&a)));
    let ref_sink = fs::read(dir.join("sink.log")).unwrap();
    assert_eq!(ref_sink.len() as u64, ref_n * 80);
    let saved = scratch().join("repair_saved");
    copy_dir(&dir, &saved);
    let again = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&again);
    assert_eq!(again.status.code(), Some(0));
    assert_eq!(crc_line(&text(&again)), ref_crc);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink, "a recovery that replays nothing changes nothing");

    // 1. the newest slot is lost: recovery from the older one, replay, the same sink
    copy_dir(&saved, &dir);
    fs::remove_file(newest_slot(&dir).unwrap()).unwrap();
    let r1 = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&r1);
    assert_eq!(r1.status.code(), Some(0), "{}", String::from_utf8_lossy(&r1.stderr));
    assert_eq!(crc_line(&text(&r1)), ref_crc);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);
    assert!(text(&r1).contains("skipped=") && !text(&r1).contains("skipped=0 "), "the replay skipped the records the first run left: {}", line_with(&text(&r1), "records "));
    eprintln!("newest slot lost -> {}", line_with(&text(&r1), "records "));

    // 2. a truncated sink (cut mid-frame): the torn tail is repaired, the lost records come back
    copy_dir(&saved, &dir);
    let mut s = ref_sink.clone();
    s.truncate(s.len() - 33);
    fs::write(dir.join("sink.log"), &s).unwrap();
    let r2 = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&r2);
    assert_eq!(r2.status.code(), Some(0), "{}", String::from_utf8_lossy(&r2.stderr));
    assert_eq!(crc_line(&text(&r2)), ref_crc);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);
    eprintln!("sink cut by 33 bytes -> {}", line_with(&text(&r2), "records "));

    // 3. a corrupted newest slot: the older slot is used
    copy_dir(&saved, &dir);
    let nw = newest_slot(&dir).unwrap();
    let mut b = fs::read(&nw).unwrap();
    let mid = b.len() / 2;
    b[mid] ^= 1;
    fs::write(&nw, &b).unwrap();
    let r3 = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&r3);
    assert_eq!(r3.status.code(), Some(0), "{}", String::from_utf8_lossy(&r3.stderr));
    assert_eq!(crc_line(&text(&r3)), ref_crc);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);

    // 4. both slots corrupted: a cold start, the whole input is replayed against the whole sink (every record skipped)
    copy_dir(&saved, &dir);
    for n in ["snapshot.0", "snapshot.1"] {
        let mut b = fs::read(dir.join(n)).unwrap();
        b[100] ^= 1;
        fs::write(dir.join(n), &b).unwrap();
    }
    let r4 = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&r4);
    assert_eq!(r4.status.code(), Some(0), "{}", String::from_utf8_lossy(&r4.stderr));
    assert_eq!(crc_line(&text(&r4)), ref_crc);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);
    assert!(line_with(&text(&r4), "records ").contains(&format!("skipped={} appended=0", ref_n)), "{}", line_with(&text(&r4), "records "));
    eprintln!("both slots corrupted -> {}", line_with(&text(&r4), "records "));
    let _ = fs::remove_dir_all(&saved);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&input);
}

#[test]
fn repair_refusals_corrupt_sink_4_edited_input_6_tail_above_the_bound_3_lock_held_7_bad_arguments_2() {
    let input = gen("refuse.txt", &["--seed", "8", "--n", "40000", "--bad-rate", "0.6"]);
    let dir = fresh_dir("refuse_state");
    let a = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&a);
    assert_eq!(a.status.code(), Some(0), "{}", String::from_utf8_lossy(&a.stderr));
    let n = records(&text(&a));
    assert!(n > 16384, "the refusal input must make more than 16384 sink records (made {})", n);
    let saved = scratch().join("refuse_saved");
    copy_dir(&dir, &saved);

    // exit 3: both slots gone, so every record is pending, and that is above the bound; nothing is lost or changed
    fs::remove_file(dir.join("snapshot.0")).unwrap();
    fs::remove_file(dir.join("snapshot.1")).unwrap();
    let r3 = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&r3);
    assert_eq!(r3.status.code(), Some(3), "{}{}", text(&r3), String::from_utf8_lossy(&r3.stderr));
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), fs::read(saved.join("sink.log")).unwrap());

    // exit 4: a flipped byte inside the log (not in the last record); the file is left byte-identical
    copy_dir(&saved, &dir);
    let mut s = fs::read(dir.join("sink.log")).unwrap();
    s[80 * 10 + 20] ^= 1;
    fs::write(dir.join("sink.log"), &s).unwrap();
    let r4 = run_with(&asan(), &input, &dir, 3000, None);
    no_sanitizer_report(&r4);
    assert_eq!(r4.status.code(), Some(4), "{}{}", text(&r4), String::from_utf8_lossy(&r4.stderr));
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), s, "a corrupt sink is not touched");

    // exit 6: one byte of the last 256 input bytes before the resume point is edited
    copy_dir(&saved, &dir);
    let mut inp = fs::read(&input).unwrap();
    let at = inp.len() - 40;
    inp[at] = if inp[at] == b'7' { b'8' } else { b'7' };
    let edited = scratch().join("refuse_edited.txt");
    fs::write(&edited, &inp).unwrap();
    let r6 = run_with(&asan(), &edited, &dir, 3000, None);
    no_sanitizer_report(&r6);
    assert_eq!(r6.status.code(), Some(6), "{}{}", text(&r6), String::from_utf8_lossy(&r6.stderr));

    // exit 7: another holder of the directory lock (flock(1) holds it while the program starts)
    copy_dir(&saved, &dir);
    if Command::new("flock").arg("--version").output().is_ok() {
        let o = Command::new("flock")
            .args(["-x", "-n"])
            .arg(&dir)
            .arg(asan())
            .arg("run")
            .arg(&input)
            .arg(&dir)
            .args(["0", "3000", "65536"])
            .env("ASAN_OPTIONS", "detect_leaks=1")
            .output()
            .expect("flock");
        assert_eq!(o.status.code(), Some(7), "{}{}", text(&o), String::from_utf8_lossy(&o.stderr));
        assert_eq!(fs::read(dir.join("sink.log")).unwrap(), fs::read(saved.join("sink.log")).unwrap(), "a refused lock changes nothing");
    }

    // exit 2: bad arguments; a missing input is exit 7 and creates no state beyond the directory
    let o = Command::new(asan()).args(["run", "x", "y", "0", "0", "65536"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let o = Command::new(asan()).args(["bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let _ = fs::remove_dir_all(&saved);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&input);
    let _ = fs::remove_file(&edited);
}

#[test]
fn refusal_partition_mismatch_on_snapshots_and_sink() {
    // 1. Run partition 0 then partition 1 on the same directory (snapshots + sink records): must refuse non-zero.
    let input = gen("part_mismatch.txt", &["--seed", "11", "--n", "2000", "--bad-rate", "0.1"]);
    let dir = fresh_dir("part_mismatch_state");
    let r0 = run_part_with(&asan(), &input, &dir, 0, 500, None);
    no_sanitizer_report(&r0);
    assert_eq!(r0.status.code(), Some(0), "initial partition-0 run: {}", String::from_utf8_lossy(&r0.stderr));
    let ref_sink = fs::read(dir.join("sink.log")).unwrap();
    assert!(!ref_sink.is_empty(), "expected non-empty sink.log");
    let ref_s0 = fs::read(dir.join("snapshot.0")).ok();
    let ref_s1 = fs::read(dir.join("snapshot.1")).ok();

    let r1 = run_part_with(&asan(), &input, &dir, 1, 500, None);
    no_sanitizer_report(&r1);
    assert!(r1.status.code() != Some(0), "partition 1 on a partition-0 state directory must exit non-zero, got stdout:\n{}", text(&r1));
    let out1 = text(&r1).to_lowercase();
    assert!(out1.contains("partition"), "expected clear partition refusal message, got:\n{}", text(&r1));
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink, "refused run must not modify sink.log");
    assert_eq!(fs::read(dir.join("snapshot.0")).ok(), ref_s0, "refused run must not modify snapshot.0");
    assert_eq!(fs::read(dir.join("snapshot.1")).ok(), ref_s1, "refused run must not modify snapshot.1");

    // Same partition (0) still succeeds.
    let r0_again = run_part_with(&asan(), &input, &dir, 0, 500, None);
    no_sanitizer_report(&r0_again);
    assert_eq!(r0_again.status.code(), Some(0));

    // 2. Only sink.log remains (snapshots removed): partition 1 must still refuse against sink records.
    let dir_sink_only = fresh_dir("part_mismatch_sink_only");
    copy_dir(&dir, &dir_sink_only);
    let _ = fs::remove_file(dir_sink_only.join("snapshot.0"));
    let _ = fs::remove_file(dir_sink_only.join("snapshot.1"));
    let r_sink = run_part_with(&asan(), &input, &dir_sink_only, 1, 500, None);
    no_sanitizer_report(&r_sink);
    assert!(r_sink.status.code() != Some(0), "partition 1 on partition-0 sink-only dir must exit non-zero, got stdout:\n{}", text(&r_sink));
    assert!(text(&r_sink).to_lowercase().contains("partition"), "expected partition refusal message, got:\n{}", text(&r_sink));
    assert_eq!(fs::read(dir_sink_only.join("sink.log")).unwrap(), ref_sink, "refused run must not modify sink.log");

    // 3. Only snapshot remains (empty sink.log from clean events): partition 1 must refuse against snapshot slot.
    let clean_input = scratch().join("part_mismatch_clean.txt");
    fs::write(&clean_input, "1,1000000,5000\n2,1001000,5000\n3,1002000,5000\n").unwrap();
    let dir_snap_only = fresh_dir("part_mismatch_snap_only");
    let rc0 = run_part_with(&asan(), &clean_input, &dir_snap_only, 0, 2, None);
    no_sanitizer_report(&rc0);
    assert_eq!(rc0.status.code(), Some(0));
    assert_eq!(fs::read(dir_snap_only.join("sink.log")).unwrap().len(), 0);
    let rc1 = run_part_with(&asan(), &clean_input, &dir_snap_only, 1, 2, None);
    no_sanitizer_report(&rc1);
    assert!(rc1.status.code() != Some(0), "partition 1 on partition-0 snapshot-only dir must exit non-zero, got stdout:\n{}", text(&rc1));
    assert!(text(&rc1).to_lowercase().contains("partition"), "expected partition refusal message, got:\n{}", text(&rc1));

    // 4. Reverse direction: partition 1 directory then partition 0 run.
    let dir_p1 = fresh_dir("part_mismatch_p1");
    let rp1 = run_part_with(&asan(), &input, &dir_p1, 1, 500, None);
    no_sanitizer_report(&rp1);
    assert_eq!(rp1.status.code(), Some(0));
    let rp0 = run_part_with(&asan(), &input, &dir_p1, 0, 500, None);
    no_sanitizer_report(&rp0);
    assert!(rp0.status.code() != Some(0), "partition 0 on partition-1 dir must exit non-zero, got stdout:\n{}", text(&rp0));
    assert!(text(&rp0).to_lowercase().contains("partition"), "expected partition refusal message, got:\n{}", text(&rp0));

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir_sink_only);
    let _ = fs::remove_dir_all(&dir_snap_only);
    let _ = fs::remove_dir_all(&dir_p1);
    let _ = fs::remove_file(&input);
    let _ = fs::remove_file(&clean_input);
}

// ---------- memory: flat ----------

fn stat(path: &Path, key: &str) -> u64 {
    let text = fs::read_to_string(path).expect("the stats record");
    let rest = text.split(key).nth(1).unwrap_or_else(|| panic!("no {} in {}", key, text));
    rest.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

#[test]
fn mem_allocs_and_peak_live_bytes_of_a_run_and_a_recovery_are_flat_at_1e5_and_1e6_events() {
    let mut rows = Vec::new();
    for (n, name) in [(100000u64, "mem_1e5.txt"), (1000000u64, "mem_1e6.txt")] {
        let f = gen(name, &["--seed", "9", "--n", &n.to_string(), "--churn", "1.0"]);
        let dir = fresh_dir(if n == 100000 { "mem_state_1e5" } else { "mem_state_1e6" });
        let (j1, j2) = (scratch().join(format!("mem_run_{}.json", n)), scratch().join(format!("mem_rec_{}.json", n)));
        // ten snapshots plus the final one at both sizes: the runtime copies a path for some calls (open, replace, directory
        // sync), about 4 blocks per snapshot, each freed at once, so the allocation COUNT follows the number of snapshots and
        // not the number of events; live blocks and peak bytes are flat in both. (Directory names have the same length so the
        // path strings do too.)
        let every = n / 10;
        let a = run_with(&asan(), &f, &dir, every, Some(&j1));
        no_sanitizer_report(&a);
        assert_eq!(a.status.code(), Some(0), "{}", String::from_utf8_lossy(&a.stderr));
        // the recovery: the newest slot is lost, so up to n/10 lines are replayed against the records they made
        fs::remove_file(newest_slot(&dir).unwrap()).unwrap();
        let b = run_with(&asan(), &f, &dir, every, Some(&j2));
        no_sanitizer_report(&b);
        assert_eq!(b.status.code(), Some(0), "{}", String::from_utf8_lossy(&b.stderr));
        assert_eq!(crc_line(&text(&a)), crc_line(&text(&b)));
        eprintln!("stats record, run, n={}: {}", n, fs::read_to_string(&j1).unwrap().trim());
        eprintln!("stats record, recovery, n={}: {}", n, fs::read_to_string(&j2).unwrap().trim());
        assert_eq!(stat(&j1, "\"live\":"), stat(&j2, "\"live\":"), "live blocks at exit");
        assert_eq!(stat(&j1, "\"allocs\":") - stat(&j1, "\"frees\":"), stat(&j1, "\"live\":"), "every block but the live ones is freed");
        rows.push((n, stat(&j1, "\"allocs\":"), stat(&j1, "\"peak_live_bytes\":"), stat(&j2, "\"allocs\":"), stat(&j2, "\"peak_live_bytes\":")));
        let _ = fs::remove_file(&f);
        let _ = fs::remove_dir_all(&dir);
    }
    eprintln!("rows (n, run allocs, run peak_live_bytes, recovery allocs, recovery peak_live_bytes), gcc -O0 + ASan/UBSan: {:?}", rows);
    assert_eq!(rows[0].1, rows[1].1, "run allocs must not depend on the number of events");
    assert_eq!(rows[0].2, rows[1].2, "run peak_live_bytes must not depend on the number of events");
    assert_eq!(rows[0].3, rows[1].3, "recovery allocs must not depend on the number of events");
    assert_eq!(rows[0].4, rows[1].4, "recovery peak_live_bytes must not depend on the number of events");
}

#[test]
fn tick_at_full_sink_stops_before_the_tick_exits_8_and_resumes_when_cap_is_raised() {
    let input = scratch().join("tick_full_sink.txt");
    let body = "1,1000000,5000\n2,1001000,5000\nbadline1\nbadline2\nt,8204000\n1,8204000,5000\n2,8205000,5000\n";
    fs::write(&input, body).unwrap();
    let pre_tick_len = "1,1000000,5000\n2,1001000,5000\nbadline1\nbadline2\n".len();
    assert_eq!(pre_tick_len, 48);
    assert_eq!(body.len(), 88);

    // Uninterrupted reference with cap above 2: tick advances the watermark and post-silence events apply.
    let ref_dir = fresh_dir("tick_full_ref");
    let ref_out = run_part_with_cap(&asan(), &input, &ref_dir, 0, 2, 512, Some(10), None);
    no_sanitizer_report(&ref_out);
    assert_eq!(ref_out.status.code(), Some(0), "{}", String::from_utf8_lossy(&ref_out.stderr));
    let ref_txt = text(&ref_out);
    assert_eq!(line_with(&ref_txt, "counters "), "counters read=6 applied=4 late=0 future=0 bad=2 refused=0 evicted=2 alerts=0");
    assert_eq!(line_with(&ref_txt, "resume "), "resume 88");
    assert_eq!(records(&ref_txt), 2);
    let ref_crc = crc_line(&ref_txt);
    let ref_sink = fs::read(ref_dir.join("sink.log")).unwrap();
    assert_eq!(ref_sink.len(), 160);

    // Run with CAP=2: the 2 bad lines fill the sink, so the next line (tick t,8204000) stops BEFORE consuming the tick and exits 8.
    let dir = fresh_dir("tick_full_cap2");
    let o1 = run_part_with_cap(&asan(), &input, &dir, 0, 3, 512, Some(2), None);
    no_sanitizer_report(&o1);
    assert_eq!(o1.status.code(), Some(8), "expected exit 8, got {:?}: stdout=\n{}\nstderr=\n{}", o1.status.code(), text(&o1), String::from_utf8_lossy(&o1.stderr));
    let t1 = text(&o1);
    assert!(t1.contains("sink full: 2 records, last snapshot taken at resume 48"), "{}", t1);
    assert_eq!(line_with(&t1, "counters "), "counters read=4 applied=2 late=0 future=0 bad=2 refused=0 evicted=0 alerts=0");
    assert_eq!(line_with(&t1, "resume "), "resume 48");
    assert_eq!(records(&t1), 2);
    let crc1 = crc_line(&t1);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);

    // Re-run at the same CAP=2: recovers at resume 48, immediately sees the due tick at full sink, exits 8 without consuming it.
    let o2 = run_part_with_cap(&asan(), &input, &dir, 0, 3, 512, Some(2), None);
    no_sanitizer_report(&o2);
    assert_eq!(o2.status.code(), Some(8), "{}", text(&o2));
    let t2 = text(&o2);
    assert_eq!(line_with(&t2, "resume "), "resume 48");
    assert_eq!(line_with(&t2, "counters "), "counters read=4 applied=2 late=0 future=0 bad=2 refused=0 evicted=0 alerts=0");
    assert_eq!(crc_line(&t2), crc1);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);

    // Crash recovery with pending records at CAP=2: delete snapshots so the 2 sink records are pending, then recover with CAP=2.
    let dir_pend = fresh_dir("tick_full_pend");
    copy_dir(&dir, &dir_pend);
    let _ = fs::remove_file(dir_pend.join("snapshot.0"));
    let _ = fs::remove_file(dir_pend.join("snapshot.1"));
    let op = run_part_with_cap(&asan(), &input, &dir_pend, 0, 3, 512, Some(2), None);
    no_sanitizer_report(&op);
    assert_eq!(op.status.code(), Some(8), "{}", text(&op));
    let tp = text(&op);
    assert_eq!(line_with(&tp, "resume "), "resume 48");
    assert_eq!(line_with(&tp, "counters "), "counters read=4 applied=2 late=0 future=0 bad=2 refused=0 evicted=0 alerts=0");
    assert_eq!(line_with(&tp, "records "), "records 2 skipped=2 appended=0");
    assert_eq!(crc_line(&tp), crc1);

    // Raise CAP to 3 on the stopped directory: recovery consumes t,8204000, evicts both keys, applies post-silence events, exits 0.
    let o3 = run_part_with_cap(&asan(), &input, &dir, 0, 3, 512, Some(3), None);
    no_sanitizer_report(&o3);
    assert_eq!(o3.status.code(), Some(0), "{}", text(&o3));
    let t3 = text(&o3);
    assert_eq!(line_with(&t3, "counters "), "counters read=6 applied=4 late=0 future=0 bad=2 refused=0 evicted=2 alerts=0");
    assert_eq!(line_with(&t3, "resume "), "resume 88");
    assert_eq!(crc_line(&t3), ref_crc);
    assert_eq!(fs::read(dir.join("sink.log")).unwrap(), ref_sink);

    let _ = fs::remove_file(&input);
    let _ = fs::remove_dir_all(&ref_dir);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir_pend);
}

#[test]
fn b1233_effective_rule_offsets_and_audit_before_alerts() {
    // Build a synthetic input with two alert bursts: one at offset 0 (under rule R1: vel >= 3)
    // and one after an effective offset mid-file (under rule R2: vel >= 99, suppressing alerts).
    let mut lines = String::new();
    for j in 0..4 {
        lines.push_str(&format!("10,{},1000\n", 1000000 + j * 1000));
    }
    let eff_off = lines.len();
    for j in 0..4 {
        lines.push_str(&format!("20,{},1000\n", 1100000 + j * 1000));
    }
    let input = scratch().join("b1233_input.txt");
    fs::write(&input, &lines).unwrap();

    // Generate rules.log + rule_<dig>.tbl using a tiny helper program via caiman-proto.
    let gen_cm = scratch().join("b1233_gen_rules.cm");
    let gen_src = format!(
        r#"
import std.acl;
import std.rules;
import std.io;

enum Perm {{ P, A, X, R }}
impl Permission for Perm {{
    fn bit(self): Int {{
        match self {{ Perm::P => 0, Perm::A => 1, Perm::X => 2, Perm::R => 3 }}
    }}
}}
fn pol(): Bytes {{
    var p = acl_policy_new();
    discard acl_policy_allow(p, 0, 0);
    discard acl_policy_allow(p, 1, 1);
    discard acl_policy_allow(p, 2, 2);
    p
}}
fn pr(id: Int, roles: Int): Principal {{
    var t = acl_tab_new();
    let s = bytes_from_str("p");
    discard acl_tab_add(t, s, id, roles);
    match acl_tab_find(t, s) {{ Some(p) => p, None => pr(id, roles) }}
}}
fn mk_tbl(txt: Str): Bytes {{
    let b = bytes_from_str(txt);
    var t = bytes_new(0);
    discard rl_parse(b, 0, bytes_len(b), t);
    t
}}
fn write_bytes(path: Str, b: borrow Bytes) with Disk {{
    match file_create(path) {{
        Ok(f) => {{ discard file_append(f, b, 0, bytes_len(b)); discard f.close(); }},
        Err(_) => {{ exit(1); }},
    }}
}}
pub fn main() with Disk {{
    let dir = arg(0);
    let p = pol();
    let perms = rl_perms(Perm::P, Perm::A, Perm::X, Perm::R);
    let ana = pr(1, 1);
    let ben = pr(2, 6);
    let t1 = mk_tbl("ruleset version=1 name=r1 threshold=50 cooldown_ms=0\nrule vel weight=60 when wcount >= 3\nend\n");
    let t2 = mk_tbl("ruleset version=2 name=r2 threshold=50 cooldown_ms=60000\nrule vel weight=60 when wcount >= 99\nend\n");
    let d1 = rl_digest(t1);
    let d2 = rl_digest(t2);
    var log = bytes_new(0);
    discard rl_propose(p, ana, perms, t1, 0, log);
    discard rl_shadow_start(p, ana, perms, d1, 0, log);
    discard rl_shadow_stop(p, ana, perms, d1, 0, 10, 0, log);
    discard rl_approve(p, ben, perms, d1, 0, 0, log);
    discard rl_activate(p, ben, perms, d1, 0, log);
    discard rl_propose(p, ana, perms, t2, {eff_off}, log);
    discard rl_shadow_start(p, ana, perms, d2, {eff_off}, log);
    discard rl_shadow_stop(p, ana, perms, d2, {eff_off}, 10, 0, log);
    discard rl_approve(p, ben, perms, d2, {eff_off}, 0, log);
    discard rl_activate(p, ben, perms, d2, {eff_off}, log);
    write_bytes(dir + "/rules.log", log);
    write_bytes(dir + "/rule_" + int_str(d1) + ".tbl", t1);
    write_bytes(dir + "/rule_" + int_str(d2) + ".tbl", t2);
}}
"#
    );
    fs::write(&gen_cm, gen_src).unwrap();

    let ref_dir = fresh_dir("b1233_ref");
    let gen_out = Command::new(bin()).args(["--run-c", gen_cm.to_str().unwrap(), ref_dir.to_str().unwrap()]).output().unwrap();
    assert!(gen_out.status.success(), "gen rules: {}", String::from_utf8_lossy(&gen_out.stderr));

    // Reference run: snapshots every 2 lines; key 10 triggers alerts under R1 (before eff_off), key 20 is suppressed under R2.
    let ref_run = run_with(&asan(), &input, &ref_dir, 2, None);
    no_sanitizer_report(&ref_run);
    assert_eq!(ref_run.status.code(), Some(0), "{}{}", text(&ref_run), String::from_utf8_lossy(&ref_run.stderr));
    let ref_txt = text(&ref_run);
    assert!(line_with(&ref_txt, "counters ").contains("alerts=2"), "expected 2 alerts from R1 before eff_off, got:\n{}", ref_txt);
    let ref_sink = fs::read(ref_dir.join("sink.log")).unwrap();
    let ref_audit = fs::read(ref_dir.join("audit-000001.log")).unwrap();
    assert!(!ref_audit.is_empty(), "expected audit-000001.log to be written before alerts");

    // Crash recovery: copy ref_dir, delete newest snapshots (taken after eff_off under R2) leaving only early R1 snapshot or cold recovery.
    let crash_dir = fresh_dir("b1233_crash");
    copy_dir(&ref_dir, &crash_dir);
    let nw = newest_slot(&crash_dir).unwrap();
    fs::remove_file(&nw).unwrap();
    let rec_run = run_with(&asan(), &input, &crash_dir, 2, None);
    no_sanitizer_report(&rec_run);
    assert_eq!(rec_run.status.code(), Some(0), "{}{}", text(&rec_run), String::from_utf8_lossy(&rec_run.stderr));
    assert_eq!(crc_line(&text(&rec_run)), crc_line(&ref_txt));
    assert_eq!(fs::read(crash_dir.join("sink.log")).unwrap(), ref_sink);

    let _ = fs::remove_file(&input);
    let _ = fs::remove_file(&gen_cm);
    let _ = fs::remove_dir_all(&ref_dir);
    let _ = fs::remove_dir_all(&crash_dir);
}
