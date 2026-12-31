// Null server for calibrating the load generator's ceiling (DECISIONS 72.2). Std only, Linux only
// (epoll through extern "C"), single thread.
//
// It speaks only the framing of the Kafka subset: a 4-byte big-endian size, then a v1 request header
// (api key, api version, correlation id, client id). It answers, with fixed canned bodies and the
// request's correlation id:
//   ApiVersions (18) v0, Metadata (3) v0 for topic "events" on one broker, Produce (0) v3 with
//   partition 0 at error 0 and base offset 0 (the request body is never parsed, records are not stored).
// Any other api key closes the connection. Fetch is not answered, so fetch workloads and --verify
// fail against this server, as they should: it stores nothing.
//
// Usage: nullserver --port P [--host 127.0.0.1]   (port 0 picks a free port; READY is printed to stdout)
use std::collections::VecDeque;
use std::env;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::raw::c_int;
use std::process::exit;

const TOPIC: &str = "events";
const LISTENER_TOKEN: u64 = u64::MAX;
const EPOLL_CLOEXEC: c_int = 0o2000000;
const EPOLL_CTL_ADD: c_int = 1;
const EPOLL_CTL_DEL: c_int = 2;
const EPOLL_CTL_MOD: c_int = 3;
const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EINTR: i32 = 4;
const MAX_FRAME: usize = 64 << 20;

// The kernel declares epoll_event packed on x86-64 only.
#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

extern "C" {
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(epfd: c_int, op: c_int, fd: c_int, event: *mut EpollEvent) -> c_int;
    fn epoll_wait(epfd: c_int, events: *mut EpollEvent, maxevents: c_int, timeout: c_int) -> c_int;
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as i16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

// Bodies without the correlation id. Built once.
struct Canned {
    api_versions: Vec<u8>,
    metadata: Vec<u8>,
    produce: Vec<u8>,
}

impl Canned {
    fn new(host: &str, port: u16) -> Canned {
        // ApiVersions v0: error, [api key, min, max].
        let mut api_versions = Vec::new();
        api_versions.extend_from_slice(&0i16.to_be_bytes());
        api_versions.extend_from_slice(&3i32.to_be_bytes());
        for (key, max) in [(0i16, 3i16), (1, 4), (3, 0)] {
            api_versions.extend_from_slice(&key.to_be_bytes());
            api_versions.extend_from_slice(&0i16.to_be_bytes());
            api_versions.extend_from_slice(&max.to_be_bytes());
        }
        // Metadata v0: brokers [node id, host, port], topics [error, name, partitions [error, index, leader, replicas, isr]].
        let mut metadata = Vec::new();
        metadata.extend_from_slice(&1i32.to_be_bytes());
        metadata.extend_from_slice(&0i32.to_be_bytes());
        put_str(&mut metadata, host);
        metadata.extend_from_slice(&(port as i32).to_be_bytes());
        metadata.extend_from_slice(&1i32.to_be_bytes());
        metadata.extend_from_slice(&0i16.to_be_bytes());
        put_str(&mut metadata, TOPIC);
        metadata.extend_from_slice(&1i32.to_be_bytes());
        metadata.extend_from_slice(&0i16.to_be_bytes());
        metadata.extend_from_slice(&0i32.to_be_bytes()); // partition index
        metadata.extend_from_slice(&0i32.to_be_bytes()); // leader
        metadata.extend_from_slice(&1i32.to_be_bytes());
        metadata.extend_from_slice(&0i32.to_be_bytes()); // replicas [0]
        metadata.extend_from_slice(&1i32.to_be_bytes());
        metadata.extend_from_slice(&0i32.to_be_bytes()); // isr [0]
        // Produce v3: topics [name, partitions [index, error, base offset, log append time]], throttle time.
        let mut produce = Vec::new();
        produce.extend_from_slice(&1i32.to_be_bytes());
        put_str(&mut produce, TOPIC);
        produce.extend_from_slice(&1i32.to_be_bytes());
        produce.extend_from_slice(&0i32.to_be_bytes());
        produce.extend_from_slice(&0i16.to_be_bytes());
        produce.extend_from_slice(&0i64.to_be_bytes());
        produce.extend_from_slice(&(-1i64).to_be_bytes());
        produce.extend_from_slice(&0i32.to_be_bytes());
        Canned { api_versions, metadata, produce }
    }
}

struct Conn {
    stream: TcpStream,
    rbuf: Vec<u8>,
    wbuf: VecDeque<u8>,
    want_out: bool,
}

// Appends the response frame for one request to `out`. Returns false for an unsupported api key.
fn respond(canned: &Canned, api: i16, corr: i32, out: &mut Vec<u8>) -> bool {
    let body = match api {
        18 => &canned.api_versions,
        3 => &canned.metadata,
        0 => &canned.produce,
        _ => return false,
    };
    out.extend_from_slice(&((4 + body.len()) as i32).to_be_bytes());
    out.extend_from_slice(&corr.to_be_bytes());
    out.extend_from_slice(body);
    true
}

// Handles every complete request frame in the connection's read buffer. Err closes the connection.
fn process(canned: &Canned, c: &mut Conn) -> Result<(), String> {
    let mut p = 0usize;
    let mut out = Vec::new();
    while c.rbuf.len() - p >= 4 {
        let size = i32::from_be_bytes(c.rbuf[p..p + 4].try_into().unwrap());
        if size < 8 || size as usize > MAX_FRAME {
            return Err(format!("bad frame size {size}"));
        }
        let size = size as usize;
        if c.rbuf.len() - p - 4 < size {
            break;
        }
        let f = &c.rbuf[p + 4..p + 4 + size];
        let api = i16::from_be_bytes([f[0], f[1]]);
        let corr = i32::from_be_bytes([f[4], f[5], f[6], f[7]]);
        if !respond(canned, api, corr, &mut out) {
            return Err(format!("unsupported api key {api}"));
        }
        p += 4 + size;
    }
    c.rbuf.drain(..p);
    c.wbuf.extend(out);
    Ok(())
}

// Writes as much of wbuf as the socket takes. Returns true when bytes remain.
fn flush(c: &mut Conn) -> Result<bool, String> {
    while !c.wbuf.is_empty() {
        let (front, _) = c.wbuf.as_slices();
        match c.stream.write(front) {
            Ok(0) => return Err("write returned 0".into()),
            Ok(n) => {
                c.wbuf.drain(..n);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(true),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("write: {e}")),
        }
    }
    Ok(false)
}

fn set_interest(ep: c_int, c: &mut Conn, token: u64, want: bool) -> Result<(), String> {
    if want == c.want_out {
        return Ok(());
    }
    let mut ev = EpollEvent { events: EPOLLIN | if want { EPOLLOUT } else { 0 }, data: token };
    if unsafe { epoll_ctl(ep, EPOLL_CTL_MOD, c.stream.as_raw_fd(), &mut ev) } < 0 {
        return Err(format!("epoll_ctl mod: {}", std::io::Error::last_os_error()));
    }
    c.want_out = want;
    Ok(())
}

fn drop_conn(ep: c_int, slab: &mut [Option<Conn>], token: usize, why: &str) {
    if let Some(c) = slab[token].take() {
        if why != "eof" {
            eprintln!("conn {token}: {why}");
        }
        let mut ev = EpollEvent { events: 0, data: 0 };
        unsafe { epoll_ctl(ep, EPOLL_CTL_DEL, c.stream.as_raw_fd(), &mut ev) };
    }
}

fn parse_args() -> (String, u16) {
    let args: Vec<String> = env::args().collect();
    let usage = || -> ! {
        eprintln!("usage: nullserver --port P [--host 127.0.0.1]");
        exit(64)
    };
    let (mut host, mut port) = ("127.0.0.1".to_string(), None);
    let mut i = 1;
    while i < args.len() {
        let v = match args.get(i + 1) {
            Some(v) => v.clone(),
            None => usage(),
        };
        match args[i].as_str() {
            "--host" => host = v,
            "--port" => port = Some(v.parse().unwrap_or_else(|_| usage())),
            _ => usage(),
        }
        i += 2;
    }
    (host, port.unwrap_or_else(|| usage()))
}

fn main() {
    let (host, port) = parse_args();
    let listener = match TcpListener::bind((host.as_str(), port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("bind {host}:{port}: {e}");
            exit(1);
        }
    };
    listener.set_nonblocking(true).expect("nonblocking listener");
    let bound = listener.local_addr().expect("local addr").port();
    let canned = Canned::new(&host, bound);
    let ep = unsafe { epoll_create1(EPOLL_CLOEXEC) };
    if ep < 0 {
        eprintln!("epoll_create1: {}", std::io::Error::last_os_error());
        exit(1);
    }
    let mut ev = EpollEvent { events: EPOLLIN, data: LISTENER_TOKEN };
    if unsafe { epoll_ctl(ep, EPOLL_CTL_ADD, listener.as_raw_fd(), &mut ev) } < 0 {
        eprintln!("epoll_ctl listener: {}", std::io::Error::last_os_error());
        exit(1);
    }
    println!("READY port={bound} policy=null next_offset=0");
    let mut slab: Vec<Option<Conn>> = Vec::new();
    let mut free: Vec<usize> = Vec::new();
    let mut evs = vec![EpollEvent { events: 0, data: 0 }; 512];
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = unsafe { epoll_wait(ep, evs.as_mut_ptr(), evs.len() as c_int, -1) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            eprintln!("epoll_wait: {}", std::io::Error::last_os_error());
            exit(1);
        }
        for ev in evs.iter().take(n as usize).copied().collect::<Vec<_>>() {
            let (events, token) = (ev.events, ev.data);
            if token == LISTENER_TOKEN {
                loop {
                    match listener.accept() {
                        Ok((s, _)) => {
                            if s.set_nonblocking(true).is_err() || s.set_nodelay(true).is_err() {
                                continue;
                            }
                            let idx = free.pop().unwrap_or_else(|| {
                                slab.push(None);
                                slab.len() - 1
                            });
                            let mut ev = EpollEvent { events: EPOLLIN, data: idx as u64 };
                            if unsafe { epoll_ctl(ep, EPOLL_CTL_ADD, s.as_raw_fd(), &mut ev) } < 0 {
                                free.push(idx);
                                continue;
                            }
                            slab[idx] = Some(Conn { stream: s, rbuf: Vec::new(), wbuf: VecDeque::new(), want_out: false });
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        Err(e) => {
                            eprintln!("accept: {e}");
                            break;
                        }
                    }
                }
                continue;
            }
            let idx = token as usize;
            let Some(c) = slab[idx].as_mut() else { continue };
            let mut failure: Option<String> = None;
            if events & EPOLLIN != 0 {
                let mut eof = false;
                loop {
                    match c.stream.read(&mut buf) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(k) => c.rbuf.extend_from_slice(&buf[..k]),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        Err(e) => {
                            failure = Some(format!("read: {e}"));
                            break;
                        }
                    }
                }
                if failure.is_none() {
                    if let Err(e) = process(&canned, c) {
                        failure = Some(e);
                    }
                }
                if eof && failure.is_none() {
                    failure = Some("eof".into());
                }
            }
            if failure.is_none() && events & (EPOLLERR | EPOLLHUP) != 0 && events & EPOLLIN == 0 {
                failure = Some("socket error or hangup".into());
            }
            if failure.is_none() {
                match flush(c).and_then(|want| set_interest(ep, c, idx as u64, want)) {
                    Ok(()) => {}
                    Err(e) => failure = Some(e),
                }
            }
            if let Some(why) = failure {
                drop_conn(ep, &mut slab, idx, &why);
                free.push(idx);
            }
        }
    }
}
