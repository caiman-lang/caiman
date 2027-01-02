//! Run the installed SDK interface from clean workspaces. Use Python's JSON
//! decoder to validate wire data independently of the SDK's own encoder.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SDK: &str = env!("CARGO_BIN_EXE_caiman");
const PROTO: &str = env!("CARGO_BIN_EXE_caiman-proto");
const FIRST: &str = include_str!("../../docs/recipes/001-read-file-by-lines.md");

struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("caiman_onboarding_{label}_{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn cmd(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.0)
            .env_remove("CAIMAN_STD_ROOT")
            .env_remove("CAIMAN_RUNTIME_ROOT");
        cmd
    }

    fn sdk(&self, args: &[&str]) -> String {
        ok(self.cmd(SDK).args(args))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn ok(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn check_json(text: &str, assertions: &str) {
    let script = format!("import json, pathlib, sys\ndocs = pathlib.Path('docs')\nd = json.load(sys.stdin)\n{assertions}");
    let mut child = Command::new("python3")
        .args(["-c", &script])
        .current_dir(repo())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "{assertions}");
}

#[test]
fn list_search_show_offline_and_errors() {
    let tmp = Temp::new("cli");
    let list = tmp.sdk(&["recipe"]);
    assert_eq!(list, tmp.sdk(&["recipe", "list"]));
    assert!(
        list.contains("001-read-file-by-lines")
            && list.contains("021-distributed-fanout-backpressure")
    );
    check_json(
        &tmp.sdk(&["recipe", "list", "--json"]),
        r#"
files = sorted((docs / "recipes").glob("[0-9][0-9][0-9]-*.md"))
rows = d["recipes"]
assert len(rows) == len(files) >= 21
for i in range(len(files)):
    r, file = rows[i], files[i]
    assert r["id"] == file.stem and r["slug"] == file.stem[4:]
    assert r["title"] and r["goal"] and r["tags"]
    assert r["markdown"] == file.read_text(encoding="utf8")
"#,
    );
    for key in ["001", "read-file-by-lines", "001-read-file-by-lines"] {
        assert_eq!(tmp.sdk(&["recipe", "show", key]), FIRST);
    }
    check_json(
        &ok(tmp.cmd(PROTO).args(["recipe", "--json", "show", "001"])),
        r#"assert d["markdown"] == (docs / "recipes/001-read-file-by-lines.md").read_text(encoding="utf8")"#,
    );
    let search = tmp.sdk(&["recipe", "search", "FILE lines"]);
    assert!(search.contains(FIRST));
    check_json(
        &tmp.sdk(&["recipe", "search", "io_line_", "--json"]),
        r#"assert d["recipes"][0]["slug"] == "read-file-by-lines""#,
    );
    assert_eq!(
        tmp.sdk(&["recipe", "search", "no-such-topic", "--json"])
            .trim(),
        r#"{"recipes":[]}"#
    );
    for (args, code) in [
        (vec!["show", "../README.md"], 1),
        (vec!["show", "000"], 1),
        (vec!["show"], 2),
        (vec!["search", " "], 2),
        (vec!["list", "--json", "--json"], 2),
    ] {
        let out = tmp.cmd(SDK).arg("recipe").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code));
        assert!(!out.stderr.is_empty() && out.stdout.is_empty());
    }
}

#[test]
fn standalone_binary_and_installed_catalog_extension() {
    let tmp = Temp::new("relocated");
    let bin = tmp.0.join("bin").join(Path::new(SDK).file_name().unwrap());
    fs::create_dir(tmp.0.join("bin")).unwrap();
    fs::copy(SDK, &bin).unwrap();
    let list = ok(tmp.cmd(&bin).args(["recipe", "list"]));
    assert_eq!(list.lines().collect::<Vec<_>>().len(), 21);
    assert_eq!(ok(tmp.cmd(&bin).args(["recipe", "show", "001"])), FIRST);
    let dir = tmp.0.join("share/caiman/docs/recipes");
    fs::create_dir_all(&dir).unwrap();
    let next = dir.join("099-extension.md");
    fs::write(dir.join("INDEX.md"), "index").unwrap();
    fs::write(&next, FIRST).unwrap();
    assert_eq!(ok(tmp.cmd(&bin).args(["recipe", "show", "099"])), FIRST);
    assert_eq!(
        ok(tmp.cmd(&bin).args(["recipe", "list"]))
            .lines()
            .collect::<Vec<_>>()
            .len(),
        22
    );
    fs::write(&next, FIRST.split_once("Fix diff:").unwrap().0).unwrap();
    let failed = tmp
        .cmd(&bin)
        .args(["recipe", "show", "099"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed.stderr).starts_with("error: incomplete recipe"));
    // Exact lookup only opens candidates, even if another document is corrupt.
    assert_eq!(ok(tmp.cmd(&bin).args(["recipe", "show", "001"])), FIRST);
    fs::write(dir.join("001-new-example.md"), FIRST).unwrap();
    let ambiguous = tmp
        .cmd(&bin)
        .args(["recipe", "show", "001"])
        .output()
        .unwrap();
    assert_eq!(ambiguous.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("ambiguous recipe"));
    assert_eq!(
        ok(tmp.cmd(&bin).args(["recipe", "show", "001-new-example"])),
        FIRST
    );
}

#[test]
fn recipe_cli_latency() {
    let tmp = Temp::new("timing");
    for args in [&["list"][..], &["search", "json"], &["show", "021"]] {
        for json in [false, true] {
            let mut cmd = tmp.cmd(SDK);
            cmd.arg("recipe").args(args);
            if json {
                cmd.arg("--json");
            }
            ok(&mut cmd);
            let start = Instant::now();
            let out = cmd.output().unwrap();
            let elapsed = start.elapsed();
            assert!(out.status.success() && !out.stdout.is_empty());
            eprintln!("recipe {args:?} json={json} {elapsed:?}");
            if !cfg!(debug_assertions) {
                assert!(
                    elapsed < Duration::from_millis(10),
                    "{cmd:?} took {elapsed:?}"
                );
            }
        }
    }
}

#[test]
fn mcp_catalog_search_validation_and_latency() {
    let tmp = Temp::new("mcp");
    let mut child = tmp
        .cmd(SDK)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.as_mut().unwrap());
    let mut send = |request: &str| {
        writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut buf = String::new();
        assert!(reader.read_line(&mut buf).unwrap() > 0);
        buf
    };
    let tools = send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    assert!(tools.contains("caiman_search_recipes") && tools.contains("caiman_search_std"));
    let resources = send(r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#);
    assert!(
        resources.contains("caiman://recipes/index") && resources.contains("caiman://skill/author")
    );
    check_json(
        &send(
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"caiman://recipes/index"}}"#,
        ),
        r#"
entry = d["result"]["contents"][0]
assert entry["mimeType"] == "application/json"
assert len(json.loads(entry["text"])["recipes"]) >= 21
"#,
    );
    check_json(
        &send(
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"caiman://skill/author"}}"#,
        ),
        r#"assert d["result"]["contents"][0]["text"] == (docs / "CAIMAN_AUTHOR_SKILL.md").read_text(encoding="utf8")"#,
    );
    let request = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"caiman_search_recipes","arguments":{"query":"FILE lines"}}}"#;
    let response = send(request);
    check_json(
        &response,
        r#"
result = d["result"]
assert not result["isError"]
assert json.loads(result["content"][0]["text"]) == result["structuredContent"]
assert result["structuredContent"]["recipes"][0]["markdown"] == (docs / "recipes/001-read-file-by-lines.md").read_text(encoding="utf8")
"#,
    );
    for bad in ["false", "\"\"", "null", "\" \""] {
        assert!(send(&request.replace("\"FILE lines\"", bad)).contains("\"code\":-32602"));
    }
    assert!(send(&request.replace("FILE lines", r"\ud800\u0041")).contains("\"code\":-32700"));
    let mut times = Vec::new();
    for _ in 0..20 {
        let start = Instant::now();
        let reply = send(request);
        times.push(start.elapsed());
        assert_eq!(reply, response);
    }
    times.sort();
    eprintln!("recipe MCP p95 {:?}", times[18]);
    assert!(times[18] < Duration::from_millis(50), "{times:?}");
    assert!(child.wait().unwrap().success());
}

#[test]
fn templates_generate_agent_guide_and_mcp_without_overwriting() {
    let tmp = Temp::new("templates");
    for template in ["ddd-service", "grpc-service", "cli", "c-lib"] {
        tmp.sdk(&["new", template, "--template", template]);
        let root = tmp.0.join(template);
        let guide = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert!(guide.lines().nth(120).is_none());
        for phrase in [
            "borrow",
            "effects",
            "Result",
            "caiman check",
            "caiman test",
            "caiman recipe",
            "caiman audit",
        ] {
            assert!(guide.contains(phrase), "{template}: missing {phrase}");
        }
        check_json(
            &fs::read_to_string(root.join(".mcp.json")).unwrap(),
            r#"assert d["mcpServers"]["caiman"] == {"command":"caiman","args":["mcp"]}"#,
        );
    }
    let existing = tmp.0.join("existing");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join(".mcp.json"), "keep").unwrap();
    assert!(!tmp
        .cmd(SDK)
        .args(["new", "existing"])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        fs::read_to_string(existing.join(".mcp.json")).unwrap(),
        "keep"
    );
    assert!(fs::read_dir(existing).unwrap().nth(1).is_none());
}

#[test]
fn quickstart_examples_compile_and_run_on_both_engines() {
    let tmp = Temp::new("guide");
    let mut lines = include_str!("../../docs/QUICKSTART_30MIN.md").lines();
    let mut example_number = 0;
    while let Some(line) = lines.next() {
        if !matches!(line.trim(), "```cm" | "```caiman" | "```.cm") {
            continue;
        }
        let mut source = String::new();
        loop {
            let line = lines.next().expect("unclosed Caiman example");
            if line.trim() == "```" {
                break;
            }
            source.push_str(line);
            source.push('\n');
        }
        let name = format!("guide{example_number}.cm");
        fs::write(tmp.0.join(&name), source).unwrap();
        tmp.sdk(&["check", &name]);
        tmp.sdk(&["test", &name, "--engine", "both"]);
        let interp = ok(tmp.cmd(PROTO).arg(&name));
        assert_eq!(ok(tmp.cmd(PROTO).args(["--run-c", &name])), interp);
        example_number += 1;
    }
    assert!(example_number > 0);
}

#[test]
fn llms_outputs_are_reproducible_and_publishable() {
    let tmp = Temp::new("llms");
    let script = repo().join("tools/gen_llms_txt.py");
    for subdir in ["a", "b"] {
        ok(tmp.cmd("python3").arg(&script).args(["--out-dir", subdir]));
    }
    for filename in ["llms.txt", "llms-full.txt"] {
        let a = fs::read(tmp.0.join("a").join(filename)).unwrap();
        assert!(!a.is_empty());
        assert_eq!(a, fs::read(tmp.0.join("b").join(filename)).unwrap());
    }
    let full = fs::read_to_string(tmp.0.join("a/llms-full.txt")).unwrap();
    assert!(full.contains(include_str!("../../docs/CAIMAN_AUTHOR_SKILL.md").trim_end()));
    assert!(full.contains("std/ctx"));
    assert!(full.contains(FIRST.trim_end()));
    for section in ["## Program", "## Wrong attempt", "## Fix"] {
        assert!(full.contains(section), "missing {section}");
    }
    let audit = ok(Command::new("bash")
        .current_dir(repo())
        .args(["tools/publish_audit.sh", "--tree"])
        .arg(&tmp.0)
        .arg("--no-gitleaks"));
    assert!(audit.contains("TOTAL=0"), "{audit}");
}

#[test]
fn mcp_rejects_corrupt_transport_without_partial_results() {
    let tmp = Temp::new("transport");
    let request = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let framed = |size: usize, body: &[u8]| {
        let mut data = format!("Content-Length: {size}\r\n\r\n").into_bytes();
        data.extend_from_slice(body);
        data
    };
    let run = |bytes: &[u8]| {
        let mut child = tmp
            .cmd(SDK)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
        child.wait_with_output().unwrap()
    };
    let valid = run(&framed(request.len(), request));
    assert!(valid.status.success());
    assert!(String::from_utf8(valid.stdout)
        .unwrap()
        .contains(r#""result":{}"#));
    for input in [
        framed(request.len() + 1, request),
        framed(1, &[0xff]),
        framed(16 * 1024 * 1024 + 1, b""),
        Vec::from(b"Content-Length: 3\r\n"),
        Vec::from(b"Content-Length: oops\r\n\r\n"),
        Vec::from(b"Content-Length: 1\r\nContent-Length: 2\r\n\r\n{}"),
        vec![b' '; 16 * 1024 * 1024 + 1],
    ] {
        let result = run(&input);
        let response = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(1), "{response}");
        assert!(response.contains(r#""error":"#) && !response.contains(r#""result":"#));
    }
}
