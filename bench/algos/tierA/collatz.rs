// Tier A collatz, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(300000, |s| s.parse().unwrap());
    let (mut best, mut bs) = (0i64, 0i64);
    for i in 1..n {
        let (mut x, mut steps) = (i, 0i64);
        while x != 1 { x = if x % 2 == 0 { x / 2 } else { 3 * x + 1 }; steps += 1; }
        if steps > best { best = steps; bs = i; }
    }
    println!("chk 1 {:020}", best * 10000000 + bs);
}
