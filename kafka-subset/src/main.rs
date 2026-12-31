// kafka-subset: a std-only Kafka wire subset broker for ONE topic, partition 0.
// Wire versions: ApiVersions v0, Metadata v1, Produce v3, Fetch v4 (all non-flexible).
// Storage: one segment file holding record batches as received (baseOffset rewritten).
// Durability policies: fsync | batch-fsync | none (see RESULTS.md).

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::process;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

type R<T> = Result<T, String>;

const API_PRODUCE: i16 = 0;
const API_FETCH: i16 = 1;
const API_METADATA: i16 = 3;
const API_VERSIONS: i16 = 18;

// (api_key, min_version, max_version) advertised in ApiVersions: exactly what is implemented.
const ADVERTISED: [(i16, i16, i16); 4] = [
    (API_PRODUCE, 3, 3),
    (API_FETCH, 4, 4),
    (API_METADATA, 1, 1),
    (API_VERSIONS, 0, 0),
];

const ERR_NONE: i16 = 0;
const ERR_OFFSET_OUT_OF_RANGE: i16 = 1;
const ERR_UNKNOWN_TOPIC_OR_PARTITION: i16 = 3;
const ERR_INVALID_RECORD: i16 = 87;

const MAX_FRAME: usize = 64 << 20;
const BATCH_PREFIX: usize = 12; // baseOffset (8) + batchLength (4)
const BATCH_HEADER: usize = 61; // fixed header incl. prefix, before records
const SEGMENT_NAME: &str = "00000000000000000000.log";
const SIGTERM: i32 = 15;
const SIG_BLOCK: i32 = 0; // Linux value

// ---------- CRC-32C (Castagnoli), reflected poly 0x82F63B31 ----------

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0x82F6_3B78 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC_TABLE: [u32; 256] = crc_table();

fn crc32c(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

// ---------- decoding / encoding helpers ----------

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        if self.b.len() - self.p < n {
            return Err("short read".into());
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn i8(&mut self) -> R<i8> {
        Ok(self.take(1)?[0] as i8)
    }
    fn i16(&mut self) -> R<i16> {
        let s = self.take(2)?;
        Ok(i16::from_be_bytes([s[0], s[1]]))
    }
    fn i32(&mut self) -> R<i32> {
        let s = self.take(4)?;
        Ok(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i64(&mut self) -> R<i64> {
        let s = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(i64::from_be_bytes(a))
    }
    fn nstr(&mut self) -> R<Option<String>> {
        let n = self.i16()?;
        if n < 0 {
            return Ok(None);
        }
        let s = self.take(n as usize)?;
        Ok(Some(String::from_utf8_lossy(s).into_owned()))
    }
    fn str(&mut self) -> R<String> {
        Ok(self.nstr()?.unwrap_or_default())
    }
    fn nbytes(&mut self) -> R<Option<&'a [u8]>> {
        let n = self.i32()?;
        if n < 0 {
            return Ok(None);
        }
        Ok(Some(self.take(n as usize)?))
    }
    fn count(&mut self) -> R<usize> {
        let n = self.i32()?;
        if n < 0 {
            return Err("negative array length".into());
        }
        Ok(n as usize)
    }
}

fn w8(o: &mut Vec<u8>, v: i8) {
    o.push(v as u8);
}
fn w16(o: &mut Vec<u8>, v: i16) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn w32(o: &mut Vec<u8>, v: i32) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn w64(o: &mut Vec<u8>, v: i64) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn wstr(o: &mut Vec<u8>, s: &str) {
    w16(o, s.len() as i16);
    o.extend_from_slice(s.as_bytes());
}

fn bad(e: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

// Storage errors are fatal: the process exits and recovery handles the tail on restart.
fn fatal<T>(r: io::Result<T>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => {
            eprintln!("fatal I/O error: {e}");
            process::exit(2);
        }
    }
}

// ---------- record batch validation ----------

/// Checks one record batch at the start of `b` (magic 2, CRC-32C, uncompressed).
/// Returns (total bytes including the 12-byte prefix, lastOffsetDelta).
fn check_batch(b: &[u8]) -> R<(usize, i32)> {
    if b.len() < BATCH_PREFIX {
        return Err("partial batch prefix".into());
    }
    let blen = i32::from_be_bytes([b[8], b[9], b[10], b[11]]);
    if blen < (BATCH_HEADER - BATCH_PREFIX) as i32 {
        return Err("bad batch length".into());
    }
    let total = BATCH_PREFIX + blen as usize;
    if total > b.len() {
        return Err("truncated batch".into());
    }
    let batch = &b[..total];
    if batch[16] != 2 {
        return Err("magic is not 2".into());
    }
    let crc = u32::from_be_bytes([batch[17], batch[18], batch[19], batch[20]]);
    if crc32c(&batch[21..]) != crc {
        return Err("crc mismatch".into());
    }
    let attrs = i16::from_be_bytes([batch[21], batch[22]]);
    if attrs & 0x7 != 0 {
        return Err("compressed batches not supported".into());
    }
    let last_delta = i32::from_be_bytes([batch[23], batch[24], batch[25], batch[26]]);
    if last_delta < 0 {
        return Err("negative lastOffsetDelta".into());
    }
    Ok((total, last_delta))
}

// ---------- log state ----------

struct Meta {
    last: u64, // last offset in the batch
    pos: u64,  // byte position in the segment
    len: usize,
}

struct State {
    file: File,
    index: Vec<Meta>,
    first_offsets: Vec<u64>, // base offset of each batch (parallel to index)
    end_pos: u64,
    next: u64,    // log end offset (next offset to assign)
    durable: u64, // offsets below this are acknowledged and visible to Fetch
    dirty: bool,  // batch-fsync: written but not yet synced
    last_sync: Instant,
    stop: bool,
}

struct Broker {
    topic: String,
    host: String,
    port: u16,
    policy: Policy,
    window: Duration,
    st: Mutex<State>,
    durable_cv: Condvar,
    sync_cv: Condvar,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Policy {
    Fsync,
    BatchFsync,
    NoSync,
}

fn wait_cv<'a>(cv: &Condvar, g: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
    cv.wait(g).unwrap_or_else(|e| e.into_inner())
}

fn wait_cv_timeout<'a>(cv: &Condvar, g: MutexGuard<'a, State>, d: Duration) -> MutexGuard<'a, State> {
    cv.wait_timeout(g, d).unwrap_or_else(|e| e.into_inner()).0
}

/// Opens the segment, scans it, truncates a torn or corrupt tail, and rebuilds the index.
fn recover(dir: &PathBuf) -> io::Result<State> {
    let path = dir.join(SEGMENT_NAME);
    let data = match fs::read(&path) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let mut index = Vec::new();
    let mut first_offsets = Vec::new();
    let mut pos = 0usize;
    let mut next = 0u64;
    while pos < data.len() {
        let rest = &data[pos..];
        let (total, last_delta) = match check_batch(rest) {
            Ok(v) => v,
            Err(_) => break,
        };
        let base = i64::from_be_bytes(rest[0..8].try_into().unwrap()) as u64;
        if base != next {
            break;
        }
        let last = next + last_delta as u64;
        index.push(Meta { last, pos: pos as u64, len: total });
        first_offsets.push(next);
        next = last + 1;
        pos += total;
    }
    let file = OpenOptions::new().read(true).append(true).create(true).open(&path)?;
    if pos < data.len() {
        eprintln!("recovery: truncating {} tail bytes at position {}", data.len() - pos, pos);
        file.set_len(pos as u64)?;
        file.sync_data()?;
    }
    Ok(State {
        file,
        index,
        first_offsets,
        end_pos: pos as u64,
        next,
        durable: next,
        dirty: false,
        last_sync: Instant::now(),
        stop: false,
    })
}

impl Broker {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Appends the record batches in `recs` (partition 0). Returns the base offset,
    /// or an error code. The reply is sent only after the policy's durability point.
    fn append(&self, recs: &[u8]) -> Result<u64, i16> {
        let mut g = self.lock();
        let base = g.next;
        let mut out = Vec::with_capacity(recs.len());
        let mut metas = Vec::new();
        let mut next = base;
        let mut p = 0usize;
        while p < recs.len() {
            let (total, last_delta) = check_batch(&recs[p..]).map_err(|_| ERR_INVALID_RECORD)?;
            let start = out.len();
            out.extend_from_slice(&recs[p..p + total]);
            // Rewrite baseOffset; the CRC covers attributes onward, so it stays valid.
            out[start..start + 8].copy_from_slice(&(next as i64).to_be_bytes());
            let last = next + last_delta as u64;
            metas.push((next, Meta { last, pos: g.end_pos + start as u64, len: total }));
            next = last + 1;
            p += total;
        }
        if !out.is_empty() {
            fatal(g.file.write_all(&out));
            g.end_pos += out.len() as u64;
            for (first, m) in metas {
                g.first_offsets.push(first);
                g.index.push(m);
            }
            g.next = next;
        }
        match self.policy {
            Policy::NoSync => {
                g.durable = next;
                self.durable_cv.notify_all();
            }
            Policy::Fsync => {
                fatal(g.file.sync_data());
                g.durable = next;
                self.durable_cv.notify_all();
            }
            Policy::BatchFsync => {
                g.dirty = true;
                self.sync_cv.notify_one();
                while g.durable < next && !g.stop {
                    g = wait_cv(&self.durable_cv, g);
                }
            }
        }
        Ok(base)
    }

    /// Returns (error code, high watermark, record bytes). Only durable batches are returned.
    fn fetch(&self, off: i64, max_bytes: usize, max_wait: Duration) -> (i16, i64, Vec<u8>) {
        let mut g = self.lock();
        if off >= 0 && (off as u64) >= g.durable && !max_wait.is_zero() {
            let deadline = Instant::now() + max_wait;
            while (off as u64) >= g.durable && !g.stop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                g = wait_cv_timeout(&self.durable_cv, g, deadline - now);
            }
        }
        let hw = g.durable;
        if off < 0 || (off as u64) > g.next {
            return (ERR_OFFSET_OUT_OF_RANGE, hw as i64, Vec::new());
        }
        let off = off as u64;
        let mut out = Vec::new();
        if off < hw {
            let start = g.index.partition_point(|m| m.last < off);
            let st: &State = &g;
            for m in &st.index[start..] {
                if m.last >= hw {
                    break;
                }
                if !out.is_empty() && out.len() + m.len > max_bytes {
                    break; // at least one batch is always returned
                }
                let mut buf = vec![0u8; m.len];
                fatal(st.file.read_exact_at(&mut buf, m.pos));
                out.extend_from_slice(&buf);
            }
        }
        (ERR_NONE, hw as i64, out)
    }
}

/// Group commit for batch-fsync: at most one sync per window, acks wait for it.
fn syncer(b: Arc<Broker>) {
    let mut g = b.lock();
    loop {
        while !g.dirty && !g.stop {
            g = wait_cv(&b.sync_cv, g);
        }
        if !g.dirty && g.stop {
            return;
        }
        loop {
            let due = g.last_sync + b.window;
            let now = Instant::now();
            if now >= due || g.stop {
                break;
            }
            g = wait_cv_timeout(&b.sync_cv, g, due - now);
        }
        g.dirty = false;
        let target = g.next;
        let f = fatal(g.file.try_clone());
        drop(g);
        fatal(f.sync_data());
        g = b.lock();
        g.last_sync = Instant::now();
        if g.durable < target {
            g.durable = target;
        }
        b.durable_cv.notify_all();
    }
}

// ---------- request handlers (return response body, without the correlation id) ----------

fn api_versions_body() -> Vec<u8> {
    let mut o = Vec::new();
    w16(&mut o, ERR_NONE);
    w32(&mut o, ADVERTISED.len() as i32);
    for (k, min, max) in ADVERTISED {
        w16(&mut o, k);
        w16(&mut o, min);
        w16(&mut o, max);
    }
    o
}

impl Broker {
    fn metadata_body(&self, body: &[u8]) -> R<Vec<u8>> {
        let mut r = Rd { b: body, p: 0 };
        let n = r.i32()?; // nullable array: -1 means all topics
        let mut wanted = Vec::new();
        if n >= 0 {
            for _ in 0..n {
                wanted.push(r.str()?);
            }
        }
        let topics: Vec<(i16, String)> = if n < 0 {
            vec![(ERR_NONE, self.topic.clone())]
        } else {
            wanted
                .into_iter()
                .map(|t| if t == self.topic { (ERR_NONE, t) } else { (ERR_UNKNOWN_TOPIC_OR_PARTITION, t) })
                .collect()
        };
        let mut o = Vec::new();
        w32(&mut o, 1); // brokers
        w32(&mut o, 0); // node_id
        wstr(&mut o, &self.host);
        w32(&mut o, self.port as i32);
        w16(&mut o, -1); // rack null
        w32(&mut o, 0); // controller_id
        w32(&mut o, topics.len() as i32);
        for (err, name) in topics {
            w16(&mut o, err);
            wstr(&mut o, &name);
            w8(&mut o, 0); // is_internal
            if err == ERR_NONE {
                w32(&mut o, 1);
                w16(&mut o, ERR_NONE);
                w32(&mut o, 0); // partition_index
                w32(&mut o, 0); // leader_id
                w32(&mut o, 1);
                w32(&mut o, 0); // replica_nodes
                w32(&mut o, 1);
                w32(&mut o, 0); // isr_nodes
            } else {
                w32(&mut o, 0);
            }
        }
        Ok(o)
    }

    /// Produce v3. Returns None when acks=0 (no response is sent).
    fn produce_body(&self, body: &[u8]) -> R<Option<Vec<u8>>> {
        let mut r = Rd { b: body, p: 0 };
        let _txn = r.nstr()?;
        let acks = r.i16()?;
        let _timeout = r.i32()?;
        let nt = r.count()?;
        let mut topics_out = Vec::new();
        for _ in 0..nt {
            let name = r.str()?;
            let np = r.count()?;
            let mut parts_out = Vec::new();
            for _ in 0..np {
                let index = r.i32()?;
                let recs = r.nbytes()?;
                let (err, base) = if name == self.topic && index == 0 {
                    match self.append(recs.unwrap_or(&[])) {
                        Ok(b) => (ERR_NONE, b as i64),
                        Err(code) => (code, -1),
                    }
                } else {
                    (ERR_UNKNOWN_TOPIC_OR_PARTITION, -1)
                };
                w32(&mut parts_out, index);
                w16(&mut parts_out, err);
                w64(&mut parts_out, base);
                w64(&mut parts_out, -1); // log_append_time
            }
            wstr(&mut topics_out, &name);
            w32(&mut topics_out, np as i32);
            topics_out.extend_from_slice(&parts_out);
        }
        if acks == 0 {
            return Ok(None);
        }
        let mut o = Vec::new();
        w32(&mut o, nt as i32);
        o.extend_from_slice(&topics_out);
        w32(&mut o, 0); // throttle_time_ms
        Ok(Some(o))
    }

    fn fetch_body(&self, body: &[u8]) -> R<Vec<u8>> {
        let mut r = Rd { b: body, p: 0 };
        let _replica = r.i32()?;
        let max_wait = r.i32()?;
        let _min_bytes = r.i32()?;
        let max_bytes = r.i32()?;
        let _iso = r.i8()?;
        let nt = r.count()?;
        let mut topics_out = Vec::new();
        for _ in 0..nt {
            let name = r.str()?;
            let np = r.count()?;
            let mut parts_out = Vec::new();
            for _ in 0..np {
                let part = r.i32()?;
                let off = r.i64()?;
                let pmax = r.i32()?;
                let (err, hw, data) = if name == self.topic && part == 0 {
                    let wait = Duration::from_millis(max_wait.max(0) as u64);
                    self.fetch(off, pmax.max(0) as usize, wait)
                } else {
                    (ERR_UNKNOWN_TOPIC_OR_PARTITION, -1, Vec::new())
                };
                let _ = max_bytes;
                w32(&mut parts_out, part);
                w16(&mut parts_out, err);
                w64(&mut parts_out, hw); // high_watermark
                w64(&mut parts_out, hw); // last_stable_offset (no transactions)
                w32(&mut parts_out, -1); // aborted_transactions: null
                w32(&mut parts_out, data.len() as i32);
                parts_out.extend_from_slice(&data);
            }
            wstr(&mut topics_out, &name);
            w32(&mut topics_out, np as i32);
            topics_out.extend_from_slice(&parts_out);
        }
        let mut o = Vec::new();
        w32(&mut o, 0); // throttle_time_ms
        w32(&mut o, nt as i32);
        o.extend_from_slice(&topics_out);
        Ok(o)
    }
}

fn serve(b: Arc<Broker>, mut s: TcpStream) -> io::Result<()> {
    s.set_nodelay(true)?;
    loop {
        let mut lb = [0u8; 4];
        match s.read_exact(&mut lb) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        let size = i32::from_be_bytes(lb);
        if size < 8 || size as usize > MAX_FRAME {
            return Err(bad(format!("bad frame size {size}")));
        }
        let mut buf = vec![0u8; size as usize];
        s.read_exact(&mut buf)?;
        // Request header v1: api_key, api_version, correlation_id, client_id (nullable string).
        let mut r = Rd { b: &buf, p: 0 };
        let api = r.i16().map_err(bad)?;
        let ver = r.i16().map_err(bad)?;
        let corr = r.i32().map_err(bad)?;
        let _client = r.nstr().map_err(bad)?;
        let body = &buf[r.p..];
        let resp = match (api, ver) {
            (API_VERSIONS, 0) => Some(api_versions_body()),
            (API_METADATA, 1) => Some(b.metadata_body(body).map_err(bad)?),
            (API_PRODUCE, 3) => b.produce_body(body).map_err(bad)?,
            (API_FETCH, 4) => Some(b.fetch_body(body).map_err(bad)?),
            _ => {
                // Unadvertised api or version: close the connection.
                return Err(io::Error::new(io::ErrorKind::Unsupported, format!("unsupported api {api} v{ver}")));
            }
        };
        if let Some(body) = resp {
            // Response header v0: correlation_id, then body.
            let mut out = Vec::with_capacity(body.len() + 8);
            w32(&mut out, (body.len() + 4) as i32);
            w32(&mut out, corr);
            out.extend_from_slice(&body);
            s.write_all(&out)?;
        }
    }
}

// ---------- signals: block SIGTERM everywhere, wait for it with sigwait ----------

extern "C" {
    fn sigemptyset(set: *mut u64) -> i32;
    fn sigaddset(set: *mut u64, signo: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const u64, old: *mut u64) -> i32;
    fn sigwait(set: *const u64, sig: *mut i32) -> i32;
}

fn block_sigterm() -> [u64; 16] {
    let mut set = [0u64; 16]; // sigset_t is 128 bytes on glibc
    // SAFETY: set is a valid, writable 128-byte buffer; pthread_sigmask with a null old set is valid.
    unsafe {
        sigemptyset(set.as_mut_ptr());
        sigaddset(set.as_mut_ptr(), SIGTERM);
        pthread_sigmask(SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
    }
    set
}

fn wait_sigterm(set: &[u64; 16]) -> i32 {
    let mut sig = 0i32;
    // SAFETY: set and sig are valid for the call; sigwait blocks until a blocked signal arrives.
    unsafe {
        sigwait(set.as_ptr(), &mut sig);
    }
    sig
}

// ---------- main ----------

fn usage() -> ! {
    eprintln!("usage: kafka-subset --data-dir DIR [--port 9092] [--topic events] [--policy fsync|batch-fsync|none] [--window-ms 5]");
    process::exit(64);
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let arg = |i: usize| -> String { args.get(i).cloned().unwrap_or_else(|| usage()) };
    let mut dir: Option<PathBuf> = None;
    let mut port: u16 = 9092;
    let mut topic = "events".to_string();
    let mut policy = Policy::Fsync;
    let mut window_ms: u64 = 5;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => dir = Some(PathBuf::from(arg(i + 1))),
            "--port" => port = arg(i + 1).parse().unwrap_or_else(|_| usage()),
            "--topic" => topic = arg(i + 1),
            "--policy" => {
                policy = match arg(i + 1).as_str() {
                    "fsync" => Policy::Fsync,
                    "batch-fsync" => Policy::BatchFsync,
                    "none" => Policy::NoSync,
                    _ => usage(),
                }
            }
            "--window-ms" => window_ms = arg(i + 1).parse().unwrap_or_else(|_| usage()),
            _ => usage(),
        }
        i += 2;
    }
    let dir = dir.unwrap_or_else(|| usage());
    fatal(fs::create_dir_all(&dir));
    let state = fatal(recover(&dir));
    fatal(File::open(&dir).and_then(|d| d.sync_all()));
    let next = state.next;
    let broker = Arc::new(Broker {
        topic,
        host: "127.0.0.1".to_string(),
        port,
        policy,
        window: Duration::from_millis(window_ms),
        st: Mutex::new(state),
        durable_cv: Condvar::new(),
        sync_cv: Condvar::new(),
    });
    let mask = block_sigterm(); // before any thread is spawned, so all threads inherit it
    if policy == Policy::BatchFsync {
        let b = broker.clone();
        thread::spawn(move || syncer(b));
    }
    let listener = fatal(TcpListener::bind(("127.0.0.1", port)));
    let accept_broker = broker.clone();
    thread::spawn(move || {
        for s in listener.incoming() {
            if let Ok(s) = s {
                let b = accept_broker.clone();
                thread::spawn(move || {
                    let _ = serve(b, s);
                });
            }
        }
    });
    let policy_name = match policy {
        Policy::Fsync => "fsync",
        Policy::BatchFsync => "batch-fsync",
        Policy::NoSync => "none",
    };
    println!("READY port={port} policy={policy_name} next_offset={next}");
    let _ = io::stdout().flush();
    let sig = wait_sigterm(&mask);
    // Clean stop: sync anything written but not yet synced, then exit.
    {
        let mut g = broker.lock();
        if g.dirty {
            fatal(g.file.sync_data());
            g.dirty = false;
        }
        let end = g.next;
        g.durable = end;
        g.stop = true;
    }
    broker.sync_cv.notify_all();
    broker.durable_cv.notify_all();
    eprintln!("stopped on signal {sig}");
    process::exit(0);
}
