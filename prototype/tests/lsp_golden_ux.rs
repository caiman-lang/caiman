//! Golden multi-turn LSP editing & auditing UX transcript + diagnostic enrichment & VS Code bundle checks (`B-2541`).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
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
fn multi_turn_editing_and_auditing_golden_transcript() {
    let root = std::env::temp_dir().join(format!("caiman_lsp_golden_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = std::fs::canonicalize(&root).unwrap();

    let file = root.join("workflow.cm");
    let turn1_src = "\
enum Step { Init, Running(Int), Done }
fn eval_step(s: Step): Int {
    match s {
        Step::Init => 0
    }
}
pub fn main() {
    print(eval_step(Step::Done));
}
";
    std::fs::write(&file, turn1_src).unwrap();
    let uri = uri_of(&file);

    let mut lsp = LspHarness::spawn(&root);
    lsp.request("initialize", &format!("{{\"rootUri\":{}}}", jstr(&uri_of(&root))));
    lsp.send_raw("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}");

    // Turn 1: open incomplete match -> E1407 diagnostic names exact missing variants
    let diag1 = lsp.notify_and_wait_diag(
        "textDocument/didOpen",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"languageId\":\"caiman\",\"version\":1,\"text\":{}}}}}",
            jstr(&uri),
            jstr(turn1_src)
        ),
    );
    assert!(diag1.contains("E1407"), "turn1 diag={}", diag1);
    assert!(diag1.contains("Step::Running") && diag1.contains("Step::Done"), "missing variants in diag: {}", diag1);

    // Turn 2: unsaved edit introducing `Classified[Str]` + `cls_reveal_str` + clean `match`
    let turn2_src = "\
import std.classified;
enum Step { Init, Running(Int), Done }
fn eval_step(s: Step): Int {
    match s {
        Step::Init => 0,
        Step::Running(n) => n,
        Step::Done => 1
    }
}
pub fn main() with Clock, Suspend {
    let audit_ch = channel(4, Block);
    let secret_tag = classify(\"redacted-golden-payload\");
    let shown = match cls_reveal_str(secret_tag, audit_ch, 1, 1, 1, 1) {
        Ok(s) => s,
        Err(e) => \"refused\",
    };
    let _ = shown;
    print(eval_step(Step::Done) + now());
}
";
    let diag2 = lsp.notify_and_wait_diag(
        "textDocument/didChange",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"version\":2}},\"contentChanges\":[{{\"text\":{}}}]}}",
            jstr(&uri),
            jstr(turn2_src)
        ),
    );
    assert!(diag2.contains("\"diagnostics\":[]"), "turn2 should compile cleanly: {}", diag2);

    // Verify unsaved buffer CodeLens & InlayHints reflect the unsaved PII reveal without writing disk
    let lenses = lsp.request(
        "textDocument/codeLens",
        &format!("{{\"textDocument\":{{\"uri\":{}}}}}", jstr(&uri)),
    );
    assert!(
        lenses.contains("PII Reveals=") && !lenses.contains("PII Reveals=0") && lenses.contains("Effects=[Clock, Suspend]"),
        "turn2 lenses={}",
        lenses
    );

    let hints = lsp.request(
        "textDocument/inlayHint",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":20,\"character\":0}}}}}}",
            jstr(&uri)
        ),
    );
    assert!(hints.contains("AUDITED PII REVEAL"), "turn2 hints={}", hints);
    assert!(!hints.contains("redacted-golden-payload"), "PII leaked in turn2 hints: {}", hints);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), turn1_src, "didChange must not mutate disk");

    lsp.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cli_diagnostics_json_carries_type_directed_enrichment_and_cols() {
    let root = std::env::temp_dir().join(format!("caiman_diag_enrich_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // 1. E1407 missing variants in declaration order + column span fields
    let mfile = root.join("missing_match.cm");
    std::fs::write(
        &mfile,
        "enum State { Alpha, Beta, Gamma }\nfn f(s: State): Int {\n    match s {\n        State::Alpha => 1\n    }\n}\npub fn main() { print(f(State::Alpha)); }\n",
    )
    .unwrap();
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&mfile).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("\"code\": \"E1407\""), "{}", err);
    assert!(err.contains("\"col\": "), "{}", err);
    assert!(err.contains("State::Beta") && err.contains("State::Gamma"), "{}", err);

    // 2. E1402 typo suggestion
    let tfile = root.join("typo.cm");
    std::fs::write(
        &tfile,
        "pub fn main() {\n    let customer_total = 10;\n    print(customer_totl);\n}\n",
    )
    .unwrap();
    let out2 = Command::new(BIN).arg("--diagnostics=json").arg(&tfile).output().unwrap();
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(err2.contains("\"code\": \"E1402\""), "{}", err2);
    assert!(err2.contains("customer_total"), "expected typo suggestion: {}", err2);

    // 3. E0706 opaque type public accessor suggestion
    let pkg_dir = root.join("vault");
    let app_dir = root.join("app");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::write(
        pkg_dir.join("caiman.toml"),
        "package = \"vault\"\nlayer = 1\nexposes = [\"TokenBox\", \"make_box\", \"read_box_id\"]\nopaque = [\"TokenBox\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg_dir.join("vault.cm"),
        "struct TokenBox { secret_id: Int }\npub fn make_box(v: Int): TokenBox { TokenBox { secret_id: v } }\npub fn read_box_id(b: borrow TokenBox): Int { b.secret_id }\n",
    )
    .unwrap();
    std::fs::write(
        app_dir.join("caiman.toml"),
        "package = \"app\"\nlayer = 2\ndepends = [\"vault\"]\nexposes = [\"main\"]\n",
    )
    .unwrap();
    let app_main = app_dir.join("main.cm");
    std::fs::write(
        &app_main,
        "import vault.vault;\npub fn main() {\n    let b = make_box(7);\n    print(b.secret_id);\n}\n",
    )
    .unwrap();
    let out3 = Command::new(BIN).arg("--diagnostics=json").arg(&app_main).output().unwrap();
    let err3 = String::from_utf8_lossy(&out3.stderr);
    assert!(err3.contains("\"code\": \"E0706\""), "{}", err3);
    assert!(err3.contains("read_box_id"), "expected opaque accessor hint: {}", err3);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn vscode_bundle_and_spec_doc_are_present() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let pkg = std::fs::read_to_string(repo_root.join("editors/vscode/package.json")).unwrap();
    assert!(pkg.contains("\"caiman.toggleAuditorMode\""));
    assert!(pkg.contains("\"./out/extension.js\""));
    let tm = std::fs::read_to_string(repo_root.join("editors/vscode/syntaxes/caiman.tmLanguage.json")).unwrap();
    assert!(tm.contains("source.caiman") && tm.contains("Classified"));
    let ts = std::fs::read_to_string(repo_root.join("editors/vscode/src/extension.ts")).unwrap();
    let js = std::fs::read_to_string(repo_root.join("editors/vscode/out/extension.js")).unwrap();
    assert!(ts.contains("caiman.showAuditSummary") && js.contains("caiman.showAuditSummary"));
    let spec = std::fs::read_to_string(repo_root.join("docs/spec/CAIMAN_LSP.md")).unwrap();
    assert!(spec.contains("Status: current") && spec.contains("P-LSP-1"));
}
