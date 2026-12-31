// Tier B knucleotide, Rust twin (see knucleotide.cm for the definition). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn count_k(seq: &[u8], k: usize) -> i64 {
    let size = 1usize << (2 * k);
    let mask = size - 1;
    let mut counts = vec![0i64; size];
    let mut key = 0usize;
    for (i, &c) in seq.iter().enumerate() {
        key = ((key << 2) | c as usize) & mask;
        if i + 1 >= k { counts[key] += 1; }
    }
    counts.iter().map(|c| c * c).sum()
}
fn main() {
    let n: usize = std::env::args().nth(1).map_or(2000000, |s| s.parse().unwrap());
    let mut seq = vec![0u8; n];
    let mut x: i64 = 42;
    for s in seq.iter_mut() { x = (x * 3877 + 29573) % 139968; *s = (x * 4 / 139968) as u8; }
    let t: i64 = [1usize, 2, 3, 4, 6, 8].iter().map(|&k| count_k(&seq, k)).sum();
    println!("chk 1 {:020}", t);
}
