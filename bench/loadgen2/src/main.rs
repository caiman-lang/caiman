// Load generator 2 for the Kafka-subset brokers (std only, Linux). A copy and adaptation of
// bench/loadgen/src/main.rs (which stays unchanged, so the DECISIONS 31.2 results reproduce with it).
// See bench/loadgen2/README.md for the flags, the output fields and the validity rule.
//
// What is new: --threads T worker threads share --conns C connections; each thread drives its
// connections with non-blocking sockets and one epoll loop (extern "C"), closed loop per connection
// with --pipeline D outstanding requests; --records and --size shape each Produce batch; --mode
// produce|fetch|mixed; Fetch v4 with --fetch-max-bytes, checksum of returned values on a sample.
//
// Wire format: request header v1, Produce v3, Fetch v4, record batch magic 2 with CRC-32C, the same
// layout as kafka-subset/tests/client.py.
use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::raw::{c_int, c_long};
use std::process::exit;
use std::sync::{Barrier, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

type R<T> = Result<T, String>;

mod keys;
mod murmur2;
mod verify_parts;
mod wire_parts;

#[cfg(test)]
mod golden_tests;

const TOPIC: &str = "events";
const BATCH_TS: i64 = 1_700_000_000_000;
const MAX_RESP: usize = 64 << 20;
const POLL_MS: c_int = 1000;
const STALL_LIMIT_MS: u64 = 20_000;
// Timed mode: after the measured window ends, in-flight requests get this long to complete.
// Requests still pending then are "dropped" (not completed by the end).
const DRAIN: Duration = Duration::from_secs(5);
// Timed mode: delay between "all connections are up" and the schedule anchor (t = 0).
const LEAD: Duration = Duration::from_millis(200);
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const FNV_BASIS: u64 = 0xcbf2_9ce4_8422_2325;

const EPOLL_CLOEXEC: c_int = 0o2000000;
const EPOLL_CTL_ADD: c_int = 1;
const EPOLL_CTL_DEL: c_int = 2;
const EPOLL_CTL_MOD: c_int = 3;
const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EINTR: i32 = 4;
const SC_CLK_TCK: c_int = 2;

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
    fn close(fd: c_int) -> c_int;
    fn sysconf(name: c_int) -> c_long;
}

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { 0x82F6_3B78 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC_T: [u32; 256] = crc_table();

fn crc32c(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = CRC_T[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

fn put_zz(out: &mut Vec<u8>, n: i64) {
    let mut u = ((n << 1) ^ (n >> 63)) as u64;
    loop {
        let b = (u & 0x7f) as u8;
        u >>= 7;
        if u != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            break;
        }
    }
}

fn get_zz(buf: &[u8], p: &mut usize) -> R<i64> {
    let mut u: u64 = 0;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*p).ok_or("short varint")?;
        *p += 1;
        u |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 63 {
            return Err("varint too long".into());
        }
    }
    Ok(((u >> 1) as i64) ^ -((u & 1) as i64))
}

// Deterministic payload for global record index g (the same data on every broker and every run).
fn value(g: u64, size: usize) -> Vec<u8> {
    let mut s = g.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v = Vec::with_capacity(size + 8);
    while v.len() < size {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        v.extend_from_slice(&s.to_le_bytes());
    }
    v.truncate(size);
    v
}

// One uncompressed magic-2 batch with null keys (same layout as client.py make_batch).
fn make_batch(values: &[Vec<u8>]) -> Vec<u8> {
    build_batch(values.iter().map(|v| (None, v.as_slice())))
}

// The same batch where each record may carry a key (--keys); a None key is written as keyLength -1.
fn build_batch<'a>(items: impl ExactSizeIterator<Item = (Option<&'a [u8]>, &'a [u8])>) -> Vec<u8> {
    let n = items.len();
    let mut recs = Vec::new();
    for (i, (key, v)) in items.enumerate() {
        let mut body = Vec::new();
        body.push(0u8); // attributes
        put_zz(&mut body, 0); // timestampDelta
        put_zz(&mut body, i as i64); // offsetDelta
        match key {
            None => put_zz(&mut body, -1), // keyLength = null
            Some(k) => {
                put_zz(&mut body, k.len() as i64);
                body.extend_from_slice(k);
            }
        }
        put_zz(&mut body, v.len() as i64);
        body.extend_from_slice(v);
        put_zz(&mut body, 0); // headers
        put_zz(&mut recs, body.len() as i64);
        recs.extend_from_slice(&body);
    }
    // CRC covers attributes onward.
    let mut span = Vec::new();
    span.extend_from_slice(&0i16.to_be_bytes()); // attributes
    span.extend_from_slice(&(n as i32 - 1).to_be_bytes()); // lastOffsetDelta
    span.extend_from_slice(&BATCH_TS.to_be_bytes()); // baseTimestamp
    span.extend_from_slice(&BATCH_TS.to_be_bytes()); // maxTimestamp
    span.extend_from_slice(&(-1i64).to_be_bytes()); // producerId
    span.extend_from_slice(&(-1i16).to_be_bytes()); // producerEpoch
    span.extend_from_slice(&(-1i32).to_be_bytes()); // baseSequence
    span.extend_from_slice(&(n as i32).to_be_bytes()); // record count
    span.extend_from_slice(&recs);
    let crc = crc32c(&span);
    let mut after = Vec::new();
    after.extend_from_slice(&(-1i32).to_be_bytes()); // partitionLeaderEpoch
    after.push(2u8); // magic
    after.extend_from_slice(&crc.to_be_bytes());
    let blen = after.len() + span.len();
    let mut out = Vec::with_capacity(12 + blen);
    out.extend_from_slice(&0i64.to_be_bytes()); // baseOffset (rewritten by the broker)
    out.extend_from_slice(&(blen as i32).to_be_bytes());
    out.extend_from_slice(&after);
    out.extend_from_slice(&span);
    out
}

// Parses every complete batch in `buf`, checking magic and CRC; appends (offset, value).
fn parse_batches(buf: &[u8], out: &mut Vec<(i64, Vec<u8>)>) -> R<()> {
    walk_batches(buf, |off, _key, v| out.push((off, v.to_vec())))
}

// The walk behind parse_batches: calls `f(offset, key, value)` for every record of every complete batch.
fn walk_batches(buf: &[u8], mut f: impl FnMut(i64, Option<&[u8]>, &[u8])) -> R<()> {
    let mut p = 0usize;
    while p + 12 <= buf.len() {
        let blen = i32::from_be_bytes(buf[p + 8..p + 12].try_into().unwrap());
        if blen < 49 {
            return Err(format!("bad batch length {blen}"));
        }
        let total = 12 + blen as usize;
        if p + total > buf.len() {
            break; // truncated batch at the end of the response
        }
        let b = &buf[p..p + total];
        if b[16] != 2 {
            return Err(format!("magic {}", b[16]));
        }
        let crc = u32::from_be_bytes(b[17..21].try_into().unwrap());
        if crc32c(&b[21..]) != crc {
            return Err("crc mismatch".into());
        }
        let base = i64::from_be_bytes(b[0..8].try_into().unwrap());
        let count = i32::from_be_bytes(b[57..61].try_into().unwrap());
        let mut q = 61usize;
        for _ in 0..count.max(0) {
            let rlen = get_zz(b, &mut q)? as usize;
            let rstart = q;
            q += 1; // attributes
            get_zz(b, &mut q)?; // timestampDelta
            let od = get_zz(b, &mut q)?;
            let klen = get_zz(b, &mut q)?;
            let key = if klen >= 0 {
                let ks = q;
                q += klen as usize;
                Some(b.get(ks..q).ok_or("key outside batch")?)
            } else {
                None
            };
            let vlen = get_zz(b, &mut q)?;
            if vlen < 0 || q + vlen as usize > b.len() {
                return Err("value outside batch".into());
            }
            f(base + od, key, &b[q..q + vlen as usize]);
            q = rstart + rlen;
        }
        p += total;
    }
    Ok(())
}

// Header-only walk (no CRC, no values): number of records in the complete batches of `buf`.
fn count_records(buf: &[u8]) -> R<u64> {
    let mut p = 0usize;
    let mut n = 0u64;
    while p + 12 <= buf.len() {
        let blen = i32::from_be_bytes(buf[p + 8..p + 12].try_into().unwrap());
        if blen < 49 {
            return Err(format!("bad batch length {blen}"));
        }
        let total = 12 + blen as usize;
        if p + total > buf.len() {
            break;
        }
        if buf[p + 16] != 2 {
            return Err(format!("magic {}", buf[p + 16]));
        }
        n += i32::from_be_bytes(buf[p + 57..p + 61].try_into().unwrap()).max(0) as u64;
        p += total;
    }
    Ok(n)
}

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        if self.p + n > self.b.len() {
            return Err("short response".into());
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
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
    fn skip_str(&mut self) -> R<()> {
        let n = self.i16()?;
        if n > 0 {
            self.take(n as usize)?;
        }
        Ok(())
    }
    fn nbytes(&mut self) -> R<&'a [u8]> {
        let n = self.i32()?;
        if n < 0 {
            Ok(&[])
        } else {
            self.take(n as usize)
        }
    }
}

// Appends a full request frame (size, header, client id, body) to `out`.
fn append_frame(out: &mut Vec<u8>, api: i16, ver: i16, corr: i32, body: &[u8]) {
    let cid = b"loadgen";
    let len = 2 + 2 + 4 + 2 + cid.len() + body.len();
    out.extend_from_slice(&(len as i32).to_be_bytes());
    out.extend_from_slice(&api.to_be_bytes());
    out.extend_from_slice(&ver.to_be_bytes());
    out.extend_from_slice(&corr.to_be_bytes());
    out.extend_from_slice(&(cid.len() as i16).to_be_bytes());
    out.extend_from_slice(cid);
    out.extend_from_slice(body);
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as i16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

// Produce v3 request body on partition 0 of TOPIC (acks = all).
fn produce_body(batch: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(batch.len() + 64);
    body.extend_from_slice(&(-1i16).to_be_bytes()); // transactional id: null
    body.extend_from_slice(&(-1i16).to_be_bytes()); // acks = all
    body.extend_from_slice(&5000i32.to_be_bytes()); // timeout
    body.extend_from_slice(&1i32.to_be_bytes());
    put_str(&mut body, TOPIC);
    body.extend_from_slice(&1i32.to_be_bytes());
    body.extend_from_slice(&0i32.to_be_bytes());
    body.extend_from_slice(&(batch.len() as i32).to_be_bytes());
    body.extend_from_slice(batch);
    body
}

// Fetch v4 request body on partition 0 of TOPIC.
fn fetch_body(offset: i64, max_bytes: i32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(-1i32).to_be_bytes()); // replica id
    body.extend_from_slice(&0i32.to_be_bytes()); // max wait
    body.extend_from_slice(&1i32.to_be_bytes()); // min bytes
    body.extend_from_slice(&max_bytes.to_be_bytes());
    body.push(0u8); // isolation level
    body.extend_from_slice(&1i32.to_be_bytes());
    put_str(&mut body, TOPIC);
    body.extend_from_slice(&1i32.to_be_bytes());
    body.extend_from_slice(&0i32.to_be_bytes());
    body.extend_from_slice(&offset.to_be_bytes());
    body.extend_from_slice(&max_bytes.to_be_bytes());
    body
}

// Response bodies below are given without the 4-byte correlation id.
// Returns (error code, base offset) of partition 0.
fn parse_produce(body: &[u8]) -> R<(i16, i64)> {
    let mut r = Rd { b: body, p: 0 };
    let mut res = (-1i16, -1i64);
    let nt = r.i32()?;
    for _ in 0..nt.max(0) {
        r.skip_str()?;
        let np = r.i32()?;
        for _ in 0..np.max(0) {
            let _idx = r.i32()?;
            let err = r.i16()?;
            let base = r.i64()?;
            r.i64()?; // log append time
            res = (err, base);
        }
    }
    r.i32()?; // throttle time
    Ok(res)
}

// Returns (error code, high watermark, record bytes) of partition 0.
fn parse_fetch(body: &[u8]) -> R<(i16, i64, &[u8])> {
    parse_fetch_for(body, 0)
}

// Returns (error code, high watermark, record bytes) of the one partition entry of a reply to a Fetch for
// partition `want`; an error if the reply has another number of entries or names another partition.
fn parse_fetch_for(body: &[u8], want: i32) -> R<(i16, i64, &[u8])> {
    let mut r = Rd { b: body, p: 0 };
    r.i32()?; // throttle time
    let mut res = (-1i16, -1i64, &[][..]);
    let mut seen = Vec::new();
    let nt = r.i32()?;
    for _ in 0..nt.max(0) {
        r.skip_str()?;
        let np = r.i32()?;
        for _ in 0..np.max(0) {
            seen.push(r.i32()?);
            let err = r.i16()?;
            let hw = r.i64()?;
            r.i64()?; // last stable offset
            let nab = r.i32()?;
            for _ in 0..nab.max(0) {
                r.i64()?;
                r.i64()?;
            }
            let recs = r.nbytes()?;
            res = (err, hw, recs);
        }
    }
    match seen[..] {
        [idx] if idx == want => Ok(res),
        [idx] => Err(format!("fetch reply names partition {idx}, asked for {want}")),
        _ => Err(format!("fetch reply has {} partitions, asked for 1", seen.len())),
    }
}

#[cfg(test)]
mod fetch_reply_tests {
    use super::*;

    // Fetch v4 reply body (without the correlation id): one topic, one entry per (partition, error, hw, records).
    fn reply(entries: &[(i32, i16, i64, &[u8])]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0i32.to_be_bytes()); // throttle
        b.extend_from_slice(&1i32.to_be_bytes());
        put_str(&mut b, TOPIC);
        b.extend_from_slice(&(entries.len() as i32).to_be_bytes());
        for (idx, err, hw, recs) in entries {
            b.extend_from_slice(&idx.to_be_bytes());
            b.extend_from_slice(&err.to_be_bytes());
            b.extend_from_slice(&hw.to_be_bytes());
            b.extend_from_slice(&hw.to_be_bytes()); // last stable offset
            b.extend_from_slice(&0i32.to_be_bytes()); // aborted transactions
            b.extend_from_slice(&(recs.len() as i32).to_be_bytes());
            b.extend_from_slice(recs);
        }
        b
    }

    #[test]
    fn reply_for_the_asked_partition_is_accepted_with_the_same_tuple() {
        let b = reply(&[(2, 0, 77, b"abc")]);
        assert_eq!(parse_fetch_for(&b, 2).unwrap(), (0, 77, &b"abc"[..]));
        let z = reply(&[(0, 3, 9, b"")]);
        assert_eq!(parse_fetch(&z).unwrap(), (3, 9, &b""[..]));
    }

    #[test]
    fn reply_for_another_partition_is_an_error() {
        let b = reply(&[(1, 0, 5, b"x")]);
        let e = parse_fetch(&b).unwrap_err();
        assert_eq!(e, "fetch reply names partition 1, asked for 0");
        assert_eq!(parse_fetch_for(&b, 1).unwrap().1, 5);
        assert!(parse_fetch_for(&b, 2).is_err());
    }

    #[test]
    fn reply_with_two_partitions_is_an_error() {
        let b = reply(&[(0, 0, 5, b"x"), (1, 0, 5, b"y")]);
        assert_eq!(parse_fetch_for(&b, 0).unwrap_err(), "fetch reply has 2 partitions, asked for 1");
        let none = reply(&[]);
        assert_eq!(parse_fetch(&none).unwrap_err(), "fetch reply has 0 partitions, asked for 1");
    }
}

fn fnv(h: &mut u64, data: &[u8]) {
    for b in (data.len() as u32).to_le_bytes().iter().chain(data.iter()) {
        *h ^= *b as u64;
        *h = h.wrapping_mul(FNV_PRIME);
    }
}

fn clk_tck() -> f64 {
    let v = unsafe { sysconf(SC_CLK_TCK) };
    if v > 0 {
        v as f64
    } else {
        100.0
    }
}

// Process CPU seconds (user + system, all threads) from /proc/self/stat.
fn proc_cpu_s(tck: f64) -> f64 {
    let parsed = std::fs::read_to_string("/proc/self/stat").ok().and_then(|s| {
        let after = s.get(s.rfind(')')? + 2..)?.to_string();
        let f: Vec<&str> = after.split_whitespace().collect();
        let ut: f64 = f.get(11)?.parse().ok()?;
        let st: f64 = f.get(12)?.parse().ok()?;
        Some((ut + st) / tck)
    });
    parsed.unwrap_or(-1.0)
}

/// Broker host (--host, default 127.0.0.1). Set once in main before any connection.
static HOST: OnceLock<String> = OnceLock::new();

fn host() -> &'static str {
    HOST.get().map(|h| h.as_str()).unwrap_or("127.0.0.1")
}

// Blocking connection used for setup (prepopulation) and --verify.
struct BConn {
    s: TcpStream,
    corr: i32,
}

impl BConn {
    fn open(port: u16) -> R<BConn> {
        let s = TcpStream::connect((host(), port)).map_err(|e| format!("connect: {e}"))?;
        s.set_nodelay(true).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(20))).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(Duration::from_secs(20))).map_err(|e| e.to_string())?;
        Ok(BConn { s, corr: 0 })
    }

    fn call(&mut self, api: i16, ver: i16, body: &[u8]) -> R<Vec<u8>> {
        self.corr += 1;
        let mut msg = Vec::with_capacity(body.len() + 32);
        append_frame(&mut msg, api, ver, self.corr, body);
        self.s.write_all(&msg).map_err(|e| format!("write: {e}"))?;
        let mut sz = [0u8; 4];
        self.s.read_exact(&mut sz).map_err(|e| format!("read size: {e}"))?;
        let size = i32::from_be_bytes(sz);
        if size < 4 || size as usize > MAX_RESP {
            return Err(format!("bad response size {size}"));
        }
        let mut resp = vec![0u8; size as usize];
        self.s.read_exact(&mut resp).map_err(|e| format!("read body: {e}"))?;
        let corr = i32::from_be_bytes([resp[0], resp[1], resp[2], resp[3]]);
        if corr != self.corr {
            return Err("correlation id mismatch".into());
        }
        resp.drain(..4);
        Ok(resp)
    }
}

fn produce_blocking(c: &mut BConn, batch: &[u8]) -> R<(i16, i64)> {
    parse_produce(&c.call(0, 3, &produce_body(batch))?)
}

// Writes `batches` batches of `records` records each, batch k holding global indices k*records..
// (produced on one connection, so the log is identical on every broker). Returns the record count.
fn prepopulate(port: u16, batches: usize, records: usize, size: usize) -> R<u64> {
    let mut c = BConn::open(port)?;
    for k in 0..batches {
        let vals: Vec<Vec<u8>> = (0..records).map(|i| value((k * records + i) as u64, size)).collect();
        match produce_blocking(&mut c, &make_batch(&vals))? {
            (0, base) if base == (k * records) as i64 => {}
            other => return Err(format!("prepopulate batch {k} gave {other:?}")),
        }
    }
    Ok((batches * records) as u64)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Workload {
    Produce,
    Fetch,
    Mixed,
}

impl Workload {
    fn name(self) -> &'static str {
        match self {
            Workload::Produce => "produce",
            Workload::Fetch => "fetch",
            Workload::Mixed => "mixed",
        }
    }
}

struct Cfg {
    workload: Workload,
    conns: usize,
    warmup: u64,
    requests: u64,
    pipeline: usize,
    records: usize,
    size: usize,
    prepop: u64,
    fetch_max_bytes: i32,
    sample_every: u64,
    seed: u64,
    partitions: usize, // --partitions N (1 = the base behaviour, partition 0)
    keys: usize,       // --keys K (0 = null keys, the base behaviour)
}

impl Cfg {
    // True when --partitions or --keys changes the Produce requests.
    fn spread(&self) -> bool {
        self.partitions > 1 || self.keys > 0
    }

    // Share of a total for connection cid: the first (total % conns) connections take one more.
    fn share(total: u64, conns: usize, cid: usize) -> u64 {
        total / conns as u64 + (((cid as u64) < total % conns as u64) as u64)
    }
}

fn xorshift(s: &mut u64) -> u64 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}

// Per-thread results, merged in main.
#[derive(Default)]
struct Out {
    lat: Vec<u64>,
    ok: u64, // measured requests completed (timed mode: including the drain)
    errors: u64,
    records: u64,
    bytes: u64,
    checked: u64,
    mismatches: u64,
    fnv: u64, // XOR of per-connection hashes of the sampled fetch responses
    ok_w: u64, // measured requests completed inside the measured window (count mode: equals ok)
    records_w: u64,
    bytes_w: u64,
    offered: u64, // timed mode: measured requests issued or scheduled
    warm_sent: u64, // timed mode: warm-up requests sent
}

impl Out {
    fn merge(&mut self, o: Out) {
        self.lat.extend_from_slice(&o.lat);
        self.ok += o.ok;
        self.errors += o.errors;
        self.records += o.records;
        self.bytes += o.bytes;
        self.checked += o.checked;
        self.mismatches += o.mismatches;
        self.fnv ^= o.fnv;
        self.ok_w += o.ok_w;
        self.records_w += o.records_w;
        self.bytes_w += o.bytes_w;
        self.offered += o.offered;
        self.warm_sent += o.warm_sent;
    }
}

// Timed mode schedule, fixed before the threads start. Times are relative to `anchor`.
// Open loop: request k (k = 0, 1, ...) is intended at anchor + k / rate and goes to connection
// k mod conns; k runs over [0, slots). Closed loop: no schedule, requests go out as the pipeline allows.
#[derive(Clone, Copy)]
struct Timing {
    anchor: Instant,
    t_meas: Instant, // start of the measured window (anchor + warm-up)
    t_end: Instant,  // end of the measured window
    rate: Option<f64>,
    slots: u64,
    conns: u64,
}

impl Timing {
    fn slot_at(&self, k: u64) -> Instant {
        let r = self.rate.unwrap_or(1.0);
        self.anchor + Duration::from_secs_f64(k as f64 / r)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Warm,
    Measure,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Produce,
    Fetch,
}

struct Pending {
    corr: i32,
    t: Instant,
    kind: Kind,
    measured: bool,
}

// One non-blocking connection with its own pipeline, buffers and counters.
struct Conn {
    cid: usize,
    token: u64,
    stream: Option<TcpStream>,
    template: Vec<u8>, // produce frame for this connection; the correlation id is at bytes 8..12
    ring: Vec<Vec<u8>>, // --partitions / --keys: produce frames sent in turn instead of `template` (empty by default); one frame without --keys
    ring_next: usize,
    ring_sent: usize, // produce sends so far; without --keys the partition of send k is wire_parts::partition_for
    patch_n: usize,   // --partitions without --keys: patch the partition index of the one frame per send (0 = off)
    batch_len: usize,
    rng: u64,
    corr: i32,
    phase: Phase,
    warm_n: u64,
    meas_n: u64,
    warm_issued: u64,
    meas_issued: u64,
    inflight: VecDeque<Pending>,
    wbuf: Vec<u8>,
    wpos: usize,
    rbuf: Vec<u8>,
    rpos: usize,
    want_out: bool,
    dead: bool,
    fetch_resp_seq: u64,
    out: Out,
    tm: Option<Timing>, // timed mode only, set once the schedule anchor is known
    backlog: VecDeque<(Instant, bool)>, // open loop: due requests not yet sent (intended time, measured)
    next_k: u64,        // open loop: next global schedule slot of this connection
}

impl Conn {
    fn new(cid: usize, token: u64, cfg: &Cfg, stream: Option<TcpStream>) -> Conn {
        let mut template = Vec::new();
        let mut ring = Vec::new();
        let mut batch_len = 0;
        if cfg.workload != Workload::Fetch && cfg.spread() {
            ring = wire_parts::ring_frames(cid, cfg.partitions, cfg.keys, cfg.seed, cfg.records, cfg.size);
            batch_len = ring.iter().map(|f| f.len()).sum::<usize>() / ring.len();
        } else if cfg.workload != Workload::Fetch {
            let vals: Vec<Vec<u8>> = (0..cfg.records).map(|i| value((cid * cfg.records + i) as u64, cfg.size)).collect();
            let batch = make_batch(&vals);
            batch_len = batch.len();
            append_frame(&mut template, 0, 3, 0, &produce_body(&batch));
        }
        let mut out = Out::default();
        let dead = stream.is_none();
        if dead {
            out.errors += 1;
        }
        Conn {
            cid,
            token,
            stream,
            template,
            ring,
            ring_next: 0,
            ring_sent: 0,
            patch_n: if cfg.spread() && cfg.keys == 0 && cfg.workload != Workload::Fetch { cfg.partitions } else { 0 },
            batch_len,
            rng: (cfg.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((cid as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03))) | 1,
            corr: 0,
            phase: Phase::Warm,
            warm_n: Cfg::share(cfg.warmup, cfg.conns, cid),
            meas_n: Cfg::share(cfg.requests, cfg.conns, cid),
            warm_issued: 0,
            meas_issued: 0,
            inflight: VecDeque::new(),
            wbuf: Vec::new(),
            wpos: 0,
            rbuf: Vec::new(),
            rpos: 0,
            want_out: false,
            dead,
            fetch_resp_seq: 0,
            out,
            tm: None,
            backlog: VecDeque::new(),
            next_k: cid as u64,
        }
    }

    fn warm_drained(&self) -> bool {
        self.dead || (self.warm_issued == self.warm_n && self.inflight.is_empty())
    }

    fn finished(&self) -> bool {
        self.dead || (self.meas_issued == self.meas_n && self.inflight.is_empty())
    }

    fn fill(&mut self, cfg: &Cfg) {
        while !self.dead && self.inflight.len() < cfg.pipeline {
            let more = match self.phase {
                Phase::Warm => self.warm_issued < self.warm_n,
                Phase::Measure => self.meas_issued < self.meas_n,
            };
            if !more {
                break;
            }
            self.send_one(cfg);
        }
    }

    // Count mode (closed loop): one request in the current phase.
    fn send_one(&mut self, cfg: &Cfg) {
        let measured = self.phase == Phase::Measure;
        self.send_at(cfg, Instant::now(), measured);
        if measured {
            self.meas_issued += 1;
        } else {
            self.warm_issued += 1;
        }
    }

    // Timed mode: fills the pipeline from the backlog (open loop) or from the clock (closed loop).
    fn fill_timed(&mut self, cfg: &Cfg, now: Instant, tm: &Timing) {
        if tm.rate.is_some() {
            self.enqueue_due(tm, now);
        }
        while !self.dead && self.inflight.len() < cfg.pipeline {
            if tm.rate.is_some() {
                match self.backlog.pop_front() {
                    Some((t, measured)) => self.send_at(cfg, t, measured),
                    None => break,
                }
            } else {
                if now >= tm.t_end {
                    break;
                }
                let measured = now >= tm.t_meas;
                if measured {
                    self.out.offered += 1;
                }
                self.send_at(cfg, now, measured);
            }
        }
    }

    // Moves every schedule slot of this connection that is due at `upto` into the backlog.
    fn enqueue_due(&mut self, tm: &Timing, upto: Instant) {
        while self.next_k < tm.slots {
            let t = tm.slot_at(self.next_k);
            if t > upto {
                break;
            }
            let measured = t >= tm.t_meas;
            if measured {
                self.out.offered += 1;
            }
            self.backlog.push_back((t, measured));
            self.next_k += tm.conns;
        }
    }

    // Builds and queues one request whose latency clock starts at `t` (the intended send time).
    fn send_at(&mut self, cfg: &Cfg, t: Instant, measured: bool) {
        let kind = match cfg.workload {
            Workload::Produce => Kind::Produce,
            Workload::Fetch => Kind::Fetch,
            Workload::Mixed => {
                if xorshift(&mut self.rng) & 1 == 0 {
                    Kind::Produce
                } else {
                    Kind::Fetch
                }
            }
        };
        self.corr = self.corr.wrapping_add(1);
        match kind {
            Kind::Produce => {
                let start = self.wbuf.len();
                if self.ring.is_empty() {
                    self.wbuf.extend_from_slice(&self.template);
                } else {
                    self.wbuf.extend_from_slice(&self.ring[self.ring_next]);
                    self.ring_next = (self.ring_next + 1) % self.ring.len();
                    if self.patch_n > 0 {
                        let p = wire_parts::partition_for(self.cid, self.ring_sent, self.patch_n);
                        wire_parts::patch_partition(&mut self.wbuf[start..], p);
                    }
                    self.ring_sent += 1;
                }
                self.wbuf[start + 8..start + 12].copy_from_slice(&self.corr.to_be_bytes());
            }
            Kind::Fetch => {
                let off = xorshift(&mut self.rng) % cfg.prepop;
                append_frame(&mut self.wbuf, 1, 4, self.corr, &fetch_body(off as i64, cfg.fetch_max_bytes));
            }
        }
        if !measured {
            self.out.warm_sent += 1;
        }
        self.inflight.push_back(Pending { corr: self.corr, t, kind, measured });
    }

    // Writes as much of wbuf as the socket takes; returns true when bytes are still pending.
    fn try_flush(&mut self) -> R<bool> {
        let s = match self.stream.as_mut() {
            Some(s) => s,
            None => return Ok(false),
        };
        while self.wpos < self.wbuf.len() {
            match s.write(&self.wbuf[self.wpos..]) {
                Ok(0) => return Err("write returned 0".into()),
                Ok(n) => self.wpos += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(true),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("write: {e}")),
            }
        }
        self.wbuf.clear();
        self.wpos = 0;
        Ok(false)
    }

    fn set_interest(&mut self, ep: c_int, want: bool) -> R<()> {
        if want == self.want_out {
            return Ok(());
        }
        let fd = self.stream.as_ref().map(|s| s.as_raw_fd()).ok_or("no socket")?;
        let mut ev = EpollEvent { events: EPOLLIN | if want { EPOLLOUT } else { 0 }, data: self.token };
        if unsafe { epoll_ctl(ep, EPOLL_CTL_MOD, fd, &mut ev) } < 0 {
            return Err(format!("epoll_ctl mod: {}", std::io::Error::last_os_error()));
        }
        self.want_out = want;
        Ok(())
    }

    // Marks the connection dead, takes it out of epoll and closes it. Requests still in flight
    // are not completed (they show up as unfinished).
    fn fail(&mut self, ep: c_int, why: &str) {
        if self.dead {
            return;
        }
        eprintln!("conn {}: {why}", self.cid);
        self.out.errors += 1;
        self.dead = true;
        self.inflight.clear();
        if let Some(s) = self.stream.take() {
            let fd = s.as_raw_fd();
            let mut ev = EpollEvent { events: 0, data: 0 };
            unsafe { epoll_ctl(ep, EPOLL_CTL_DEL, fd, &mut ev) };
            drop(s);
        }
    }

    fn handle(&mut self, corr: i32, body: &[u8], cfg: &Cfg) -> R<()> {
        let p = self.inflight.pop_front().ok_or("response without a request")?;
        if p.corr != corr {
            return Err(format!("correlation id mismatch: got {corr}, expected {}", p.corr));
        }
        let now = Instant::now();
        let lat = now.duration_since(p.t).as_micros() as u64;
        let in_window = self.tm.is_none_or(|tm| now <= tm.t_end);
        match p.kind {
            Kind::Produce => {
                if cfg.spread() {
                    // Every partition of the reply must be accepted, not only the last one.
                    for (idx, code, _base) in wire_parts::parse_produce_parts(body)? {
                        if code != 0 {
                            return Err(format!("produce error code {code} on partition {idx}"));
                        }
                    }
                } else {
                    let (code, _base) = parse_produce(body)?;
                    if code != 0 {
                        return Err(format!("produce error code {code}"));
                    }
                }
                if p.measured {
                    let (records, bytes) = (cfg.records as u64, self.batch_len as u64);
                    self.done(lat, records, bytes, in_window);
                }
            }
            Kind::Fetch => {
                let (code, _hw, recs) = parse_fetch(body)?;
                if code != 0 {
                    return Err(format!("fetch error code {code}"));
                }
                let sample = self.fetch_resp_seq.is_multiple_of(cfg.sample_every);
                self.fetch_resp_seq += 1;
                let nrec = if sample {
                    let mut got = Vec::new();
                    parse_batches(recs, &mut got)?;
                    let mut h = 0u64;
                    for (off, v) in &got {
                        if (*off as u64) < cfg.prepop && *v != value(*off as u64, cfg.size) {
                            self.out.mismatches += 1;
                        }
                        fnv(&mut h, &off.to_le_bytes());
                        fnv(&mut h, v);
                    }
                    self.out.fnv ^= h;
                    self.out.checked += 1;
                    got.len() as u64
                } else {
                    count_records(recs)?
                };
                if p.measured {
                    self.done(lat, nrec, recs.len() as u64, in_window);
                }
            }
        }
        Ok(())
    }

    fn done(&mut self, lat: u64, records: u64, bytes: u64, in_window: bool) {
        self.out.ok += 1;
        self.out.lat.push(lat);
        self.out.records += records;
        self.out.bytes += bytes;
        if in_window {
            self.out.ok_w += 1;
            self.out.records_w += records;
            self.out.bytes_w += bytes;
        }
    }

    // Reads everything available, then handles each complete response frame.
    fn on_readable(&mut self, cfg: &Cfg) -> R<()> {
        let mut tmp = vec![0u8; 1 << 16];
        loop {
            let r = match self.stream.as_mut() {
                Some(s) => s.read(&mut tmp),
                None => return Ok(()),
            };
            match r {
                Ok(0) => return Err("closed by broker".into()),
                Ok(n) => self.rbuf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("read: {e}")),
            }
        }
        let buf = std::mem::take(&mut self.rbuf);
        let mut result = Ok(());
        loop {
            let avail = buf.len() - self.rpos;
            if avail < 4 {
                break;
            }
            let size = i32::from_be_bytes(buf[self.rpos..self.rpos + 4].try_into().unwrap());
            if size < 4 || size as usize > MAX_RESP {
                result = Err(format!("bad response size {size}"));
                break;
            }
            let size = size as usize;
            if avail < 4 + size {
                break;
            }
            let frame = &buf[self.rpos + 4..self.rpos + 4 + size];
            let corr = i32::from_be_bytes(frame[0..4].try_into().unwrap());
            if let Err(e) = self.handle(corr, &frame[4..], cfg) {
                result = Err(e);
                break;
            }
            self.rpos += 4 + size;
        }
        let mut buf = buf;
        if self.rpos == buf.len() {
            buf.clear();
            self.rpos = 0;
        } else if self.rpos > 0 {
            buf.drain(..self.rpos);
            self.rpos = 0;
        }
        self.rbuf = buf;
        result
    }

    // Fills the pipeline, flushes, and keeps the epoll interest in step with the write buffer.
    // Timed mode: finished when nothing is pending (open loop: the whole schedule was sent and answered).
    fn timed_finished(&self, now: Instant, tm: &Timing) -> bool {
        if self.dead {
            return true;
        }
        if !self.inflight.is_empty() {
            return false;
        }
        if tm.rate.is_some() {
            self.backlog.is_empty() && self.next_k >= tm.slots
        } else {
            now >= tm.t_end
        }
    }

    fn pump(&mut self, ep: c_int, cfg: &Cfg, now: Instant) {
        if self.dead {
            return;
        }
        match self.tm {
            Some(tm) => self.fill_timed(cfg, now, &tm),
            None => self.fill(cfg),
        }
        let res = self.try_flush().and_then(|want| self.set_interest(ep, want));
        if let Err(e) = res {
            self.fail(ep, &e);
        }
    }
}

// Opens this thread's connections and registers them in one epoll set.
fn setup_thread(cfg: &Cfg, cids: Range<usize>) -> (c_int, Vec<Conn>) {
    let ep = unsafe { epoll_create1(EPOLL_CLOEXEC) };
    let mut conns: Vec<Conn> = Vec::with_capacity(cids.len());
    for (tok, cid) in cids.clone().enumerate() {
        let stream = match TcpStream::connect((host(), port_of())) {
            Ok(s) => match s.set_nodelay(true).and_then(|_| s.set_nonblocking(true)) {
                Ok(()) => Some(s),
                Err(e) => {
                    eprintln!("conn {cid}: {e}");
                    None
                }
            },
            Err(e) => {
                eprintln!("conn {cid}: connect: {e}");
                None
            }
        };
        conns.push(Conn::new(cid, tok as u64, cfg, stream));
    }
    if ep < 0 {
        eprintln!("epoll_create1 failed: {}", std::io::Error::last_os_error());
        for c in conns.iter_mut() {
            c.fail(-1, "no epoll");
        }
    } else {
        for c in conns.iter_mut() {
            if let Some(s) = c.stream.as_ref() {
                let mut ev = EpollEvent { events: EPOLLIN, data: c.token };
                if unsafe { epoll_ctl(ep, EPOLL_CTL_ADD, s.as_raw_fd(), &mut ev) } < 0 {
                    let e = std::io::Error::last_os_error();
                    c.fail(ep, &format!("epoll_ctl add: {e}"));
                }
            }
        }
    }
    (ep, conns)
}

// Handles the events of one epoll_wait. Each connection is then pumped (fill, flush, interest).
fn dispatch(ep: c_int, conns: &mut [Conn], evs: &[EpollEvent], cfg: &Cfg) {
    for ev in evs {
        let (events, tok) = (ev.events, ev.data as usize);
        let c = &mut conns[tok];
        if c.dead {
            continue;
        }
        if events & (EPOLLERR | EPOLLHUP) != 0 && events & EPOLLIN == 0 {
            c.fail(ep, "socket error or hangup");
            continue;
        }
        if events & EPOLLIN != 0 {
            if let Err(e) = c.on_readable(cfg) {
                c.fail(ep, &e);
                continue;
            }
        }
        if events & EPOLLOUT != 0 && !c.dead {
            if let Err(e) = c.try_flush().and_then(|w| c.set_interest(ep, w)) {
                c.fail(ep, &e);
                continue;
            }
        }
        c.pump(ep, cfg, Instant::now());
    }
}

// Keeps the connections open until the main thread has sampled the broker's CPU. A broker task that
// exits before the sample (a thread per connection, for example) would drop its CPU from the schedstat sum.
fn hand_back(ep: c_int, conns: Vec<Conn>, fin: &Barrier, rel: &Barrier) -> Out {
    fin.wait();
    rel.wait();
    collect(ep, conns)
}

fn collect(ep: c_int, conns: Vec<Conn>) -> Out {
    let mut total = Out::default();
    for c in conns {
        let mut c = c;
        if let Some(s) = c.stream.take() {
            drop(s);
        }
        total.merge(std::mem::take(&mut c.out));
    }
    if ep >= 0 {
        unsafe { close(ep) };
    }
    total
}

// Count mode worker: one epoll loop, closed loop per connection. The barrier releases the measured
// window once every connection of every thread has drained its warm-up.
fn run_thread(cfg: &Cfg, cids: Range<usize>, barrier: &Barrier, fin: &Barrier, rel: &Barrier) -> Out {
    let (ep, mut conns) = setup_thread(cfg, cids);
    let mut evs = vec![EpollEvent { events: 0, data: 0 }; 256];
    let mut passed = false;
    let mut idle_ms = 0u64;
    loop {
        for c in conns.iter_mut() {
            c.pump(ep, cfg, Instant::now());
        }
        if !passed && conns.iter().all(|c| c.warm_drained()) {
            barrier.wait();
            passed = true;
            for c in conns.iter_mut() {
                c.phase = Phase::Measure;
            }
            continue;
        }
        if passed && conns.iter().all(|c| c.finished()) {
            break;
        }
        let n = unsafe { epoll_wait(ep, evs.as_mut_ptr(), evs.len() as c_int, POLL_MS) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            for c in conns.iter_mut() {
                c.fail(ep, "epoll_wait failed");
            }
            continue;
        }
        if n == 0 {
            idle_ms += POLL_MS as u64;
            if idle_ms >= STALL_LIMIT_MS {
                for c in conns.iter_mut() {
                    c.fail(ep, "stalled: no response for 20 s");
                }
            }
            continue;
        }
        idle_ms = 0;
        dispatch(ep, &mut conns, &evs[..n as usize], cfg);
    }
    hand_back(ep, conns, fin, rel)
}

// Earliest instant at which this thread has something to do without an incoming response:
// the next schedule slot of a connection (open loop) or the end of the window (closed loop).
fn next_wake(conns: &[Conn], tm: &Timing, now: Instant, hard_end: Instant) -> Instant {
    let mut next = hard_end;
    for c in conns.iter().filter(|c| !c.dead) {
        if tm.rate.is_some() {
            if c.next_k < tm.slots {
                next = next.min(tm.slot_at(c.next_k));
            }
        } else if now < tm.t_end {
            next = next.min(tm.t_end);
        }
    }
    next
}

// Timed mode worker. Barrier 1: this thread's connections are up. Barrier 2: the schedule
// (TIMING) is published. Then the loop runs until the window has ended and the pending requests
// have completed, or until DRAIN after the window end.
fn run_thread_timed(cfg: &Cfg, cids: Range<usize>, ready: &Barrier, go: &Barrier, fin: &Barrier, rel: &Barrier) -> Out {
    let (ep, mut conns) = setup_thread(cfg, cids);
    ready.wait();
    go.wait();
    let tm = *TIMING.get().expect("timing is published before the second barrier");
    for c in conns.iter_mut() {
        c.tm = Some(tm);
    }
    let hard_end = tm.t_end + DRAIN;
    let mut evs = vec![EpollEvent { events: 0, data: 0 }; 256];
    let mut last_progress = Instant::now();
    loop {
        let now = Instant::now();
        for c in conns.iter_mut() {
            c.pump(ep, cfg, now);
        }
        if now >= hard_end || conns.iter().all(|c| c.timed_finished(now, &tm)) {
            break;
        }
        let wait = next_wake(&conns, &tm, now, hard_end).saturating_duration_since(now);
        let wait_ms = (wait.as_micros() as u64).div_ceil(1000).min(POLL_MS as u64) as c_int;
        let n = unsafe { epoll_wait(ep, evs.as_mut_ptr(), evs.len() as c_int, wait_ms) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            for c in conns.iter_mut() {
                c.fail(ep, "epoll_wait failed");
            }
            continue;
        }
        if n == 0 {
            let idle = Instant::now().duration_since(last_progress);
            if idle.as_millis() as u64 >= STALL_LIMIT_MS && conns.iter().any(|c| !c.inflight.is_empty()) {
                for c in conns.iter_mut() {
                    c.fail(ep, "stalled: no response for 20 s");
                }
            }
            continue;
        }
        last_progress = Instant::now();
        dispatch(ep, &mut conns, &evs[..n as usize], cfg);
    }
    // Slots that never came due (dead connections) still count as offered, and as unfinished.
    for c in conns.iter_mut() {
        c.enqueue_due(&tm, tm.t_end);
    }
    hand_back(ep, conns, fin, rel)
}

static PORT: OnceLock<u16> = OnceLock::new();

fn port_of() -> u16 {
    *PORT.get().expect("port set in main")
}

// --verify N: one connection produces N requests of `records` records, fetches the whole partition
// back, and compares every offset and value and the checksum (as in bench/loadgen).
fn verify(port: u16, n: usize, records: usize, size: usize) -> i32 {
    let mut errors = 0u64;
    let mut c = match BConn::open(port) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("verify: {e}");
            return 1;
        }
    };
    for k in 0..n {
        let vals: Vec<Vec<u8>> = (0..records).map(|i| value((k * records + i) as u64, size)).collect();
        match produce_blocking(&mut c, &make_batch(&vals)) {
            Ok((0, base)) if base == (k * records) as i64 => {}
            other => {
                eprintln!("verify: produce request {k} gave {other:?}");
                errors += 1;
                break;
            }
        }
    }
    let mut got: Vec<(i64, Vec<u8>)> = Vec::new();
    let mut fetch_err = String::new();
    if errors == 0 {
        let mut off = 0i64;
        loop {
            let resp = match c.call(1, 4, &fetch_body(off, 1 << 20)) {
                Ok(r) => r,
                Err(e) => {
                    fetch_err = e;
                    break;
                }
            };
            let (err, hw, data) = match parse_fetch(&resp) {
                Ok(x) => x,
                Err(e) => {
                    fetch_err = e;
                    break;
                }
            };
            if err != 0 {
                fetch_err = format!("fetch error code {err} at offset {off}");
                break;
            }
            if data.is_empty() {
                break;
            }
            let before = got.len();
            if let Err(e) = parse_batches(data, &mut got) {
                fetch_err = e;
                break;
            }
            if got.len() == before {
                break;
            }
            off = got.last().unwrap().0 + 1;
            if off >= hw {
                break;
            }
        }
    }
    let expected_n = n * records;
    let mut h_exp = FNV_BASIS;
    for g in 0..expected_n {
        fnv(&mut h_exp, &value(g as u64, size));
    }
    let mut h_got = FNV_BASIS;
    let mut mismatches = 0u64;
    for (idx, (off, v)) in got.iter().enumerate() {
        if *off != idx as i64 || *v != value(idx as u64, size) {
            mismatches += 1;
        }
        fnv(&mut h_got, v);
    }
    let ok = errors == 0 && fetch_err.is_empty() && got.len() == expected_n && mismatches == 0 && h_got == h_exp;
    println!(
        "{{\"mode\":\"verify\",\"tool\":\"loadgen2\",\"requests\":{n},\"records\":{records},\"size\":{size},\"produce_errors\":{errors},\"fetch_error\":\"{}\",\"records_expected\":{expected_n},\"records_fetched\":{},\"mismatches\":{mismatches},\"checksum_fetched\":\"{h_got:016x}\",\"checksum_expected\":\"{h_exp:016x}\"}}",
        fetch_err.replace('"', "'"),
        got.len()
    );
    if ok { 0 } else { 1 }
}

// Timed mode: the schedule, published by main after the connections are up.
static TIMING: OnceLock<Timing> = OnceLock::new();

// CPU ns of a process (--cpu-pid): the sum over its tasks of /proc/<pid>/task/<tid>/schedstat (first
// field, ns on cpu), or utime+stime ticks of /proc/<pid>/stat when no task can be read.
fn pid_cpu_ns(pid: u32, tck: f64) -> Option<(u64, &'static str)> {
    if let Ok(rd) = fs::read_dir(format!("/proc/{pid}/task")) {
        let mut sum = 0u64;
        let mut any = false;
        for e in rd.flatten() {
            if let Ok(s) = fs::read_to_string(e.path().join("schedstat")) {
                if let Some(v) = s.split_whitespace().next().and_then(|x| x.parse::<u64>().ok()) {
                    sum += v;
                    any = true;
                }
            }
        }
        if any {
            return Some((sum, "schedstat-tasks"));
        }
    }
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = s.get(s.rfind(')')? + 2..)?.to_string();
    let f: Vec<&str> = after.split_whitespace().collect();
    let ut: f64 = f.get(11)?.parse().ok()?;
    let st: f64 = f.get(12)?.parse().ok()?;
    Some((((ut + st) * 1e9 / tck) as u64, "ticks"))
}

fn sleep_until(t: Instant) {
    let now = Instant::now();
    if t > now {
        thread::sleep(t - now);
    }
}

fn pct(lat: &[u64], p: f64) -> u64 {
    if lat.is_empty() {
        return 0;
    }
    let idx = ((p * lat.len() as f64).ceil() as usize).max(1) - 1;
    lat[idx.min(lat.len() - 1)]
}

const USAGE: &str = "usage: loadgen2 --port P [--host 127.0.0.1] [--threads 1] [--conns 1] [--pipeline 1] \
[--requests 20000] [--warmup 1000] [--duration S [--warmup-seconds W] [--rate R]] [--cpu-pid PID] \
[--records 100] [--size 100] [--mode produce|fetch|mixed] [--fetch-batches 100] [--fetch-max-bytes 1048576] \
[--sample-every 10] [--seed 1] [--verify N] [--partitions 1] [--keys 0]";

fn usage() -> ! {
    eprintln!("{USAGE}");
    exit(64)
}

fn main() {
    if CRC_T.len() != 256 || crc32c(b"123456789") != 0xE3069283 {
        eprintln!("crc32c self-test failed");
        exit(2);
    }
    let args: Vec<String> = env::args().collect();
    let (mut port, mut conns, mut requests, mut warmup) = (0u16, 1usize, 20000usize, 1000usize);
    let (mut requests_set, mut warmup_set) = (false, false);
    let (mut records, mut size, mut verify_n) = (100usize, 100usize, 0usize);
    let (mut threads, mut pipeline) = (1usize, 1usize);
    let (mut workload, mut fetch_batches, mut fetch_max_bytes) = (Workload::Produce, 100usize, 1i32 << 20);
    let (mut sample_every, mut seed) = (10u64, 1u64);
    let (mut partitions, mut keys) = (1usize, 0usize);
    let mut host_arg: Option<String> = None;
    let (mut rate, mut duration, mut warm_s): (Option<f64>, Option<f64>, Option<f64>) = (None, None, None);
    let mut cpu_pid: Option<u32> = None;
    let mut i = 1;
    while i < args.len() {
        let v = match args.get(i + 1) {
            Some(v) => v.clone(),
            None => usage(),
        };
        let num = || -> usize { v.parse().unwrap_or_else(|_| usage()) };
        let fnum = || -> f64 { v.parse().ok().filter(|x: &f64| x.is_finite()).unwrap_or_else(|| usage()) };
        match args[i].as_str() {
            "--host" => host_arg = Some(v.clone()),
            "--port" => port = v.parse().unwrap_or_else(|_| usage()),
            "--conns" => conns = num(),
            "--requests" => {
                requests = num();
                requests_set = true;
            }
            "--warmup" => {
                warmup = num();
                warmup_set = true;
            }
            "--records" => records = num(),
            "--size" => size = num(),
            "--verify" => verify_n = num(),
            "--threads" => threads = num(),
            "--pipeline" => pipeline = num(),
            "--fetch-batches" => fetch_batches = num(),
            "--fetch-max-bytes" => fetch_max_bytes = v.parse().unwrap_or_else(|_| usage()),
            "--sample-every" => sample_every = v.parse().unwrap_or_else(|_| usage()),
            "--seed" => seed = v.parse().unwrap_or_else(|_| usage()),
            "--partitions" => partitions = num(),
            "--keys" => keys = num(),
            "--rate" => rate = Some(fnum()).filter(|x| *x > 0.0),
            "--duration" => duration = Some(fnum()).filter(|x| *x > 0.0),
            "--warmup-seconds" => warm_s = Some(fnum()).filter(|x| *x >= 0.0),
            "--cpu-pid" => cpu_pid = Some(v.parse().unwrap_or_else(|_| usage())),
            "--mode" => {
                workload = match v.as_str() {
                    "produce" => Workload::Produce,
                    "fetch" => Workload::Fetch,
                    "mixed" => Workload::Mixed,
                    _ => usage(),
                }
            }
            _ => usage(),
        }
        i += 2;
    }
    if let Some(h) = host_arg {
        let _ = HOST.set(h);
    }
    if port == 0 || conns == 0 || threads == 0 || pipeline == 0 || records == 0 || size == 0 || sample_every == 0 {
        usage();
    }
    if partitions == 0 || partitions > 65535 {
        usage();
    }
    if (partitions > 1 || keys > 0) && verify_n == 0 && workload != Workload::Produce {
        eprintln!("--partitions and --keys apply to --mode produce and to --verify only");
        exit(64);
    }
    if rate.is_some() && duration.is_none() {
        eprintln!("--rate needs --duration (open loop is time based)");
        exit(64);
    }
    if duration.is_none() && warm_s.is_some() {
        eprintln!("--warmup-seconds needs --duration");
        exit(64);
    }
    if duration.is_some() && (requests_set || warmup_set) {
        eprintln!("--duration replaces --requests and --warmup; use one or the other");
        exit(64);
    }
    let _ = PORT.set(port);
    if verify_n > 0 {
        if partitions > 1 || keys > 0 {
            let prm = verify_parts::Params { requests: verify_n, records, size, partitions, keys, seed };
            exit(verify_parts::run(port, &prm));
        }
        exit(verify(port, verify_n, records, size));
    }
    let timed = duration.is_some();
    if !timed && requests == 0 {
        eprintln!("--requests must be > 0");
        exit(64);
    }
    let prepop = if workload == Workload::Produce {
        0
    } else {
        if fetch_batches == 0 {
            eprintln!("--mode {} needs --fetch-batches > 0", workload.name());
            exit(64);
        }
        match prepopulate(port, fetch_batches, records, size) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("prepopulate: {e}");
                exit(1);
            }
        }
    };
    let cfg = Cfg {
        workload,
        conns,
        warmup: warmup as u64,
        requests: requests as u64,
        pipeline,
        records,
        size,
        prepop,
        fetch_max_bytes,
        sample_every,
        seed,
        partitions,
        keys,
    };
    let t_used = threads.min(conns);
    let (base, extra) = (conns / t_used, conns % t_used);
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for t in 0..t_used {
        let len = base + usize::from(t < extra);
        ranges.push(start..start + len);
        start += len;
    }
    let tck = clk_tck();
    // (outs, window start, window end, process cpu at start and end, broker cpu at start and end)
    type Sample = Option<(u64, &'static str)>;
    let (outs, t0, t1, cpu0, cpu1, b0, b1): (Vec<Out>, Instant, Instant, f64, f64, Sample, Sample) = if timed {
        let (dur, warm) = (duration.unwrap_or(0.0), warm_s.unwrap_or(0.0));
        let slots = rate.map_or(0, |r| ((warm + dur) * r).floor() as u64);
        let (ready, go) = (Barrier::new(t_used + 1), Barrier::new(t_used + 1));
        let (fin, rel) = (Barrier::new(t_used + 1), Barrier::new(t_used + 1));
        thread::scope(|s| {
            let (cfg_ref, ready_ref, go_ref, fin_ref, rel_ref) = (&cfg, &ready, &go, &fin, &rel);
            let handles: Vec<_> = ranges
                .into_iter()
                .map(|r| s.spawn(move || run_thread_timed(cfg_ref, r, ready_ref, go_ref, fin_ref, rel_ref)))
                .collect();
            ready.wait();
            let anchor = Instant::now() + LEAD;
            let t_meas = anchor + Duration::from_secs_f64(warm);
            let t_end = t_meas + Duration::from_secs_f64(dur);
            let _ = TIMING.set(Timing {
                anchor,
                t_meas,
                t_end,
                rate,
                slots,
                conns: conns as u64,
            });
            go.wait();
            sleep_until(t_meas);
            let (t0, cpu0) = (Instant::now(), proc_cpu_s(tck));
            let b0 = cpu_pid.and_then(|p| pid_cpu_ns(p, tck));
            sleep_until(t_end);
            let (t1, cpu1) = (Instant::now(), proc_cpu_s(tck));
            let b1 = cpu_pid.and_then(|p| pid_cpu_ns(p, tck));
            fin.wait();
            rel.wait();
            let outs: Vec<Out> = handles.into_iter().map(|h| h.join().expect("worker panicked")).collect();
            (outs, t0, t1, cpu0, cpu1, b0, b1)
        })
    } else {
        let barrier = Barrier::new(t_used + 1);
        let (fin, rel) = (Barrier::new(t_used + 1), Barrier::new(t_used + 1));
        thread::scope(|s| {
            let (cfg_ref, barrier_ref, fin_ref, rel_ref) = (&cfg, &barrier, &fin, &rel);
            let handles: Vec<_> = ranges
                .into_iter()
                .map(|r| s.spawn(move || run_thread(cfg_ref, r, barrier_ref, fin_ref, rel_ref)))
                .collect();
            barrier.wait();
            let (t0, cpu0) = (Instant::now(), proc_cpu_s(tck));
            let b0 = cpu_pid.and_then(|p| pid_cpu_ns(p, tck));
            fin.wait();
            let (t1, cpu1) = (Instant::now(), proc_cpu_s(tck));
            let b1 = cpu_pid.and_then(|p| pid_cpu_ns(p, tck));
            rel.wait();
            let outs: Vec<Out> = handles.into_iter().map(|h| h.join().expect("worker panicked")).collect();
            (outs, t0, t1, cpu0, cpu1, b0, b1)
        })
    };
    let mut all = Out::default();
    for o in outs {
        all.merge(o);
    }
    let open = rate.is_some();
    let target_count: u64 = (0..conns).map(|cid| Cfg::share(cfg.requests, conns, cid)).sum();
    let warm_count: u64 = (0..conns).map(|cid| Cfg::share(cfg.warmup, conns, cid)).sum();
    let (target, warm_total) = if timed { (all.offered, all.warm_sent) } else { (target_count, warm_count) };
    let wall = t1.duration_since(t0).as_secs_f64();
    let cpu = (cpu1 - cpu0).max(0.0);
    let frac = if wall > 0.0 { cpu / (wall * t_used as f64) } else { 0.0 };
    let valid = frac < 0.70;
    if !valid {
        eprintln!("loadgen_cpu_fraction {frac:.3} is at or above 0.70: this run is not valid for a broker comparison");
    }
    let mut lat = all.lat;
    lat.sort_unstable();
    let rate_of = |n: u64| if wall > 0.0 { n as f64 / wall } else { 0.0 };
    let unfinished = target.saturating_sub(all.ok);
    // New fields only when a new flag is given, so the default line is unchanged.
    let spread_fields = if cfg.spread() {
        format!("\"partitions\":{partitions},\"keys\":{keys},")
    } else {
        String::new()
    };
    let checksum = if workload == Workload::Fetch {
        format!("\"{:016x}\"", all.fnv)
    } else {
        "null".to_string()
    };
    let mode = if open { "open" } else { "closed" };
    let offered_rps = match (rate, duration) {
        (Some(_), Some(d)) => format!("{:.1}", target as f64 / d),
        _ => "null".to_string(),
    };
    let duration_s = duration.map_or("null".to_string(), |d| format!("{d:.3}"));
    let warmup_seconds = if timed { format!("{:.3}", warm_s.unwrap_or(0.0)) } else { "null".to_string() };
    let (broker_cpu_ns, broker_cpu_method) = match (b0, b1) {
        (Some((x, mx)), Some((y, my))) if mx == my => (y.saturating_sub(x).to_string(), format!("\"{mx}\"")),
        _ => ("null".to_string(), "null".to_string()),
    };
    let achieved_rps = rate_of(all.ok_w);
    let (requests_per_s, records_per_s, mb_per_s) = (rate_of(all.ok_w), rate_of(all.records_w), rate_of(all.bytes_w) / 1e6);
    let (p50, p99, p999, pmax) = (pct(&lat, 0.50), pct(&lat, 0.99), pct(&lat, 0.999), lat.last().copied().unwrap_or(0));
    let (ok, errors, ok_window, records_window) = (all.ok, all.errors, all.ok_w, all.records_w);
    let (fetch_checked, fetch_mismatches) = (all.checked, all.mismatches);
    let host_s = host().replace('"', "'");
    let workload_s = workload.name();
    println!(
        "{{\"kind\":\"bench2\",\"mode\":\"{mode}\",\"tool\":\"loadgen2\",\"host\":\"{host_s}\",\"port\":{port},\"workload\":\"{workload_s}\",\"threads\":{t_used},\"threads_requested\":{threads},\"conns\":{conns},\"pipeline\":{pipeline},\"records\":{records},\"size\":{size},{spread_fields}\"warmup\":{warm_total},\"requests\":{target},\"offered_rps\":{offered_rps},\"achieved_rps\":{achieved_rps:.1},\"dropped\":{unfinished},\"latency_from_intended\":{open},\"duration_s\":{duration_s},\"warmup_seconds\":{warmup_seconds},\"prepopulated_records\":{prepop},\"ok\":{ok},\"errors\":{errors},\"ok_window\":{ok_window},\"unfinished\":{unfinished},\"wall_s\":{wall:.6},\"requests_per_s\":{requests_per_s:.1},\"records_per_s\":{records_per_s:.1},\"records_window\":{records_window},\"mb_per_s\":{mb_per_s:.3},\"p50_us\":{p50},\"p99_us\":{p99},\"p999_us\":{p999},\"max_us\":{pmax},\"loadgen_cpu_s\":{cpu:.3},\"loadgen_cpu_fraction\":{frac:.3},\"valid_by_cpu\":{valid},\"broker_cpu_ns\":{broker_cpu_ns},\"broker_cpu_method\":{broker_cpu_method},\"fetch_checked\":{fetch_checked},\"fetch_mismatches\":{fetch_mismatches},\"fetch_checksum\":{checksum},\"clk_tck\":{tck}}}"
    );
    let clean = errors == 0 && unfinished == 0 && fetch_mismatches == 0;
    exit(if clean { 0 } else { 1 });
}
