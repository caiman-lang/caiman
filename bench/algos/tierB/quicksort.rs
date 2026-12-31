// Tier B quicksort, Rust twin (same Hoare scheme). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn qsort(a: &mut [u32], lo: i64, hi: i64) {
    if lo < hi {
        let pivot = a[((lo + hi) / 2) as usize];
        let (mut i, mut j) = (lo, hi);
        while i <= j {
            while a[i as usize] < pivot { i += 1; }
            while a[j as usize] > pivot { j -= 1; }
            if i <= j { a.swap(i as usize, j as usize); i += 1; j -= 1; }
        }
        qsort(a, lo, j);
        qsort(a, i, hi);
    }
}
fn main() {
    let n: usize = std::env::args().nth(1).map_or(200000, |s| s.parse().unwrap());
    let mut a = vec![0u32; n];
    let mut x: i64 = 12345;
    for v in a.iter_mut() { x = (x * 1103515245 + 12345) % 2147483648; *v = (x % 1048576) as u32; }
    qsort(&mut a, 0, n as i64 - 1);
    let mut chk = 0i64;
    for (i, v) in a.iter().enumerate() { chk += *v as i64 * (i as i64 + 1); }
    println!("chk 1 {:020}", chk);
}
