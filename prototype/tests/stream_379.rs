//! Lane 379 (B-1092): the tick line `t,TS` of examples/apps/stream_engine (std/stream.cm `se_advance`, `se_tick_parse`)
//! on a hand-made file, on the C build with gcc -O0 and UBSan/ASan as prototype/tests/stream_346.rs builds it.
//!
//! The file `tick.txt` has 12 lines: five events (keys 1 and 2, one second apart from 1,000,000), the tick `t,8204000`,
//! six events from 8,204,000 (two hours after 1,004,000, a silence of 7,200,000 ms with max_ahead_ms 3,600,000). Hand
//! count of the expected text (written before the first run): the tick is not an event, so `read` is 11. The tick moves
//! max_ts to 8,204,000 and the watermark to 8,144,000, so the one sweep evicts both keys (1,004,000 + 600,000 is
//! below it): `evicted=2 sweeps=1`; the six events after it are applied (keys 1 and 2 are new again, 3 events each, no
//! alert): `applied=11 future=0 alerts=0`, `keys 2`. The file is 5 * 15 + 10 + 6 * 15 = 175 bytes (a CR adds one). The
//! same file without the tick line (11 lines, 165 bytes) has the stall: the six events are FUTURE, `applied=5
//! future=6 evicted=0 sweeps=0`, `resume 165`.
//! Without cargo, set CAIMAN_PROTO_BIN and run from the repository root (the file only uses std).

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
    let d = root().join("scratch/stream_379");
    fs::create_dir_all(&d).expect("scratch");
    d
}

fn app() -> PathBuf {
    root().join("examples/apps/stream_engine/main.cm")
}

static BUILD: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The C build of the example (gcc -O0, UBSan and ASan), made once per test process.
fn built() -> PathBuf {
    let mut g = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = g.as_ref() {
        return p.clone();
    }
    let dir = scratch();
    let (c, exe) = (dir.join("stream_engine.c"), dir.join("stream_engine"));
    let emit = Command::new(bin()).arg("--emit-c").arg(app()).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    *g = Some(exe.clone());
    exe
}

fn run_app(args: &[&str]) -> Output {
    Command::new(built()).args(args).env("ASAN_OPTIONS", "detect_leaks=1").current_dir(scratch()).output().expect("run the C build")
}

/// Runs the app in file mode; asserts exit 0 and no sanitizer report; returns stdout.
fn file_mode(path: &Path, chunk: usize) -> String {
    let (p, c) = (path.to_string_lossy().to_string(), chunk.to_string());
    let o = run_app(&["file", p.as_str(), c.as_str()]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:"), "sanitizer report: {}", err);
    assert_eq!(o.status.code(), Some(0), "exit status for {} chunk {}: {}", p, chunk, err);
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn line_starting(out: &str, prefix: &str) -> String {
    out.lines().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no {} line in {}", prefix, out)).to_string()
}

const BEFORE: &str = "1,1000000,5000\n2,1001000,5000\n1,1002000,5000\n2,1003000,5000\n1,1004000,5000\n";
const AFTER: &str = "1,8204000,5000\n2,8205000,5000\n1,8206000,5000\n2,8207000,5000\n1,8208000,5000\n2,8209000,5000\n";

fn write(name: &str, tick: &str) -> PathBuf {
    let f = scratch().join(name);
    fs::write(&f, format!("{}{}{}", BEFORE, tick, AFTER)).unwrap();
    f
}

/// The `counters`, `resume` and `keys` lines of the expected output.
fn expected(counters: &str, resume: u32) -> Vec<String> {
    vec![counters.to_string(), format!("resume {}", resume), "keys 2".to_string()]
}

fn lines_of(out: &str) -> Vec<String> {
    ["counters ", "resume ", "keys "].iter().map(|p| line_starting(out, p)).collect()
}

const WITH_TICK: &str = "counters read=11 applied=11 late=0 future=0 bad=0 refused=0 evicted=2 sweeps=1 alerts=0 saturated=0";
const WITHOUT_TICK: &str = "counters read=11 applied=5 late=0 future=6 bad=0 refused=0 evicted=0 sweeps=0 alerts=0 saturated=0";

#[test]
fn tick_line_lets_the_events_after_a_silence_be_applied_for_three_chunk_sizes() {
    let f = write("tick.txt", "t,8204000\n");
    assert_eq!(fs::metadata(&f).unwrap().len(), 175);
    let mut first: Option<String> = None;
    for chunk in [1usize, 7, 4096] {
        let out = file_mode(&f, chunk);
        assert_eq!(lines_of(&out), expected(WITH_TICK, 175), "chunk {}: {}", chunk, out);
        match &first {
            None => first = Some(out),
            Some(o) => assert_eq!(&out, o, "chunk {} differs from chunk 1 (whole output, crc included)", chunk),
        }
    }
    eprintln!("tick.txt (12 lines): 3 chunk sizes byte-equal; {}", line_starting(first.as_ref().unwrap(), "counters "));
    let _ = fs::remove_file(&f);
}

#[test]
fn without_the_tick_line_the_events_after_the_silence_are_future() {
    let f = scratch().join("silence.txt");
    fs::write(&f, format!("{}{}", BEFORE, AFTER)).unwrap();
    assert_eq!(fs::metadata(&f).unwrap().len(), 165);
    for chunk in [1usize, 7, 4096] {
        let out = file_mode(&f, chunk);
        assert_eq!(lines_of(&out), expected(WITHOUT_TICK, 165), "chunk {}: {}", chunk, out);
    }
    let _ = fs::remove_file(&f);
}

#[test]
fn a_tick_with_a_cr_before_the_line_feed_is_the_same() {
    let f = write("tick_cr.txt", "t,8204000\r\n");
    assert_eq!(fs::metadata(&f).unwrap().len(), 176);
    let plain = write("tick_plain.txt", "t,8204000\n");
    let want = file_mode(&plain, 4096);
    for chunk in [1usize, 7, 4096] {
        let out = file_mode(&f, chunk);
        assert_eq!(lines_of(&out), expected(WITH_TICK, 176), "chunk {}: {}", chunk, out);
        // the counters and the keys are those of the plain file; only the resume point (one more byte) differs
        assert_eq!(line_starting(&out, "counters "), line_starting(&want, "counters "));
        assert_eq!(line_starting(&out, "keys "), line_starting(&want, "keys "));
    }
    let _ = fs::remove_file(&f);
    let _ = fs::remove_file(&plain);
}

#[test]
fn a_tick_counts_neither_as_read_nor_as_bad_and_a_malformed_tick_is_bad() {
    // 7 lines, 47 bytes: `t,5` is a tick before the first event (answer -1, only the resume point moves, not read), then
    // `T,5`, `t,5,` and `t,` are bad (read 3, bad 3), then one event (read 4, applied 1, max_ts 1,000,000), then
    // `t,1000000` and `t,999999` are ticks that do not move max_ts (-1, no sweep, not read): sweeps stay 0.
    let f = scratch().join("ticks_bad.txt");
    fs::write(&f, "t,5\nT,5\nt,5,\nt,\n1,1000000,5\nt,1000000\nt,999999\n").unwrap();
    assert_eq!(fs::metadata(&f).unwrap().len(), 47);
    let want = vec![
        "counters read=4 applied=1 late=0 future=0 bad=3 refused=0 evicted=0 sweeps=0 alerts=0 saturated=0".to_string(),
        "resume 47".to_string(),
        "keys 1".to_string(),
    ];
    for chunk in [1usize, 5, 4096] {
        let out = file_mode(&f, chunk);
        assert_eq!(lines_of(&out), want, "chunk {}: {}", chunk, out);
    }
    let _ = fs::remove_file(&f);
}

#[test]
fn memory_mode_has_no_tick_line_and_still_prints_main_expected() {
    let expected = fs::read_to_string(root().join("examples/apps/stream_engine/main.expected")).expect("main.expected");
    let c = run_app(&[]);
    assert_eq!(c.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&c.stdout), expected, "memory mode differs from main.expected");
}
