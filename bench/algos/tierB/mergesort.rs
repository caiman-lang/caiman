// Tier B mergesort, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
// Top-down on half-open ranges, one auxiliary Vec<i64> allocated once (same algorithm and data layout as the Caiman source).
fn msort(a: &mut Vec<i64>, t: &mut Vec<i64>, lo: usize, hi: usize) {
    if hi - lo >= 2 {
        let mid = (lo + hi) / 2;
        msort(a, t, lo, mid);
        msort(a, t, mid, hi);
        let (mut i, mut j, mut k) = (lo, mid, lo);
        while k < hi {
            let take_left = i < mid && (j >= hi || a[i] <= a[j]);
            if take_left {
                t[k] = a[i];
                i += 1;
            } else {
                t[k] = a[j];
                j += 1;
            }
            k += 1;
        }
        for c in lo..hi {
            a[c] = t[c];
        }
    }
}
fn main() {
    let n: usize = std::env::args().nth(1).map_or(500000, |s| s.parse().unwrap());
    let mut a: Vec<i64> = vec![0; n];
    let mut t: Vec<i64> = vec![0; n];
    let mut x: i64 = 12345;
    for i in 0..n {
        x = (x * 1103515245 + 12345) % 2147483648;
        a[i] = x % 1048576;
    }
    msort(&mut a, &mut t, 0, n);
    let mut chk: i64 = 0;
    for (i, v) in a.iter().enumerate() {
        chk += *v * (i as i64 + 1);
    }
    println!("chk 1 {:020}", chk);
}
