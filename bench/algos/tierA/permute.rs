// Tier A permute, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn permute(a: &mut [u8], k: usize) -> i64 {
    let n = a.len();
    if k == n - 1 { return a[0] as i64 * 31 + a[n - 1] as i64; }
    let mut sum = 0;
    for i in k..n { a.swap(k, i); sum += permute(a, k + 1); a.swap(k, i); }
    sum
}
fn main() {
    let n: usize = std::env::args().nth(1).map_or(10, |s| s.parse().unwrap());
    let mut a: Vec<u8> = (1..=n as u8).collect();
    println!("chk 1 {:020}", permute(&mut a, 0));
}
