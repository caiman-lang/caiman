// Tier A nqueens, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn place(all: i64, cols: i64, d1: i64, d2: i64) -> i64 {
    if cols == all { return 1; }
    let mut avail = all & !(cols | d1 | d2);
    let mut count = 0;
    while avail != 0 {
        let bit = avail & (0 - avail);
        avail ^= bit;
        count += place(all, cols | bit, ((d1 | bit) << 1) & all, (d2 | bit) >> 1);
    }
    count
}
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(13, |s| s.parse().unwrap());
    println!("chk 1 {:020}", place((1 << n) - 1, 0, 0, 0));
}
