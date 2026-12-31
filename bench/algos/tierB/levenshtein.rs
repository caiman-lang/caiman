// Tier B levenshtein, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: L P
fn min2(a: i64, b: i64) -> i64 { if a < b { a } else { b } }

fn lev(d: &mut [i64], s: &[i64], t: &[i64], l: usize) -> i64 {
    for j in 0..=l { d[j] = j as i64; }
    for i in 1..=l {
        let cur = (i % 2) * (l + 1);
        let prev = ((i - 1) % 2) * (l + 1);
        d[cur] = i as i64;
        for k in 1..=l {
            let cost = if s[i - 1] == t[k - 1] { 0 } else { 1 };
            let up = d[prev + k] + 1;
            let left = d[cur + k - 1] + 1;
            let diag = d[prev + k - 1] + cost;
            d[cur + k] = min2(min2(up, left), diag);
        }
    }
    d[(l % 2) * (l + 1) + l]
}

fn main() {
    let l: usize = std::env::args().nth(1).map_or(2000, |s| s.parse().unwrap());
    let p: usize = std::env::args().nth(2).map_or(5, |s| s.parse().unwrap());
    let mut s = vec![0i64; l];
    let mut t = vec![0i64; l];
    let mut d = vec![0i64; 2 * (l + 1)];
    let mut x: i64 = 12345;
    let mut total = 0i64;
    for _ in 0..p {
        for i in 0..l { x = (x * 1103515245 + 12345) % 2147483648; s[i] = (x / 65536) % 4; }
        for i in 0..l { x = (x * 1103515245 + 12345) % 2147483648; t[i] = (x / 65536) % 4; }
        total += lev(&mut d, &s, &t, l);
    }
    println!("chk 1 {:020}", total);
}
