// K1 ETL filter-and-sum, Rust twin of k1/kernel.cm (frozen; same formulas, same output lines).
// Build: rustc -C opt-level=3 -C target-cpu=x86-64 -o k1_twin twin.rs. Arg 1: N (rows).
use std::env;

/// Row value: (i * 40503 + 7) mod 2000000, as kernel.cm computes it.
fn value_at(i: u64) -> u64 {
    (i * 40503 + 7) % 2_000_000
}

fn main() {
    let n: usize = env::args()
        .nth(1)
        .expect("usage: k1_twin <N>")
        .parse()
        .expect("N must be an integer");

    // Column: N big-endian 8-byte values in one buffer.
    let mut col: Vec<u8> = Vec::with_capacity(n * 8);
    for i in 0..n {
        col.extend_from_slice(&value_at(i as u64).to_be_bytes());
    }

    // Validity bitmap: bit k of byte j is row 8j+k, set when the value is odd.
    let mut bm = vec![0u8; (n + 7) / 8];
    for i in 0..n {
        if value_at(i as u64) & 1 == 1 {
            bm[i / 8] |= 1 << (i % 8);
        }
    }

    // Filter and sum: valid and value > 1000000.
    let mut sum: u64 = 0;
    let mut count: u64 = 0;
    for i in 0..n {
        if (bm[i / 8] >> (i % 8)) & 1 == 1 {
            let v = u64::from_be_bytes(col[8 * i..8 * i + 8].try_into().unwrap());
            if v > 1_000_000 {
                sum += v;
                count += 1;
            }
        }
    }

    println!("chk 1 {:020}", sum);
    println!("chk 2 {:020}", count);
}
