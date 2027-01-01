//! Out-of-tree integration tests for `new`, `check`, `build`, `proto`, `index`, `explain`,
//! `search`, and `mcp` (`B-2532` and `RN-D5-4`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let p = std::env::temp_dir().join(format!("caiman_sdk_oot_{}_{}_{}", tag, std::process::id(), nanos));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create temp dir");
        Self { path: p }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn oot_cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(cwd)
        .env_remove("CAIMAN_STD_ROOT")
        .env_remove("CAIMAN_RUNTIME_ROOT")
        .env_remove("CAIMAN_TRACE");
    cmd
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn assert_publish_audit_clean(dir: &Path) {
    let script = repo_root().join("tools").join("publish_audit.sh");
    let out = Command::new("bash")
        .arg(&script)
        .arg("--tree")
        .arg(dir)
        .arg("--no-gitleaks")
        .output()
        .expect("run publish_audit.sh");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "publish_audit failed on {}:\nstdout:\n{}\nstderr:\n{}",
        dir.display(),
        stdout,
        stderr
    );
    assert!(
        stdout.contains("TOTAL=0"),
        "expected TOTAL=0 on {}, got:\n{}",
        dir.display(),
        stdout
    );
}

#[test]
fn out_of_tree_ddd_service_template_check_test_build_and_pii_firewall() {
    let tmp = TempDir::new("ddd");
    let proj = tmp.path.join("my_ddd");

    // Default template is ddd-service
    let out = oot_cmd(&tmp.path)
        .args(["new", proj.to_str().unwrap()])
        .output()
        .expect("caiman new");
    assert!(out.status.success(), "new failed: {}", String::from_utf8_lossy(&out.stderr));

    assert_publish_audit_clean(&proj);

    // check --lint-deny (auto-discovers app/main.cm and accepts flags in either order)
    let chk = oot_cmd(&proj)
        .args(["check", "--lint-deny", "app/main.cm"])
        .output()
        .expect("check");
    assert!(chk.status.success(), "check failed: {}", String::from_utf8_lossy(&chk.stderr));

    let chk_json = oot_cmd(&proj)
        .args(["check", "--diagnostics=json", "--lint-deny"])
        .output()
        .expect("check json");
    assert!(chk_json.status.success(), "check json failed: {}", String::from_utf8_lossy(&chk_json.stderr));

    // test --seed 42
    let tst = oot_cmd(&proj)
        .args(["test", "--seed", "42"])
        .output()
        .expect("test --seed 42");
    assert!(
        tst.status.success(),
        "test --seed 42 failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&tst.stdout),
        String::from_utf8_lossy(&tst.stderr)
    );

    // build --release
    let bin_out = proj.join("build").join("ddd_svc");
    let bld = oot_cmd(&proj)
        .args(["build", "--release", "-o", bin_out.to_str().unwrap(), "app/main.cm"])
        .output()
        .expect("build --release");
    assert!(
        bld.status.success(),
        "build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&bld.stdout),
        String::from_utf8_lossy(&bld.stderr)
    );
    assert!(bin_out.is_file(), "built binary missing");

    let run = Command::new(&bin_out).output().expect("run built ddd binary");
    assert!(run.status.success());
    let run_stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run_stdout.contains("status 200"), "unexpected output: {}", run_stdout);
    assert!(run_stdout.contains("****9901"), "expected masked contact in {}", run_stdout);
    assert!(!run_stdout.contains("cust-ref-9901"), "raw PII leaked in {}", run_stdout);

    // Negative check: raw Classified[Str] write to WireResponse or print must fail with E1401 / E0406
    let leak_cm = proj.join("app").join("leak_probe.cm");
    std::fs::write(
        &leak_cm,
        "import std.classified;\nimport std.ctx.ctx;\nimport domain.order;\nimport ports.repo;\nimport application.service;\nimport adapters.inmem_repo;\nimport app.middleware;\npub fn bad(): WireResponse {\n    let p = classify(\"4111111111111111\");\n    WireResponse { status: 200, request_id: 1, summary: p }\n}\npub fn main() { print(1); }\n",
    )
    .unwrap();
    let leak_chk = oot_cmd(&proj)
        .args(["check", "--diagnostics=json", "app/leak_probe.cm"])
        .output()
        .expect("leak check");
    let leak_err = String::from_utf8_lossy(&leak_chk.stderr);
    assert_eq!(leak_chk.status.code(), Some(1), "unexpected leak check output: {}", leak_err);
    assert!(
        leak_err.contains("E1401") || leak_err.contains("E0406"),
        "expected E1401/E0406 on PII wire write, got: {}",
        leak_err
    );
}

#[test]
fn out_of_tree_grpc_cli_and_clib_templates() {
    let tmp = TempDir::new("templates");

    // 1. grpc-service
    let grpc_dir = tmp.path.join("grpc_svc");
    assert!(oot_cmd(&tmp.path)
        .args(["new", grpc_dir.to_str().unwrap(), "--template", "grpc-service"])
        .status()
        .unwrap()
        .success());
    assert_publish_audit_clean(&grpc_dir);
    assert!(oot_cmd(&grpc_dir)
        .args(["proto", "check", "proto/service.proto"])
        .status()
        .unwrap()
        .success());
    let proto_out = grpc_dir.join("gen_proto");
    assert!(oot_cmd(&grpc_dir)
        .args(["proto", "generate", "proto/service.proto", "--out", proto_out.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    assert!(oot_cmd(&grpc_dir)
        .args(["check", "--lint-deny", "app/main.cm"])
        .status()
        .unwrap()
        .success());
    assert!(oot_cmd(&grpc_dir)
        .args(["test", "--seed", "42"])
        .status()
        .unwrap()
        .success());
    let grpc_bin = grpc_dir.join("build").join("grpc_app");
    assert!(oot_cmd(&grpc_dir)
        .args(["build", "--release", "-o", grpc_bin.to_str().unwrap(), "app/main.cm"])
        .status()
        .unwrap()
        .success());
    let grpc_run = Command::new(&grpc_bin).output().unwrap();
    assert!(grpc_run.status.success());
    assert!(String::from_utf8_lossy(&grpc_run.stdout).contains("grpc ok ****9876"));

    // 2. cli
    let cli_dir = tmp.path.join("cli_app");
    assert!(oot_cmd(&tmp.path)
        .args(["new", cli_dir.to_str().unwrap(), "--template=cli"])
        .status()
        .unwrap()
        .success());
    assert_publish_audit_clean(&cli_dir);
    assert!(oot_cmd(&cli_dir)
        .args(["check", "--lint-deny"])
        .status()
        .unwrap()
        .success());
    assert!(oot_cmd(&cli_dir)
        .args(["test", "--seed", "42"])
        .status()
        .unwrap()
        .success());
    let cli_bin = cli_dir.join("build").join("cli_app");
    assert!(oot_cmd(&cli_dir)
        .args(["build", "--release", "-o", cli_bin.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    let cli_run = Command::new(&cli_bin).output().unwrap();
    assert!(cli_run.status.success());
    assert!(String::from_utf8_lossy(&cli_run.stdout).contains("checksum"));

    // 3. c-lib
    let clib_dir = tmp.path.join("clib_pkg");
    assert!(oot_cmd(&tmp.path)
        .args(["new", clib_dir.to_str().unwrap(), "--template", "c-lib"])
        .status()
        .unwrap()
        .success());
    assert_publish_audit_clean(&clib_dir);
    assert!(oot_cmd(&clib_dir)
        .args(["check", "--lint-deny", "src/lib.cm"])
        .status()
        .unwrap()
        .success());
    assert!(oot_cmd(&clib_dir)
        .args(["test", "--seed", "42"])
        .status()
        .unwrap()
        .success());
    let clib_out = clib_dir.join("build_clib");
    assert!(oot_cmd(&clib_dir)
        .args([
            "build",
            "--release",
            "--emit-c-lib",
            "--out-dir",
            clib_out.to_str().unwrap(),
            "src/lib.cm"
        ])
        .status()
        .unwrap()
        .success());
    let h_text = std::fs::read_to_string(clib_out.join("lib.h")).expect("lib.h generated");
    assert!(h_text.contains("clib_add") && h_text.contains("clib_hash_text"), "unexpected lib.h:\n{}", h_text);
    assert!(clib_out.join("lib.c").is_file(), "lib.c generated");
}

#[test]
fn index_explain_and_search_cli_work_out_of_tree() {
    let tmp = TempDir::new("index");

    let idx1 = oot_cmd(&tmp.path).args(["index", "--json"]).output().unwrap();
    let idx2 = oot_cmd(&tmp.path).args(["index", "--json"]).output().unwrap();
    assert!(idx1.status.success(), "index failed: {}", String::from_utf8_lossy(&idx1.stderr));
    assert_eq!(idx1.stdout, idx2.stdout, "caiman index --json must be deterministic");
    let idx_str = String::from_utf8_lossy(&idx1.stdout);
    assert!(idx_str.contains("\"format\": \"caiman-index/1\""));
    assert!(idx_str.contains("\"E0102\"") && idx_str.contains("\"manual_try\""));

    let exp = oot_cmd(&tmp.path).args(["explain", "--json", "E0102"]).output().unwrap();
    assert!(exp.status.success());
    assert!(String::from_utf8_lossy(&exp.stdout).contains("\"E0102\""));

    let exp_adv = oot_cmd(&tmp.path).args(["explain", "manual_try"]).output().unwrap();
    assert!(exp_adv.status.success());
    assert!(String::from_utf8_lossy(&exp_adv.stdout).contains("manual_try"));

    let exp_missing = oot_cmd(&tmp.path).args(["explain", "E9999"]).output().unwrap();
    assert_eq!(exp_missing.status.code(), Some(1));

    let srch = oot_cmd(&tmp.path)
        .args(["search", "--json", "--module", "std.classified", "cls_mask_last"])
        .output()
        .unwrap();
    assert!(srch.status.success(), "search failed: {}", String::from_utf8_lossy(&srch.stderr));
    assert!(String::from_utf8_lossy(&srch.stdout).contains("cls_mask_last"));
}

#[test]
fn mcp_stdio_conformance_sandbox_and_latency_ratchet() {
    let tmp = TempDir::new("mcp");
    let proj = tmp.path.join("ws");
    assert!(oot_cmd(&tmp.path)
        .args(["new", proj.to_str().unwrap(), "--template", "ddd-service"])
        .status()
        .unwrap()
        .success());

    let mut child = oot_cmd(&tmp.path)
        .args(["mcp", "--root", proj.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    fn send_recv(
        stdin: &mut std::process::ChildStdin,
        reader: &mut BufReader<std::process::ChildStdout>,
        msg: &str,
    ) -> String {
        writeln!(stdin, "{}", msg).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).expect("read mcp response");
        line
    }

    let init_resp = send_recv(&mut stdin, &mut reader, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    assert!(init_resp.contains("\"protocolVersion\":\"2024-11-05\""), "{}", init_resp);

    // Notification should produce no output; follow immediately with ping id=2
    writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#).unwrap();
    stdin.flush().unwrap();
    let ping_resp = send_recv(&mut stdin, &mut reader, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
    assert!(ping_resp.contains("\"id\":2"), "{}", ping_resp);

    let res_list = send_recv(&mut stdin, &mut reader, r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#);
    assert!(res_list.contains("caiman://skill/author"), "{}", res_list);

    let res_read = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"caiman://skill/author"}}"#,
    );
    assert!(res_read.contains("Caiman Authoring Skill"), "{}", res_read);

    let tools_list = send_recv(&mut stdin, &mut reader, r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#);
    for tool_name in [
        "caiman_check",
        "caiman_explain_error",
        "caiman_search_std",
        "caiman_complete_at",
        "caiman_type_at",
        "caiman_audit",
        "caiman_proto_preview",
        "caiman_test_sim",
    ] {
        assert!(tools_list.contains(tool_name), "missing tool {} in {}", tool_name, tools_list);
    }

    // Path sandbox check: traversal outside --root must be rejected with -32602
    let esc_resp = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"caiman_check","arguments":{"path":"../../etc/passwd"}}}"#,
    );
    assert!(esc_resp.contains("-32602"), "expected sandbox error -32602, got {}", esc_resp);

    // Tool checks
    let chk_ok = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"caiman_check","arguments":{"path":"app/main.cm","lint_deny":true}}}"#,
    );
    assert!(chk_ok.contains("\"ok\":true"), "{}", chk_ok);

    let chk_bad = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"caiman_check","arguments":{"source":"pub fn main() { let x: Int = true; print(x); }"}}}"#,
    );
    assert!(chk_bad.contains("\"ok\":false") && chk_bad.contains("E1401"), "{}", chk_bad);

    let exp = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"caiman_explain_error","arguments":{"code":"E0102"}}}"#,
    );
    assert!((exp.contains("\"found\": true") || exp.contains("\"found\":true")) && exp.contains("E0102"), "{}", exp);

    let srch = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"caiman_search_std","arguments":{"query":"cls_mask_last","module":"std.classified"}}}"#,
    );
    assert!(srch.contains("cls_mask_last"), "{}", srch);

    let typ = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"caiman_type_at","arguments":{"path":"app/main.cm","line":18}}}"#,
    );
    assert!(typ.contains("\"id\":11") && !typ.contains("\"error\":"), "{}", typ);

    let comp = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"caiman_complete_at","arguments":{"source":"enum E { A, B }\nfn f(e: E): Int {\n  match e {\n    E::A => 1,\n    \n  }\n}","line":5,"column":5}}}"#,
    );
    assert!(comp.contains("\"id\":12") && comp.contains("E::B"), "{}", comp);

    let aud = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"caiman_audit","arguments":{"path":"app/main.cm"}}}"#,
    );
    assert!(aud.contains("caiman-audit/1"), "{}", aud);

    let proto = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"caiman_proto_preview","arguments":{"source":"syntax = \"proto3\";\npackage demo.v1;\nmessage Ping { int64 id = 1; }\n"}}}"#,
    );
    assert!(proto.contains("\"ok\":true") && proto.contains("_codec.cm"), "{}", proto);

    let sim1 = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"caiman_test_sim","arguments":{"source":"pub fn main() { print(123); }","seed":42}}}"#,
    );
    let sim2 = send_recv(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"caiman_test_sim","arguments":{"source":"pub fn main() { print(123); }","seed":42}}}"#,
    );
    assert!(sim1.contains("\"ok\":true") && sim1.contains("trace_hash"), "{}", sim1);
    let extract_hash = |s: &str| -> String {
        let idx = s.find("trace_hash").unwrap();
        s[idx..].chars().skip(13).take(16).collect()
    };
    assert_eq!(extract_hash(&sim1), extract_hash(&sim2), "seeded MCP sim must be deterministic");

    // RN-D5-4 latency ratchet: warm MCP calls p95 < 50 ms
    let mut latencies_ms = Vec::new();
    let probes = [
        r#"{"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"name":"caiman_check","arguments":{"path":"app/main.cm","lint_deny":true}}}"#,
        r#"{"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"name":"caiman_explain_error","arguments":{"code":"E1401"}}}"#,
        r#"{"jsonrpc":"2.0","id":102,"method":"tools/call","params":{"name":"caiman_search_std","arguments":{"query":"Bytes -> Int"}}}"#,
        r#"{"jsonrpc":"2.0","id":103,"method":"tools/call","params":{"name":"caiman_type_at","arguments":{"path":"app/main.cm","line":18}}}"#,
    ];
    for round in 0..5 {
        for req in probes {
            let t0 = Instant::now();
            let resp = send_recv(&mut stdin, &mut reader, req);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(!resp.contains("\"error\":"), "round {} probe failed: {}", round, resp);
            latencies_ms.push(elapsed_ms);
        }
    }
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p95_idx = ((latencies_ms.len() * 95) / 100).min(latencies_ms.len() - 1);
    let p95 = latencies_ms[p95_idx];
    assert!(p95 < 50.0, "RN-D5-4 failed: p95 = {:.2} ms (latencies={:?})", p95, latencies_ms);

    drop(stdin);
    let status = child.wait().expect("wait mcp");
    assert!(status.success(), "mcp exited with {:?}", status);
}
