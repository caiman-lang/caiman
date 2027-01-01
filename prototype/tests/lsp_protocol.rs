//! LSP 3.17 protocol, sandboxing, capabilities, code actions, and `P-LSP-1` latency ratchet tests (`B-2539`).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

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

fn temp_ws(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("caiman_lsp_proto_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(&dir).unwrap()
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
fn lsp_capabilities_sandbox_and_oversized_frame() {
    let root = temp_ws("sandbox");
    let mut lsp = LspHarness::spawn(&root);
    let init = lsp.request(
        "initialize",
        &format!("{{\"processId\":1,\"rootUri\":{}}}", jstr(&uri_of(&root))),
    );
    assert!(init.contains("\"completionProvider\""), "{}", init);
    assert!(init.contains("\"inlayHintProvider\":true"), "{}", init);
    assert!(init.contains("\"semanticTokensProvider\""), "{}", init);
    assert!(init.contains("\"codeLensProvider\""), "{}", init);
    assert!(init.contains("\"implementationProvider\":true"), "{}", init);
    lsp.send_raw("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}");

    // Path traversal outside workspace root must be rejected with -32602
    let outside = root.parent().unwrap().join("outside_secret.cm");
    let err_resp = lsp.request(
        "textDocument/hover",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":0,\"character\":0}}}}",
            jstr(&uri_of(&outside))
        ),
    );
    assert!(err_resp.contains("-32602"), "expected sandbox -32602: {}", err_resp);
    lsp.shutdown();

    // Oversized frame > 16 MiB must return -32600 without OOM
    let mut lsp2 = LspHarness::spawn(&root);
    lsp2.stdin
        .write_all(b"Content-Length: 33554432\r\n\r\n")
        .unwrap();
    lsp2.stdin.flush().unwrap();
    let frame = lsp2.read_frame();
    assert!(frame.contains("-32600"), "expected -32600 on oversized frame: {}", frame);
    let _ = lsp2.child.kill();
    let _ = lsp2.child.wait();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn lsp_navigation_rename_formatting_and_code_actions() {
    let root = temp_ws("nav_actions");
    let file = root.join("main.cm");
    let src = "\
enum Color { Red, Blue, Green }
struct Point { x: Int, y: Int }
sealed trait Greeter {
    fn greet(self): Int;
}
struct LocalGreeter { v: Int }
impl Greeter for LocalGreeter {
    fn greet(self): Int { self.v }
}
fn add(a: Int, b: Int): Int { a + b }
fn use_match(c: Color): Int {
    match c {
        Color::Red => 1
    }
}
fn use_struct(): Int {
    let p = Point { x: 1 };
    p.x
}
fn use_mut(): Int {
    let count = 1;
    count = 2;
    count
}
pub fn main() {
    let g: dyn Greeter = LocalGreeter { v: 7 };
    print(add(1, g.greet()));
}
";
    std::fs::write(&file, src).unwrap();
    let uri = uri_of(&file);
    let mut lsp = LspHarness::spawn(&root);
    lsp.request("initialize", &format!("{{\"rootUri\":{}}}", jstr(&uri_of(&root))));
    lsp.send_raw("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}");
    let diags = lsp.notify_and_wait_diag(
        "textDocument/didOpen",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"languageId\":\"caiman\",\"version\":1,\"text\":{}}}}}",
            jstr(&uri),
            jstr(src)
        ),
    );
    assert!(diags.contains("E1407"), "expected E1407 diag: {}", diags);
    assert!(diags.contains("E0112"), "expected E0112 diag: {}", diags);

    // Hover on `add` call at `print(add(1, ...))` (line 26, col 11)
    let hover = lsp.request(
        "textDocument/hover",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":26,\"character\":11}}}}",
            jstr(&uri)
        ),
    );
    assert!(hover.contains("fn add(a: Int, b: Int): Int"), "hover={}", hover);

    // SignatureHelp inside `add(1, ` (line 26, col 17)
    let sig = lsp.request(
        "textDocument/signatureHelp",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":26,\"character\":17}}}}",
            jstr(&uri)
        ),
    );
    assert!(sig.contains("fn add(a: Int, b: Int): Int") && sig.contains("\"activeParameter\":1"), "sig={}", sig);

    // Definition of `add`
    let def = lsp.request(
        "textDocument/definition",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":26,\"character\":11}}}}",
            jstr(&uri)
        ),
    );
    assert!(def.contains("\"line\":9"), "def={}", def);

    // TypeDefinition of `p` on line 17 (`p.x`) -> `struct Point` on line 1
    let tdef = lsp.request(
        "textDocument/typeDefinition",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":17,\"character\":4}}}}",
            jstr(&uri)
        ),
    );
    assert!(tdef.contains("\"line\":1"), "typeDefinition={}", tdef);

    // Implementation on `Greeter` -> `impl Greeter for LocalGreeter` (line 6)
    let impls = lsp.request(
        "textDocument/implementation",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":2,\"character\":14}}}}",
            jstr(&uri)
        ),
    );
    assert!(impls.contains("\"line\":6"), "impl={}", impls);

    // References & Rename of `add`
    let refs = lsp.request(
        "textDocument/references",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":9,\"character\":4}}}}",
            jstr(&uri)
        ),
    );
    assert!(refs.contains("\"line\":9") && refs.contains("\"line\":26"), "refs={}", refs);
    let rename = lsp.request(
        "textDocument/rename",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":9,\"character\":4}},\"newName\":\"sum_two\"}}",
            jstr(&uri)
        ),
    );
    assert!(rename.contains("sum_two"), "rename={}", rename);

    // Formatting
    let fmt = lsp.request(
        "textDocument/formatting",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"options\":{{\"tabSize\":4,\"insertSpaces\":true}}}}",
            jstr(&uri)
        ),
    );
    assert!(fmt.contains("\"newText\""), "fmt={}", fmt);

    // Code actions: E1407, E0112, and E0301 in isolated `eff.cm`
    let ca_match = lsp.request(
        "textDocument/codeAction",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":11,\"character\":4}},\"end\":{{\"line\":11,\"character\":10}}}},\"context\":{{\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":11,\"character\":4}},\"end\":{{\"line\":11,\"character\":10}}}},\"code\":\"E1407\",\"message\":\"non-exhaustive `match`\"}}]}}}}",
            jstr(&uri)
        ),
    );
    assert!(ca_match.contains("Fill remaining match arms"), "ca_match={}", ca_match);

    let ca_var = lsp.request(
        "textDocument/codeAction",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":20,\"character\":4}},\"end\":{{\"line\":20,\"character\":9}}}},\"context\":{{\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":20,\"character\":4}},\"end\":{{\"line\":20,\"character\":9}}}},\"code\":\"E0112\",\"message\":\"cannot assign to `count`, which is `let`, not `var`\"}}]}}}}",
            jstr(&uri)
        ),
    );
    assert!(ca_var.contains("Promote let -> var") && ca_var.contains("\"newText\":\"var\""), "ca_var={}", ca_var);

    // E0301 undeclared effect in its own buffer `eff.cm`
    let eff_file = root.join("eff.cm");
    let eff_src = "fn use_eff(): Int {\n    now()\n}\npub fn main() {\n    print(use_eff());\n}\n";
    std::fs::write(&eff_file, eff_src).unwrap();
    let eff_uri = uri_of(&eff_file);
    let eff_diags = lsp.notify_and_wait_diag(
        "textDocument/didOpen",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"languageId\":\"caiman\",\"version\":1,\"text\":{}}}}}",
            jstr(&eff_uri),
            jstr(eff_src)
        ),
    );
    assert!(eff_diags.contains("E0301"), "expected E0301 diag in eff.cm: {}", eff_diags);
    let ca_eff = lsp.request(
        "textDocument/codeAction",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":1,\"character\":4}},\"end\":{{\"line\":1,\"character\":8}}}},\"context\":{{\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":1,\"character\":4}},\"end\":{{\"line\":1,\"character\":8}}}},\"code\":\"E0301\",\"message\":\"undeclared effect `Clock`\"}}]}}}}",
            jstr(&eff_uri)
        ),
    );
    assert!(ca_eff.contains("Add missing with Clock") && ca_eff.contains(" with Clock"), "ca_eff={}", ca_eff);

    // E0107 resource wrap in `with`
    let res_file = root.join("res.cm");
    let res_src = "\
resource type Handle closes Int {
    id: Int,
    on_unwind(self) { discard self.close(); }
}
impl Handle {
    fn close(self): Result[Int, Unit] { Ok(()) }
}
fn open_h(): Handle { Handle { id: 1 } }
pub fn main() {
    let h = open_h();
    print(h.id);
}
";
    std::fs::write(&res_file, res_src).unwrap();
    let res_uri = uri_of(&res_file);
    lsp.notify_and_wait_diag(
        "textDocument/didOpen",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"languageId\":\"caiman\",\"version\":1,\"text\":{}}}}}",
            jstr(&res_uri),
            jstr(res_src)
        ),
    );
    let ca_res = lsp.request(
        "textDocument/codeAction",
        &format!(
            "{{\"textDocument\":{{\"uri\":{}}},\"range\":{{\"start\":{{\"line\":9,\"character\":4}},\"end\":{{\"line\":9,\"character\":8}}}},\"context\":{{\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":9,\"character\":4}},\"end\":{{\"line\":9,\"character\":8}}}},\"code\":\"E0107\",\"message\":\"resource dropped without being closed\"}}]}}}}",
            jstr(&res_uri)
        ),
    );
    assert!(ca_res.contains("Wrap in with resource scope") && ca_res.contains("with h = open_h() {"), "ca_res={}", ca_res);

    lsp.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn p_lsp_1_latency_50_packages_100k_loc() {
    let root = temp_ws("perf_50pkg");
    // Create 49 library packages (~2,040 LOC each => ~100k LOC total) + 1 app package
    let mut deps = Vec::new();
    let mut imports = String::new();
    for p in 0..49 {
        let pkg_dir = root.join(format!("p{:02}", p));
        std::fs::create_dir_all(&pkg_dir).unwrap();
        let pkg_name = format!("p{:02}", p);
        deps.push(format!("\"{}\"", pkg_name));
        imports.push_str(&format!("import {}.m;\n", pkg_name));
        std::fs::write(
            pkg_dir.join("caiman.toml"),
            format!("package = \"{}\"\nlayer = 1\nexposes = [\"*\"]\n", pkg_name),
        )
        .unwrap();
        let mut src = format!("pub struct Item{:02} {{ val: Int }}\n", p);
        for k in 0..1020 {
            src.push_str(&format!(
                "pub fn f{:02}_{}(x: Int): Int {{\n    x + {}\n}}\n",
                p, k, k
            ));
        }
        std::fs::write(pkg_dir.join("m.cm"), src).unwrap();
    }

    let app_dir = root.join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::write(
        app_dir.join("caiman.toml"),
        format!(
            "package = \"app\"\nlayer = 2\ndepends = [{}]\nexposes = [\"main\"]\n",
            deps.join(", ")
        ),
    )
    .unwrap();
    let app_file = app_dir.join("main.cm");
    let app_src = format!(
        "{}struct Order {{ id: Int, total: Int }}\nfn helper(o: Order): Int {{ o.id + o.total }}\npub fn main() {{\n    let ord = Order {{ id: 1, total: 42 }};\n    print(helper(ord));\n    print(ord.);\n}}\n",
        imports
    );
    std::fs::write(&app_file, &app_src).unwrap();
    let app_uri = uri_of(&app_file);

    let mut lsp = LspHarness::spawn(&root);
    lsp.request("initialize", &format!("{{\"rootUri\":{}}}", jstr(&uri_of(&root))));
    lsp.send_raw("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}");
    lsp.notify_and_wait_diag(
        "textDocument/didOpen",
        &format!(
            "{{\"textDocument\":{{\"uri\":{},\"languageId\":\"caiman\",\"version\":1,\"text\":{}}}}}",
            jstr(&app_uri),
            jstr(&app_src)
        ),
    );

    // Warm cache once
    let comp_line = app_src.lines().count() - 2; // `    print(ord.);`
    let comp_params = format!(
        "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{},\"character\":14}}}}",
        jstr(&app_uri),
        comp_line
    );
    let hover_line = comp_line - 1;
    let hover_params = format!(
        "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{},\"character\":12}}}}",
        jstr(&app_uri),
        hover_line
    );
    let sig_params = format!(
        "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{},\"character\":18}}}}",
        jstr(&app_uri),
        hover_line
    );
    let _ = lsp.request("textDocument/completion", &comp_params);
    let _ = lsp.request("textDocument/hover", &hover_params);
    let _ = lsp.request("textDocument/signatureHelp", &sig_params);

    let mut latencies_ms: Vec<f64> = Vec::with_capacity(60);
    for round in 0..20 {
        // Trigger incremental didChange in active buffer
        let edited = app_src.replace("total: 42", &format!("total: {}", 42 + round));
        lsp.notify_and_wait_diag(
            "textDocument/didChange",
            &format!(
                "{{\"textDocument\":{{\"uri\":{},\"version\":{}}},\"contentChanges\":[{{\"text\":{}}}]}}",
                jstr(&app_uri),
                round + 2,
                jstr(&edited)
            ),
        );

        for (method, params) in [
            ("textDocument/completion", &comp_params),
            ("textDocument/hover", &hover_params),
            ("textDocument/signatureHelp", &sig_params),
        ] {
            let t0 = Instant::now();
            let resp = lsp.request(method, params);
            let dt = t0.elapsed();
            assert!(!resp.contains("\"error\""), "{} failed: {}", method, resp);
            latencies_ms.push(dt.as_secs_f64() * 1000.0);
        }
    }
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p95 = latencies_ms[((latencies_ms.len() as f64) * 0.95).ceil() as usize - 1];
    let p99 = latencies_ms[((latencies_ms.len() as f64) * 0.99).ceil() as usize - 1];
    eprintln!("P-LSP-1 50-pkg 100k-LOC latencies: p95={:.2}ms p99={:.2}ms", p95, p99);

    if cfg!(not(debug_assertions)) {
        assert!(p95 <= 15.0, "P-LSP-1 p95={:.2}ms exceeded 15ms", p95);
        assert!(p99 <= 30.0, "P-LSP-1 p99={:.2}ms exceeded 30ms", p99);
    } else {
        assert!(p95 <= 150.0, "debug P-LSP-1 p95={:.2}ms unexpectedly slow", p95);
    }
    let _ = Duration::from_millis(1);
    lsp.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
