// Tier A fannkuch, Rust twin (fannkuch-redux from its public description). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
fn main() {
    let n: usize = std::env::args().nth(1).map_or(10, |s| s.parse().unwrap());
    let mut perm1: Vec<usize> = (0..n).collect();
    let mut perm = vec![0usize; n];
    let mut count = vec![0usize; n];
    let (mut maxflips, mut checksum, mut perm_count) = (0i64, 0i64, 0i64);
    let mut r = n;
    loop {
        while r != 1 { count[r - 1] = r; r -= 1; }
        perm.copy_from_slice(&perm1);
        let mut f = 0i64;
        let mut first = perm[0];
        while first != 0 {
            perm[..=first].reverse();
            f += 1;
            first = perm[0];
        }
        if f > maxflips { maxflips = f; }
        checksum += if perm_count % 2 == 0 { f } else { -f };
        loop {
            if r == n { println!("chk 1 {:020}", checksum * 100 + maxflips); return; }
            let p0 = perm1[0];
            for j in 0..r { perm1[j] = perm1[j + 1]; }
            perm1[r] = p0;
            count[r] -= 1;
            if count[r] > 0 { break; }
            r += 1;
        }
        perm_count += 1;
    }
}
