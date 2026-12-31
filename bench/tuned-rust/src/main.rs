// tuned-kafka-subset: a std-only, single-threaded, epoll-driven twin of kafka-subset.
//
// Same behaviour as the reference (kafka-subset/src/main.rs, frozen): same wire versions, flags,
// READY line, segment file format, recovery, and durability policies (fsync | batch-fsync | none).
//
// How it is faster (the work, not the answers):
// - One thread, level-triggered epoll via extern "C", non-blocking sockets. No thread per connection.
// - Per-connection read and write buffers, reused for every request (no per-request allocation).
// - Produce is parsed in place: each batch is validated, its baseOffset rewritten in the read buffer,
//   and the whole records region goes to the segment with one write() on the O_APPEND file.
// - CRC-32C uses the SSE4.2 instruction when the CPU has it (runtime detection), else a table.
// - A sparse index (one entry per ~4 KiB of segment) is built at recovery and extended on append,
//   so Fetch never scans the segment from the start. Fetch reads its batches with one pread into
//   the write buffer.
// - batch-fsync: a produce is acknowledged once a sync covers it; a sync runs at most once per
//   window. The connection is not read until then (same as a blocked thread in the reference).
// - Fetch max_wait parks the request with a deadline and re-runs it on wake-up.
// - SIGTERM arrives through signalfd, so the clean stop runs on the loop thread.

use std::borrow::Cow;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::FileExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, Instant};

type R<T> = Result<T, ()>; // Err means: close this connection (the reference's serve() returns Err)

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

const HOST: &str = "127.0.0.1";
const MAX_FRAME: usize = 64 << 20;
const BATCH_PREFIX: usize = 12; // baseOffset (8) + batchLength (4)
const BATCH_HEADER: usize = 61; // fixed header incl. prefix, before records
const HDR_READ: usize = 27; // bytes read to get baseOffset, batchLength and lastOffsetDelta
const SEGMENT_NAME: &str = "00000000000000000000.log";
const SPARSE_BYTES: u64 = 4096;
const READ_BUF: usize = 64 << 10;
const SHRINK_OVER: usize = 1 << 20;
const SIGTERM: i32 = 15;
const SIG_BLOCK: i32 = 0; // Linux value

const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_MOD: i32 = 3;
const EPOLL_CLOEXEC: i32 = 0o2000000;
const SFD_NONBLOCK: i32 = 0o4000;
const SFD_CLOEXEC: i32 = 0o2000000;

const TOK_LISTENER: u64 = u64::MAX - 1;
const TOK_SIGNAL: u64 = u64::MAX;

// ---------- FFI: epoll and signalfd (glibc symbols; std already links libc) ----------

#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

extern "C" {
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut EpollEvent) -> i32;
    fn epoll_wait(epfd: i32, events: *mut EpollEvent, maxevents: i32, timeout: i32) -> i32;
    fn signalfd(fd: i32, mask: *const u64, flags: i32) -> i32;
    fn sigemptyset(set: *mut u64) -> i32;
    fn sigaddset(set: *mut u64, signo: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const u64, old: *mut u64) -> i32;
}

fn ep_ctl(epfd: i32, op: i32, fd: i32, events: u32, token: u64) -> io::Result<()> {
    let mut ev = EpollEvent { events, data: token };
    // SAFETY: epfd and fd are open descriptors owned by this process; ev is a valid epoll_event.
    if unsafe { epoll_ctl(epfd, op, fd, &mut ev) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Blocks SIGTERM for this thread (before any other thread exists) and returns the mask.
fn block_sigterm() -> [u64; 16] {
    let mut set = [0u64; 16]; // sigset_t is 128 bytes on glibc
    // SAFETY: set is a valid, writable 128-byte buffer.
    unsafe {
        sigemptyset(set.as_mut_ptr());
        sigaddset(set.as_mut_ptr(), SIGTERM);
        pthread_sigmask(SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
    }
    set
}

fn signal_file(mask: &[u64; 16]) -> io::Result<File> {
    // SAFETY: mask points to a valid sigset for the call.
    let fd = unsafe { signalfd(-1, mask.as_ptr(), SFD_NONBLOCK | SFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh descriptor that nothing else owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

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

/// Raw update without the initial and final inversion (the caller applies them).
fn crc_update_table(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c
}

/// Same raw update with the SSE4.2 CRC32 instruction (same polynomial, same reflection).
///
/// # Safety
/// The CPU must support SSE4.2; the caller checks with is_x86_feature_detected!.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn crc_update_sse42(c: u32, data: &[u8]) -> u32 {
    use std::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
    let mut c64 = c as u64;
    let mut chunks = data.chunks_exact(8);
    for ch in &mut chunks {
        c64 = _mm_crc32_u64(c64, u64::from_le_bytes(ch.try_into().unwrap()));
    }
    let mut c32 = c64 as u32;
    for &b in chunks.remainder() {
        c32 = _mm_crc32_u8(c32, b);
    }
    c32
}

fn crc32c(data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("sse4.2") {
            // SAFETY: SSE4.2 was detected at runtime just above.
            return !unsafe { crc_update_sse42(!0, data) };
        }
    }
    !crc_update_table(!0, data)
}

// ---------- little-endian helpers for responses (big-endian on the wire) ----------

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

/// Starts a response: a size placeholder, then the correlation id. Returns the size position.
fn begin_resp(o: &mut Vec<u8>, corr: i32) -> usize {
    let s = o.len();
    w32(o, 0);
    w32(o, corr);
    s
}

fn end_resp(o: &mut Vec<u8>, s: usize) {
    let size = (o.len() - s - 4) as i32;
    o[s..s + 4].copy_from_slice(&size.to_be_bytes());
}

/// Bounds-checked cursor over a frame. Positions are indices into the read buffer, so a parsed
/// record range can be rewritten in place without holding a borrow across the rewrite.
struct Cur {
    p: usize,
    end: usize,
}

impl Cur {
    fn take(&mut self, n: usize) -> R<usize> {
        if self.end - self.p < n {
            return Err(());
        }
        let s = self.p;
        self.p += n;
        Ok(s)
    }
    fn i8(&mut self, b: &[u8]) -> R<i8> {
        Ok(b[self.take(1)?] as i8)
    }
    fn i16(&mut self, b: &[u8]) -> R<i16> {
        let s = self.take(2)?;
        Ok(i16::from_be_bytes([b[s], b[s + 1]]))
    }
    fn i32(&mut self, b: &[u8]) -> R<i32> {
        let s = self.take(4)?;
        Ok(i32::from_be_bytes(b[s..s + 4].try_into().unwrap()))
    }
    fn i64(&mut self, b: &[u8]) -> R<i64> {
        let s = self.take(8)?;
        Ok(i64::from_be_bytes(b[s..s + 8].try_into().unwrap()))
    }
    /// Nullable string: returns the byte range (empty for null).
    fn str_range(&mut self, b: &[u8]) -> R<(usize, usize)> {
        let n = self.i16(b)?;
        if n < 0 {
            return Ok((0, 0));
        }
        let s = self.take(n as usize)?;
        Ok((s, s + n as usize))
    }
    /// Nullable bytes: None for null.
    fn nbytes_range(&mut self, b: &[u8]) -> R<Option<(usize, usize)>> {
        let n = self.i32(b)?;
        if n < 0 {
            return Ok(None);
        }
        let s = self.take(n as usize)?;
        Ok(Some((s, s + n as usize)))
    }
    fn count(&mut self, b: &[u8]) -> R<usize> {
        let n = self.i32(b)?;
        if n < 0 {
            return Err(());
        }
        Ok(n as usize)
    }
}

fn name_is(b: &[u8], topic: &str) -> bool {
    String::from_utf8_lossy(b) == topic
}

// ---------- record batch validation ----------

/// Checks one record batch at the start of `b` (magic 2, CRC-32C, uncompressed).
/// Returns (total bytes including the 12-byte prefix, lastOffsetDelta).
fn check_batch(b: &[u8]) -> R<(usize, i32)> {
    if b.len() < BATCH_PREFIX {
        return Err(());
    }
    let blen = i32::from_be_bytes([b[8], b[9], b[10], b[11]]);
    if blen < (BATCH_HEADER - BATCH_PREFIX) as i32 {
        return Err(());
    }
    let total = BATCH_PREFIX + blen as usize;
    if total > b.len() {
        return Err(());
    }
    let batch = &b[..total];
    if batch[16] != 2 {
        return Err(());
    }
    let crc = u32::from_be_bytes([batch[17], batch[18], batch[19], batch[20]]);
    if crc32c(&batch[21..]) != crc {
        return Err(());
    }
    if i16::from_be_bytes([batch[21], batch[22]]) & 0x7 != 0 {
        return Err(()); // compressed: not supported
    }
    let last_delta = i32::from_be_bytes([batch[23], batch[24], batch[25], batch[26]]);
    if last_delta < 0 {
        return Err(());
    }
    Ok((total, last_delta))
}

// ---------- log state ----------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Policy {
    Fsync,
    BatchFsync,
    NoSync,
}

struct Log {
    file: File, // O_APPEND segment
    sparse: Vec<(u64, u64)>, // (base offset, byte position) of every ~4 KiB batch boundary
    pend: Vec<(u64, u64)>,   // scratch for one produce: (base offset, position relative to the write)
    next: u64,               // log end offset (next offset to assign)
    end_pos: u64,            // segment length in bytes
    durable: u64,            // offsets below this are acknowledged and visible to Fetch
    dirty: bool,             // batch-fsync: written but not yet synced
    last_sync: Instant,
    stopping: bool,
}

fn note_sparse(sparse: &mut Vec<(u64, u64)>, base: u64, pos: u64) {
    if sparse.last().map_or(true, |&(_, p)| pos - p >= SPARSE_BYTES) {
        sparse.push((base, pos));
    }
}

/// Reads (baseOffset, total bytes, lastOffset) of the batch at `pos`, or None if fewer than
/// HDR_READ bytes remain before `end`.
fn batch_at(file: &File, pos: u64, end: u64) -> Option<(u64, u64, u64)> {
    if pos + HDR_READ as u64 > end {
        return None;
    }
    let mut h = [0u8; HDR_READ];
    fatal(file.read_exact_at(&mut h, pos));
    let base = i64::from_be_bytes(h[0..8].try_into().unwrap()) as u64;
    let blen = i32::from_be_bytes(h[8..12].try_into().unwrap());
    let last_delta = i32::from_be_bytes(h[23..27].try_into().unwrap());
    Some((base, BATCH_PREFIX as u64 + blen as u64, base + last_delta as u64))
}

/// Opens the segment, scans it, truncates a torn or corrupt tail, and builds the sparse index.
/// Same rules as the reference recover(): stop at the first bad, incomplete or non-contiguous batch.
fn recover(dir: &Path) -> io::Result<Log> {
    let path = dir.join(SEGMENT_NAME);
    let file = OpenOptions::new().read(true).append(true).create(true).open(&path)?;
    let len = file.metadata()?.len();
    let mut sparse = Vec::new();
    let mut pos = 0u64;
    let mut next = 0u64;
    let mut buf: Vec<u8> = Vec::new();
    let mut prefix = [0u8; BATCH_PREFIX];
    while pos < len {
        if len - pos < BATCH_PREFIX as u64 {
            break;
        }
        file.read_exact_at(&mut prefix, pos)?;
        let blen = i32::from_be_bytes([prefix[8], prefix[9], prefix[10], prefix[11]]);
        if blen < (BATCH_HEADER - BATCH_PREFIX) as i32 {
            break;
        }
        let total = BATCH_PREFIX as u64 + blen as u64;
        if total > len - pos {
            break;
        }
        buf.resize(total as usize, 0);
        file.read_exact_at(&mut buf, pos)?;
        let (sz, last_delta) = match check_batch(&buf) {
            Ok(v) => v,
            Err(_) => break,
        };
        let base = i64::from_be_bytes(buf[0..8].try_into().unwrap()) as u64;
        if base != next {
            break;
        }
        note_sparse(&mut sparse, base, pos);
        next = base + last_delta as u64 + 1;
        pos += sz as u64;
    }
    if pos < len {
        eprintln!("recovery: truncating {} tail bytes at position {}", len - pos, pos);
        file.set_len(pos)?;
        file.sync_data()?;
    }
    Ok(Log {
        file,
        sparse,
        pend: Vec::new(),
        next,
        end_pos: pos,
        durable: next,
        dirty: false,
        last_sync: Instant::now(),
        stopping: false,
    })
}

impl Log {
    fn sync(&mut self) {
        fatal(self.file.sync_data());
        self.durable = self.next;
        self.dirty = false;
        self.last_sync = Instant::now();
    }
}

/// Appends the record batches in `rb` (partition 0), rewriting baseOffset in place.
/// Validates every batch before writing anything, so a bad batch leaves the log unchanged.
fn append(log: &mut Log, policy: Policy, rb: &mut [u8]) -> Result<u64, i16> {
    let base = log.next;
    let mut next = base;
    log.pend.clear();
    let mut p = 0usize;
    while p < rb.len() {
        let (total, last_delta) = check_batch(&rb[p..]).map_err(|_| ERR_INVALID_RECORD)?;
        // The CRC covers attributes onward, so rewriting baseOffset keeps it valid.
        rb[p..p + 8].copy_from_slice(&(next as i64).to_be_bytes());
        log.pend.push((next, p as u64));
        next = next + last_delta as u64 + 1;
        p += total;
    }
    if p > 0 {
        fatal(log.file.write_all(&rb[..p]));
        let pos0 = log.end_pos;
        for &(b, rel) in &log.pend {
            note_sparse(&mut log.sparse, b, pos0 + rel);
        }
        log.end_pos += p as u64;
        log.next = next;
    }
    match policy {
        Policy::NoSync => log.durable = log.next,
        Policy::Fsync => {
            fatal(log.file.sync_data());
            log.durable = log.next;
        }
        Policy::BatchFsync => log.dirty = true,
    }
    Ok(base)
}

/// Finds the bytes Fetch returns for offset `off` (off < hw): (start position, byte count).
/// Starts at the nearest sparse entry, skips headers below `off`, then counts whole batches
/// below the high watermark, up to max_bytes (at least one batch).
fn fetch_span(log: &Log, off: u64, hw: u64, max_bytes: usize) -> Option<(u64, usize)> {
    let i = log.sparse.partition_point(|&(b, _)| b <= off);
    if i == 0 {
        return None;
    }
    let mut pos = log.sparse[i - 1].1;
    loop {
        let (_, len, last) = batch_at(&log.file, pos, log.end_pos)?;
        if last >= off {
            break;
        }
        pos += len;
    }
    let start = pos;
    let mut total = 0u64;
    while let Some((_, len, last)) = batch_at(&log.file, pos, log.end_pos) {
        if last >= hw {
            break;
        }
        if total > 0 && total + len > max_bytes as u64 {
            break;
        }
        total += len;
        pos += len;
    }
    Some((start, total as usize))
}

/// Returns (error code, high watermark, start position, byte count) for one partition.
fn fetch_partition(log: &Log, off: i64, max_bytes: usize) -> (i16, i64, u64, usize) {
    let hw = log.durable;
    if off < 0 || off as u64 > log.next {
        return (ERR_OFFSET_OUT_OF_RANGE, hw as i64, 0, 0);
    }
    let off = off as u64;
    if off >= hw {
        return (ERR_NONE, hw as i64, 0, 0);
    }
    match fetch_span(log, off, hw, max_bytes) {
        Some((start, total)) => (ERR_NONE, hw as i64, start, total),
        None => (ERR_NONE, hw as i64, 0, 0),
    }
}

fn fatal<T>(r: io::Result<T>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => {
            eprintln!("fatal I/O error: {e}");
            process::exit(2);
        }
    }
}

// ---------- connections ----------

struct Conn {
    sock: TcpStream,
    fd: i32,
    rbuf: Vec<u8>, // read buffer; frames live in rbuf[rstart..rend]
    rstart: usize,
    rend: usize,
    wbuf: Vec<u8>, // responses; wbuf[wpos..] is not yet written
    wpos: usize,
    interest: u32,            // epoll events currently registered
    await_durable: Option<u64>, // batch-fsync: produce ack held until durable >= this
    parked: bool,             // a Fetch is parked; its frame stays at rstart and is re-run on wake
    fetch_deadline: Option<Instant>,
    wait_off: u64,            // wake a parked Fetch once durable > this
    in_blocked: bool,
    eof: bool,
}

impl Conn {
    fn new(sock: TcpStream) -> Conn {
        let fd = sock.as_raw_fd();
        Conn {
            sock,
            fd,
            rbuf: vec![0u8; READ_BUF],
            rstart: 0,
            rend: 0,
            wbuf: Vec::with_capacity(READ_BUF),
            wpos: 0,
            interest: EPOLLIN,
            await_durable: None,
            parked: false,
            fetch_deadline: None,
            wait_off: 0,
            in_blocked: false,
            eof: false,
        }
    }
    fn blocked(&self) -> bool {
        self.await_durable.is_some() || self.parked
    }
    fn wpending(&self) -> bool {
        self.wpos < self.wbuf.len()
    }
}

/// Writes queued output. Ok(true) when everything is out, Ok(false) when the socket is full.
fn flush(c: &mut Conn) -> io::Result<bool> {
    while c.wpos < c.wbuf.len() {
        match c.sock.write(&c.wbuf[c.wpos..]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => c.wpos += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    c.wbuf.clear();
    c.wpos = 0;
    if c.wbuf.capacity() > SHRINK_OVER {
        c.wbuf = Vec::with_capacity(READ_BUF);
    }
    Ok(true)
}

/// Reads once into the free part of the read buffer, compacting or growing it as needed.
fn read_into(c: &mut Conn) -> io::Result<usize> {
    if c.rstart > 0 {
        c.rbuf.copy_within(c.rstart..c.rend, 0);
        c.rend -= c.rstart;
        c.rstart = 0;
    }
    let mut want = c.rbuf.len();
    if c.rend >= 4 {
        let sz = i32::from_be_bytes([c.rbuf[0], c.rbuf[1], c.rbuf[2], c.rbuf[3]]);
        if sz >= 8 && sz as usize <= MAX_FRAME {
            want = want.max(4 + sz as usize);
        }
    }
    if c.rend == c.rbuf.len() || want > c.rbuf.len() {
        let grown = (c.rbuf.len() * 2).max(want);
        c.rbuf.resize(grown, 0);
    }
    loop {
        match c.sock.read(&mut c.rbuf[c.rend..]) {
            Ok(n) => {
                c.rend += n;
                return Ok(n);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Handles every complete frame in the read buffer. Stops when a frame is incomplete, output is
/// pending, or the connection is blocked (ack held or Fetch parked).
fn process(log: &mut Log, cfg: &Cfg, c: &mut Conn, now: Instant) -> R<()> {
    loop {
        if c.blocked() || c.wpending() {
            return Ok(());
        }
        let avail = c.rend - c.rstart;
        if avail < 4 {
            return Ok(());
        }
        let s = c.rstart;
        let sz = i32::from_be_bytes([c.rbuf[s], c.rbuf[s + 1], c.rbuf[s + 2], c.rbuf[s + 3]]);
        if sz < 8 || sz as usize > MAX_FRAME {
            return Err(());
        }
        let sz = sz as usize;
        if avail < 4 + sz {
            return Ok(());
        }
        let (f0, f1) = (s + 4, s + 4 + sz);
        if dispatch(log, cfg, c, f0, f1, now)? {
            c.rstart = f1;
        } else {
            c.parked = true;
            return Ok(());
        }
    }
}

/// Runs the connection as far as it can go. Err means close it.
fn drive(log: &mut Log, cfg: &Cfg, c: &mut Conn, mut can_read: bool, now: Instant) -> R<()> {
    loop {
        if c.blocked() {
            return Ok(()); // never write a held ack early
        }
        if c.wpending() {
            match flush(c) {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(_) => return Err(()),
            }
        }
        process(log, cfg, c, now)?;
        if c.blocked() || c.wpending() {
            continue;
        }
        if c.eof {
            return Err(());
        }
        if !can_read {
            return Ok(());
        }
        can_read = false; // one read per readable event; level-triggered epoll reports the rest
        match read_into(c) {
            Ok(0) => c.eof = true,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(_) => return Err(()),
        }
    }
}

// ---------- requests ----------

struct Cfg {
    topic: String,
    port: u16,
    policy: Policy,
    window: Duration,
}

/// Handles the frame at [f0, f1). Ok(true) when consumed; Ok(false) when a Fetch must park
/// (the frame stays in the buffer and is re-run on wake-up).
fn dispatch(log: &mut Log, cfg: &Cfg, c: &mut Conn, f0: usize, f1: usize, now: Instant) -> R<bool> {
    let Conn { rbuf, wbuf, await_durable, fetch_deadline, wait_off, .. } = c;
    let rb: &mut [u8] = rbuf.as_mut_slice();
    // Request header v1: api_key, api_version, correlation_id, client_id (nullable string).
    let mut cur = Cur { p: f0, end: f1 };
    let api = cur.i16(rb)?;
    let ver = cur.i16(rb)?;
    let corr = cur.i32(rb)?;
    cur.str_range(rb)?;
    let (a, b) = (cur.p, f1);
    match (api, ver) {
        (API_VERSIONS, 0) => api_versions(wbuf, corr),
        (API_METADATA, 1) => metadata(cfg, rb, a, b, wbuf, corr)?,
        (API_PRODUCE, 3) => *await_durable = produce(log, cfg, rb, a, b, wbuf, corr)?,
        (API_FETCH, 4) => {
            return fetch(log, cfg, rb, a, b, wbuf, corr, fetch_deadline, wait_off, now);
        }
        _ => return Err(()), // unadvertised api or version: close, as the reference does
    }
    Ok(true)
}

fn api_versions(wbuf: &mut Vec<u8>, corr: i32) {
    let s = begin_resp(wbuf, corr);
    w16(wbuf, ERR_NONE);
    w32(wbuf, ADVERTISED.len() as i32);
    for (k, min, max) in ADVERTISED {
        w16(wbuf, k);
        w16(wbuf, min);
        w16(wbuf, max);
    }
    end_resp(wbuf, s);
}

fn meta_topic(wbuf: &mut Vec<u8>, err: i16, name: &str) {
    w16(wbuf, err);
    wstr(wbuf, name);
    w8(wbuf, 0); // is_internal
    if err == ERR_NONE {
        w32(wbuf, 1);
        w16(wbuf, ERR_NONE);
        w32(wbuf, 0); // partition_index
        w32(wbuf, 0); // leader_id
        w32(wbuf, 1);
        w32(wbuf, 0); // replica_nodes
        w32(wbuf, 1);
        w32(wbuf, 0); // isr_nodes
    } else {
        w32(wbuf, 0);
    }
}

fn metadata(cfg: &Cfg, rb: &[u8], a: usize, b: usize, wbuf: &mut Vec<u8>, corr: i32) -> R<()> {
    let s = begin_resp(wbuf, corr);
    let mut cur = Cur { p: a, end: b };
    let n = cur.i32(rb)?; // nullable array: -1 means all topics
    w32(wbuf, 1); // brokers
    w32(wbuf, 0); // node_id
    wstr(wbuf, HOST);
    w32(wbuf, cfg.port as i32);
    w16(wbuf, -1); // rack null
    w32(wbuf, 0); // controller_id
    if n < 0 {
        w32(wbuf, 1);
        meta_topic(wbuf, ERR_NONE, &cfg.topic);
    } else {
        w32(wbuf, n);
        for _ in 0..n {
            let (x, y) = cur.str_range(rb)?;
            let name: Cow<str> = String::from_utf8_lossy(&rb[x..y]);
            let err = if name == cfg.topic.as_str() { ERR_NONE } else { ERR_UNKNOWN_TOPIC_OR_PARTITION };
            meta_topic(wbuf, err, &name);
        }
    }
    end_resp(wbuf, s);
    Ok(())
}

/// Produce v3. Returns Some(target) when the ack must wait for durability (batch-fsync).
fn produce(log: &mut Log, cfg: &Cfg, rb: &mut [u8], a: usize, b: usize, wbuf: &mut Vec<u8>, corr: i32) -> R<Option<u64>> {
    let s = begin_resp(wbuf, corr);
    let mut cur = Cur { p: a, end: b };
    cur.str_range(rb)?; // transactional_id
    let acks = cur.i16(rb)?;
    cur.i32(rb)?; // timeout
    let nt = cur.count(rb)?;
    w32(wbuf, nt as i32);
    let mut appended = false;
    for _ in 0..nt {
        let (x, y) = cur.str_range(rb)?;
        let is_topic = name_is(&rb[x..y], &cfg.topic);
        wstr(wbuf, &String::from_utf8_lossy(&rb[x..y]));
        let np = cur.count(rb)?;
        w32(wbuf, np as i32);
        for _ in 0..np {
            let index = cur.i32(rb)?;
            let recs = cur.nbytes_range(rb)?;
            let (err, base) = if is_topic && index == 0 {
                let (ra, rz) = recs.unwrap_or((0, 0));
                match append(log, cfg.policy, &mut rb[ra..rz]) {
                    Ok(bs) => {
                        appended = true;
                        (ERR_NONE, bs as i64)
                    }
                    Err(code) => (code, -1),
                }
            } else {
                (ERR_UNKNOWN_TOPIC_OR_PARTITION, -1)
            };
            w32(wbuf, index);
            w16(wbuf, err);
            w64(wbuf, base);
            w64(wbuf, -1); // log_append_time
        }
    }
    w32(wbuf, 0); // throttle_time_ms
    if acks == 0 {
        wbuf.truncate(s); // no response for acks=0; the appends still happened
    } else {
        end_resp(wbuf, s);
    }
    let wait = appended && cfg.policy == Policy::BatchFsync && log.durable < log.next;
    Ok(if wait { Some(log.next) } else { None })
}

/// Fetch v4. Returns Ok(false) when the request must park (max_wait with no data yet).
/// The first pass has no side effects, so a parked request is simply re-run later.
#[allow(clippy::too_many_arguments)]
fn fetch(
    log: &Log,
    cfg: &Cfg,
    rb: &[u8],
    a: usize,
    b: usize,
    wbuf: &mut Vec<u8>,
    corr: i32,
    deadline: &mut Option<Instant>,
    wait_off: &mut u64,
    now: Instant,
) -> R<bool> {
    let mut cur = Cur { p: a, end: b };
    cur.i32(rb)?; // replica
    let max_wait = cur.i32(rb)?;
    cur.i32(rb)?; // min_bytes (ignored, as in the reference)
    cur.i32(rb)?; // max_bytes (ignored, as in the reference)
    cur.i8(rb)?; // isolation
    let nt = cur.count(rb)?;

    // Pass 1: does a partition need to wait?
    let mut woff: Option<u64> = None;
    for _ in 0..nt {
        let (x, y) = cur.str_range(rb)?;
        let is_topic = name_is(&rb[x..y], &cfg.topic);
        let np = cur.count(rb)?;
        for _ in 0..np {
            let part = cur.i32(rb)?;
            let off = cur.i64(rb)?;
            cur.i32(rb)?; // partition_max_bytes
            if is_topic && part == 0 && max_wait > 0 && off >= 0 && (off as u64) >= log.durable && !log.stopping {
                let o = off as u64;
                woff = Some(woff.map_or(o, |w| w.max(o)));
            }
        }
    }
    if let Some(w) = woff {
        let d = *deadline.get_or_insert(now + Duration::from_millis(max_wait as u64));
        if now < d {
            *wait_off = w;
            return Ok(false);
        }
    }
    *deadline = None;

    // Pass 2: write the response. Data is read straight into the write buffer.
    let mut cur = Cur { p: a, end: b };
    cur.i32(rb)?;
    cur.i32(rb)?;
    cur.i32(rb)?;
    cur.i32(rb)?;
    cur.i8(rb)?;
    cur.count(rb)?;
    let s = begin_resp(wbuf, corr);
    w32(wbuf, 0); // throttle_time_ms
    w32(wbuf, nt as i32);
    for _ in 0..nt {
        let (x, y) = cur.str_range(rb)?;
        let is_topic = name_is(&rb[x..y], &cfg.topic);
        wstr(wbuf, &String::from_utf8_lossy(&rb[x..y]));
        let np = cur.count(rb)?;
        w32(wbuf, np as i32);
        for _ in 0..np {
            let part = cur.i32(rb)?;
            let off = cur.i64(rb)?;
            let pmax = cur.i32(rb)?;
            w32(wbuf, part);
            if is_topic && part == 0 {
                let (err, hw, start, total) = fetch_partition(log, off, pmax.max(0) as usize);
                w16(wbuf, err);
                w64(wbuf, hw);
                w64(wbuf, hw); // last_stable_offset (no transactions)
                w32(wbuf, -1); // aborted_transactions: null
                w32(wbuf, total as i32);
                if total > 0 {
                    let old = wbuf.len();
                    wbuf.resize(old + total, 0);
                    fatal(log.file.read_exact_at(&mut wbuf[old..], start));
                }
            } else {
                w16(wbuf, ERR_UNKNOWN_TOPIC_OR_PARTITION);
                w64(wbuf, -1);
                w64(wbuf, -1);
                w32(wbuf, -1);
                w32(wbuf, 0);
            }
        }
    }
    end_resp(wbuf, s);
    Ok(true)
}

// ---------- the event loop ----------

struct Server {
    epfd: i32,
    listener: TcpListener,
    _sigfd: File,
    log: Log,
    cfg: Cfg,
    conns: Vec<Option<Box<Conn>>>,
    free: Vec<usize>,
    blocked: Vec<usize>, // connections waiting for an ack or a parked Fetch
}

impl Server {
    fn accept_all(&mut self) {
        loop {
            // A transient accept error (or WouldBlock) returns; level-triggered epoll reports again.
            let (sock, _) = match self.listener.accept() {
                Ok(v) => v,
                Err(_) => return,
            };
            if sock.set_nonblocking(true).is_err() || sock.set_nodelay(true).is_err() {
                continue;
            }
            let conn = Box::new(Conn::new(sock));
            let fd = conn.fd;
            let slot = match self.free.pop() {
                Some(s) => {
                    self.conns[s] = Some(conn);
                    s
                }
                None => {
                    self.conns.push(Some(conn));
                    self.conns.len() - 1
                }
            };
            fatal(ep_ctl(self.epfd, EPOLL_CTL_ADD, fd, EPOLLIN, slot as u64));
        }
    }

    fn close(&mut self, slot: usize) {
        self.conns[slot] = None; // dropping the socket also removes it from epoll
        self.free.push(slot);
        self.blocked.retain(|&s| s != slot);
    }

    fn conn_event(&mut self, slot: usize, ev: u32, now: Instant) {
        let res = match self.conns[slot].as_mut() {
            None => return,
            Some(c) => {
                if ev & (EPOLLERR | EPOLLHUP) != 0 && c.blocked() {
                    Err(()) // peer gone while its ack or fetch is held: nothing to send it
                } else {
                    let readable = ev & (EPOLLIN | EPOLLERR | EPOLLHUP) != 0;
                    drive(&mut self.log, &self.cfg, c, readable, now)
                }
            }
        };
        self.settle(slot, res);
    }

    /// Updates epoll interest and the blocked list after a connection was driven.
    fn settle(&mut self, slot: usize, res: R<()>) {
        let epfd = self.epfd;
        let close = res.is_err();
        if let Some(c) = self.conns[slot].as_mut() {
            if !close {
                let want = if c.blocked() {
                    0
                } else if c.wpending() {
                    EPOLLOUT
                } else {
                    EPOLLIN
                };
                if want != c.interest {
                    fatal(ep_ctl(epfd, EPOLL_CTL_MOD, c.fd, want, slot as u64));
                    c.interest = want;
                }
                if c.blocked() && !c.in_blocked {
                    c.in_blocked = true;
                    self.blocked.push(slot);
                }
            }
        }
        if close {
            self.close(slot);
        }
    }

    /// Resumes held connections whose ack is durable, or whose parked Fetch is due.
    fn service(&mut self, now: Instant) {
        if self.blocked.is_empty() {
            return;
        }
        let (durable, stopping) = (self.log.durable, self.log.stopping);
        let list = std::mem::take(&mut self.blocked);
        for slot in list {
            let ready = match self.conns[slot].as_ref() {
                None => continue,
                Some(c) => match (c.await_durable, c.parked) {
                    (Some(t), _) => durable >= t || stopping,
                    (None, true) => c.fetch_deadline.map_or(true, |d| now >= d || durable > c.wait_off || stopping),
                    (None, false) => true,
                },
            };
            if !ready {
                self.blocked.push(slot);
                continue;
            }
            let res = match self.conns[slot].as_mut() {
                None => continue,
                Some(c) => {
                    c.in_blocked = false;
                    c.await_durable = None;
                    c.parked = false;
                    drive(&mut self.log, &self.cfg, c, false, now)
                }
            };
            self.settle(slot, res);
        }
    }

    /// Milliseconds until the next group-commit sync or Fetch deadline; -1 to wait for events.
    fn timeout_ms(&self, now: Instant) -> i32 {
        let mut due: Option<Instant> = if self.log.dirty { Some(self.log.last_sync + self.cfg.window) } else { None };
        for &s in &self.blocked {
            if let Some(c) = self.conns[s].as_ref() {
                if let Some(d) = c.fetch_deadline {
                    due = Some(due.map_or(d, |x| x.min(d)));
                }
            }
        }
        match due {
            None => -1,
            Some(d) => {
                let us = d.saturating_duration_since(now).as_micros();
                ((us + 999) / 1000).min(i32::MAX as u128) as i32
            }
        }
    }

    /// Clean stop, as the reference: sync dirty data, mark everything durable, release held
    /// requests, flush what can be flushed, exit 0.
    fn shutdown(&mut self) -> ! {
        if self.log.dirty {
            self.log.sync();
        }
        self.log.durable = self.log.next;
        self.log.stopping = true;
        self.service(Instant::now());
        for c in self.conns.iter_mut().flatten() {
            let _ = flush(c);
        }
        eprintln!("stopped on signal {SIGTERM}");
        process::exit(0);
    }

    fn run(&mut self) -> ! {
        let mut events = vec![EpollEvent { events: 0, data: 0 }; 256];
        loop {
            let timeout = self.timeout_ms(Instant::now());
            // SAFETY: events is a valid array of 256 epoll_event; epfd is our epoll instance.
            let n = unsafe { epoll_wait(self.epfd, events.as_mut_ptr(), events.len() as i32, timeout) };
            let now = Instant::now();
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    fatal(Err::<(), _>(e));
                }
            }
            for i in 0..n.max(0) as usize {
                let (ev, tok) = (events[i].events, events[i].data);
                match tok {
                    TOK_LISTENER => self.accept_all(),
                    TOK_SIGNAL => self.shutdown(),
                    slot => self.conn_event(slot as usize, ev, now),
                }
            }
            if self.log.dirty && now >= self.log.last_sync + self.cfg.window {
                self.log.sync(); // group commit: one sync per window covers every write so far
            }
            self.service(now);
        }
    }
}

// ---------- main ----------

fn usage() -> ! {
    eprintln!("usage: tuned-kafka-subset --data-dir DIR [--port 9092] [--topic events] [--policy fsync|batch-fsync|none] [--window-ms 5]");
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
    let log = fatal(recover(&dir));
    fatal(File::open(&dir).and_then(|d| d.sync_all()));
    let next = log.next;
    let mask = block_sigterm(); // before the loop, so SIGTERM is read through signalfd only
    let sigfd = fatal(signal_file(&mask));
    // SAFETY: plain syscall; the result is checked.
    let epfd = unsafe { epoll_create1(EPOLL_CLOEXEC) };
    if epfd < 0 {
        fatal(Err::<(), _>(io::Error::last_os_error()));
    }
    let listener = fatal(TcpListener::bind((HOST, port)));
    fatal(listener.set_nonblocking(true));
    fatal(ep_ctl(epfd, EPOLL_CTL_ADD, listener.as_raw_fd(), EPOLLIN, TOK_LISTENER));
    fatal(ep_ctl(epfd, EPOLL_CTL_ADD, sigfd.as_raw_fd(), EPOLLIN, TOK_SIGNAL));
    let policy_name = match policy {
        Policy::Fsync => "fsync",
        Policy::BatchFsync => "batch-fsync",
        Policy::NoSync => "none",
    };
    println!("READY port={port} policy={policy_name} next_offset={next}");
    let _ = io::stdout().flush();
    let mut server = Server {
        epfd,
        listener,
        _sigfd: sigfd,
        log,
        cfg: Cfg { topic, port, policy, window: Duration::from_millis(window_ms) },
        conns: Vec::new(),
        free: Vec::new(),
        blocked: Vec::new(),
    };
    server.run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_check_value() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn crc_paths_agree() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i.wrapping_mul(37) + 11) as u8).collect();
        for n in [0usize, 1, 7, 8, 9, 63, 500, 999] {
            let want = !crc_update_table(!0, &data[..n]);
            assert_eq!(crc32c(&data[..n]), want, "len {n}");
            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("sse4.2") {
                assert_eq!(!unsafe { crc_update_sse42(!0, &data[..n]) }, want, "hw len {n}");
            }
        }
    }
}
