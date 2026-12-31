// Closed-loop Produce load generator for the Kafka-subset brokers (std only).
// Wire format: request header v1, Produce v3, Fetch v4, record batch magic 2 with CRC-32C,
// the same layout as kafka-subset/tests/client.py. See DECISIONS.md 31.2.
//
// Bench mode: --conns connections, each sends Produce requests back to back (one in flight per
// connection). --warmup and --requests are totals across connections; each connection does its
// share of the warm-up, then all wait at a barrier and the measured window starts.
// Verify mode (--verify N): one connection produces N requests of --records records, fetches the
// whole partition back and prints a checksum of the fetched values next to the expected one.
//
// Output: one JSON line on stdout. Exit status 0 only when there were no errors.
use std::env;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::exit;
use std::sync::{Barrier, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

type R<T> = Result<T, String>;

const TOPIC: &str = "events";
const BATCH_TS: i64 = 1_700_000_000_000;
const MAX_RESP: usize = 64 << 20;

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

// Deterministic 100-byte-style payload for global record index g.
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
    let n = values.len();
    let mut recs = Vec::new();
    for (i, v) in values.iter().enumerate() {
        let mut body = Vec::new();
        body.push(0u8); // attributes
        put_zz(&mut body, 0); // timestampDelta
        put_zz(&mut body, i as i64); // offsetDelta
        put_zz(&mut body, -1); // keyLength = null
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
            if klen >= 0 {
                q += klen as usize;
            }
            let vlen = get_zz(b, &mut q)?;
            if vlen < 0 || q + vlen as usize > b.len() {
                return Err("value outside batch".into());
            }
            out.push((base + od, b[q..q + vlen as usize].to_vec()));
            q = rstart + rlen;
        }
        p += total;
    }
    Ok(())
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

fn frame(api: i16, ver: i16, corr: i32, body: &[u8]) -> Vec<u8> {
    let cid = b"loadgen";
    let mut msg = Vec::with_capacity(body.len() + 32);
    msg.extend_from_slice(&api.to_be_bytes());
    msg.extend_from_slice(&ver.to_be_bytes());
    msg.extend_from_slice(&corr.to_be_bytes());
    msg.extend_from_slice(&(cid.len() as i16).to_be_bytes());
    msg.extend_from_slice(cid);
    msg.extend_from_slice(body);
    let mut out = Vec::with_capacity(msg.len() + 4);
    out.extend_from_slice(&(msg.len() as i32).to_be_bytes());
    out.extend_from_slice(&msg);
    out
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as i16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// Broker host (--host, default 127.0.0.1). Set once in main before any connection.
static HOST: OnceLock<String> = OnceLock::new();

struct Conn {
    s: TcpStream,
    corr: i32,
}

impl Conn {
    fn open(port: u16) -> R<Conn> {
        let host = HOST.get().map(|h| h.as_str()).unwrap_or("127.0.0.1");
        let s = TcpStream::connect((host, port)).map_err(|e| format!("connect: {e}"))?;
        s.set_nodelay(true).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(20))).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(Duration::from_secs(20))).map_err(|e| e.to_string())?;
        Ok(Conn { s, corr: 0 })
    }

    fn call(&mut self, api: i16, ver: i16, body: &[u8]) -> R<Vec<u8>> {
        self.corr += 1;
        let msg = frame(api, ver, self.corr, body);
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

// Produce v3 on partition 0 of TOPIC. Returns (error code, base offset).
fn produce(c: &mut Conn, batch: &[u8]) -> R<(i16, i64)> {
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
    let resp = c.call(0, 3, &body)?;
    let mut r = Rd { b: &resp, p: 0 };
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

// Fetch v4 on partition 0 of TOPIC. Returns (error code, high watermark, record bytes).
fn fetch(c: &mut Conn, offset: i64, max_bytes: i32) -> R<(i16, i64, Vec<u8>)> {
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
    let resp = c.call(1, 4, &body)?;
    let mut r = Rd { b: &resp, p: 0 };
    r.i32()?; // throttle time
    let mut res = (-1i16, -1i64, Vec::new());
    let nt = r.i32()?;
    for _ in 0..nt.max(0) {
        r.skip_str()?;
        let np = r.i32()?;
        for _ in 0..np.max(0) {
            let _idx = r.i32()?;
            let err = r.i16()?;
            let hw = r.i64()?;
            r.i64()?; // last stable offset
            let nab = r.i32()?;
            for _ in 0..nab.max(0) {
                r.i64()?;
                r.i64()?;
            }
            let recs = r.nbytes()?;
            res = (err, hw, recs.to_vec());
        }
    }
    Ok(res)
}

fn fnv(h: &mut u64, data: &[u8]) {
    for b in (data.len() as u32).to_le_bytes().iter().chain(data.iter()) {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn self_cpu_s() -> f64 {
    // utime and stime (fields 14 and 15), in clock ticks; USER_HZ is 100 on this platform.
    let parsed = std::fs::read_to_string("/proc/self/stat").ok().and_then(|s| {
        let after = s.get(s.rfind(')')? + 2..)?.to_string();
        let f: Vec<&str> = after.split_whitespace().collect();
        let ut: f64 = f.get(11)?.parse().ok()?;
        let st: f64 = f.get(12)?.parse().ok()?;
        Some((ut + st) / 100.0)
    });
    parsed.unwrap_or(-1.0)
}

fn verify(port: u16, n: usize, records: usize, size: usize) -> i32 {
    let mut errors = 0u64;
    let mut c = match Conn::open(port) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("verify: {e}");
            return 1;
        }
    };
    for k in 0..n {
        let vals: Vec<Vec<u8>> = (0..records).map(|i| value((k * records + i) as u64, size)).collect();
        let batch = make_batch(&vals);
        match produce(&mut c, &batch) {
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
            let (err, hw, data) = match fetch(&mut c, off, 1 << 20) {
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
            if let Err(e) = parse_batches(&data, &mut got) {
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
    let mut h_exp = 0xcbf2_9ce4_8422_2325u64;
    for g in 0..expected_n {
        fnv(&mut h_exp, &value(g as u64, size));
    }
    let mut h_got = 0xcbf2_9ce4_8422_2325u64;
    let mut mismatches = 0u64;
    for (idx, (off, v)) in got.iter().enumerate() {
        if *off != idx as i64 || *v != value(idx as u64, size) {
            mismatches += 1;
        }
        fnv(&mut h_got, v);
    }
    let ok = errors == 0 && fetch_err.is_empty() && got.len() == expected_n && mismatches == 0 && h_got == h_exp;
    println!(
        "{{\"mode\":\"verify\",\"requests\":{n},\"produce_errors\":{errors},\"fetch_error\":\"{}\",\"records_expected\":{expected_n},\"records_fetched\":{},\"mismatches\":{mismatches},\"checksum_fetched\":\"{h_got:016x}\",\"checksum_expected\":\"{h_exp:016x}\"}}",
        fetch_err.replace('"', "'"),
        got.len()
    );
    if ok { 0 } else { 1 }
}

fn one(c: &mut Option<Conn>, batch: &[u8], errs: &mut u64) -> Option<Duration> {
    let conn = c.as_mut()?;
    let t = Instant::now();
    match produce(conn, batch) {
        Ok((0, _)) => Some(t.elapsed()),
        Ok((code, _)) => {
            eprintln!("produce error code {code}");
            *errs += 1;
            *c = None;
            None
        }
        Err(e) => {
            eprintln!("produce: {e}");
            *errs += 1;
            *c = None;
            None
        }
    }
}

// Returns (latencies in microseconds, errors, time the worker finished its measured loop).
fn worker(port: u16, id: usize, warm: usize, meas: usize, records: usize, size: usize, barrier: &Barrier) -> (Vec<u64>, u64, Instant) {
    let vals: Vec<Vec<u8>> = (0..records).map(|i| value((id * records + i) as u64, size)).collect();
    let batch = make_batch(&vals);
    let mut errs = 0u64;
    let mut c = match Conn::open(port) {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("conn {id}: {e}");
            errs += 1;
            None
        }
    };
    for _ in 0..warm {
        if one(&mut c, &batch, &mut errs).is_none() {
            break;
        }
    }
    barrier.wait();
    let mut lat = Vec::with_capacity(meas);
    for _ in 0..meas {
        match one(&mut c, &batch, &mut errs) {
            Some(d) => lat.push(d.as_micros() as u64),
            None => break,
        }
    }
    (lat, errs, Instant::now())
}

fn bench(port: u16, conns: usize, requests: usize, warmup: usize, records: usize, size: usize) -> i32 {
    let warm = warmup / conns;
    let meas = requests / conns;
    let barrier = Barrier::new(conns + 1);
    let (results, t0) = thread::scope(|s| {
        let handles: Vec<_> = (0..conns)
            .map(|id| {
                let b = &barrier;
                s.spawn(move || worker(port, id, warm, meas, records, size, b))
            })
            .collect();
        barrier.wait();
        let t0 = Instant::now();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().expect("worker panicked")).collect();
        (results, t0)
    });
    let end = results.iter().map(|r| r.2).max().unwrap_or(t0);
    let elapsed = end.duration_since(t0).as_secs_f64();
    let mut lat: Vec<u64> = Vec::new();
    let mut errors = 0u64;
    for (l, e, _) in &results {
        lat.extend_from_slice(l);
        errors += e;
    }
    lat.sort_unstable();
    let ok = lat.len();
    let pct = |p: f64| -> u64 {
        if ok == 0 {
            return 0;
        }
        let idx = ((p * ok as f64).ceil() as usize).max(1) - 1;
        lat[idx.min(ok - 1)]
    };
    let thr = if elapsed > 0.0 { ok as f64 / elapsed } else { 0.0 };
    println!(
        "{{\"mode\":\"bench\",\"port\":{port},\"conns\":{conns},\"warmup\":{warm_total},\"requests\":{meas_total},\"records\":{records},\"size\":{size},\"ok\":{ok},\"errors\":{errors},\"elapsed_s\":{elapsed:.6},\"throughput_rps\":{thr:.1},\"p50_us\":{},\"p99_us\":{},\"max_us\":{},\"self_cpu_s\":{:.3}}}",
        pct(0.50),
        pct(0.99),
        lat.last().copied().unwrap_or(0),
        self_cpu_s(),
        warm_total = warm * conns,
        meas_total = meas * conns,
    );
    if errors == 0 && ok == meas * conns { 0 } else { 1 }
}

fn main() {
    if CRC_T.len() != 256 || crc32c(b"123456789") != 0xE3069283 {
        eprintln!("crc32c self-test failed");
        exit(2);
    }
    let args: Vec<String> = env::args().collect();
    let usage = || -> ! {
        eprintln!("usage: loadgen --port P [--host 127.0.0.1] [--conns 1] [--requests 20000] [--warmup 1000] [--records 100] [--size 100] [--verify N]");
        exit(64)
    };
    let (mut port, mut conns, mut requests, mut warmup) = (0u16, 1usize, 20000usize, 1000usize);
    let (mut records, mut size, mut verify_n) = (100usize, 100usize, 0usize);
    let mut i = 1;
    while i < args.len() {
        let v = match args.get(i + 1) {
            Some(v) => v.clone(),
            None => usage(),
        };
        if args[i] == "--host" {
            let _ = HOST.set(v.clone());
            i += 2;
            continue;
        }
        let num = || -> usize { v.parse().unwrap_or_else(|_| usage()) };
        match args[i].as_str() {
            "--port" => port = v.parse().unwrap_or_else(|_| usage()),
            "--conns" => conns = num(),
            "--requests" => requests = num(),
            "--warmup" => warmup = num(),
            "--records" => records = num(),
            "--size" => size = num(),
            "--verify" => verify_n = num(),
            _ => usage(),
        }
        i += 2;
    }
    if port == 0 || conns == 0 || records == 0 || size == 0 {
        usage();
    }
    if verify_n > 0 {
        exit(verify(port, verify_n, records, size));
    }
    if requests % conns != 0 || warmup % conns != 0 || requests == 0 {
        eprintln!("--requests and --warmup must be multiples of --conns, and --requests > 0");
        exit(64);
    }
    exit(bench(port, conns, requests, warmup, records, size));
}
