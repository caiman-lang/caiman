// K0 even/odd, Rust twin (lane 065). Mutual tail calls. Args: n (default 10000000).
fn is_even(n: i64) -> bool { if n == 0 { true } else { is_odd(n - 1) } }
fn is_odd(n: i64) -> bool { if n == 0 { false } else { is_even(n - 1) } }
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(10_000_000, |s| s.parse().unwrap());
    println!("chk 1 {:020}", if is_even(n) { 1 } else { 0 });
}
