//! Check that this SDK can build programs and talk to editors.
//! The compiler only links the probes. No generated program is executed.

use crate::{
    loader,
    lsp::LspServer,
    mcp::{self, json_escape},
    pkg,
    sdk_new::MCP_CONFIG,
};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const USAGE: &str = "usage: caiman doctor [--json] [--verbose]";
const EDITOR: &str = r#"{"caiman.lsp.path":"caiman"}"#;
type Check = Result<String, String>;

struct Probe {
    name: &'static str,
    result: Check,
    fix: &'static str,
}

impl Probe {
    fn required(&self) -> bool {
        self.name != "sanitizers"
    }

    fn detail(&self) -> &str {
        match &self.result {
            Ok(s) | Err(s) => s,
        }
    }

    fn json(&self) -> String {
        let fix = if self.result.is_err() {
            json_escape(self.fix)
        } else {
            "null".into()
        };
        format!(
            r#"{{"name":"{}","required":{},"ok":{},"detail":{},"remediation":{}}}"#,
            self.name,
            self.required(),
            self.result.is_ok(),
            json_escape(self.detail()),
            fix
        )
    }
}

fn report(probes: &[Probe], json: bool, verbose: bool) -> ExitCode {
    let healthy = probes.iter().all(|p| !p.required() || p.result.is_ok());
    if json {
        let rows = probes.iter().map(Probe::json).collect::<Vec<_>>().join(",");
        let config = if verbose || !healthy {
            format!(r#","mcp_config":{},"editor":{}"#, MCP_CONFIG.trim(), EDITOR)
        } else {
            String::new()
        };
        println!(r#"{{"ok":{healthy},"probes":[{rows}]{config}}}"#);
    } else {
        for p in probes {
            let status = if p.result.is_ok() {
                "ok"
            } else if p.required() {
                "FAIL"
            } else {
                "advisory"
            };
            println!("[{status}] {}: {}", p.name, p.detail());
            if p.result.is_err() {
                println!("  {}", p.fix);
            }
        }
        if verbose || !healthy {
            println!(
                ".mcp.json\n{}\nEditor settings\n{EDITOR}",
                MCP_CONFIG.trim()
            );
        }
    }
    if healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// The flat std package need not have a lock. Vendored sources live in
// nested packages, including ones that have accidentally lost their lock.
fn stdlib_lock() -> Check {
    let root = loader::resolve_std_root(None)?;
    let mut dirs = vec![root.clone()];
    let mut pins = 0;
    while let Some(dir) = dirs.pop() {
        if dir == root || dir.join(pkg::MANIFEST).exists() || dir.join(pkg::LOCK_FILE).exists() {
            let path = dir.to_str().ok_or("non-UTF-8 std path")?;
            pins += pkg::lock_check_dir(path).map_err(|errors| errors.join("\n"))?;
        }
        let entries = fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for item in entries {
            let entry = item.map_err(|e| e.to_string())?;
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_symlink() {
                return Err(format!(
                    "unexpected symbolic link in std: {}",
                    entry.path().display()
                ));
            }
            if kind.is_dir() && entry.file_name() != "vendor" {
                dirs.push(entry.path());
            }
        }
    }
    if pins == 0 {
        return Err("no SHA-256 entries in std package caiman.lock files".into());
    }
    Ok(format!("{pins} SHA-256 entries verified"))
}

fn ide() -> Check {
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#;
    let mut lsp = LspServer::new(env::current_dir().map_err(|e| e.to_string())?);
    let mut server = mcp::McpServer::new(None, None)?;
    let lsp_ok = lsp.handle_message(init).iter().any(|s| mcp::initialized(s));
    let mcp_ok = server
        .handle_message(init)
        .as_deref()
        .is_some_and(mcp::initialized);
    if lsp_ok && mcp_ok {
        Ok("LSP and MCP initialized".into())
    } else {
        Err(format!(
            "initialize failed (LSP ready: {lsp_ok}, MCP ready: {mcp_ok})"
        ))
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = env::temp_dir().join(format!("caiman-doctor-{}-{nonce}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&path)
            .map_err(|e| format!("cannot create temporary directory: {e}"))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Share one wall-clock budget across compiler invocations and pkg-config.
// Group linker subprocesses with the compiler so a stuck wrapper cannot
// keep writing scratch files after the check has finished.
fn execute(cmd: &mut Command, deadline: Instant) -> Check {
    if Instant::now() >= deadline {
        return Err("probe timed out".into());
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let Ok(result) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
        #[cfg(unix)]
        let _ = Command::new("/bin/kill")
            .args(["-9", &format!("-{pid}")])
            .output();
        #[cfg(windows)]
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
        return Err("probe timed out".into());
    };
    let output = result.map_err(|e| e.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{}: {}",
            output.status,
            stderr.lines().next().unwrap_or("command failed")
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn compiler() -> Result<Vec<String>, String> {
    if let Some(cc) = env::var_os("CC").filter(|v| !v.is_empty()) {
        let raw = cc.to_str().ok_or("CC is not UTF-8")?;
        let args = crate::split_cflags(raw).map_err(|e| e.replace("CAIMAN_CFLAGS", "CC"))?;
        if args.is_empty() {
            return Err("CC is blank".into());
        }
        if args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-E" | "-S" | "-c" | "-M" | "-MM" | "-r" | "-shared" | "-dynamiclib"
            )
        }) {
            return Err(
                "CC must link an executable. Remove flags that change the output type".into(),
            );
        }
        return Ok(args);
    }
    let path = env::var_os("PATH").unwrap_or_default();
    for name in ["cc", "clang", "gcc"] {
        let binary = format!("{name}{}", env::consts::EXE_SUFFIX);
        if env::split_paths(&path).any(|dir| dir.join(&binary).is_file()) {
            return Ok(vec![name.into()]);
        }
    }
    Err("no cc, clang or gcc in PATH".into())
}

struct Toolchain {
    cc: Vec<String>,
    dir: Scratch,
    deadline: Instant,
}

const C11: &str = "_Static_assert(__STDC_VERSION__ >= 201112L, \"need C11\");\nint main(void) {\n    return 0;\n}\n";
const LIBS: &str = r#"#include <openssl/ssl.h>
#include <sqlite3.h>
#include <zlib.h>
int main(void) {
    return OPENSSL_init_ssl(0, 0) && sqlite3_libversion() && zlibVersion() ? 0 : 1;
}
"#;
const SANITIZERS: &str = "extern void __lsan_do_leak_check(void);\nint main(void) { __lsan_do_leak_check(); return 0; }\n";

impl Toolchain {
    fn new(deadline: Instant) -> Result<Self, String> {
        Ok(Self {
            cc: compiler()?,
            dir: Scratch::new()?,
            deadline,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.cc[0]);
        cmd.args(&self.cc[1..]).env("TMPDIR", &self.dir.0);
        cmd
    }

    fn link(&self, name: &str, source: &str, flags: &[String]) -> Result<(), String> {
        let input = self.dir.0.join(format!("{name}.c"));
        let output = self
            .dir
            .0
            .join(format!("{name}{}", env::consts::EXE_SUFFIX));
        fs::write(&input, source).map_err(|e| e.to_string())?;
        execute(
            self.command()
                .arg("-std=c11")
                .arg(&input)
                .args(flags)
                .arg("-o")
                .arg(&output),
            self.deadline,
        )?;
        let metadata = fs::metadata(output).map_err(|e| format!("no linked executable: {e}"))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("compiler produced no executable".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err("compiler output is not executable".into());
            }
        }
        Ok(())
    }

    fn dependencies(&self) -> Check {
        let mut flags = Vec::new();
        if let Some(dir) = env::var_os("OPENSSL_DIR") {
            add_prefix(&mut flags, Path::new(&dir));
        }
        if cfg!(target_os = "macos") {
            let brew = env::var_os("HOMEBREW_PREFIX")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(if cfg!(target_arch = "aarch64") {
                        "/opt/homebrew"
                    } else {
                        "/usr/local"
                    })
                });
            for lib in ["openssl@3", "sqlite", "zlib"] {
                add_prefix(&mut flags, &brew.join("opt").join(lib));
            }
        }
        for pkg in ["openssl", "sqlite3", "zlib"] {
            let cmd = &mut Command::new("pkg-config");
            if let Ok(paths) = execute(
                cmd.args(["--cflags-only-I", "--libs-only-L", pkg]),
                self.deadline,
            ) {
                flags.extend(
                    crate::split_cflags(&paths)?
                        .into_iter()
                        .filter(|v| v.starts_with("-I") || v.starts_with("-L")),
                );
            }
        }
        flags.extend(["-lssl", "-lcrypto", "-lsqlite3", "-lz"].map(String::from));
        self.link("deps", LIBS, &flags)
            .map_err(|why| format!("OpenSSL, SQLite and zlib link check failed ({why})"))?;
        Ok("OpenSSL, SQLite and zlib linked".into())
    }
}

fn add_prefix(flags: &mut Vec<String>, path: &Path) {
    for (arg, sub) in [("-I", "include"), ("-L", "lib")] {
        let dir = path.join(sub);
        if dir.is_dir() {
            flags.push(format!("{arg}{}", dir.display()));
        }
    }
}

fn native(deadline: Instant) -> [Check; 3] {
    let tools = match Toolchain::new(deadline) {
        Ok(t) => t,
        Err(e) => return [Err(e.clone()), Err(e.clone()), Err(e)],
    };
    thread::scope(|scope| {
        let compiler = scope.spawn(|| tools.link("c11", C11, &[]));
        let deps = scope.spawn(|| tools.dependencies());
        let san =
            scope.spawn(|| tools.link("san", SANITIZERS, &["-fsanitize=address,undefined".into()]));
        let version = execute(tools.command().arg("--version"), deadline)
            .ok()
            .and_then(|s| s.lines().next().map(str::to_owned))
            .unwrap_or_else(|| tools.cc[0].clone());
        let cc = compiler
            .join()
            .unwrap()
            .map(|_| format!("{version} (C11 linked)"));
        let sanitizer = if version.contains("Apple clang") {
            Err("Apple clang lacks LeakSanitizer".into())
        } else {
            san.join()
                .unwrap()
                .map(|_| "ASan, UBSan and LeakSanitizer linked".into())
        };
        [cc, deps.join().unwrap(), sanitizer]
    })
}

fn install_commands() -> [&'static str; 3] {
    match env::consts::OS {
        "macos" => [
            "Check CC or run xcode-select --install",
            "brew install openssl@3 sqlite zlib",
            "brew install llvm\n  export CC=\"$(brew --prefix llvm)/bin/clang\"",
        ],
        "windows" => [
            "Check CC or run pacman -S mingw-w64-ucrt-x86_64-gcc",
            "pacman -S mingw-w64-ucrt-x86_64-{openssl,sqlite3,zlib}",
            "Use a compiler with sanitizer runtimes",
        ],
        _ if Path::new("/etc/redhat-release").exists() => [
            "Check CC or run sudo dnf install gcc clang",
            "sudo dnf install openssl-devel sqlite-devel zlib-devel",
            "sudo dnf install libasan libubsan liblsan",
        ],
        _ if Path::new("/etc/arch-release").exists() => [
            "Check CC or run sudo pacman -S base-devel clang",
            "sudo pacman -S openssl sqlite zlib",
            "sudo pacman -S compiler-rt",
        ],
        _ => [
            "Check CC or run sudo apt-get install build-essential clang",
            "sudo apt-get install libssl-dev libsqlite3-dev zlib1g-dev",
            "sudo apt-get install libclang-rt-dev",
        ],
    }
}

/// Run all five checks and return failure only for missing required tools.
pub fn main(args: &[String]) -> ExitCode {
    let deadline = Instant::now() + Duration::from_millis(930);
    let (mut json, mut verbose) = (false, false);
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--verbose" => verbose = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => {
                eprintln!("unknown option `{arg}`\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    // Reading a broken SDK mounted on a remote filesystem can block.
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(stdlib_lock());
    });
    let editor = thread::spawn(ide);
    let [cc, deps, san] = native(deadline);
    let locks = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| Err("caiman.lock check timed out".into()));
    let editor = editor.join().unwrap();
    let [cc_fix, deps_fix, san_fix] = install_commands();
    let probes = [
        Probe {
            name: "stdlib_lock",
            result: locks,
            fix: "Set or unset CAIMAN_STD_ROOT, or reinstall the SDK to restore caiman.lock files",
        },
        Probe {
            name: "c11_compiler",
            result: cc,
            fix: cc_fix,
        },
        Probe {
            name: "c_system_deps",
            result: deps,
            fix: deps_fix,
        },
        Probe {
            name: "sanitizers",
            result: san,
            fix: san_fix,
        },
        Probe {
            name: "ide_lsp_mcp",
            result: editor,
            fix: "Reinstall the SDK and check the editor configuration",
        },
    ];
    report(&probes, json, verbose)
}
