//! Exercise the SDK and prototype drivers from an empty project.
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const SDK: &str = env!("CARGO_BIN_EXE_caiman");
const PROTO: &str = env!("CARGO_BIN_EXE_caiman-proto");

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("doctor-{tag}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("temp")).unwrap();
        Self(path)
    }

    fn cmd(&self, bin: &str) -> Command {
        let mut cmd = Command::new(bin);
        cmd.arg("doctor")
            .current_dir(&self.0)
            .env("TMPDIR", self.0.join("temp"))
            .env("TMP", self.0.join("temp"))
            .env_remove("CAIMAN_STD_ROOT")
            .env_remove("CC");
        cmd
    }

    fn run(&self, cmd: &mut Command, code: i32) -> String {
        let Output {
            status,
            stdout,
            stderr,
        } = cmd.output().unwrap();
        let stdout = String::from_utf8(stdout).unwrap();
        assert_eq!(
            status.code(),
            Some(code),
            "{stdout}\n{}",
            String::from_utf8_lossy(&stderr)
        );
        assert!(fs::read_dir(self.0.join("temp")).unwrap().next().is_none());
        stdout
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_json(report: &str, assertions: &str) {
    let mut child = Command::new("python3")
        .args([
            "-c",
            &format!(
                r#"
import json, sys
d = json.load(sys.stdin)
assert type(d["ok"]) is bool
assert [p["name"] for p in d["probes"]] == [
    "stdlib_lock", "c11_compiler", "c_system_deps", "sanitizers", "ide_lsp_mcp"
]
for p in d["probes"]:
    assert p["required"] is (p["name"] != "sanitizers")
    assert type(p["ok"]) is bool and p["detail"]
    if not p["ok"]: assert p["remediation"]
failures = [p["name"] for p in d["probes"] if p["required"] and not p["ok"]]
assert d["ok"] == (not failures)
{assertions}
"#
            ),
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(report.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "{report}");
}

#[test]
fn healthy_json_and_text_within_one_second() {
    let scratch = Scratch::new("healthy");
    let start = Instant::now();
    let json = scratch.run(scratch.cmd(SDK).arg("--json"), 0);
    assert!(
        start.elapsed() <= Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    check_json(
        &json,
        "assert d['ok'] and 'SHA-256' in d['probes'][0]['detail']",
    );
    let start = Instant::now();
    let text = scratch.run(scratch.cmd(PROTO).arg("--verbose"), 0);
    assert!(
        start.elapsed() <= Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert!(
        text.contains("ide_lsp_mcp")
            && text.contains("mcpServers")
            && text.contains("caiman.lsp.path")
    );
}

#[test]
fn invalid_cc_has_platform_remediation() {
    let scratch = Scratch::new("cc");
    let out = scratch.run(scratch.cmd(SDK).env("CC", "/nonexistent/cc"), 1);
    assert!(out.contains("CC") && out.contains(".mcp.json"), "{out}");
    if cfg!(target_os = "macos") {
        assert!(out.contains("xcode-select --install"));
    } else if cfg!(target_os = "linux") {
        assert!(out.contains("install") || out.contains("pacman -S"));
    }
    // A compiler can return success after preprocessing or writing an object.
    for cc in ["cc -c", "cc -E", "cc -S"] {
        let json = scratch.run(scratch.cmd(SDK).env("CC", cc).arg("--json"), 1);
        check_json(&json, "assert not d['probes'][1]['ok']");
    }
    scratch.run(scratch.cmd(SDK).arg("--bogus"), 2);
}

#[test]
fn empty_std_override_stops_discovery() {
    let scratch = Scratch::new("std");
    let out = scratch.run(scratch.cmd(SDK).env("CAIMAN_STD_ROOT", &scratch.0), 1);
    assert!(
        out.contains("CAIMAN_STD_ROOT") && out.contains("caiman.lock"),
        "{out}"
    );
}

#[test]
fn corrupt_or_missing_nested_lock_fails() {
    let scratch = Scratch::new("lock");
    let nested = scratch.0.join("sub");
    fs::create_dir_all(nested.join("vendor")).unwrap();
    fs::write(scratch.0.join("caiman.toml"), "package = \"std\"\n").unwrap();
    fs::write(nested.join("caiman.toml"), "package = \"sub\"\n").unwrap();
    fs::write(nested.join("vendor/a.c"), b"changed").unwrap();
    let mut cmd = scratch.cmd(SDK);
    cmd.env("CAIMAN_STD_ROOT", &scratch.0)
        .env("CC", "/nonexistent/cc")
        .arg("--json");
    for content in [
        None,
        Some("bad lock\n".to_owned()),
        Some(format!("# caiman-lock 1\n{}  vendor/a.c\n", "0".repeat(64))),
    ] {
        if let Some(text) = content {
            fs::write(nested.join("caiman.lock"), text).unwrap();
        }
        let json = scratch.run(&mut cmd, 1);
        check_json(
            &json,
            "assert not d['probes'][0]['ok'] and 'caiman.lock' in d['probes'][0]['detail']",
        );
    }
}

#[cfg(unix)]
#[test]
fn missing_sanitizers_are_advisory() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("advisory");
    let wrapper = scratch.0.join("mycc");
    fs::write(
        &wrapper,
        "#!/bin/sh\ncase \"$*\" in *-fsanitize=*) exit 1;; esac\nexec cc \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let json = scratch.run(
        scratch
            .cmd(SDK)
            .arg("--json")
            .arg("--verbose")
            .env("CC", &wrapper),
        0,
    );
    check_json(&json, "assert d['ok'] and not d['probes'][3]['ok']\nassert d['mcp_config']['mcpServers']['caiman']['args'] == ['mcp']");
    fs::write(
        &wrapper,
        "#!/bin/sh\ncase \"$*\" in *-lsqlite3*) exit 1;; esac\nexec cc \"$@\"\n",
    )
    .unwrap();
    let json = scratch.run(scratch.cmd(PROTO).arg("--json").env("CC", &wrapper), 1);
    check_json(
        &json,
        "assert d['probes'][1]['ok'] and not d['probes'][2]['ok']",
    );
}
