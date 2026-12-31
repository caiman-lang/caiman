// Baseline B1: the keyed event-stream rules of docs/spec/STREAM_TWIN_SPEC.md in plain Rust.
// std only, one thread. Usage: stream-twin-rust FILE [MAX_KEYS]

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{Read, Write};

const WINDOW_MS: u64 = 60_000;
const BUCKET_MS: u64 = 10_000;
const LATENESS_MS: i64 = 60_000;
const IDLE_MS: i64 = 600_000;
const MAX_AHEAD_MS: u64 = 3_600_000;
const VEL_N: u64 = 5;
const OUT_MIN_EVENTS: u64 = 5;
const OUT_MIN_AMOUNT: u64 = 20_000;
const OUT_FACTOR: u64 = 5;
const COOLDOWN_MS: i64 = 60_000;
const THRESHOLD: u64 = 50;
const VEL_WEIGHT: u64 = 60;
const OUT_WEIGHT: u64 = 50;

const N_BUCKETS: u64 = WINDOW_MS / BUCKET_MS;
const RING_LEN: usize = (N_BUCKETS + (LATENESS_MS as u64 + BUCKET_MS - 1) / BUCKET_MS + 1) as usize;

const MAX_LINE: usize = 256;
const MAX_TS: u64 = (1u64 << 42) - 1;
const MAX_AMOUNT: u64 = 1u64 << 40;
const MAX_KEY: u64 = 1u64 << 62;
const SAT: u128 = 1u128 << 62;
const NO_ALERT_SINCE: i64 = 1i64 << 60;

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_u64(&mut self, v: u64) {
        let x = v.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = x ^ (x >> 32);
    }
}

#[derive(Clone, Copy)]
struct Slot {
    id: i64,
    count: u64,
    sum: u64,
}

struct Rec {
    last_ts: i64,
    last_alert: Option<i64>,
    count: u64,
    sum: u64,
    ring: [Slot; RING_LEN],
}

#[derive(Default)]
struct Counters {
    read: u64,
    applied: u64,
    late: u64,
    future: u64,
    bad: u64,
    refused: u64,
    evicted: u64,
    sweeps: u64,
    alerts: u64,
    saturated: u64,
}

struct Engine<W: Write> {
    max_keys: usize,
    sweep_every: u64,
    max_ts: Option<u64>,
    since_sweep: u64,
    table: HashMap<u64, Rec, BuildHasherDefault<KeyHasher>>,
    c: Counters,
    out: W,
}

fn parse_field(f: &[u8]) -> Option<u64> {
    if f.is_empty() || f.len() > 18 {
        return None;
    }
    let mut v = 0u64;
    for &d in f {
        if !d.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (d - b'0') as u64;
    }
    Some(v)
}

fn parse_line(body: &[u8]) -> Option<(u64, u64, u64)> {
    if body.len() > MAX_LINE {
        return None;
    }
    let body = match body.last() {
        Some(&b'\r') => &body[..body.len() - 1],
        _ => body,
    };
    let mut it = body.split(|&b| b == b',');
    let k = parse_field(it.next()?)?;
    let t = parse_field(it.next()?)?;
    let a = parse_field(it.next()?)?;
    if it.next().is_some() {
        return None;
    }
    Some((k, t, a))
}

fn sat_add(saturated: &mut u64, a: u64, b: u64) -> u64 {
    let r = (a as u128).min(SAT) + (b as u128).min(SAT);
    if r > SAT {
        *saturated += 1;
        SAT as u64
    } else {
        r as u64
    }
}

fn sat_mul(saturated: &mut u64, a: u64, b: u64) -> u64 {
    let r = (a as u128).min(SAT) * (b as u128).min(SAT);
    if r > SAT {
        *saturated += 1;
        SAT as u64
    } else {
        r as u64
    }
}

impl<W: Write> Engine<W> {
    fn watermark(&self) -> Option<i64> {
        self.max_ts.map(|m| m as i64 - LATENESS_MS)
    }

    fn sweep(&mut self) {
        if let Some(w) = self.watermark() {
            let before = self.table.len();
            self.table.retain(|_, r| r.last_ts + IDLE_MS >= w);
            self.c.evicted += (before - self.table.len()) as u64;
        }
        self.c.sweeps += 1;
        self.since_sweep = 0;
    }

    fn line(&mut self, body: &[u8]) {
        if self.since_sweep >= self.sweep_every {
            self.sweep();
        }
        self.since_sweep += 1;
        self.c.read += 1;
        let (key, ts, amount) = match parse_line(body) {
            None => {
                self.c.bad += 1;
                return;
            }
            Some(e) => e,
        };
        if key > MAX_KEY || ts > MAX_TS || amount > MAX_AMOUNT {
            self.c.bad += 1;
            return;
        }
        if let Some(m) = self.max_ts {
            if ts > m + MAX_AHEAD_MS {
                self.c.future += 1;
                return;
            }
        }
        if let Some(w) = self.watermark() {
            if (ts as i64) < w {
                self.c.late += 1;
                return;
            }
        }
        if self.table.len() >= self.max_keys && !self.table.contains_key(&key) {
            self.sweep();
            if self.table.len() >= self.max_keys {
                self.c.refused += 1;
                return;
            }
        }
        self.c.applied += 1;
        self.apply(key, ts, amount);
    }

    fn apply(&mut self, key: u64, ts: u64, amount: u64) {
        let b = (ts / BUCKET_MS) as i64;
        let sat = &mut self.c.saturated;
        let rec = self.table.entry(key).or_insert_with(|| Rec {
            last_ts: ts as i64,
            last_alert: None,
            count: 0,
            sum: 0,
            ring: [Slot { id: -1, count: 0, sum: 0 }; RING_LEN],
        });
        // (1) the bucket of the event
        let slot = &mut rec.ring[(b as usize) % RING_LEN];
        if slot.id != b {
            *slot = Slot { id: b, count: 0, sum: 0 };
        }
        slot.count += 1;
        slot.sum = sat_add(sat, slot.sum, amount);
        // (2) the window, this event included
        let mut wcount = 0u64;
        let mut wsum = 0u64;
        for id in (b - N_BUCKETS as i64 + 1).max(0)..=b {
            let s = rec.ring[(id as usize) % RING_LEN];
            if s.id == id {
                wcount += s.count;
                wsum = sat_add(sat, wsum, s.sum);
            }
        }
        let _ = wsum; // not used by the two fixed rules; formed because saturation is counted
        // (3) the two fixed rules, on the lifetime totals before this event
        let pcount = rec.count;
        let psum = rec.sum;
        let since_a = match rec.last_alert {
            Some(t) => ts as i64 - t,
            None => NO_ALERT_SINCE,
        };
        let lhs = sat_mul(sat, amount, pcount);
        let rhs = sat_mul(sat, OUT_FACTOR, psum);
        let mut score = 0u64;
        if wcount >= VEL_N {
            score += VEL_WEIGHT;
        }
        if pcount >= OUT_MIN_EVENTS && amount >= OUT_MIN_AMOUNT && lhs > rhs {
            score += OUT_WEIGHT;
        }
        if score >= THRESHOLD && since_a >= COOLDOWN_MS {
            self.c.alerts += 1;
            rec.last_alert = Some(ts as i64);
            let _ = writeln!(self.out, "alert key={} ts={} score={}", key, ts, score);
        }
        // (4) the lifetime totals, and the key's last time
        rec.count += 1;
        rec.sum = sat_add(sat, rec.sum, amount);
        rec.last_ts = rec.last_ts.max(ts as i64);
        self.max_ts = Some(self.max_ts.map_or(ts, |m| m.max(ts)));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: stream-twin-rust FILE [MAX_KEYS]");
        std::process::exit(2);
    }
    let max_keys: usize = match args.get(2) {
        Some(s) => match parse_field(s.as_bytes()) {
            Some(v) if (1..=1_048_576).contains(&v) => v as usize,
            _ => {
                eprintln!("bad MAX_KEYS (digits only, 1 to 1048576)");
                std::process::exit(2)
            }
        },
        None => 4096,
    };
    let mut f = std::fs::File::open(&args[1]).unwrap_or_else(|e| {
        eprintln!("cannot open {}: {}", args[1], e);
        std::process::exit(2)
    });
    let stdout = std::io::stdout();
    let mut eng = Engine {
        max_keys,
        sweep_every: max_keys as u64,
        max_ts: None,
        since_sweep: 0,
        table: HashMap::default(),
        c: Counters::default(),
        out: std::io::BufWriter::new(stdout.lock()),
    };
    // read in chunks; keep a line only while it can still be a valid one
    let mut buf = vec![0u8; 1 << 16];
    let mut line: Vec<u8> = Vec::with_capacity(MAX_LINE + 2);
    let mut line_len: usize = 0; // octets of the body seen so far, kept or not
    let mut pos: u64 = 0;
    let mut resume: u64 = 0;
    loop {
        let n = f.read(&mut buf).unwrap_or_else(|e| {
            eprintln!("read error: {}", e);
            std::process::exit(2)
        });
        if n == 0 {
            break;
        }
        let mut start = 0usize;
        while start < n {
            match buf[start..n].iter().position(|&b| b == b'\n') {
                Some(i) => {
                    let part = &buf[start..start + i];
                    line_len += part.len();
                    if line_len <= MAX_LINE + 1 {
                        line.extend_from_slice(part);
                    }
                    // a body longer than the limit is unparsable whatever it holds
                    if line_len > MAX_LINE {
                        eng.line(&[0u8; MAX_LINE + 1]);
                    } else {
                        eng.line(&line);
                    }
                    line.clear();
                    line_len = 0;
                    start += i + 1;
                    resume = pos + start as u64;
                }
                None => {
                    let part = &buf[start..n];
                    line_len += part.len();
                    if line_len <= MAX_LINE + 1 {
                        line.extend_from_slice(part);
                    }
                    start = n;
                }
            }
        }
        pos += n as u64;
    }
    let c = &eng.c;
    let counters = format!(
        "counters read={} applied={} late={} future={} bad={} refused={} evicted={} sweeps={} alerts={} saturated={}",
        c.read, c.applied, c.late, c.future, c.bad, c.refused, c.evicted, c.sweeps, c.alerts, c.saturated
    );
    let keys = eng.table.len();
    let _ = writeln!(eng.out, "{}", counters);
    let _ = writeln!(eng.out, "resume {}", resume);
    let _ = writeln!(eng.out, "keys {}", keys);
    let _ = eng.out.flush();
}
