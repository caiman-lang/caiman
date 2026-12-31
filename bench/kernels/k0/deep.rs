// K0 deep, Rust twin. Runs on a thread with a 1 GiB stack (the default 8 MiB main stack would overflow at depth 1,000,000 in some builds).
#[inline(never)]
fn sum(n: i64) -> i64 { if n == 0 { 0 } else { n + sum(n - 1) } }
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(1_000_000, |s| s.parse().unwrap());
    let r = std::thread::Builder::new().stack_size(1 << 30).spawn(move || sum(n)).unwrap().join().unwrap();
    println!("chk 1 {:020}", r);
}
