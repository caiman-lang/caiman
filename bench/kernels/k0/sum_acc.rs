// K0 sum_acc, Rust twin (lane 065). Self tail recursion. Args: n (default 10000000).
fn sum_acc(n: i64, acc: i64) -> i64 { if n == 0 { acc } else { sum_acc(n - 1, acc + n) } }
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(10_000_000, |s| s.parse().unwrap());
    println!("chk 1 {:020}", sum_acc(n, 0));
}
