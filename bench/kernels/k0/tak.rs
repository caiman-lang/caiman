// K0 tak, Rust twin (lane 065). Args: x y z (default 18 12 6).
fn tak(x: i64, y: i64, z: i64) -> i64 { if y < x { tak(tak(x - 1, y, z), tak(y - 1, z, x), tak(z - 1, x, y)) } else { z } }
fn main() {
    let a: Vec<i64> = std::env::args().skip(1).map(|s| s.parse().unwrap()).collect();
    let (x, y, z) = (*a.get(0).unwrap_or(&18), *a.get(1).unwrap_or(&12), *a.get(2).unwrap_or(&6));
    println!("chk 1 {:020}", tak(x, y, z));
}
