//! Auditor DX lenses & `P-LSP-2` single-source-of-truth parity tests (`B-2540`).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

struct LspHarness {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: i64,
}

impl LspHarness {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(BIN)
            .args(["lsp", "--stdio", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn caiman-proto lsp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        Self {
            child,
            stdin,
            reader: BufReader::new(stdout),
            next_id: 1,
        }
    }

    fn send_raw(&mut self, body: &str) {
        let hdr = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stdin.write_all(hdr.as_bytes()).unwrap();
        self.stdin.write_all(body.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read_frame(&mut self) -> String {
        let mut content_len: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF from caiman lsp");
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                if k.trim().eq_ignore_ascii_case("Content-Length") {
                    content_len = Some(v.trim().parse().unwrap());
                }
            }
        }
        let len = content_len.expect("Content-Length header");
        let mut buf = vec![0u8; len];
        self.reader.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    fn request(&mut self, method: &str, params_json: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        let msg = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"method\":\"{}\",\"params\":{}}}",
            id, method, params_json
        );
        self.send_raw(&msg);
        let needle = format!("\"id\":{}", id);
        loop {
            let frame = self.read_frame();
            if frame.contains(&needle) {
                return frame;
            }
        }
    }

    fn notify_and_wait_diag(&mut self, method: &str, params_json: &str) -> String {
        let msg = format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":\"{}\",\"params\":{}}}",
            method, params_json
        );
        self.send_raw(&msg);
        loop {
            let frame = self.read_frame();
            if frame.contains("textDocument/publishDiagnostics") {
                return frame;
            }
        }
    }

    fn shutdown(mut self) {
        let _ = self.request("shutdown", "null");
        self.send_raw("{\"jsonrpc\":\"2.0\",\"method\":\"exit\",\"params\":null}");
        let st = self.child.wait().unwrap();
        assert!(st.success(), "lsp exit status: {:?}", st);
    }
}

fn jstr(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn uri_of(p: &Path) -> String {
    format!("file://{}", p.to_string_lossy().replace('\\', "/"))
}

#[test]
fn auditor_lenses_match_cli_audit_and_emit_allocs_with_zero_pii_leaks() {
    let root = std::env::temp_dir().join(format!("caiman_lsp_audit_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = std::fs::canonicalize(&root).unwrap();

    let file = root.join("audit_target.cm");
    let pii_literal = "sensitive-pii-fixture-value-991";
    let src = format!(
        "\
import std.classified;
fn emit_event(tag: Str): Int with Clock {{
    let ts = now();
    let _ = tag;
    ts
}}
fn loop_work(n: Int): Int {{
    var i = 0;
    var acc = 0;
    while i < n {{
        let buf = bytes_new(16);
        acc = acc + bytes_len(buf);
        i = i + 1;
    }}
    acc
}}
fn clean_loop(n: Int): Int {{
    var i = 0;
    var acc = 0;
    while i < n {{
        acc = acc + i;
        i = i + 1;
    }}
    acc
}}
pub fn main() with Clock, Suspend {{
    let audit_ch = channel(4, Block);
    let pii_field = classify(\"{}\");
    let revealed = match cls_reveal_str(pii_field, audit_ch, 1, 1, 1, 1) {{
        Ok(s) => s,
        Err(e) => \"refused\",
    }};
    let x = loop_work(2) + clean_loop(3) + emit_event(revealed);
    print(x);
}}
test \"smoke_audit\" {{
    check clean_loop(3) == 3;
}}
",
        pii_literal
    );
    std::fs::write(&file, &src).unwrap();
    let uri = uri_of(&file);

    // Ground truth from CLI `--audit --json` and `--emit-allocs --json`
    let audit_out = Command::new(BIN).args(["--audit", "--json"]).arg(&file).output().unwrap();
    assert!(audit_out.status.success(), "{}", String::from_utf8_lossy(&audit_out.stderr));
    let audit_json = String::from_utf8_lossy(&audit_out.stdout);
    assert!(audit_json.contains("\"kind\": \"reveal\""), "{}", audit_json);

    let allocs_out = Command::new(BIN).args(["--emit-allocs", "--json"]).arg(&file).output().unwrap();
    assert!(allocs_out.status.success(), "{}", String::from_utf8_lossy(&allocs_out.stderr));
    let allocs_json = String::from_utf8_lossy(&allocs_out.stdout);
    assert!(allocs_json.contains("\"kind\": \"bytes_new\""), "{}", allocs_json);

    // Query LSP server
    let mut lsp = LspHarness::spawn(&root);
    lsp.request("initialize", &format!("{{\"rootUri\":{}}}", jstr(&uri_of(&root))));
    lsp.send_raw("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}");
    lsp.notify_and_wait_diag(
        "textDocument/didOpen",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"languageId\":\"caiman\",\"version\":1,\"text\":{}}}}}",
            jstr(&uri),
            jstr(&src)
        ),
    );

    // Author mode inlay hints (default: PII + allocs + 0-alloc loop)
    let hints_author = lsp.request(
        "textDocument/inlayHint",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":40,\"character\":0}}}}}}",
            jstr(&uri)
        ),
    );
    assert!(hints_author.contains("PII:"), "missing PII hint: {}", hints_author);
    assert!(hints_author.contains("AUDITED PII REVEAL"), "missing reveal hint: {}", hints_author);
    assert!(hints_author.contains("alloc: bytes_new"), "missing bytes_new alloc hint: {}", hints_author);
    assert!(hints_author.contains("0-alloc loop"), "missing 0-alloc loop hint: {}", hints_author);
    assert!(!hints_author.contains(pii_literal), "PII literal leaked into inlay hints: {}", hints_author);

    // Toggle Auditor mode -> inferred types + call-site effects appear
    let mode_resp = lsp.request("caiman/setAuditorMode", "{\"enabled\":true}");
    assert!(mode_resp.contains("\"auditorMode\":true"), "{}", mode_resp);
    let hints_auditor = lsp.request(
        "textDocument/inlayHint",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":40,\"character\":0}}}}}}",
            jstr(&uri)
        ),
    );
    assert!(hints_auditor.contains("with Clock"), "missing Auditor call-site effect hint: {}", hints_auditor);
    assert!(hints_auditor.contains("@pure"), "missing Auditor @pure hint: {}", hints_auditor);
    assert!(!hints_auditor.contains(pii_literal), "PII literal leaked in Auditor mode: {}", hints_auditor);

    // Semantic tokens encode PII, mutable var, and trust boundary modifiers
    let sem = lsp.request(
        "textDocument/semanticTokens/full",
        &format!("{{\"textDocument\":{{\"uri\":{}}}}}", jstr(&uri)),
    );
    assert!(sem.contains("\"data\":["), "semanticTokens={}", sem);

    // CodeLens shows live `--audit` parity summary + runnable test lens
    let reveals_count: usize = audit_json
        .split("\"reveals\": ")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|d| d.parse().ok())
        .expect("reveals count in audit JSON");
    assert!(reveals_count >= 1, "{}", audit_json);

    let lenses = lsp.request(
        "textDocument/codeLens",
        &format!("{{\"textDocument\":{{\"uri\":{}}}}}", jstr(&uri)),
    );
    assert!(lenses.contains("caiman.showAuditSummary"), "missing audit summary lens: {}", lenses);
    assert!(
        lenses.contains(&format!("PII Reveals={}", reveals_count)),
        "audit CodeLens parity mismatch with --audit (expected {}): {}",
        reveals_count,
        lenses
    );
    assert!(lenses.contains("Effects=[Clock, Suspend]"), "effects parity mismatch: {}", lenses);
    assert!(lenses.contains("caiman.runTestSeeded"), "missing runnable test lens: {}", lenses);

    lsp.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
