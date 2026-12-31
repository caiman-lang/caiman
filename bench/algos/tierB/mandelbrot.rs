// Tier B mandelbrot, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn inside(cr: f64, ci: f64) -> bool {
    let (mut zr, mut zi) = (0.0f64, 0.0f64);
    for _ in 0..50 {
        let t = zr * zr - zi * zi + cr;
        zi = 2.0 * zr * zi + ci;
        zr = t;
        if zr * zr + zi * zi > 4.0 { return false; }
    }
    true
}
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(800, |s| s.parse().unwrap());
    let mut count = 0i64;
    for y in 0..n { for x in 0..n {
        if inside(2.0 * x as f64 / n as f64 - 1.5, 2.0 * y as f64 / n as f64 - 1.0) { count += 1; }
    } }
    println!("chk 1 {:020}", count);
}
