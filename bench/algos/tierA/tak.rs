// Tier A tak, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: x y
fn tak(x: i64, y: i64, z: i64) -> i64 { if y < x { tak(tak(x - 1, y, z), tak(y - 1, z, x), tak(z - 1, x, y)) } else { z } }
fn main() {
    let a: Vec<i64> = std::env::args().skip(1).map(|s| s.parse().unwrap()).collect();
    let (x, y) = if a.len() > 1 { (a[0], a[1]) } else { (18, 12) };
    let mut s = 0;
    for z in 2..6 { s += tak(x, y, z); }
    println!("chk 1 {:020}", s);
}
