// Tier B heap, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
// Binary min-heap in one Vec<i64> of n (0-based, children 2i+1 and 2i+2): n values pushed one by one, then n pops (same algorithm and data layout as the Caiman source).
fn sift_up(h: &mut Vec<i64>, start: usize) {
    let mut i = start;
    while i > 0 {
        let p = (i - 1) / 2;
        if h[p] > h[i] {
            let tp = h[p];
            h[p] = h[i];
            h[i] = tp;
            i = p;
        } else {
            break;
        }
    }
}
fn sift_down(h: &mut Vec<i64>, size: usize) {
    let mut i = 0;
    loop {
        let c = 2 * i + 1;
        if c >= size {
            break;
        }
        let mut m = c;
        if c + 1 < size && h[c + 1] < h[c] {
            m = c + 1;
        }
        if h[m] < h[i] {
            let ti = h[i];
            h[i] = h[m];
            h[m] = ti;
            i = m;
        } else {
            break;
        }
    }
}
fn main() {
    let n: usize = std::env::args().nth(1).map_or(500000, |s| s.parse().unwrap());
    let mut h: Vec<i64> = vec![0; n];
    let mut x: i64 = 12345;
    let mut size: usize = 0;
    for _ in 0..n {
        x = (x * 1103515245 + 12345) % 2147483648;
        h[size] = x % 1048576;
        sift_up(&mut h, size);
        size += 1;
    }
    let mut chk: i64 = 0;
    for k in 0..n {
        let top = h[0];
        size -= 1;
        h[0] = h[size];
        sift_down(&mut h, size);
        chk += top * (k as i64 + 1);
    }
    println!("chk 1 {:020}", chk);
}
