//! Lane 333 (B-966, HTTP half; DECISIONS 117.333): the HTTP/1.1 server toolkit and client of std/httpnet.cm on the wire, and the
//! seeded mutation fuzz of std/http.cm in C. C backend only (the interpreter has no sockets).
//!
//! Every program is emitted as C and compiled with `gcc -O0 -fsanitize=undefined,address -Wall -Werror` (the fuzz at -O2 as
//! well) and run with `ASAN_OPTIONS=detect_leaks=1`; a run that prints a sanitizer report fails. Every socket is on 127.0.0.1:
//! the server under test listens there and the raw `TcpStream`s and the Rust-side servers of the client test use only that
//! address. The ports are free ports written into the source (`common::free_ports`). Wire tests run one at a time (a lock), and
//! the time bounds are the stated ones multiplied by `common::load_factor()` (reports from a loaded laptop, not guarantees).
//! Generated files go to `scratch/http_333/` (git-ignored).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/http_333"), "run")).clone()
}

fn host_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host").join(format!("{name}.cm"))).expect("read the host program")
}

/// Emit C for `text`, compile it (sanitizers, or `-O2` alone), return the binary. Panics with the compiler's text on failure.
fn build_text(name: &str, text: &str, sanitize: bool, trace: bool) -> PathBuf {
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
    let mut cc = Command::new("gcc");
    if sanitize {
        cc.args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]);
    } else {
        cc.args(["-O2", "-Wall", "-Werror", "-o"]);
    }
    let cc = cc.arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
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
// the server under test
// ---------------------------------------------------------------------------------------------------------------------

struct Server {
    child: Option<Child>,
    out_rx: mpsc::Receiver<String>,
    err_rx: mpsc::Receiver<String>,
    port: u16,
}

struct Cfg {
    window: u32,
    keep: u32,
    head: u32,
    idle: u32,
    body: u32,
    maxreq: u32,
    conns: u32,
}

const GENEROUS: Cfg = Cfg { window: 65536, keep: 20000, head: 20000, idle: 20000, body: 30000, maxreq: 1000, conns: 64 };

fn server_source(cfg: &Cfg, port: u16) -> String {
    host_source("http_333_server")
        .replace("__PORT__", &port.to_string())
        .replace("__KEEP__", &cfg.keep.to_string())
        .replace("__HEAD__", &cfg.head.to_string())
        .replace("__IDLE__", &cfg.idle.to_string())
        .replace("__BODY__", &cfg.body.to_string())
        .replace("__MAXREQ__", &cfg.maxreq.to_string())
        .replace("__CONNS__", &cfg.conns.to_string())
        .replace("__WINDOW__", &cfg.window.to_string())
}

// The server program (tests/host/http_333_server.cm) calls hn_permits_new once and hn_read_request for every request it serves, and
// the tests that start it (c4_wire_..., c2_two_hundred_..., c6_slow_head_..., c7_drain_..., c9_one_thousand_...) compare what it
// sends with the spec's bytes, not with the interpreter (sockets have no interpreter run). tools/core_map.py reads the next line and
// fills the diff and unit cells of these two functions with this file (docs/spec/CORE_MAP_SPEC.md, DECISIONS 117.145).
// diff-model: hn_read_request hn_permits_new
impl Server {
    fn start(name: &str, cfg: &Cfg, stats: Option<&Path>) -> Server {
        let port = common::free_ports(1)[0];
        let bin = build_text(name, &server_source(cfg, port), true, stats.is_some());
        let mut cmd = Command::new(&bin);
        if stats.is_some() {
            cmd.env("CAIMAN_TRACE", "on");
        }
        cmd.env("ASAN_OPTIONS", "detect_leaks=1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(p) = stats {
            cmd.env("CAIMAN_STATS_JSON", p);
        }
        let mut child = cmd.spawn().expect("start the server");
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
            assert!(n > 0, "the server ended before it reported READY");
            if line.trim().ends_with("READY") {
                break;
            }
        }
        // the rest of stdout is read all the time: a run with CAIMAN_TRACE prints a line per scheduler step
        let (otx, out_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = String::new();
            let _ = stdout.read_to_string(&mut rest);
            let _ = otx.send(rest);
        });
        Server { child: Some(child), out_rx, err_rx, port }
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().expect("child").id()
    }

    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect to the server");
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
        let mut child = self.child.take().expect("child");
        let (tx, rx) = mpsc::channel();
        let h = std::thread::spawn(move || {
            let st = child.wait();
            let _ = tx.send(());
            st
        });
        rx.recv_timeout(limit(60)).expect("the server did not end after POST /shutdown (drain hung)");
        let status = h.join().unwrap().expect("wait");
        let rest = self.out_rx.recv_timeout(limit(10)).unwrap_or_default();
        let err = self.err_rx.recv_timeout(limit(10)).unwrap_or_default();
        clean_stderr(&err);
        assert!(status.success(), "server exit status {status:?}\nstdout: {rest}\nstderr: {err}");
        rest
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// a small HTTP/1.1 response reader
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
    if resp.header("transfer-encoding").map(|v| v.eq_ignore_ascii_case("chunked")).unwrap_or(false) {
        loop {
            let mut sz = String::new();
            r.read_line(&mut sz).unwrap();
            let n = usize::from_str_radix(sz.trim().split(';').next().unwrap(), 16).expect("chunk size");
            if n == 0 {
                let mut e = String::new();
                r.read_line(&mut e).unwrap();
                break;
            }
            let mut buf = vec![0u8; n + 2];
            r.read_exact(&mut buf).unwrap();
            resp.body.extend_from_slice(&buf[..n]);
        }
    } else if let Some(n) = resp.header("content-length").map(|v| v.parse::<usize>().expect("length")) {
        resp.body = vec![0u8; n];
        r.read_exact(&mut resp.body).unwrap();
    } else {
        r.read_to_end(&mut resp.body).unwrap();
    }
    Some(resp)
}

/// Read to the end of the stream: the bytes still there (an `Err` of a reset counts as the end).
fn rest_of<R: Read>(r: &mut R) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = r.read_to_end(&mut v);
    v
}

/// The bytes the server's `/data/<n>` route makes: an LCG seeded n, and their sum.
fn data_of(n: usize) -> (Vec<u8>, u64) {
    let mut x = n as u64;
    let mut v = Vec::with_capacity(n);
    let mut sum = 0u64;
    for _ in 0..n {
        x = (x * 1103515245 + 12345) % 2147483648;
        let b = ((x / 65536) % 256) as u8;
        sum += b as u64;
        v.push(b);
    }
    (v, sum)
}

fn check_data(resp: &Resp, n: usize, head_req: bool) {
    assert_eq!(resp.status, 200, "{resp:?}");
    let (body, sum) = data_of(n);
    assert_eq!(resp.header("x-sum"), Some(sum.to_string().as_str()));
    assert_eq!(resp.header("content-length"), Some(n.to_string().as_str()));
    assert!(resp.header("date").map(|d| d.ends_with(" GMT")).unwrap_or(false), "Date header: {resp:?}");
    if head_req {
        assert!(resp.body.is_empty());
    } else {
        assert_eq!(resp.body, body);
    }
}

fn get(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: t\r\n\r\n").into_bytes()
}

// ---------------------------------------------------------------------------------------------------------------------
// c1 to c5 and the request cap: one server
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn c4_wire_keep_alive_pipelining_bodies_limits_and_smuggling() {
    let _g = lock();
    let srv = Server::start("http_333_server_a", &GENEROUS, None);

    // (c1) 100 sequential requests on one keep-alive connection
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        for i in 0..100usize {
            let n = (i * 37) % 3000;
            s.write_all(&get(&format!("/data/{n}"))).unwrap();
            let resp = read_response(&mut r, false).expect("an answer");
            check_data(&resp, n, false);
            assert!(!resp.closes(), "request {i} said close");
        }
        s.write_all(&get("/count")).unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!(String::from_utf8_lossy(&resp.body), "101");
    }
    // (c1) 50 concurrent connections of 20 requests each
    let port = srv.port;
    let handles: Vec<_> = (0..50usize)
        .map(|k| {
            std::thread::spawn(move || {
                let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
                s.set_read_timeout(Some(limit(30))).unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                for i in 0..20usize {
                    let n = (k * 131 + i * 17) % 5000;
                    s.write_all(&get(&format!("/data/{n}"))).unwrap();
                    let resp = read_response(&mut r, false).expect("an answer");
                    check_data(&resp, n, false);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("a client thread failed");
    }
    // (c2) 20 pipelined requests in one write, answered in order
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut all = Vec::new();
        for i in 0..20usize {
            all.extend(get(&format!("/data/{}", i * 11)));
        }
        s.write_all(&all).unwrap();
        for i in 0..20usize {
            let resp = read_response(&mut r, false).expect("an answer");
            check_data(&resp, i * 11, false);
        }
    }
    // (c3) a chunked request body, Expect: 100-continue, HEAD, 404 and 405 with Allow
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;x=y\r\n world\r\n0\r\nTr: 1\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (200, &b"hello world"[..]));
        assert_eq!(resp.header("x-len"), Some("11"));
        s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n").unwrap();
        let interim = read_response(&mut r, false).expect("the 100 line");
        assert_eq!(interim.status, 100);
        s.write_all(b"abcde").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (200, &b"abcde"[..]));
        s.write_all(b"HEAD /data/10 HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        let resp = read_response(&mut r, true).unwrap();
        check_data(&resp, 10, true);
        s.write_all(&get("/nope")).unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().status, 404);
        s.write_all(b"DELETE /health HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!(resp.status, 405);
        assert_eq!(resp.header("allow"), Some("GET, HEAD"));
        s.write_all(b"GET /echo HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.header("allow")), (405, Some("POST")));
        s.write_all(&get("/health")).unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
        // Expect: 100-continue on a request with no body gets no 100 line
        s.write_all(b"GET /health HTTP/1.1\r\nHost: t\r\nExpect: 100-continue\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (200, &b"ok"[..]));
        // B-1175: Upgrade, and a Connection token that names it, are kept and never acted on: an ordinary 200 (never 101 or
        // 426), the connection stays open and the next request on it is answered
        s.write_all(b"GET /health HTTP/1.1\r\nHost: t\r\nConnection: Upgrade, HTTP2-Settings\r\nUpgrade: h2c\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.body.as_slice(), resp.closes()), (200, &b"ok"[..], false), "Upgrade: {resp:?}");
        assert!(resp.header("upgrade").is_none(), "Upgrade: {resp:?}");
        s.write_all(&get("/health")).unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
        // header lines that would break the framing are refused by hn_respond: one answer, a 500
        s.write_all(&get("/badheaders")).unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (500, &b"headers refused"[..]));
        s.write_all(&get("/health")).unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
    }
    // an HTTP/1.0 request that asks for keep-alive gets Connection: keep-alive and the connection stays usable
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(b"GET /health HTTP/1.0\r\nConnection: keep-alive\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!((resp.status, resp.header("connection")), (200, Some("keep-alive")));
        s.write_all(b"GET /health HTTP/1.0\r\nConnection: keep-alive\r\n\r\n").unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
    }
    // an HTTP/1.0 request is answered and closed
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(b"GET /health HTTP/1.0\r\n\r\n").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert!(resp.status == 200 && resp.closes());
        assert!(rest_of(&mut r).is_empty());
    }
    // (c4) each limit gets its status and then the connection closes
    let big_header = |n: usize| format!("X: {}\r\n", "v".repeat(n));
    let mut many = String::from("GET /health HTTP/1.1\r\nHost: t\r\n");
    for i in 0..64 {
        many.push_str(&format!("F{i}: v\r\n"));
    }
    many.push_str("\r\n");
    let limits: Vec<(&str, Vec<u8>, u16)> = vec![
        ("body over max_body", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 1048577\r\n\r\n".to_vec(), 413),
        ("expect with a body over max_body", b"POST /echo HTTP/1.1\r\nHost: t\r\nExpect: 100-continue\r\nContent-Length: 2000000\r\n\r\n".to_vec(), 413),
        ("header block", format!("GET /health HTTP/1.1\r\nHost: t\r\n{}{}{}\r\n", big_header(8000), big_header(8000), big_header(900)).into_bytes(), 431),
        ("field count", many.into_bytes(), 431),
        ("field value over 8192", format!("GET /health HTTP/1.1\r\nHost: t\r\n{}\r\n", big_header(8193)).into_bytes(), 431),
        ("request line", format!("GET /{} HTTP/1.1\r\nHost: t\r\n\r\n", "a".repeat(8200)).into_bytes(), 414),
        ("version 2.0", b"GET /health HTTP/2.0\r\nHost: t\r\n\r\n".to_vec(), 505),
        ("version 1.2", b"GET /health HTTP/1.2\r\nHost: t\r\n\r\n".to_vec(), 505),
        ("version garbage", b"GET /health HTTP/x\r\nHost: t\r\n\r\n".to_vec(), 400),
        ("chunk total over max_body", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\n100001\r\n".to_vec(), 413),
    ];
    for (what, bytes, status) in limits {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(&bytes).unwrap();
        let resp = read_response(&mut r, false).unwrap_or_else(|| panic!("{what}: no answer"));
        assert_eq!(resp.status, status, "{what}: {resp:?}");
        assert!(resp.closes(), "{what}: no Connection: close");
        assert!(rest_of(&mut r).is_empty(), "{what}: bytes after the answer");
    }
    // (c5) each smuggling and desynchronisation row: exactly one answer, then the end of the stream, and the request that
    // follows in the same bytes is never parsed
    let tail = b"GET /health HTTP/1.1\r\nHost: t\r\n\r\n";
    let rows: Vec<(&str, &[u8], u16)> = vec![
        ("CL then TE", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", 400),
        ("TE then CL", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n", 400),
        ("two CL, equal", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello", 400),
        ("two CL, different", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello", 400),
        ("CL list", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5, 5\r\n\r\nhello", 400),
        ("CL with plus", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: +5\r\n\r\nhello", 400),
        ("CL negative", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: -1\r\n\r\n", 400),
        ("CL hex", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 0x5\r\n\r\nhello", 400),
        ("CL with a letter", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5a\r\n\r\nhello", 400),
        ("CL empty", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length:\r\n\r\n", 400),
        ("CL of 19 digits", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 1000000000000000000\r\n\r\n", 400),
        ("TE gzip", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: gzip\r\n\r\n", 501),
        ("TE chunked, gzip", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked, gzip\r\n\r\n0\r\n\r\n", 501),
        ("TE gzip, chunked", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n", 501),
        ("TE twice", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", 501),
        ("TE in HTTP/1.0", b"POST /echo HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", 400),
        ("space before the colon", b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length : 5\r\n\r\nhello", 400),
        ("obsolete line fold", b"GET /health HTTP/1.1\r\nHost: t\r\nX: a\r\n folded\r\n\r\n", 400),
        ("bare LF in the head", b"GET /health HTTP/1.1\nHost: t\n\n", 400),
        ("bare CR in a value", b"GET /health HTTP/1.1\r\nHost: t\r\nX: a\rb\r\n\r\n", 400),
        ("NUL in a value", b"GET /health HTTP/1.1\r\nHost: t\r\nX: a\x00b\r\n\r\n", 400),
        ("control byte in a value", b"GET /health HTTP/1.1\r\nHost: t\r\nX: a\x01b\r\n\r\n", 400),
        ("name that is not a token", b"GET /health HTTP/1.1\r\nHost: t\r\nX(Y: v\r\n\r\n", 400),
        ("two Host", b"GET /health HTTP/1.1\r\nHost: t\r\nHost: u\r\n\r\n", 400),
        ("no Host", b"GET /health HTTP/1.1\r\n\r\n", 400),
        ("ftp target", b"GET ftp://t/ HTTP/1.1\r\nHost: t\r\n\r\n", 400),
        ("Host with userinfo (B-1175)", b"GET /health HTTP/1.1\r\nHost: u@t\r\n\r\n", 400),
        ("Host with a space (B-1175)", b"GET /health HTTP/1.1\r\nHost: t t\r\n\r\n", 400),
        ("userinfo in an absolute-form target (B-1175)", b"GET http://u:p@t/health HTTP/1.1\r\nHost: t\r\n\r\n", 400),
        ("asterisk with GET", b"GET * HTTP/1.1\r\nHost: t\r\n\r\n", 400),
        ("CONNECT", b"CONNECT t:443 HTTP/1.1\r\nHost: t\r\n\r\n", 501),
        ("two empty lines before the request", b"\r\n\r\nGET /health HTTP/1.1\r\nHost: t\r\n\r\n", 400),
        ("chunk size garbage", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nhello\r\n0\r\n\r\n", 400),
        ("chunk size without digits", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\n\r\nhello\r\n0\r\n\r\n", 400),
        ("chunk size overflow", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n", 400),
        ("chunk not followed by CRLF", b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhelloXX0\r\n\r\n", 400),
    ];
    let count = rows.len();
    for (what, bytes, status) in rows {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut all = bytes.to_vec();
        all.extend_from_slice(tail);
        s.write_all(&all).unwrap();
        let resp = read_response(&mut r, false).unwrap_or_else(|| panic!("{what}: no answer"));
        assert_eq!(resp.status, status, "{what}: {resp:?}");
        let after = rest_of(&mut r);
        assert!(after.is_empty(), "{what}: bytes after the one answer: {:?}", String::from_utf8_lossy(&after));
    }
    eprintln!("http_333: {count} smuggling rows, each one answer then the end of the stream");
    // near misses that must pass
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length:   5  \r\n\r\nhello").unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"hello");
        s.write_all(b"POST /echo HTTP/1.1\r\nHost:t\r\nTransfer-Encoding: Chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n").unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"hi");
        s.write_all(b"\r\nGET /health HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
    }
    // the requests-per-connection cap: the 1,000th request on a connection is answered with Connection: close
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        for i in 1..=1000usize {
            s.write_all(&get("/health")).unwrap();
            let resp = read_response(&mut r, false).expect("an answer");
            assert_eq!(resp.closes(), i == 1000, "request {i}: {resp:?}");
        }
        assert!(rest_of(&mut r).is_empty());
    }
    let out = srv.shutdown();
    assert!(out.contains("DRAINED connections"), "{out}");
}

// ---------------------------------------------------------------------------------------------------------------------
// c2 with a small parser window: 200 pipelined requests in one write, answered in order (the reader must not drop the bytes
// that the window could not take: found by the validator of lane 333)
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn c2_two_hundred_pipelined_requests_through_a_window_of_1024_bytes() {
    let _g = lock();
    let cfg = Cfg { window: 1024, keep: 20000, head: 20000, idle: 20000, body: 30000, maxreq: 1000, conns: 8 };
    let srv = Server::start("http_333_server_w", &cfg, None);
    let mut s = srv.connect();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut all = Vec::new();
    for i in 1..=200usize {
        all.extend(get(&format!("/data/{i}")));
    }
    all.extend_from_slice(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 3000\r\n\r\n");
    all.extend(std::iter::repeat(b'z').take(3000));
    all.extend_from_slice(b"GET /health HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n");
    s.write_all(&all).unwrap();
    for i in 1..=200usize {
        let resp = read_response(&mut r, false).unwrap_or_else(|| panic!("no answer for request {i}"));
        check_data(&resp, i, false);
    }
    let resp = read_response(&mut r, false).expect("the echo answer");
    assert_eq!(resp.body.len(), 3000);
    let resp = read_response(&mut r, false).expect("the last answer");
    assert_eq!((resp.status, resp.body.as_slice()), (200, &b"ok"[..]));
    assert!(resp.closes());
    assert!(rest_of(&mut r).is_empty());
    let out = srv.shutdown();
    assert!(out.contains("DRAINED"), "{out}");
}

// ---------------------------------------------------------------------------------------------------------------------
// c6: deadlines (limits: keep-alive idle 500 ms, head total 1,000 ms)
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn c6_slow_head_gets_408_and_an_idle_keep_alive_connection_closes_at_its_time() {
    let _g = lock();
    let cfg = Cfg { window: 65536, keep: 500, head: 1000, idle: 5000, body: 30000, maxreq: 1000, conns: 16 };
    let srv = Server::start("http_333_server_b", &cfg, None);
    let f = common::load_factor();
    // a client that sends one byte every 300 ms: 408 within 1,500 ms, then the close
    {
        let s = srv.connect();
        let mut w = s.try_clone().unwrap();
        let t0 = Instant::now();
        let feeder = std::thread::spawn(move || {
            for b in b"GET /health HTTP/1.1\r\nHost: t\r\n".iter() {
                if w.write_all(&[*b]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        let mut r = BufReader::new(s.try_clone().unwrap());
        let resp = read_response(&mut r, false).expect("a 408 answer");
        let t_answer = t0.elapsed();
        assert_eq!(resp.status, 408, "{resp:?}");
        assert!(resp.closes());
        assert!(rest_of(&mut r).is_empty());
        let t_close = t0.elapsed();
        s.shutdown(std::net::Shutdown::Both).ok();
        feeder.join().unwrap();
        eprintln!("http_333: slow head: 408 after {:?}, close after {:?} (head time 1000 ms; bound 1500 ms x load factor {f}; a report from a loaded laptop)", t_answer, t_close);
        assert!(t_answer >= Duration::from_millis(900), "408 too early: {t_answer:?}");
        assert!(t_close <= Duration::from_millis(1500 * f), "close too late: {t_close:?}");
    }
    // an idle keep-alive connection closes silently at the idle time (500 ms), within 650 ms
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(&get("/health")).unwrap();
        assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
        let t0 = Instant::now();
        let rest = rest_of(&mut r);
        let t = t0.elapsed();
        eprintln!("http_333: idle keep-alive closed after {t:?} (idle time 500 ms; bound 650 ms x load factor {f}; a report from a loaded laptop)");
        assert!(rest.is_empty(), "bytes on an idle close: {rest:?}");
        assert!(t >= Duration::from_millis(400), "closed too early: {t:?}");
        assert!(t <= Duration::from_millis(650 * f), "closed too late: {t:?}");
    }
    // a connection that sends nothing is closed without an answer
    {
        let s = srv.connect();
        let mut r = BufReader::new(s);
        let t0 = Instant::now();
        let rest = rest_of(&mut r);
        assert!(rest.is_empty() && t0.elapsed() >= Duration::from_millis(400) && t0.elapsed() <= Duration::from_millis(650 * f));
    }
    // a body that stops half way is a 408 at the idle time of a read (5,000 ms is too long here: send the head and 3 of 10 bytes
    // is covered by the head and body clocks of the library; this row checks only that a complete slow-start body is served)
    {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 6\r\n\r\nabc").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        s.write_all(b"def").unwrap();
        let resp = read_response(&mut r, false).unwrap();
        assert_eq!(resp.body, b"abcdef");
    }
    let out = srv.shutdown();
    assert!(out.contains("DRAINED"), "{out}");
}

// ---------------------------------------------------------------------------------------------------------------------
// c7: cancelling the acceptor while a request is in flight
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn c7_drain_lets_the_request_in_flight_finish_and_returns_every_permit() {
    let _g = lock();
    let cfg = Cfg { window: 65536, keep: 20000, head: 20000, idle: 20000, body: 30000, maxreq: 1000, conns: 4 };
    let mut srv = Server::start("http_333_server_c", &cfg, None);
    let mut slow = srv.connect();
    let mut slow_r = BufReader::new(slow.try_clone().unwrap());
    slow.write_all(&get("/wait")).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // the shutdown request arrives while /wait is in flight
    let mut s = srv.connect();
    let mut r = BufReader::new(s.try_clone().unwrap());
    s.write_all(b"POST /shutdown HTTP/1.1\r\nHost: t\r\nContent-Length: 0\r\n\r\n").unwrap();
    assert_eq!(read_response(&mut r, false).unwrap().body, b"bye");
    // the request in flight finishes, says close, and the connection ends
    let resp = read_response(&mut slow_r, false).expect("the request in flight is answered");
    assert_eq!((resp.status, resp.body.as_slice()), (200, &b"done"[..]));
    assert!(resp.closes(), "a connection draining must say Connection: close: {resp:?}");
    assert!(rest_of(&mut slow_r).is_empty());
    // no request is served after the cancel: the listener is gone
    std::thread::sleep(Duration::from_millis(100));
    match TcpStream::connect(("127.0.0.1", srv.port)) {
        Err(_) => {}
        Ok(mut late) => {
            late.set_read_timeout(Some(Duration::from_secs(2))).ok();
            let _ = late.write_all(&get("/health"));
            let got = rest_of(&mut late);
            assert!(got.is_empty(), "a request was served after the cancel: {:?}", String::from_utf8_lossy(&got));
        }
    }
    let out = srv.finish();
    assert!(out.contains("DRAINED connections 2 requests 2"), "{out}");
}

// ---------------------------------------------------------------------------------------------------------------------
// c9: 1,000 sequential connections: descriptors and memory stay flat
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

fn many_connections(name: &str, n: usize) -> (u64, usize, usize) {
    let cfg = Cfg { window: 65536, keep: 20000, head: 20000, idle: 20000, body: 30000, maxreq: 1000, conns: 16 };
    let json = scratch().join(format!("{name}.json"));
    let _ = fs::remove_file(&json);
    let srv = Server::start(name, &cfg, Some(&json));
    let mut fds_start = 0;
    for i in 0..n {
        let mut s = srv.connect();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(format!("GET /data/{} HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n", i % 50).as_bytes()).unwrap();
        let resp = read_response(&mut r, false).expect("an answer");
        check_data(&resp, i % 50, false);
        assert!(rest_of(&mut r).is_empty());
        if i == 0 {
            // Sample baseline fds after connection 0 closes (EOF above proves server closed its socket) so lazy persistent reactor init (epoll/kqueue) is settled.
            fds_start = fd_count(srv.pid());
        }
    }
    // a last request is the barrier: every earlier connection has been closed by the server before it is answered
    let mut s = srv.connect();
    let mut r = BufReader::new(s.try_clone().unwrap());
    s.write_all(&get("/health")).unwrap();
    assert_eq!(read_response(&mut r, false).unwrap().body, b"ok");
    let fds_busy = fd_count(srv.pid());
    drop(r);
    drop(s);
    let out = srv.shutdown();
    assert!(out.contains(&format!("DRAINED connections {} requests {}", n + 2, n + 2)), "{out}");
    (peak_of(&json), fds_start, fds_busy)
}

#[test]
fn c9_one_thousand_sequential_connections_leave_descriptors_and_memory_flat() {
    let _g = lock();
    let (peak100, fd0_a, fd1_a) = many_connections("http_333_server_d100", 100);
    let (peak1000, fd0_b, fd1_b) = many_connections("http_333_server_d1000", 1000);
    eprintln!("http_333: peak_live_bytes after 100 connections {peak100}, after 1000 connections {peak1000}; descriptors {fd0_a} to {fd1_a} and {fd0_b} to {fd1_b} (the barrier connection is open at the second count)");
    // the second count includes the barrier connection itself (one socket) and nothing else
    assert_eq!(fd1_a, fd0_a + 1);
    assert_eq!(fd1_b, fd0_b + 1);
    assert_eq!(fd0_a, fd0_b, "the server starts with the same descriptors");
    let diff = peak1000.abs_diff(peak100);
    assert!(diff <= 4096, "peak_live_bytes differs by {diff} (> 4096): {peak100} versus {peak1000}");
}

// ---------------------------------------------------------------------------------------------------------------------
// c8: the client against a scripted server written in Rust
// ---------------------------------------------------------------------------------------------------------------------

enum Hold {
    UntilClientCloses,
    CloseNow,
    CloseAfterWrite,
}

fn read_head<R: BufRead>(r: &mut R) -> String {
    let mut head = String::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap() == 0 {
            return head;
        }
        head.push_str(&l);
        if l == "\r\n" {
            return head;
        }
    }
}

fn scripted(case: usize) -> (Vec<u8>, Hold) {
    let h = |s: &str| s.as_bytes().to_vec();
    match case {
        0 => (h("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello"), Hold::UntilClientCloses),
        1 => (h("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n"), Hold::UntilClientCloses),
        2 => (h("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nuntil-close"), Hold::CloseAfterWrite),
        3 => (h("HTTP/1.1 204 No Content\r\n\r\n"), Hold::UntilClientCloses),
        4 => (h("HTTP/1.1 304 Not Modified\r\nContent-Length: 100\r\n\r\n"), Hold::UntilClientCloses),
        5 => (h("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n"), Hold::UntilClientCloses),
        6 => (h("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"), Hold::UntilClientCloses),
        7 => (h("HTTP/1.1 2x0 OK\r\n\r\n"), Hold::UntilClientCloses),
        8 => (h("HTTP/1.1 200 OK\r\nContent-Length: 2000000\r\n\r\n"), Hold::UntilClientCloses),
        9 => (h("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), Hold::UntilClientCloses),
        10 => (Vec::new(), Hold::CloseNow),
        11 => (h("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab"), Hold::UntilClientCloses),
        12 => (h("HTTP/1.1 201 Created\r\nContent-Length: 1\r\n\r\nk"), Hold::UntilClientCloses),
        // B-1169: a close in the middle of a body of 10 after 4 bytes
        14 => (h("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabcd"), Hold::CloseAfterWrite),
        _ => (h("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\none"), Hold::UntilClientCloses),
    }
}

#[test]
fn c8_the_client_reads_every_framing_and_reports_every_failure() {
    let _g = lock();
    let ports = common::free_ports(1);
    let port = ports[0];
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind the scripted server");
    let bin = build_text("http_333_client", &host_source("http_333_client").replace("__PORT__", &port.to_string()), true, false);
    let (done_tx, done_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for case in 0..15usize {
            let (mut conn, _) = listener.accept().expect("accept");
            conn.set_read_timeout(Some(limit(20))).unwrap();
            let mut r = BufReader::new(conn.try_clone().unwrap());
            let head = read_head(&mut r);
            if case == 10 {
                // closes without an answer
                drop(r);
                drop(conn);
                continue;
            }
            assert!(head.contains("Accept-Encoding: identity\r\n"), "case {case}: {head:?}");
            assert!(head.contains("Host: "), "case {case}: {head:?}");
            if case == 5 {
                assert!(head.starts_with("HEAD /p HTTP/1.1\r\n"), "{head:?}");
            }
            if case == 12 {
                assert_eq!(head, "POST /p HTTP/1.1\r\nHost: h\r\nAccept-Encoding: identity\r\nX-Test: 1\r\nContent-Length: 4\r\n\r\n");
                let mut body = [0u8; 4];
                r.read_exact(&mut body).unwrap();
                assert_eq!(&body, b"data");
            }
            let (bytes, hold) = scripted(case);
            conn.write_all(&bytes).unwrap();
            if case == 13 {
                // keep-alive: a second request on the same connection
                let head2 = read_head(&mut r);
                assert!(head2.starts_with("GET /q HTTP/1.1\r\n"), "{head2:?}");
                conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\ntwo").unwrap();
            }
            match hold {
                Hold::CloseNow => {}
                Hold::CloseAfterWrite => {
                    conn.shutdown(std::net::Shutdown::Write).ok();
                    let mut sink = Vec::new();
                    let _ = r.read_to_end(&mut sink);
                }
                Hold::UntilClientCloses => {
                    let mut sink = Vec::new();
                    let _ = r.read_to_end(&mut sink);
                }
            }
        }
        done_tx.send(()).ok();
    });
    let out = common::output_within(Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1"), limit(120), "the client program").expect("run the client");
    clean_stderr(&String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "client exit {:?}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    done_rx.recv_timeout(limit(20)).expect("the scripted server saw every case");
    server.join().expect("the scripted server thread");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let want = [
        "case 0 status 200 body 5:hello",
        "case 1 status 200 body 9:Wikipedia",
        "case 2 status 200 body 11:until-close",
        "case 3 status 204 body 0:",
        "case 4 status 304 body 0:",
        "case 5 status 200 body 0:",
        "case 6 status 200 body 2:ok",
        "case 7 status -3 body 0:",
        "case 8 status -4 body 0:",
        "case 9 status -5 body 0:",
        "case 10 status -1 body 0:",
        "case 11 status -2 body 2:ab",
        "case 12 status 201 body 1:k",
        "case 120 status -6 body 0:",
        "case 121 status -6 body 0:",
        "case 122 status -6 body 0:",
        "case 123 status -6 body 0:",
        "case 124 status -6 body 0:",
        "case 125 status -6 body 0:",
        "case 126 status -6 body 0:",
        "case 127 status -6 body 0:",
        "case 128 status -6 body 0:",
        "case 13 status 200 body 3:one",
        "case 130 status 200 body 3:two",
        "case 14 status -1 body 4:abcd",
    ];
    let got: Vec<&str> = text.lines().filter(|l| l.starts_with("case ")).collect();
    assert_eq!(got, want, "client output:\n{text}");
    assert!(text.contains("client done"));
}

// ---------------------------------------------------------------------------------------------------------------------
// C3, C only: the seeded mutation fuzz of std/http.cm (not coverage-guided)
// ---------------------------------------------------------------------------------------------------------------------

fn fuzz_run(name: &str, total: u64, sanitize: bool) -> String {
    let src = host_source("http_333_fuzz").replace("let total = 100;", &format!("let total = {total};"));
    assert!(src.contains(&format!("let total = {total};")));
    let bin = build_text(name, &src, sanitize, false);
    let out = common::output_within(Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1"), limit(1200), "the fuzz program").expect("run the fuzz");
    clean_stderr(&String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{name}: exit {:?}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn expect_fuzz(text: &str, total: u64) {
    assert!(text.contains("DIGEST10K 77244652"), "the first 10,000 mutants must give the digest of the interpreter test: {text}");
    let line = text.lines().find(|l| l.starts_with("MUTANTS")).expect("the final line");
    let f: Vec<&str> = line.split_whitespace().collect();
    let get = |k: &str| -> u64 { f.iter().position(|w| *w == k).map(|i| f[i + 1].parse().unwrap()).unwrap() };
    assert_eq!(get("MUTANTS"), total);
    assert_eq!(get("RUNS"), 3 * total);
    for k in ["I1", "I3", "I4", "I5", "I6"] {
        assert_eq!(get(k), 0, "invariant {k} violated: {line}");
    }
    assert!(get("ACCEPTED") > total / 10 && get("ERRORS") > total / 10, "{line}");
    eprintln!("http_333 fuzz: {line}");
}

#[test]
fn c3_fuzz_200000_mutants_at_o2_in_c() {
    let _g = lock();
    let text = fuzz_run("http_333_fuzz_o2", 200_000, false);
    expect_fuzz(&text, 200_000);
}

#[test]
fn c3_fuzz_20000_mutants_under_undefined_and_address_sanitizers() {
    let _g = lock();
    let text = fuzz_run("http_333_fuzz_asan", 20_000, true);
    expect_fuzz(&text, 20_000);
}
