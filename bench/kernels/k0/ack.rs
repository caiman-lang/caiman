// K0 ack, Rust twin. Args: n (ack(3, n))
fn ack(m: i64, n: i64) -> i64 { if m == 0 { n + 1 } else if n == 0 { ack(m - 1, 1) } else { ack(m - 1, ack(m, n - 1)) } }
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(9, |s| s.parse().unwrap());
    println!("chk 1 {:020}", ack(3, n));
}
