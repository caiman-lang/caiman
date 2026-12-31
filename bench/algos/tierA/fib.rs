// K0 fib, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(32, |s| s.parse().unwrap());
    println!("chk 1 {:020}", fib(n));
}
