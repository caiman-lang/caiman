// Tier A sieve, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn main() {
    let n: usize = std::env::args().nth(1).map_or(5000000, |s| s.parse().unwrap());
    let mut f = vec![0u8; n];
    let mut count = 0i64;
    for i in 2..n {
        if f[i] == 0 {
            count += 1;
            let mut j = i * i;
            while j < n { f[j] = 1; j += i; }
        }
    }
    println!("chk 1 {:020}", count);
}
