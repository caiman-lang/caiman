//! Lane 577: a result ledger for the corpus gate steps (diff_c and fuzz_tail). With `CAIMAN_LEDGER_DIR` set, every unit (one
//! program at one set of gcc arguments) that ended equal to the interpreter is recorded under a content key together with the
//! head and the tree of the worktree; a later invocation in the same directory and the same tree does not rebuild a recorded
//! unit, and an invocation stops starting units at its deadline (by default 85 percent of the gate's step limit) and fails with
//! a `BUDGET:` line, so the next invocation continues. With the variable unset nothing here runs: no line, no child process.
//!
//! The file `<dir>/<step>.tsv` holds a header line (`# caiman-ledger/1 tool=<tool>`) and one line per unit that ended equal:
//! key, tree, head, seconds, 1-minute load, unix time, tab-separated. `<dir>/<step>.progress.json` is the process-wide record.
//! Hashes come from the `sha256sum` command (no crate). Only an equal outcome is recorded; a failed unit runs again.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HEADER_SCHEMA: &str = "caiman-ledger/1";
pub const PROGRESS_SCHEMA: &str = "caiman-ledger-progress/1";

/// The unix time now, in seconds.
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// D2. `get` reads a variable (the harness passes `|k| std::env::var(k).ok()`, the tests pass a map). An empty value counts
/// as unset. Ok(None): CAIMAN_LEDGER_DIR unset or empty (ledger off). Err(message): a malformed value (the caller panics).
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub dir: PathBuf,
    pub step: String,
    /// Unix seconds; None = `none` (no deadline).
    pub deadline: Option<u64>,
}

impl Config {
    pub fn from_env(target: &str, start_unix: u64, get: &dyn Fn(&str) -> Option<String>) -> Result<Option<Config>, String> {
        let val = |k: &str| get(k).filter(|v| !v.is_empty());
        let Some(dir) = val("CAIMAN_LEDGER_DIR") else {
            return Ok(None);
        };
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err(format!("CAIMAN_LEDGER_DIR={} is not an absolute directory", dir.display()));
        }
        let step = match val("CAIMAN_LEDGER_STEP") {
            Some(s) => {
                if s.contains('/') || s.chars().any(|c| c.is_whitespace()) {
                    return Err(format!("CAIMAN_LEDGER_STEP={s} must not contain a slash or a space"));
                }
                s
            }
            None => {
                match val("RT_OS").as_deref() {
                    Some("portable") => format!("{target}_portable"),
                    Some("macos") => format!("{target}_macos"),
                    _ => target.to_string(),
                }
            }
        };
        let deadline = match val("CAIMAN_LEDGER_DEADLINE") {
            Some(v) if v == "none" => None,
            Some(v) => Some(v.trim().parse::<u64>().map_err(|_| format!("CAIMAN_LEDGER_DEADLINE={v} is neither `none` nor unix seconds"))?),
            None => default_deadline(start_unix, get)?,
        };
        Ok(Some(Config { dir, step, deadline }))
    }
}

/// F4, the rule of tools/gate_lib.sh `gate_step_limit`: GATE_STEP_TIMEOUT if set, else 3600 times the load factor
/// (GATE_LOAD_FACTOR if set, used as given, else load_factor_from(1-minute load of /proc/loadavg, available_parallelism)).
pub fn gate_step_limit(get: &dyn Fn(&str) -> Option<String>) -> Result<u64, String> {
    let val = |k: &str| get(k).filter(|v| !v.is_empty());
    if let Some(v) = val("GATE_STEP_TIMEOUT") {
        return v.trim().parse::<u64>().map_err(|_| format!("GATE_STEP_TIMEOUT={v} is not an integer"));
    }
    let factor = match val("GATE_LOAD_FACTOR") {
        Some(v) => v.trim().parse::<u64>().map_err(|_| format!("GATE_LOAD_FACTOR={v} is not an integer"))?,
        None => {
            let load = load_text().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0);
            let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
            load_factor_from(load, cores)
        }
    };
    Ok(3600 * factor)
}

/// ceil(load / cores), clamped to 1..=3 (the awk of gate_load_factor).
pub fn load_factor_from(load: f64, cores: usize) -> u64 {
    let f = (load / cores.max(1) as f64).ceil();
    if f.is_nan() || f < 1.0 {
        1
    } else if f > 3.0 {
        3
    } else {
        f as u64
    }
}

/// Some(start + limit * 85 / 100) (integer division). GATE_LOAD_FACTOR=2 -> start + 6120; GATE_STEP_TIMEOUT=1000 -> start + 850.
/// A limit of 0 is None (no deadline): the gate hands the limit to GNU `timeout`, which reads 0 as "no timeout".
pub fn default_deadline(start_unix: u64, get: &dyn Fn(&str) -> Option<String>) -> Result<Option<u64>, String> {
    let limit = gate_step_limit(get)?;
    Ok(if limit == 0 { None } else { Some(start_unix + limit * 85 / 100) })
}

/// The first field of /proc/loadavg (the 1-minute load), as text.
fn load_text() -> Option<String> {
    let s = fs::read_to_string("/proc/loadavg").ok()?;
    let w = s.split_whitespace().next()?.to_string();
    w.parse::<f64>().ok().map(|_| w)
}

/// D3 identity of one invocation.
#[derive(Clone, Debug, PartialEq)]
pub struct Ident {
    pub tool: String,
    pub tree: String,
    pub head: String,
    pub dirty: bool,
}

/// Runs a command; its stdout, trimmed, with its lines joined by one space. Err when it fails or prints nothing.
fn run_text(cmd: &mut Command, what: &str) -> Result<String, String> {
    let o = cmd.stdin(Stdio::null()).output().map_err(|e| format!("{what}: cannot start: {e}"))?;
    if !o.status.success() {
        return Err(format!("{what}: failed ({}): {}", o.status, String::from_utf8_lossy(&o.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let joined = text.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return Err(format!("{what}: printed nothing"));
    }
    Ok(joined)
}

const RUNTIME_ENV_KEYS: [&str; 7] = [
    "ASAN_OPTIONS",
    "CAIMAN_CRC",
    "CAIMAN_EPOLL",
    "CAIMAN_SEED",
    "CAIMAN_STATS",
    "LSAN_OPTIONS",
    "UBSAN_OPTIONS",
];

fn sanitize_env_val(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            ':' => out.push_str("%3A"),
            '\n' | '\r' | '\t' | ' ' => out.push('_'),
            _ => out.push(c),
        }
    }
    out
}

/// Formats inherited runtime environment variables (`CAIMAN_EPOLL`, `CAIMAN_CRC`, `CAIMAN_SEED`, `CAIMAN_STATS`,
/// `ASAN_OPTIONS`, `UBSAN_OPTIONS`, `LSAN_OPTIONS`) with `:` escaped so the `sha256:gcc:kernel:libc` colon count stays 3.
pub fn runtime_env_tag(get: &dyn Fn(&str) -> Option<String>) -> String {
    let mut parts = Vec::new();
    for k in RUNTIME_ENV_KEYS {
        if let Some(v) = get(k).filter(|v| !v.is_empty()) {
            parts.push(format!("{k}={}", sanitize_env_val(&v)));
        }
    }
    parts.join(",")
}

/// `<sha256 of exe>:<gcc -dumpfullversion and gcc -dumpmachine, joined by a space>:<uname -r>:<getconf GNU_LIBC_VERSION>`
/// followed by ` env=<...>` when any runtime behavior variable (`CAIMAN_EPOLL`, `CAIMAN_CRC`, `CAIMAN_SEED`, `CAIMAN_STATS`,
/// `ASAN_OPTIONS`, `UBSAN_OPTIONS`, `LSAN_OPTIONS`) is set.
pub fn tool_id_with_env(exe: &Path, get: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let sha = sha256_file(exe)?;
    // Two runs: gcc stops at the first -dump option, so one command with both would print the version only.
    // macOS: gcc is Homebrew clang, which has no -dumpfullversion, so fall back to -dumpversion. The fallbacks run only
    // when the first spelling fails, which never happens with GNU gcc.
    let gcc_version = run_text(Command::new("gcc").arg("-dumpfullversion"), "gcc -dumpfullversion")
        .or_else(|_| run_text(Command::new("gcc").arg("-dumpversion"), "gcc -dumpversion"))?;
    let gcc = format!("{} {}", gcc_version, run_text(Command::new("gcc").arg("-dumpmachine"), "gcc -dumpmachine")?);
    let uname = run_text(Command::new("uname").arg("-r"), "uname -r")?;
    // macOS has no GNU_LIBC_VERSION; fall back to a colon-free value so the 3-colon format holds.
    let libc = run_text(Command::new("getconf").arg("GNU_LIBC_VERSION"), "getconf GNU_LIBC_VERSION")
        .or_else(|_| run_text(Command::new("sw_vers").arg("-productVersion"), "sw_vers -productVersion"))
        .unwrap_or_else(|_| "libSystem".to_string());
    let env_tag = runtime_env_tag(get);
    if env_tag.is_empty() {
        Ok(format!("{sha}:{gcc}:{uname}:{libc}"))
    } else {
        Ok(format!("{sha}:{gcc}:{uname}:{libc} env={env_tag}"))
    }
}

pub fn tool_id(exe: &Path) -> Result<String, String> {
    tool_id_with_env(exe, &|k| std::env::var(k).ok())
}

/// (tree, head, dirty): `git -C <repo> rev-parse HEAD^{tree}`, `git -C <repo> rev-parse HEAD`,
/// dirty = `git -C <repo> status --porcelain -- prototype runtime std examples` printed anything. Err when git fails.
pub fn git_state(repo: &Path) -> Result<(String, String, bool), String> {
    let tree = run_text(Command::new("git").arg("-C").arg(repo).args(["rev-parse", "HEAD^{tree}"]), "git rev-parse HEAD^{tree}")?;
    let head = run_text(Command::new("git").arg("-C").arg(repo).args(["rev-parse", "HEAD"]), "git rev-parse HEAD")?;
    let st = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["status", "--porcelain", "--", "prototype", "runtime", "std", "examples"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git status: cannot start: {e}"))?;
    if !st.status.success() {
        return Err(format!("git status: failed ({}): {}", st.status, String::from_utf8_lossy(&st.stderr).trim()));
    }
    Ok((tree, head, !st.stdout.is_empty()))
}

fn hex_of_sha256sum(out: &[u8], what: &str) -> Result<String, String> {
    let text = String::from_utf8_lossy(out);
    let h: String = text.chars().take(64).collect();
    if h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
        Ok(h)
    } else {
        Err(format!("{what}: unexpected output {:?}", text.trim()))
    }
}

/// `sha256sum -b -` on stdin; 64 lower-case hex.
pub fn sha256_bytes(data: &[u8]) -> Result<String, String> {
    let mut child = Command::new("sha256sum")
        .args(["-b", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("sha256sum: cannot start: {e}"))?;
    let mut stdin = child.stdin.take().expect("stdin pipe");
    // The writer runs beside the wait, so a large input cannot block on a full pipe.
    let o = std::thread::scope(|s| {
        s.spawn(move || {
            let _ = stdin.write_all(data);
        });
        child.wait_with_output()
    })
    .map_err(|e| format!("sha256sum: wait failed: {e}"))?;
    if !o.status.success() {
        return Err(format!("sha256sum: failed ({}): {}", o.status, String::from_utf8_lossy(&o.stderr).trim()));
    }
    hex_of_sha256sum(&o.stdout, "sha256sum")
}

/// `sha256sum -b <path>`.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let o = Command::new("sha256sum")
        .arg("-b")
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("sha256sum: cannot start: {e}"))?;
    if !o.status.success() {
        return Err(format!("sha256sum {}: failed ({}): {}", path.display(), o.status, String::from_utf8_lossy(&o.stderr).trim()));
    }
    hex_of_sha256sum(&o.stdout, "sha256sum")
}

/// The bytes the arguments hash is taken of: every argument except those equal to `out` or `c`, each followed by one 0 byte.
pub fn args_bytes(args: &[OsString], out: &Path, c: &Path) -> Vec<u8> {
    let mut v = Vec::new();
    for a in args {
        if a.as_os_str() == out.as_os_str() || a.as_os_str() == c.as_os_str() {
            continue;
        }
        v.extend_from_slice(a.as_bytes());
        v.push(0);
    }
    v
}

/// stdout, one 0 byte, the exit code in decimal ASCII (`signal` when the code is None).
pub fn expected_bytes(stdout: &[u8], code: Option<i32>) -> Vec<u8> {
    let mut v = stdout.to_vec();
    v.push(0);
    match code {
        Some(c) => v.extend_from_slice(c.to_string().as_bytes()),
        None => v.extend_from_slice(b"signal"),
    }
    v
}

/// `<c_hash>:<args_hash>:<expected_hash>`.
pub fn key_from(c_hash: &str, args_hash: &str, expected_hash: &str) -> String {
    format!("{c_hash}:{args_hash}:{expected_hash}")
}

/// key_from(sha256_file(c), sha256_bytes(args_bytes(args, out, c)), sha256_bytes(expected_bytes(stdout, code))).
pub fn unit_key(c: &Path, args: &[OsString], out: &Path, stdout: &[u8], code: Option<i32>) -> Result<String, String> {
    Ok(key_from(&sha256_file(c)?, &sha256_bytes(&args_bytes(args, out, c))?, &sha256_bytes(&expected_bytes(stdout, code))?))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnitEnd {
    Carried,
    Compiled,
    Skipped,
    Unsupported,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counts {
    pub total: usize,
    pub done: usize,
    pub carried: usize,
    pub compiled: usize,
    pub skipped: usize,
    pub unsupported: usize,
    pub failed: usize,
}

impl Counts {
    /// total - done (saturating).
    pub fn left(&self) -> usize {
        self.total.saturating_sub(self.done)
    }

    /// D6: `ledger <label>: compiled: <compiled> carried: <carried> skipped: <s> unsupported: <u> failed: <f> left: <l> of <total>`
    pub fn line(&self, label: &str) -> String {
        format!(
            "ledger {label}: compiled: {} carried: {} skipped: {} unsupported: {} failed: {} left: {} of {}",
            self.compiled,
            self.carried,
            self.skipped,
            self.unsupported,
            self.failed,
            self.left(),
            self.total
        )
    }

    /// D6, exactly: `BUDGET: <done> of <total> units checked (<carried> carried); run this step again to continue`
    pub fn budget_line(&self) -> String {
        format!("BUDGET: {} of {} units checked ({} carried); run this step again to continue", self.done, self.total, self.carried)
    }
}

struct ModeState {
    counts: Counts,
    finished: bool,
}

struct Inner {
    file: File,
    keys: HashSet<String>,
    modes: Vec<ModeState>,
    append_warned: bool,
    progress_warned: bool,
}

#[cfg(unix)]
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

pub struct Ledger {
    cfg: Config,
    ident: Ident,
    tsv: PathBuf,
    progress: PathBuf,
    _lock_file: File,
    inner: Mutex<Inner>,
}

fn is_hex(s: &str, lens: &[usize]) -> bool {
    lens.contains(&s.len()) && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// A counted line: key (three 64-hex fields joined by `:`), tree and head (40 or 64 hex), seconds, load, unix time.
/// Returns the key and the tree.
fn parse_line(line: &str) -> Option<(&str, &str)> {
    let f: Vec<&str> = line.split('\t').collect();
    if f.len() != 6 {
        return None;
    }
    let parts: Vec<&str> = f[0].split(':').collect();
    if parts.len() != 3 || !parts.iter().all(|p| is_hex(p, &[64])) {
        return None;
    }
    if !is_hex(f[1], &[40, 64]) || !is_hex(f[2], &[40, 64]) {
        return None;
    }
    f[3].parse::<f64>().ok()?;
    f[4].parse::<f64>().ok()?;
    f[5].parse::<u64>().ok()?;
    Some((f[0], f[1]))
}

/// JSON string with `"`, `\` and control characters escaped.
fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl Ledger {
    /// D3: opens `<dir>/<step>.tsv` (creating the directory), acquires an exclusive advisory lock on `<dir>/<step>.lock`
    /// so concurrent invocations on one ledger directory serialize cleanly, sets a file of another tool aside as
    /// `<step>.tsv.stale-<n>`, drops a torn last line and reads the keys of this tree.
    pub fn open(cfg: Config, ident: Ident) -> Result<Ledger, String> {
        fs::create_dir_all(&cfg.dir).map_err(|e| format!("cannot create {}: {e}", cfg.dir.display()))?;
        let lock_path = cfg.dir.join(format!("{}.lock", cfg.step));
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("cannot open lock {}: {e}", lock_path.display()))?;
        #[cfg(unix)]
        {
            const LOCK_EX: i32 = 2;
            loop {
                // SAFETY: `lock_file` holds a valid open fd and `LOCK_EX` blocks until held exclusively.
                if unsafe { flock(lock_file.as_raw_fd(), LOCK_EX) } == 0 {
                    break;
                }
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("cannot lock {}: {err}", lock_path.display()));
            }
        }
        let tsv = cfg.dir.join(format!("{}.tsv", cfg.step));
        let progress = cfg.dir.join(format!("{}.progress.json", cfg.step));
        let header = format!("# {HEADER_SCHEMA} tool={}", ident.tool);
        let existing = match fs::read(&tsv) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("cannot read {}: {e}", tsv.display())),
        };
        let mut keys = HashSet::new();
        let mut write_header = existing.is_empty();
        if !existing.is_empty() {
            let first_end = existing.iter().position(|b| *b == b'\n');
            let same_tool = first_end.map_or(false, |i| existing[..i] == *header.as_bytes());
            if !same_tool {
                let mut n = 1;
                let stale = loop {
                    let p = cfg.dir.join(format!("{}.tsv.stale-{n}", cfg.step));
                    if !p.exists() {
                        break p;
                    }
                    n += 1;
                };
                fs::rename(&tsv, &stale).map_err(|e| format!("cannot rename {} to {}: {e}", tsv.display(), stale.display()))?;
                write_header = true;
            } else {
                // A last line without its newline is torn: cut it off the file and ignore it.
                let last_nl = existing.iter().rposition(|b| *b == b'\n').expect("a header line has a newline");
                if last_nl + 1 != existing.len() {
                    let f = OpenOptions::new().write(true).open(&tsv).map_err(|e| format!("cannot open {}: {e}", tsv.display()))?;
                    f.set_len((last_nl + 1) as u64).map_err(|e| format!("cannot truncate {}: {e}", tsv.display()))?;
                }
                let body = String::from_utf8_lossy(&existing[first_end.unwrap() + 1..=last_nl]).to_string();
                for line in body.lines() {
                    if let Some((key, tree)) = parse_line(line) {
                        if tree == ident.tree {
                            keys.insert(key.to_string());
                        }
                    }
                }
            }
        }
        if write_header {
            fs::write(&tsv, format!("{header}\n")).map_err(|e| format!("cannot write {}: {e}", tsv.display()))?;
        }
        let file = OpenOptions::new().append(true).open(&tsv).map_err(|e| format!("cannot open {}: {e}", tsv.display()))?;
        Ok(Ledger { cfg, ident, tsv, progress, _lock_file: lock_file, inner: Mutex::new(Inner { file, keys, modes: Vec::new(), append_warned: false, progress_warned: false }) })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn tsv_path(&self) -> &Path {
        &self.tsv
    }

    pub fn progress_path(&self) -> &Path {
        &self.progress
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn ident(&self) -> &Ident {
        &self.ident
    }

    /// The deadline is Some(d) and the unix time now is d or later.
    pub fn past_deadline(&self) -> bool {
        self.cfg.deadline.map_or(false, |d| unix_now() >= d)
    }

    /// A line holds this exact key and this tree.
    pub fn carried(&self, key: &str) -> bool {
        self.lock().keys.contains(key)
    }

    /// How many keys of this tree the file holds.
    pub fn carried_keys(&self) -> usize {
        self.lock().keys.len()
    }

    /// D3 line, appended and flushed under the mutex; the key joins the set.
    pub fn record(&self, key: &str, secs: f64) {
        let load = load_text().unwrap_or_else(|| "0.00".to_string());
        let line = format!("{key}\t{}\t{}\t{secs:.3}\t{load}\t{}\n", self.ident.tree, self.ident.head, unix_now());
        let mut g = self.lock();
        let r = g.file.write_all(line.as_bytes()).and_then(|_| g.file.flush());
        if let Err(e) = r {
            if !g.append_warned {
                g.append_warned = true;
                eprintln!("ledger: cannot append to {}: {e}", self.tsv.display());
            }
        }
        g.keys.insert(key.to_string());
    }

    /// Registers a group of units (one diff_c mode test, or fuzz_tail).
    pub fn mode(&self, _label: &str, total: usize) -> Mode<'_> {
        let mut g = self.lock();
        g.modes.push(ModeState { counts: Counts { total, ..Counts::default() }, finished: false });
        let idx = g.modes.len() - 1;
        self.write_progress(&mut g);
        Mode { ledger: self, idx }
    }

    /// D5: the process-wide record, rewritten by a temp file and a rename. Called with the mutex held.
    fn write_progress(&self, g: &mut Inner) {
        let (mut total, mut done, mut failed, mut carried) = (0, 0, 0, 0);
        let (mut running, mut left) = (false, false);
        for m in &g.modes {
            total += m.counts.total;
            done += m.counts.done;
            failed += m.counts.failed;
            carried += m.counts.carried;
            running |= !m.finished;
            left |= m.counts.left() > 0;
        }
        let state = if failed > 0 {
            "failed"
        } else if running {
            "running"
        } else if left {
            "budget"
        } else {
            "done"
        };
        let text = format!(
            "{{\n  \"schema\": {},\n  \"step\": {},\n  \"tool\": {},\n  \"head\": {},\n  \"tree\": {},\n  \"dirty\": {},\n  \"units_total\": {total},\n  \"units_done\": {done},\n  \"units_failed\": {failed},\n  \"carried\": {carried},\n  \"state\": {},\n  \"updated\": {}\n}}\n",
            json_str(PROGRESS_SCHEMA),
            json_str(&self.cfg.step),
            json_str(&self.ident.tool),
            json_str(&self.ident.head),
            json_str(&self.ident.tree),
            self.ident.dirty,
            json_str(state),
            unix_now()
        );
        let tmp = self.cfg.dir.join(format!("{}.progress.json.tmp-{}", self.cfg.step, std::process::id()));
        let r = fs::write(&tmp, text).and_then(|_| fs::rename(&tmp, &self.progress));
        if let Err(e) = r {
            if !g.progress_warned {
                g.progress_warned = true;
                eprintln!("ledger: cannot write {}: {e}", self.progress.display());
            }
        }
    }
}

pub struct Mode<'a> {
    ledger: &'a Ledger,
    idx: usize,
}

impl<'a> Mode<'a> {
    /// Counts one finished unit and rewrites progress.json.
    pub fn unit(&self, end: UnitEnd) {
        let mut g = self.ledger.lock();
        {
            let c = &mut g.modes[self.idx].counts;
            c.done += 1;
            match end {
                UnitEnd::Carried => c.carried += 1,
                UnitEnd::Compiled => c.compiled += 1,
                UnitEnd::Skipped => c.skipped += 1,
                UnitEnd::Unsupported => c.unsupported += 1,
                UnitEnd::Failed => c.failed += 1,
            }
        }
        self.ledger.write_progress(&mut g);
    }

    /// fuzz_tail: a panic while the guard lives counts one Failed unit.
    pub fn guard(&self) -> UnitGuard<'_> {
        UnitGuard { mode: self, armed: true }
    }

    /// Marks the mode ended, rewrites progress.json, returns this mode's counts.
    pub fn finish(&self) -> Counts {
        let mut g = self.ledger.lock();
        g.modes[self.idx].finished = true;
        self.ledger.write_progress(&mut g);
        g.modes[self.idx].counts.clone()
    }
}

pub struct UnitGuard<'a> {
    mode: &'a Mode<'a>,
    armed: bool,
}

impl UnitGuard<'_> {
    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for UnitGuard<'_> {
    fn drop(&mut self) {
        if self.armed && std::thread::panicking() {
            self.mode.unit(UnitEnd::Failed);
        }
    }
}

static GLOBAL: OnceLock<Option<Ledger>> = OnceLock::new();

/// The process-wide ledger of one test target, opened at the first call. None when CAIMAN_LEDGER_DIR is unset or empty: then
/// nothing is printed and nothing is spawned. A malformed variable panics; when git or a tool command cannot give the identity
/// the ledger is off and one line says why (D3).
pub fn global(target: &str) -> Option<&'static Ledger> {
    GLOBAL.get_or_init(|| init_global(target)).as_ref()
}

fn init_global(target: &str) -> Option<Ledger> {
    let start = unix_now();
    let get = |k: &str| std::env::var(k).ok();
    let cfg = match Config::from_env(target, start, &get) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(e) => panic!("ledger: {e}"),
    };
    let off = |why: String| -> Option<Ledger> {
        eprintln!("ledger: off ({why})");
        None
    };
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return off(format!("cannot find the test executable: {e}")),
    };
    let tool = match tool_id(&exe) {
        Ok(t) => t,
        Err(e) => return off(e),
    };
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (tree, head, dirty) = match git_state(&repo) {
        Ok(s) => s,
        Err(e) => return off(e),
    };
    let ident = Ident { tool, tree, head, dirty };
    let deadline = cfg.deadline;
    let ledger = match Ledger::open(cfg, ident) {
        Ok(l) => l,
        Err(e) => return off(e),
    };
    let when = match deadline {
        Some(d) => format!("deadline {d} ({} s from now)", d as i64 - start as i64),
        None => "deadline none".to_string(),
    };
    eprintln!(
        "ledger: on, step {}, file {}, {} carried keys for this tree, {when}, tree {}, head {}, dirty {}, tool {}",
        ledger.cfg.step,
        ledger.tsv.display(),
        ledger.carried_keys(),
        ledger.ident.tree,
        ledger.ident.head,
        ledger.ident.dirty,
        ledger.ident.tool
    );
    Some(ledger)
}
