//! Lane 334 (B-966, router half; DECISIONS 117.334): the REST layer of std/rest.cm on the wire, through the users service of
//! tests/host/rest_334_users.cm. C backend only (the interpreter has no sockets). The service is emitted as C and compiled with
//! `gcc -O0 -fsanitize=undefined,address -Wall -Werror`, run with `ASAN_OPTIONS=detect_leaks=1`; a run that prints a sanitizer
//! report fails. Every socket is on 127.0.0.1: the service listens there and the raw `TcpStream`s of this file connect only
//! there. The ports are free ports written into the source (`common::free_ports`). Wire tests run one at a time (a lock) and
//! the time bounds are multiplied by `common::load_factor()` (reports from a loaded laptop, not guarantees; no timing is claimed).
//! Generated files go to `scratch/rest_334/` (git-ignored).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/rest_334"), "run")).clone()
}

fn host_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host").join(format!("{name}.cm"))).expect("read the host program")
}

/// Emit C for `text`, compile it with the sanitizers, return the binary. Panics with the compiler's text on failure.
fn build_text(name: &str, text: &str, trace: bool) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let src = scratch().join(format!("{unique}.cm"));
    fs::write(&src, text).expect("write the program");
    let c = scratch().join(format!("{unique}.c"));
    let mut emit = Command::new(BIN);
    if trace {
        emit.env("CAIMAN_TRACE", "on");
    }
    let emit = emit.arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(&unique);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn clean_stderr(err: &str) {
    for bad in ["AddressSanitizer", "LeakSanitizer", "runtime error", "deadlock", "SUMMARY:"] {
        assert!(!err.contains(bad), "stderr holds `{bad}`:\n{err}");
    }
}

fn limit(base_secs: u64) -> Duration {
    common::scaled(base_secs)
}

// ---------------------------------------------------------------------------------------------------------------------
// the service under test
// ---------------------------------------------------------------------------------------------------------------------

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

struct Server {
    child: Option<Child>,
    pid: Option<u32>,
    waiter: Option<std::thread::JoinHandle<std::io::Result<std::process::ExitStatus>>>,
    out_rx: mpsc::Receiver<String>,
    err_rx: mpsc::Receiver<String>,
    port: u16,
}

impl Server {
    fn start(name: &str, conns: u32, stats: Option<&Path>) -> Server {
        let port = common::free_ports(1)[0];
        let text = host_source("rest_334_users").replace("__PORT__", &port.to_string()).replace("__CONNS__", &conns.to_string());
        let bin = build_text(name, &text, stats.is_some());
        let mut cmd = Command::new(&bin);
        if stats.is_some() {
            cmd.env("CAIMAN_TRACE", "on");
        }
        cmd.env("ASAN_OPTIONS", "detect_leaks=1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(p) = stats {
            cmd.env("CAIMAN_STATS_JSON", p);
        }
        let mut child = cmd.spawn().expect("start the service");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut err = child.stderr.take().expect("stderr");
        let (tx, err_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            let _ = tx.send(s);
        });
        loop {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).expect("read the READY line");
            assert!(n > 0, "the service ended before it reported READY");
            if line.trim().ends_with("READY") {
                break;
            }
        }
        let pid = child.id();
        // the rest of stdout is read all the time: a run with CAIMAN_TRACE prints a line per scheduler step
        let (otx, out_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = String::new();
            let _ = stdout.read_to_string(&mut rest);
            let _ = otx.send(rest);
        });
        Server { child: Some(child), pid: Some(pid), waiter: None, out_rx, err_rx, port }
    }

    fn pid(&self) -> u32 {
        self.pid.expect("pid")
    }

    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect to the service");
        s.set_read_timeout(Some(limit(20))).unwrap();
        s.set_write_timeout(Some(limit(20))).unwrap();
        s.set_nodelay(true).unwrap();
        s
    }

    /// POST /shutdown, then wait for the program to drain and end. Returns its stdout (after READY).
    fn shutdown(mut self) -> String {
        let mut s = self.connect();
        s.write_all(b"POST /shutdown HTTP/1.1\r\nHost: t\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        let mut r = BufReader::new(s);
        let resp = read_response(&mut r, false).expect("a shutdown answer");
        assert_eq!(resp.status, 200);
        self.finish()
    }

    fn finish(&mut self) -> String {
        self.finish_within(limit(60))
    }

    fn finish_within(&mut self, timeout: Duration) -> String {
        let mut child = self.child.take().expect("child");
        let (tx, rx) = mpsc::channel();
        let h = std::thread::spawn(move || {
            let st = child.wait();
            let _ = tx.send(());
            st
        });
        self.waiter = Some(h);
        rx.recv_timeout(timeout).expect("the service did not end after POST /shutdown (drain hung)");
        let status = self.waiter.take().expect("waiter").join().unwrap().expect("wait");
        self.pid = None;
        let rest = self.out_rx.recv_timeout(limit(10)).unwrap_or_default();
        let err = self.err_rx.recv_timeout(limit(10)).unwrap_or_default();
        clean_stderr(&err);
        assert!(status.success(), "service exit status {status:?}\nstdout: {rest}\nstderr: {err}");
        rest
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
            self.pid = None;
        } else if let Some(pid) = self.pid.take() {
            if pid > 1 {
                unsafe { kill(pid as i32, 9); }
            }
            if let Some(h) = self.waiter.take() {
                let _ = h.join();
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// a small HTTP/1.1 client
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Debug)]
struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn closes(&self) -> bool {
        self.header("connection").map(|v| v.eq_ignore_ascii_case("close")).unwrap_or(false)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

/// One response; `None` when the stream ends before its first byte. `head_req` says the request was HEAD (no body).
fn read_response<R: BufRead>(r: &mut R, head_req: bool) -> Option<Resp> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let status: u16 = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("bad status line {line:?}"));
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        let n = r.read_line(&mut h).expect("read a header line");
        assert!(n > 0, "the stream ended inside a head");
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        let (n, v) = h.split_once(':').unwrap_or_else(|| panic!("bad header line {h:?}"));
        headers.push((n.trim().to_string(), v.trim().to_string()));
    }
    let mut resp = Resp { status, headers, body: Vec::new() };
    if head_req || status < 200 || status == 204 || status == 304 {
        return Some(resp);
    }
    let n: usize = resp.header("content-length").expect("every answer of the service has a Content-Length").parse().expect("length");
    resp.body = vec![0u8; n];
    r.read_exact(&mut resp.body).unwrap();
    Some(resp)
}

fn rest_of<R: Read>(r: &mut R) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = r.read_to_end(&mut v);
    v
}

/// A client on one connection.
struct Client {
    s: TcpStream,
    r: BufReader<TcpStream>,
}

impl Client {
    fn new(s: TcpStream) -> Client {
        let r = BufReader::new(s.try_clone().unwrap());
        Client { s, r }
    }

    fn send(&mut self, method: &str, path: &str, headers: &str, body: &str) -> Resp {
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: t\r\n{headers}");
        if !body.is_empty() {
            req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        req.push_str("\r\n");
        req.push_str(body);
        self.s.write_all(req.as_bytes()).unwrap();
        read_response(&mut self.r, method == "HEAD").unwrap_or_else(|| panic!("{method} {path}: no answer"))
    }

    fn json(&mut self, method: &str, path: &str, body: &str) -> Resp {
        self.send(method, path, "Content-Type: application/json\r\n", body)
    }

    fn get(&mut self, path: &str) -> Resp {
        self.send("GET", path, "", "")
    }
}

/// The members of an error body `{"error":{"status":N,"code":"..",["row":R,]"field":"..","offset":K}}`.
#[derive(Debug, PartialEq)]
struct ErrBody {
    status: u16,
    code: String,
    row: Option<i64>,
    field: String,
    offset: i64,
}

fn num_after(text: &str, key: &str) -> Option<i64> {
    let rest = text.split(&format!("\"{key}\":")).nth(1)?;
    let digits: String = rest.chars().enumerate().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && *c == '-')).map(|(_, c)| c).collect();
    digits.parse().ok()
}

fn str_after(text: &str, key: &str) -> Option<String> {
    let rest = text.split(&format!("\"{key}\":\"")).nth(1)?;
    Some(rest.split('"').next()?.to_string())
}

fn err_of(resp: &Resp) -> ErrBody {
    let t = resp.text();
    assert!(t.starts_with("{\"error\":{\"status\":") && t.ends_with("}}"), "not an error body: {t}");
    assert_eq!(resp.header("content-type"), Some("application/json"), "{resp:?}");
    let e = ErrBody {
        status: num_after(&t, "status").unwrap() as u16,
        code: str_after(&t, "code").unwrap(),
        row: num_after(&t, "row"),
        field: str_after(&t, "field").unwrap(),
        offset: num_after(&t, "offset").unwrap(),
    };
    assert_eq!(e.status, resp.status, "the body status differs from the status line: {t}");
    e
}

fn expect_err(resp: &Resp, status: u16, code: &str, field: &str, offset: i64) {
    let e = err_of(resp);
    assert_eq!(resp.status, status, "{resp:?}");
    assert_eq!((e.code.as_str(), e.field.as_str(), e.offset), (code, field, offset), "{resp:?}");
}

/// A batch body of n users; the object at `bad_at` has an age of 500.
fn batch_body(n: usize, bad_at: Option<usize>, tag: &str) -> String {
    let rows: Vec<String> = (0..n)
        .map(|i| {
            let age = if Some(i) == bad_at { 500 } else { i % 100 };
            format!("{{\"name\":\"{tag}{i}\",\"age\":{age}}}")
        })
        .collect();
    format!("[{}]", rows.join(","))
}

fn user_count(c: &mut Client) -> i64 {
    let r = c.get("/users?limit=1000");
    assert_eq!(r.status, 200, "{r:?}");
    num_after(&r.text(), "count").expect("count")
}

// ---------------------------------------------------------------------------------------------------------------------
// the create, read, delete sequence, every error row, the batch and the smuggling rows: one service
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn c4_wire_crud_errors_batch_and_smuggling() {
    let _g = lock();
    let srv = Server::start("rest_334_users_a", 64, None);
    let mut c = Client::new(srv.connect());

    // health, with the headers every answer carries
    let r = c.get("/health");
    assert_eq!((r.status, r.text().as_str()), (200, "{\"status\":\"ok\"}"));
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert!(r.header("date").map(|d| d.ends_with(" GMT")).unwrap_or(false), "{r:?}");

    // create, read, delete
    let r = c.json("POST", "/users", "{\"name\":\"ann\",\"age\":30,\"email\":\"a@b.c\"}");
    assert_eq!(r.status, 201, "{r:?}");
    assert_eq!(r.header("location"), Some("/users/1"));
    assert_eq!(r.text(), "{\"id\":1,\"name\":\"ann\",\"age\":30,\"email\":\"a@b.c\"}");
    let r = c.get("/users/1");
    assert_eq!((r.status, r.text().as_str()), (200, "{\"id\":1,\"name\":\"ann\",\"age\":30,\"email\":\"a@b.c\"}"));
    let r = c.send("HEAD", "/users/1", "", "");
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), Some("46"), "{r:?}");
    assert!(r.body.is_empty());
    let r = c.json("POST", "/users", "{\"name\":\"bob\",\"age\":41}");
    assert_eq!((r.status, r.header("location"), r.text().as_str()), (201, Some("/users/2"), "{\"id\":2,\"name\":\"bob\",\"age\":41}"));
    let r = c.send("DELETE", "/users/1", "", "");
    assert_eq!(r.status, 204, "{r:?}");
    assert!(r.body.is_empty());
    let r = c.get("/users/1");
    expect_err(&r, 404, "not_found", "", -1);
    let r = c.send("DELETE", "/users/1", "", "");
    expect_err(&r, 404, "not_found", "", -1);
    assert_eq!(user_count(&mut c), 1);

    // 404 for the paths the matcher refuses, 405 with Allow, OPTIONS
    for path in ["/nowhere", "/users/", "/users/abc", "/users/%2e%2e/health", "/users/%2E", "//users", "/users//2", "/health/", "/users/2/", "/users/-2", "/users/%00", "/users/%zz", "/./health", "/users/99999999999999999999"] {
        let r = c.get(path);
        expect_err(&r, 404, "not_found", "", -1);
    }
    let r = c.send("DELETE", "/health", "", "");
    expect_err(&r, 405, "method_not_allowed", "", -1);
    assert_eq!(r.header("allow"), Some("GET, HEAD, OPTIONS"));
    let r = c.send("PUT", "/users/2", "", "");
    expect_err(&r, 405, "method_not_allowed", "", -1);
    assert_eq!(r.header("allow"), Some("GET, HEAD, DELETE, OPTIONS"));
    let r = c.send("PATCH", "/users", "", "");
    assert_eq!(r.header("allow"), Some("GET, HEAD, POST, OPTIONS"));
    let r = c.send("GET", "/users/batch", "", "");
    assert_eq!(r.header("allow"), Some("POST, OPTIONS"));
    let r = c.send("OPTIONS", "/users", "", "");
    assert_eq!(r.status, 204, "{r:?}");
    assert_eq!(r.header("allow"), Some("GET, HEAD, POST, OPTIONS"));
    let r = c.send("OPTIONS", "/nowhere", "", "");
    expect_err(&r, 404, "not_found", "", -1);

    // 400, 415, 422 and the decode 413, one body each
    expect_err(&c.json("POST", "/users", "{\"name\":\"ann\","), 400, "syntax", "", 14);
    expect_err(&c.json("POST", "/users", "not json"), 400, "syntax", "", 1);
    expect_err(&c.json("POST", "/users", ""), 400, "syntax", "", 0);
    expect_err(&c.json("POST", "/users", "{\"name\":1,\"age\":30}"), 422, "type", "name", 8);
    expect_err(&c.json("POST", "/users", "{\"name\":\"ann\"}"), 422, "missing", "age", 13);
    expect_err(&c.json("POST", "/users", "{\"name\":\"a\",\"name\":\"b\",\"age\":1}"), 422, "duplicate", "name", 12);
    expect_err(&c.json("POST", "/users", "{\"name\":\"ann\",\"age\":200}"), 422, "range", "age", 20);
    expect_err(&c.json("POST", "/users", "{\"name\":\"ann\",\"age\":3,\"admin\":true}"), 422, "unknown_key", "", 22);
    expect_err(&c.json("POST", "/users", "{\"name\":\"abcdefghijklmnopq\",\"age\":1}"), 413, "limit", "name", 8);
    expect_err(&c.send("POST", "/users", "Content-Type: text/plain\r\n", "{\"name\":\"ann\",\"age\":30}"), 415, "unsupported_media_type", "", -1);
    expect_err(&c.send("POST", "/users", "Content-Type: application/json; charset=latin1\r\n", "{\"name\":\"ann\",\"age\":30}"), 415, "unsupported_media_type", "", -1);
    expect_err(&c.send("POST", "/users", "", "{\"name\":\"ann\",\"age\":30}"), 415, "unsupported_media_type", "", -1);
    let r = c.send("POST", "/users", "Content-Type: Application/JSON; charset=UTF-8\r\n", "{\"name\":\"cy\",\"age\":5}");
    assert_eq!((r.status, r.header("location")), (201, Some("/users/3")));
    // an error never echoes a value, in the body or in any header
    for body in [
        "{\"name\":\"secret-value-1234\",\"age\":1}",
        "{\"name\":\"ann\",\"age\":\"secret-value-1234\"}",
        "{\"name\":\"ann\",\"age\":1,\"secret-value-1234\":1}",
        "{\"name\":\"ann\",\"age\":1,\"email\":\"secret-value-1234secret-value-1234\"}",
    ] {
        let r = c.json("POST", "/users", body);
        assert!(r.status == 413 || r.status == 422, "{r:?}");
        let all = format!("{:?}", r);
        assert!(!all.contains("secret"), "an error answer echoes input: {all}");
        err_of(&r);
    }
    assert_eq!(user_count(&mut c), 2, "a refused create must not store a user");

    // the query limit
    let r = c.get("/users?limit=1");
    assert_eq!(num_after(&r.text(), "count"), Some(1));
    for q in ["limit=0", "limit=abc", "limit=1001", "limit=-1", "limit="] {
        let r = c.get(&format!("/users?{q}"));
        expect_err(&r, 400, "bad_request", "", -1);
    }

    // the batch: 100 objects, then 100 with a bad row at index 57 (nothing applied), then bad JSON in the middle
    let r = c.json("POST", "/users/batch", &batch_body(100, None, "b"));
    assert_eq!(r.status, 201, "{r:?}");
    assert_eq!(r.text(), "{\"created\":100,\"first\":4,\"last\":103}");
    assert_eq!(user_count(&mut c), 102);
    let bad = batch_body(100, Some(57), "x");
    let r = c.json("POST", "/users/batch", &bad);
    let e = err_of(&r);
    assert_eq!((r.status, e.code.as_str(), e.row, e.field.as_str()), (422, "range", Some(57), "age"), "{r:?}");
    assert_eq!(e.offset as usize, bad.find("\"age\":500").unwrap() + 6, "the offset is absolute in the body");
    assert_eq!(user_count(&mut c), 102, "a rejected batch applied a row");
    let r = c.json("POST", "/users/batch", "[{\"name\":\"x\",\"age\":1},{\"name\":\"y\",\"age\":2},{\"name\":");
    let e = err_of(&r);
    assert_eq!((r.status, e.code.as_str(), e.row), (400, "syntax", Some(2)), "{r:?}");
    assert_eq!(user_count(&mut c), 102);
    let r = c.json("POST", "/users/batch", "{\"name\":\"x\",\"age\":1}");
    assert!(r.status == 422 || r.status == 400, "{r:?}");
    assert_eq!(user_count(&mut c), 102);
    expect_err(&c.send("POST", "/users/batch", "Content-Type: text/plain\r\n", "[]"), 415, "unsupported_media_type", "", -1);
    let r = c.json("POST", "/users/batch", "[]");
    assert_eq!(r.text(), "{\"created\":0,\"first\":0,\"last\":0}");

    // the body over the limit of the service (256 KiB) is refused from the head, then the connection ends
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(b"POST /users HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: 300000\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).expect("an answer");
        expect_err(&resp, 413, "body_too_large", "", -1);
        assert!(resp.closes(), "{resp:?}");
        assert!(rest_of(&mut r).is_empty());
    }

    // smuggling rows of lane 333: one 400 (or 501), then the end of the stream; the request that follows is never parsed
    let tail = b"GET /health HTTP/1.1\r\nHost: t\r\n\r\n";
    let rows: Vec<(&str, &[u8], u16)> = vec![
        ("CL then TE", b"POST /users HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", 400),
        ("two CL", b"POST /users HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello", 400),
        ("CL with plus", b"POST /users HTTP/1.1\r\nHost: t\r\nContent-Length: +5\r\n\r\nhello", 400),
        ("TE gzip", b"POST /users HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: gzip\r\n\r\n", 501),
        ("space before the colon", b"POST /users HTTP/1.1\r\nHost: t\r\nContent-Length : 5\r\n\r\nhello", 400),
        ("bare LF in the head", b"GET /health HTTP/1.1\nHost: t\n\n", 400),
        ("two Host", b"GET /health HTTP/1.1\r\nHost: t\r\nHost: u\r\n\r\n", 400),
    ];
    for (what, bytes, status) in rows {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut all = bytes.to_vec();
        all.extend_from_slice(tail);
        s.write_all(&all).unwrap();
        let resp = read_response(&mut r, false).unwrap_or_else(|| panic!("{what}: no answer"));
        assert_eq!(resp.status, status, "{what}: {resp:?}");
        err_of(&resp);
        assert!(resp.closes(), "{what}: no Connection: close");
        let after = rest_of(&mut r);
        assert!(after.is_empty(), "{what}: bytes after the one answer: {:?}", String::from_utf8_lossy(&after));
    }
    // a near miss that passes: a chunked JSON body
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let (p1, p2) = ("{\"name\":", "\"dee\",\"age\":7,\"email\":\"d@e\"}");
        let req = format!("POST /users HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{p1}\r\n{:x}\r\n{p2}\r\n0\r\n\r\n", p1.len(), p2.len());
        s.write_all(req.as_bytes()).unwrap();
        let resp = read_response(&mut r, false).expect("an answer");
        assert_eq!(resp.status, 201, "{resp:?}");
    }
    drop(c);
    let out = srv.shutdown();
    assert!(out.contains("DRAINED connections"), "{out}");
    eprintln!("rest_334: crud, the error rows, a 100-row batch, a rejected batch at row 57, 7 smuggling rows; drain: {}", out.trim());
}

// ---------------------------------------------------------------------------------------------------------------------
// 20 concurrent clients, each creating 20 users: distinct ids, and the final list holds all 400
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn c4_twenty_concurrent_clients_create_twenty_users_each() {
    let _g = lock();
    let srv = Server::start("rest_334_users_b", 64, None);
    let port = srv.port;
    let handles: Vec<_> = (0..20usize)
        .map(|k| {
            std::thread::spawn(move || {
                let s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
                s.set_read_timeout(Some(limit(60))).unwrap();
                let mut c = Client::new(s);
                let mut ids = Vec::new();
                for i in 0..20usize {
                    let r = c.json("POST", "/users", &format!("{{\"name\":\"c{k}u{i}\",\"age\":{}}}", (k + i) % 100));
                    assert_eq!(r.status, 201, "{r:?}");
                    let loc = r.header("location").expect("Location").to_string();
                    let id: i64 = loc.strip_prefix("/users/").unwrap().parse().unwrap();
                    assert!(r.text().starts_with(&format!("{{\"id\":{id},\"name\":\"c{k}u{i}\"")), "{r:?}");
                    ids.push(id);
                }
                ids
            })
        })
        .collect();
    let mut all: Vec<i64> = Vec::new();
    for h in handles {
        all.extend(h.join().expect("a client thread"));
    }
    let n = all.len();
    all.sort();
    all.dedup();
    assert_eq!((n, all.len()), (400, 400), "ids are not distinct");
    assert_eq!((all[0], all[399]), (1, 400));
    let mut c = Client::new(srv.connect());
    let r = c.get("/users?limit=1000");
    let t = r.text();
    assert_eq!(num_after(&t, "count"), Some(400));
    assert_eq!(t.matches("\"id\":").count(), 400);
    for k in 0..20 {
        for i in 0..20 {
            assert!(t.contains(&format!("\"name\":\"c{k}u{i}\"")), "user c{k}u{i} missing from the list");
        }
    }
    drop(c);
    let out = srv.shutdown();
    assert!(out.contains("DRAINED connections 22 requests 402"), "{out}");
    eprintln!("rest_334: 20 clients x 20 creates, 400 distinct ids, the list holds 400; drain: {}", out.trim());
}

// ---------------------------------------------------------------------------------------------------------------------
// 1,000 sequential requests: descriptors and memory stay flat
// ---------------------------------------------------------------------------------------------------------------------

fn fd_count(pid: u32) -> usize {
    common::open_fd_count(pid).expect("the descriptor count of the server")
}

fn peak_of(json: &Path) -> u64 {
    let text = fs::read_to_string(json).expect("the stats record");
    let rest = text.split("\"peak_live_bytes\":").nth(1).expect("peak_live_bytes in the record");
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().expect("a number")
}

/// n requests, a connection per ten of them (the tenth says close): health, a read, a refused create, a 404, a 405.
fn many_requests(name: &str, n: usize) -> (u64, usize, usize) {
    let json = scratch().join(format!("{name}.json"));
    let _ = fs::remove_file(&json);
    let srv = Server::start(name, 16, Some(&json));
    {
        let mut c = Client::new(srv.connect());
        let r = c.send("POST", "/users", "Content-Type: application/json\r\nConnection: close\r\n", "{\"name\":\"ann\",\"age\":30}");
        assert_eq!(r.status, 201);
        assert!(rest_of(&mut c.r).is_empty());
    }
    // Sample baseline fds after the setup connection closes (EOF proves service closed its socket) so lazy persistent reactor init (epoll/kqueue) is settled.
    let fds_start = fd_count(srv.pid());
    let mut done = 0;
    while done < n {
        let mut c = Client::new(srv.connect());
        for k in 0..10usize {
            let last = k == 9;
            let hdr = if last { "Connection: close\r\n" } else { "" };
            let (r, status) = match (done + k) % 5 {
                0 => (c.send("GET", "/health", hdr, ""), 200),
                1 => (c.send("GET", "/users/1", hdr, ""), 200),
                2 => (c.send("POST", "/users", &format!("Content-Type: application/json\r\n{hdr}"), "{\"name\":1,\"age\":2}"), 422),
                3 => (c.send("GET", "/users/9", hdr, ""), 404),
                _ => (c.send("DELETE", "/health", hdr, ""), 405),
            };
            assert_eq!(r.status, status, "{r:?}");
            if last {
                assert!(r.closes());
                assert!(rest_of(&mut c.r).is_empty());
            }
        }
        done += 10;
    }
    // a last request is the barrier: every earlier connection has been closed by the service before it is answered
    let mut c = Client::new(srv.connect());
    assert_eq!(c.get("/health").status, 200);
    let fds_busy = fd_count(srv.pid());
    drop(c);
    let out = srv.shutdown();
    let conns = n / 10 + 3; // the n requests, the creating connection, the barrier and the shutdown
    assert!(out.contains(&format!("DRAINED connections {conns} requests {}", n + 3)), "{out}");
    (peak_of(&json), fds_start, fds_busy)
}

#[test]
fn c4_one_thousand_sequential_requests_leave_descriptors_and_memory_flat() {
    let _g = lock();
    let (peak100, fd0_a, fd1_a) = many_requests("rest_334_users_d100", 100);
    let (peak1000, fd0_b, fd1_b) = many_requests("rest_334_users_d1000", 1000);
    eprintln!("rest_334: peak_live_bytes after 100 requests {peak100}, after 1000 requests {peak1000}; descriptors {fd0_a} to {fd1_a} and {fd0_b} to {fd1_b} (the barrier connection is open at the second count)");
    // the second count includes the barrier connection itself (one socket) and nothing else
    assert_eq!(fd1_a, fd0_a + 1);
    assert_eq!(fd1_b, fd0_b + 1);
    assert_eq!(fd0_a, fd0_b, "the service starts with the same descriptors");
    let diff = peak1000.abs_diff(peak100);
    assert!(diff <= 4096, "peak_live_bytes differs by {diff} (> 4096): {peak100} versus {peak1000}");
}

#[test]
fn drop_kills_hanging_child_even_when_finish_panics() {
    let child = Command::new("sleep").arg("60").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("spawn sleep");
    let pid = child.id();
    let (_otx, out_rx) = mpsc::channel();
    let (_etx, err_rx) = mpsc::channel();
    let mut srv = Server { child: Some(child), pid: Some(pid), waiter: None, out_rx, err_rx, port: 0 };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = srv.finish_within(Duration::from_millis(50));
    }));
    assert!(res.is_err());
    drop(srv);
    let still_alive = unsafe { kill(pid as i32, 0) } == 0;
    if still_alive {
        unsafe { kill(pid as i32, 9); }
        panic!("orphan process pid {pid} survived Server::drop after finish panic");
    }
}
