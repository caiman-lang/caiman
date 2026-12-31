// Tier A towers, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn move_disks(n: i64, from: i64, to: i64, via: i64) -> i64 {
    if n == 0 { 0 } else { move_disks(n - 1, from, via, to) + (from * 3 + to) + move_disks(n - 1, via, to, from) }
}
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(25, |s| s.parse().unwrap());
    println!("chk 1 {:020}", move_disks(n, 0, 1, 2));
}
