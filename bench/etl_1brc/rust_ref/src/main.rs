use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

// ---------- Minimal dependency-free SHA-256 ----------

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(Self::K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            self.compress(&blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finish_hex(mut self) -> String {
        let total = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&total.to_be_bytes());
        let blk = self.buf;
        self.compress(&blk);
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{:08x}", word));
        }
        out
    }
}

// ---------- W1: 1BRC-shaped weather ----------

struct W1Agg {
    min: i64,
    max: i64,
    sum: i64,
    count: i64,
}

fn parse_tenths(b: &[u8]) -> Option<i64> {
    if b.is_empty() {
        return None;
    }
    let (neg, mut i) = if b[0] == b'-' { (true, 1) } else { (false, 0) };
    let mut whole: i64 = 0;
    let mut saw_digit = false;
    while i < b.len() && b[i] != b'.' {
        let c = b[i];
        if !c.is_ascii_digit() {
            return None;
        }
        whole = whole * 10 + (c - b'0') as i64;
        saw_digit = true;
        i += 1;
    }
    if !saw_digit || i + 2 != b.len() || b[i] != b'.' || !b[i + 1].is_ascii_digit() {
        return None;
    }
    let val = whole * 10 + (b[i + 1] - b'0') as i64;
    Some(if neg { -val } else { val })
}

fn fmt_tenths(v: i64) -> String {
    if v == 0 {
        return "0.0".to_string();
    }
    if v < 0 {
        let a = -v;
        format!("-{}.{}", a / 10, a % 10)
    } else {
        format!("{}.{}", v / 10, v % 10)
    }
}

fn mean_tenths_exact(sum: i64, count: i64) -> i64 {
    if sum >= 0 {
        (sum * 2 + count) / (2 * count)
    } else {
        -(((-sum) * 2 + count) / (2 * count))
    }
}

fn run_w1(input: &Path, out: Option<&Path>) -> io::Result<()> {
    let f = File::open(input)?;
    let mut reader = BufReader::with_capacity(1 << 20, f);
    let mut map: HashMap<Box<[u8]>, W1Agg> = HashMap::with_capacity(1024);
    let mut line = Vec::with_capacity(64);
    let mut rows: u64 = 0;

    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if line.ends_with(b"\n") {
            line.pop();
        }
        if line.is_empty() {
            continue;
        }
        if let Some(pos) = line.iter().position(|&b| b == b';') {
            if let Some(t) = parse_tenths(&line[pos + 1..]) {
                rows += 1;
                let key = &line[..pos];
                if let Some(st) = map.get_mut(key) {
                    if t < st.min {
                        st.min = t;
                    }
                    if t > st.max {
                        st.max = t;
                    }
                    st.sum += t;
                    st.count += 1;
                } else {
                    map.insert(
                        key.to_vec().into_boxed_slice(),
                        W1Agg { min: t, max: t, sum: t, count: 1 },
                    );
                }
            }
        }
    }

    let mut entries: Vec<(Box<[u8]>, W1Agg)> = map.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut writer = out.map(|p| BufWriter::new(File::create(p).expect("create w1 out")));
    for (k, st) in &entries {
        let mn = fmt_tenths(st.min);
        let mean = fmt_tenths(mean_tenths_exact(st.sum, st.count));
        let mx = fmt_tenths(st.max);
        let row = format!("{}={}/{}/{}\n", String::from_utf8_lossy(k), mn, mean, mx);
        hasher.update(row.as_bytes());
        if let Some(w) = writer.as_mut() {
            w.write_all(row.as_bytes())?;
        }
    }
    if let Some(mut w) = writer {
        w.flush()?;
    }
    println!(
        "{{\"workload\":\"w1\",\"rows\":{},\"stations\":{},\"sha256\":\"{}\"}}",
        rows,
        entries.len(),
        hasher.finish_hex()
    );
    Ok(())
}

// ---------- W2: skewed & dirty NYC-Taxi CSV + NDJSON ----------

struct W2Agg {
    count: i64,
    sum_fare: i64,
    sum_tip: i64,
    min_fare: i64,
    max_fare: i64,
}

fn parse_i64_strict(b: &[u8]) -> Option<i64> {
    if b.is_empty() {
        return None;
    }
    let (neg, mut i) = if b[0] == b'-' { (true, 1) } else { (false, 0) };
    if i >= b.len() {
        return None;
    }
    let mut v: i64 = 0;
    while i < b.len() {
        let c = b[i];
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((c - b'0') as i64)?;
        i += 1;
    }
    Some(if neg { -v } else { v })
}

fn parse_w2_csv_line(line: &[u8]) -> Option<(i64, i64, i64)> {
    let mut it = line.split(|&b| b == b',');
    let v = parse_i64_strict(it.next()?)?;
    let z = parse_i64_strict(it.next()?)?;
    let f = parse_i64_strict(it.next()?)?;
    let t = parse_i64_strict(it.next()?)?;
    let d = parse_i64_strict(it.next()?)?;
    if it.next().is_some() {
        return None;
    }
    if (1..=4).contains(&v) && (1..=256).contains(&z) && f >= 0 && t >= 0 && d >= 0 {
        Some((z, f, t))
    } else {
        None
    }
}

fn parse_w2_ndjson_line(line: &[u8]) -> Option<(i64, i64, i64)> {
    let s = std::str::from_utf8(line).ok()?.trim();
    if !s.starts_with('{') || !s.ends_with('}') {
        return None;
    }
    let inner = &s[1..s.len() - 1];
    let mut vendor = None;
    let mut zone = None;
    let mut fare = None;
    let mut tip = None;
    let mut dist = None;
    for part in inner.split(',') {
        let (k_raw, v_raw) = part.split_once(':')?;
        let k = k_raw.trim().trim_matches('"');
        let val_s = v_raw.trim();
        let val = parse_i64_strict(val_s.as_bytes())?;
        match k {
            "vendor_id" => vendor = Some(val),
            "zone_id" => zone = Some(val),
            "fare_cents" => fare = Some(val),
            "tip_cents" => tip = Some(val),
            "distance_m" => dist = Some(val),
            _ => {}
        }
    }
    let (v, z, f, t, d) = (vendor?, zone?, fare?, tip?, dist?);
    if (1..=4).contains(&v) && (1..=256).contains(&z) && f >= 0 && t >= 0 && d >= 0 {
        Some((z, f, t))
    } else {
        None
    }
}

fn process_w2_file(
    path: &Path,
    has_header: bool,
    is_json: bool,
    agg_out: Option<&Path>,
    dlq_out: Option<&Path>,
) -> io::Result<(u64, u64, String, String)> {
    let f = File::open(path)?;
    let mut reader = BufReader::with_capacity(1 << 20, f);
    let mut map: HashMap<i64, W2Agg> = HashMap::with_capacity(512);
    let mut h_dlq = Sha256::new();
    let mut dlq_writer = dlq_out.map(|p| BufWriter::new(File::create(p).expect("create dlq out")));
    let mut line = Vec::with_capacity(256);
    let mut lno: u64 = 0;
    let mut valid_rows: u64 = 0;
    let mut dlq_count: u64 = 0;

    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        lno += 1;
        if line.ends_with(b"\n") {
            line.pop();
        }
        if has_header && lno == 1 {
            continue;
        }
        let parsed = if is_json {
            parse_w2_ndjson_line(&line)
        } else {
            parse_w2_csv_line(&line)
        };
        if let Some((z, fare, tip)) = parsed {
            valid_rows += 1;
            if let Some(st) = map.get_mut(&z) {
                st.count += 1;
                st.sum_fare += fare;
                st.sum_tip += tip;
                if fare < st.min_fare {
                    st.min_fare = fare;
                }
                if fare > st.max_fare {
                    st.max_fare = fare;
                }
            } else {
                map.insert(
                    z,
                    W2Agg {
                        count: 1,
                        sum_fare: fare,
                        sum_tip: tip,
                        min_fare: fare,
                        max_fare: fare,
                    },
                );
            }
        } else {
            dlq_count += 1;
            let prefix = format!("{}|", lno);
            h_dlq.update(prefix.as_bytes());
            h_dlq.update(&line);
            h_dlq.update(b"\n");
            if let Some(w) = dlq_writer.as_mut() {
                w.write_all(prefix.as_bytes())?;
                w.write_all(&line)?;
                w.write_all(b"\n")?;
            }
        }
    }
    if let Some(mut w) = dlq_writer {
        w.flush()?;
    }

    let mut entries: Vec<(i64, W2Agg)> = map.into_iter().collect();
    entries.sort_by_key(|x| x.0);
    let mut h_agg = Sha256::new();
    let mut agg_writer = agg_out.map(|p| BufWriter::new(File::create(p).expect("create agg out")));
    for (z, st) in &entries {
        let row = format!(
            "{},{},{},{},{},{}\n",
            z, st.count, st.sum_fare, st.sum_tip, st.min_fare, st.max_fare
        );
        h_agg.update(row.as_bytes());
        if let Some(w) = agg_writer.as_mut() {
            w.write_all(row.as_bytes())?;
        }
    }
    if let Some(mut w) = agg_writer {
        w.flush()?;
    }
    Ok((valid_rows, dlq_count, h_agg.finish_hex(), h_dlq.finish_hex()))
}

fn run_w2(csv: &Path, ndjson: &Path, out_dir: Option<&Path>) -> io::Result<()> {
    if let Some(d) = out_dir {
        fs::create_dir_all(d)?;
    }
    let csv_agg = out_dir.map(|d| d.join("w2_csv_agg.out"));
    let csv_dlq = out_dir.map(|d| d.join("w2_csv_dlq.out"));
    let json_agg = out_dir.map(|d| d.join("w2_ndjson_agg.out"));
    let json_dlq = out_dir.map(|d| d.join("w2_ndjson_dlq.out"));
    let (cv, cd, c_agg_h, c_dlq_h) = process_w2_file(
        csv,
        true,
        false,
        csv_agg.as_deref(),
        csv_dlq.as_deref(),
    )?;
    let (jv, jd, j_agg_h, j_dlq_h) = process_w2_file(
        ndjson,
        false,
        true,
        json_agg.as_deref(),
        json_dlq.as_deref(),
    )?;
    println!(
        "{{\"workload\":\"w2\",\"csv_valid\":{},\"csv_dlq\":{},\"csv_agg_sha256\":\"{}\",\"csv_dlq_sha256\":\"{}\",\"ndjson_valid\":{},\"ndjson_dlq\":{},\"ndjson_agg_sha256\":\"{}\",\"ndjson_dlq_sha256\":\"{}\"}}",
        cv, cd, c_agg_h, c_dlq_h, jv, jd, j_agg_h, j_dlq_h
    );
    Ok(())
}

// ---------- W3: Out-of-core hash-partitioned join & rollup ----------

#[derive(Eq, PartialEq)]
struct MergeItem {
    orderkey: i64,
    part_idx: usize,
    status: u8,
    count: i64,
    sum: i64,
    min: i64,
    max: i64,
}

impl Ord for MergeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other.orderkey.cmp(&self.orderkey)
    }
}

impl PartialOrd for MergeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn read_part_record(r: &mut BufReader<File>) -> io::Result<Option<(i64, u8, i64, i64, i64, i64)>> {
    let mut buf = [0u8; 41];
    match r.read_exact(&mut buf) {
        Ok(()) => {
            let k = i64::from_be_bytes(buf[0..8].try_into().unwrap());
            let status = buf[8];
            let count = i64::from_be_bytes(buf[9..17].try_into().unwrap());
            let sum = i64::from_be_bytes(buf[17..25].try_into().unwrap());
            let min = i64::from_be_bytes(buf[25..33].try_into().unwrap());
            let max = i64::from_be_bytes(buf[33..41].try_into().unwrap());
            Ok(Some((k, status, count, sum, min, max)))
        }
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

fn run_w3(
    orders_path: &Path,
    lineitem_path: &Path,
    out: Option<&Path>,
    spill_dir: &Path,
    partitions: usize,
) -> io::Result<()> {
    fs::create_dir_all(spill_dir)?;
    let p_count = partitions.max(1);

    // Phase 1: hash-partition orders into binary (i64 orderkey, u8 status)
    {
        let mut writers: Vec<BufWriter<File>> = (0..p_count)
            .map(|p| {
                let f = File::create(spill_dir.join(format!("ord_{}.bin", p))).unwrap();
                BufWriter::with_capacity(32 * 1024, f)
            })
            .collect();
        let f = File::open(orders_path)?;
        let mut reader = BufReader::with_capacity(1 << 20, f);
        let mut line = Vec::with_capacity(128);
        let mut first = true;
        while reader.read_until(b'\n', &mut line)? > 0 {
            if line.ends_with(b"\n") {
                line.pop();
            }
            if first {
                first = false;
                line.clear();
                continue;
            }
            let mut it = line.split(|&b| b == b',');
            if let (Some(k_b), Some(_c_b), Some(st_b)) = (it.next(), it.next(), it.next()) {
                if let Some(k) = parse_i64_strict(k_b) {
                    let st = *st_b.first().unwrap_or(&b'F');
                    let part = (k as u64).wrapping_mul(0x9E3779B97F4A7C15) as usize % p_count;
                    writers[part].write_all(&k.to_be_bytes())?;
                    writers[part].write_all(&[st])?;
                }
            }
            line.clear();
        }
        for w in &mut writers {
            w.flush()?;
        }
    }

    // Phase 2: hash-partition lineitem into binary (i64 orderkey, i64 extprice)
    {
        let mut writers: Vec<BufWriter<File>> = (0..p_count)
            .map(|p| {
                let f = File::create(spill_dir.join(format!("li_{}.bin", p))).unwrap();
                BufWriter::with_capacity(32 * 1024, f)
            })
            .collect();
        let f = File::open(lineitem_path)?;
        let mut reader = BufReader::with_capacity(1 << 20, f);
        let mut line = Vec::with_capacity(256);
        let mut first = true;
        while reader.read_until(b'\n', &mut line)? > 0 {
            if line.ends_with(b"\n") {
                line.pop();
            }
            if first {
                first = false;
                line.clear();
                continue;
            }
            let mut it = line.split(|&b| b == b',');
            let k_b = it.next();
            let _ = it.next();
            let _ = it.next();
            let _ = it.next();
            let _ = it.next();
            let p_b = it.next();
            if let (Some(kb), Some(pb)) = (k_b, p_b) {
                if let (Some(k), Some(price)) = (parse_i64_strict(kb), parse_i64_strict(pb)) {
                    let part = (k as u64).wrapping_mul(0x9E3779B97F4A7C15) as usize % p_count;
                    writers[part].write_all(&k.to_be_bytes())?;
                    writers[part].write_all(&price.to_be_bytes())?;
                }
            }
            line.clear();
        }
        for w in &mut writers {
            w.flush()?;
        }
    }

    // Phase 3: per-partition bounded-RAM hash join + aggregate, emit sorted binary run
    let mut spill_bytes: u64 = 0;
    for p in 0..p_count {
        let ord_p = spill_dir.join(format!("ord_{}.bin", p));
        let li_p = spill_dir.join(format!("li_{}.bin", p));
        spill_bytes += fs::metadata(&ord_p)?.len() + fs::metadata(&li_p)?.len();

        let mut map: HashMap<i64, (u8, i64, i64, i64, i64)> = HashMap::new();
        {
            let mut r = BufReader::with_capacity(64 * 1024, File::open(&ord_p)?);
            let mut buf = [0u8; 9];
            loop {
                match r.read_exact(&mut buf) {
                    Ok(()) => {
                        let k = i64::from_be_bytes(buf[0..8].try_into().unwrap());
                        let st = buf[8];
                        map.insert(k, (st, 0, 0, i64::MAX, i64::MIN));
                    }
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e),
                }
            }
        }
        {
            let mut r = BufReader::with_capacity(64 * 1024, File::open(&li_p)?);
            let mut buf = [0u8; 16];
            loop {
                match r.read_exact(&mut buf) {
                    Ok(()) => {
                        let k = i64::from_be_bytes(buf[0..8].try_into().unwrap());
                        let price = i64::from_be_bytes(buf[8..16].try_into().unwrap());
                        if let Some(entry) = map.get_mut(&k) {
                            entry.1 += 1;
                            entry.2 += price;
                            if price < entry.3 {
                                entry.3 = price;
                            }
                            if price > entry.4 {
                                entry.4 = price;
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e),
                }
            }
        }
        let _ = fs::remove_file(&ord_p);
        let _ = fs::remove_file(&li_p);

        let mut rows: Vec<(i64, u8, i64, i64, i64, i64)> = map
            .into_iter()
            .filter(|(_, v)| v.1 > 0)
            .map(|(k, v)| (k, v.0, v.1, v.2, v.3, v.4))
            .collect();
        rows.sort_unstable_by_key(|x| x.0);

        let run_p = spill_dir.join(format!("run_{}.bin", p));
        let mut w = BufWriter::with_capacity(64 * 1024, File::create(&run_p)?);
        for (k, st, cnt, sum, mn, mx) in rows {
            w.write_all(&k.to_be_bytes())?;
            w.write_all(&[st])?;
            w.write_all(&cnt.to_be_bytes())?;
            w.write_all(&sum.to_be_bytes())?;
            w.write_all(&mn.to_be_bytes())?;
            w.write_all(&mx.to_be_bytes())?;
        }
        w.flush()?;
    }

    // Phase 4: P-way merge into sorted output + SHA-256
    let mut readers: Vec<BufReader<File>> = (0..p_count)
        .map(|p| BufReader::with_capacity(8 * 1024, File::open(spill_dir.join(format!("run_{}.bin", p))).unwrap()))
        .collect();
    let mut heap = BinaryHeap::new();
    for (p, r) in readers.iter_mut().enumerate() {
        if let Some((k, status, count, sum, min, max)) = read_part_record(r)? {
            heap.push(MergeItem { orderkey: k, part_idx: p, status, count, sum, min, max });
        }
    }

    let mut hasher = Sha256::new();
    let mut writer = out.map(|p| BufWriter::with_capacity(1 << 20, File::create(p).expect("create w3 out")));
    let mut out_groups: u64 = 0;

    while let Some(item) = heap.pop() {
        out_groups += 1;
        let line = format!(
            "{},{},{},{},{},{}\n",
            item.orderkey, item.status as char, item.count, item.sum, item.min, item.max
        );
        hasher.update(line.as_bytes());
        if let Some(w) = writer.as_mut() {
            w.write_all(line.as_bytes())?;
        }
        if let Some((k, status, count, sum, min, max)) = read_part_record(&mut readers[item.part_idx])? {
            heap.push(MergeItem {
                orderkey: k,
                part_idx: item.part_idx,
                status,
                count,
                sum,
                min,
                max,
            });
        }
    }
    if let Some(mut w) = writer {
        w.flush()?;
    }
    for p in 0..p_count {
        let _ = fs::remove_file(spill_dir.join(format!("run_{}.bin", p)));
    }

    println!(
        "{{\"workload\":\"w3\",\"groups\":{},\"spill_bytes\":{},\"partitions\":{},\"sha256\":\"{}\"}}",
        out_groups,
        spill_bytes,
        p_count,
        hasher.finish_hex()
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    let mut workload = String::from("w1");
    let mut input = PathBuf::new();
    let mut csv = PathBuf::new();
    let mut ndjson = PathBuf::new();
    let mut orders = PathBuf::new();
    let mut lineitem = PathBuf::new();
    let mut out: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut spill_dir = PathBuf::from("scratch/rust_spill");
    let mut partitions: usize = 64;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--workload" => { workload = args[i + 1].clone(); i += 2; }
            "--input" => { input = PathBuf::from(&args[i + 1]); i += 2; }
            "--csv" => { csv = PathBuf::from(&args[i + 1]); i += 2; }
            "--ndjson" => { ndjson = PathBuf::from(&args[i + 1]); i += 2; }
            "--orders" => { orders = PathBuf::from(&args[i + 1]); i += 2; }
            "--lineitem" => { lineitem = PathBuf::from(&args[i + 1]); i += 2; }
            "--out" => { out = Some(PathBuf::from(&args[i + 1])); i += 2; }
            "--out-dir" => { out_dir = Some(PathBuf::from(&args[i + 1])); i += 2; }
            "--spill-dir" => { spill_dir = PathBuf::from(&args[i + 1]); i += 2; }
            "--partitions" => { partitions = args[i + 1].parse().unwrap_or(64); i += 2; }
            other => {
                eprintln!("Unknown arg: {}", other);
                std::process::exit(2);
            }
        }
    }

    let t0 = Instant::now();
    match workload.as_str() {
        "w1" => run_w1(&input, out.as_deref())?,
        "w2" => run_w2(&csv, &ndjson, out_dir.as_deref())?,
        "w3" => run_w3(&orders, &lineitem, out.as_deref(), &spill_dir, partitions)?,
        _ => {
            eprintln!("Unsupported workload: {}", workload);
            std::process::exit(2);
        }
    }
    eprintln!("elapsed_ms={:.3}", t0.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}
