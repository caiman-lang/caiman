// Tier B matmul, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn main() {
    let n: usize = std::env::args().nth(1).map_or(120, |s| s.parse().unwrap());
    let mut a = vec![0i64; n * n];
    let mut b = vec![0i64; n * n];
    let mut c = vec![0i64; n * n];
    for i in 0..n { for j in 0..n {
        a[i * n + j] = ((i * 7 + j * 3) % 11) as i64;
        b[i * n + j] = ((i * 5 + j * 2) % 13) as i64;
    } }
    for i in 0..n { for j in 0..n {
        let mut s = 0i64;
        for k in 0..n { s += a[i * n + k] * b[k * n + j]; }
        c[i * n + j] = s;
    } }
    let mut chk = 0i64;
    for i in 0..n { for j in 0..n { chk += c[i * n + j] * (i + j + 1) as i64; } }
    println!("chk 1 {:020}", chk);
}
