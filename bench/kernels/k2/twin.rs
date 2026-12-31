// K2 record decode and re-encode, Rust twin of k2/kernel.cm (frozen; same wire format, same output lines).
// Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64 -o k2_twin twin.rs. Arg 1: N (records).
use std::env;

/// A decoded record: offsets into the input buffer, as in kernel.cm.
#[derive(Clone, Copy)]
struct Rec {
    offset: u64,
    key_at: usize,
    key_len: usize,
    val_at: usize,
    val_len: usize,
    body: usize,
    next: usize,
}

fn key_len_of(i: u64) -> usize {
    (i % 40) as usize
}

fn val_len_of(i: u64) -> usize {
    ((i * 7) % 200) as usize
}

/// Unsigned LEB128 length of a varint (bodies here are below 16384, so 1 or 2 bytes).
fn varint_len(x: usize) -> usize {
    if x > 127 { 2 } else { 1 }
}

fn put_varint(out: &mut Vec<u8>, mut x: usize) {
    while x > 127 {
        out.push((x % 128) as u8 | 0x80);
        x /= 128;
    }
    out.push(x as u8);
}

fn decode(inp: &[u8], p: usize) -> Rec {
    let mut pos = p;
    let mut body = 0usize;
    let mut mul = 1usize;
    loop {
        let x = inp[pos] as usize;
        let hi = x / 128;
        body += (x - hi * 128) * mul;
        mul *= 128;
        pos += 1;
        if hi != 1 {
            break;
        }
    }
    let offset = u64::from_be_bytes(inp[pos..pos + 8].try_into().unwrap());
    let key_len = u16::from_be_bytes(inp[pos + 8..pos + 10].try_into().unwrap()) as usize;
    let val_len = u32::from_be_bytes(inp[pos + 10..pos + 14].try_into().unwrap()) as usize;
    let start = pos + 16;
    Rec {
        offset,
        key_at: start,
        key_len,
        val_at: start + key_len,
        val_len,
        body,
        next: pos + body,
    }
}

fn encode(out: &mut Vec<u8>, r: &Rec, inp: &[u8]) {
    put_varint(out, r.body);
    out.extend_from_slice(&r.offset.to_be_bytes());
    out.extend_from_slice(&(r.key_len as u16).to_be_bytes());
    out.extend_from_slice(&(r.val_len as u32).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&inp[r.key_at..r.key_at + r.key_len]);
    out.extend_from_slice(&inp[r.val_at..r.val_at + r.val_len]);
}

fn main() {
    let n: u64 = env::args()
        .nth(1)
        .expect("usage: k2_twin <N>")
        .parse()
        .expect("N must be an integer");

    // Input generation, the same bytes as kernel.cm.
    let mut total = 0usize;
    for i in 0..n {
        let body = 16 + key_len_of(i) + val_len_of(i);
        total += varint_len(body) + body;
    }
    let mut inp: Vec<u8> = Vec::with_capacity(total);
    for i in 0..n {
        let klen = key_len_of(i);
        let vlen = val_len_of(i);
        let body = 16 + klen + vlen;
        put_varint(&mut inp, body);
        inp.extend_from_slice(&i.to_be_bytes());
        inp.extend_from_slice(&(klen as u16).to_be_bytes());
        inp.extend_from_slice(&(vlen as u32).to_be_bytes());
        inp.extend_from_slice(&1u16.to_be_bytes());
        for j in 0..klen as u64 {
            inp.push(((i + j) % 256) as u8);
        }
        for j in 0..vlen as u64 {
            inp.push(((i * 3 + j) % 256) as u8);
        }
    }

    // Decode each record into a Rec, fold the fields into the checksum, re-encode into a second buffer.
    let mut out: Vec<u8> = Vec::with_capacity(total);
    let mut cs: u64 = 0;
    let mut p = 0usize;
    for _ in 0..n {
        let r = decode(&inp, p);
        cs = cs.wrapping_add(r.offset)
            .wrapping_add(r.key_len as u64 * 3)
            .wrapping_add(r.val_len as u64 * 5);
        if r.val_len > 0 {
            cs = cs.wrapping_add(inp[r.val_at] as u64);
        }
        encode(&mut out, &r, &inp);
        p = r.next;
    }
    let eq = inp == out;

    println!("chk 1 {:020}", cs);
    println!("chk 2 {:020}", if eq { 1 } else { 0 });
    println!("chk 3 {:020}", total);
}
