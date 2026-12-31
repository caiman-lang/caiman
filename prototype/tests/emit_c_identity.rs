//! Lane 147 (B-534). `tests/emit_c_baseline.tsv` holds, for every `.cm` file tracked by git when the baseline was
//! written and for the generated 10 000-line program (`gen:10000`): the exit status, the length and FNV-1a 64 of
//! `--emit-c` stdout, and the FNV-1a 64 of its stderr. This test re-emits every listed file with today's binary and
//! fails on any difference, so a change to the emitted C (one byte is enough) must come with a regenerated baseline.
//! Paths are relative to the repository root, and the compiler runs with that root as its current directory, because
//! the emitted C carries `#line N "path"` directives with the path as given. The repository root in stdout and stderr
//! is written as `<root>` before hashing, so the baseline does not depend on where the checkout lives (two package
//! programs print absolute paths in their size-lint warnings).
//! Regenerate from `prototype/` with `CAIMAN_WRITE_EMIT_C_BASELINE=1 cargo test --test emit_c_identity`. That writes
//! the file from `git ls-files '*.cm'` and then checks against it, so a regeneration also shows that two runs agree.
//! A merge conflict in the baseline is resolved by regenerating it.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 300;
const GEN_KEY: &str = "gen:10000";
const GEN_PATH: &str = "scratch/emit_c_identity/gen10000.cm";
const MIN_CHECKED: usize = 416;

fn fnv(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `b` with every occurrence of `root` replaced by `<root>`, so that a hash does not depend on where the checkout lives.
fn rooted(b: &[u8], root: &[u8]) -> Vec<u8> {
    if root.is_empty() {
        return b.to_vec();
    }
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(root) {
            out.extend_from_slice(b"<root>");
            i += root.len();
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().expect("repo root")
}

/// Run `cmd` within the shared time limit; a hang or a failure to start becomes an error message.
fn run(cmd: &mut Command, what: &str) -> Result<Output, String> {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what)
}

/// Write the generated 10 000-line program to `GEN_PATH` under the repository root.
fn write_generated(root: &Path) {
    let mut cmd = Command::new("python3");
    cmd.args(["prototype/tools/gen.py", "--lines", "10000", "--c-subset"]).current_dir(root);
    let out = run(&mut cmd, "gen.py").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "gen.py failed: {}", String::from_utf8_lossy(&out.stderr));
    let path = root.join(GEN_PATH);
    std::fs::create_dir_all(path.parent().expect("scratch directory")).expect("create scratch/emit_c_identity");
    std::fs::write(&path, &out.stdout).expect("write the generated program");
}

/// The baseline line for `key`: a repository-relative path, or `GEN_KEY` for the generated program.
fn emit_line(key: &str, root: &Path) -> String {
    let rel = if key == GEN_KEY { GEN_PATH } else { key };
    let mut cmd = Command::new(BIN);
    for (name, _) in std::env::vars() {
        if name.starts_with("CAIMAN_") {
            cmd.env_remove(name);
        }
    }
    // The baseline pins the Linux runtime adapter; without RT_OS the macOS host would embed the macos adapter.
    cmd.env("CAIMAN_TRACE", "on").env("RT_OS", "linux").arg("--emit-c").arg(rel).current_dir(root).stdin(Stdio::null());
    match run(&mut cmd, &format!("--emit-c {rel}")) {
        Ok(o) => {
            let root_text = root.to_string_lossy();
            let out = rooted(&o.stdout, root_text.as_bytes());
            let err = rooted(&o.stderr, root_text.as_bytes());
            format!("{}\t{}\t{}\t{:016x}\t{:016x}", key, o.status.code().unwrap_or(-1), out.len(), fnv(&out), fnv(&err))
        }
        Err(e) => format!("{}\tERROR\t{}", key, e),
    }
}

/// Emit every key on up to four threads (each thread takes every fourth index); the lines come back in the order of `keys`.
fn emit_all(keys: &[String], root: &Path) -> Vec<String> {
    if keys.iter().any(|k| k == GEN_KEY) {
        write_generated(root);
    }
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(4);
    let mut lines = vec![String::new(); keys.len()];
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|w| s.spawn(move || (w..keys.len()).step_by(workers).map(|i| (i, emit_line(&keys[i], root))).collect::<Vec<_>>()))
            .collect();
        for h in handles {
            for (i, line) in h.join().expect("emit worker panicked") {
                lines[i] = line;
            }
        }
    });
    lines
}

#[test]
fn emit_c_output_matches_the_baseline() {
    let root = repo_root();
    let tsv = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/emit_c_baseline.tsv");
    if std::env::var("CAIMAN_WRITE_EMIT_C_BASELINE").is_ok_and(|v| !v.is_empty()) {
        let mut cmd = Command::new("git");
        cmd.args(["ls-files", "-z", "--", "*.cm"]).current_dir(&root);
        let listed = run(&mut cmd, "git ls-files").unwrap_or_else(|e| panic!("{e}"));
        assert!(listed.status.success(), "git ls-files failed");
        let mut files: Vec<String> = String::from_utf8(listed.stdout)
            .expect("tracked file names are UTF-8")
            .split('\0')
            .filter(|f| !f.is_empty())
            .map(String::from)
            .collect();
        files.sort();
        let tracked = files.len();
        files.push(GEN_KEY.to_string());
        let lines = emit_all(&files, &root);
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&tsv, text).expect("write tests/emit_c_baseline.tsv");
        println!("emit_c_baseline.tsv written: {} lines ({} tracked .cm files plus {})", lines.len(), tracked, GEN_KEY);
    }

    let baseline = std::fs::read_to_string(&tsv).expect("read tests/emit_c_baseline.tsv");
    let want: Vec<&str> = baseline.lines().collect();
    let keys: Vec<String> = want
        .iter()
        .map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            assert_eq!(f.len(), 5, "bad baseline line: {line}");
            f[0].to_string()
        })
        .collect();
    let got = emit_all(&keys, &root);

    let mut bad = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        if key != GEN_KEY && !root.join(key).exists() {
            bad.push(format!("{key}\n  want {}\n  got  missing file", want[i]));
        } else if got[i] != want[i] {
            bad.push(format!("{key}\n  want {}\n  got  {}", want[i], got[i]));
        }
    }
    assert!(want.len() >= MIN_CHECKED, "only {} baseline lines checked, expected at least {MIN_CHECKED}", want.len());
    assert!(
        bad.is_empty(),
        "{} of {} emit-c baseline entries changed; first 20:\n{}\nIf the new C is intended, regenerate from prototype/: CAIMAN_WRITE_EMIT_C_BASELINE=1 cargo test --test emit_c_identity",
        bad.len(),
        want.len(),
        bad.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
}
