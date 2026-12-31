// Tier B bfs-dijkstra, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: V D R
fn sift_up(h: &mut [i64], i0: usize) {
    let mut i = i0;
    while i > 0 {
        let p = (i - 1) / 2;
        if h[p] > h[i] { h.swap(p, i); i = p; } else { break; }
    }
}

fn sift_down(h: &mut [i64], n: usize) {
    let mut i = 0usize;
    loop {
        let l = 2 * i + 1;
        if l >= n { break; }
        let mut c = l;
        if l + 1 < n && h[l + 1] < h[l] { c = l + 1; }
        if h[c] < h[i] { h.swap(c, i); i = c; } else { break; }
    }
}

fn bfs(s: usize, d: usize, dst: &[i64], dist: &mut [i64], q: &mut [i64]) -> i64 {
    for x in dist.iter_mut() { *x = -1; }
    dist[s] = 0;
    q[0] = s as i64;
    let (mut head, mut tail) = (0usize, 1usize);
    while head < tail {
        let u = q[head] as usize;
        head += 1;
        for e in 0..d {
            let w = dst[u * d + e] as usize;
            if dist[w] < 0 {
                dist[w] = dist[u] + 1;
                q[tail] = w as i64;
                tail += 1;
            }
        }
    }
    let mut sum = 0i64;
    for x in dist.iter() { if *x >= 0 { sum += *x; } }
    sum
}

fn dijkstra(s: usize, d: usize, dst: &[i64], wt: &[i64], best: &mut [i64], h: &mut [i64]) -> i64 {
    for x in best.iter_mut() { *x = -1; }
    best[s] = 0;
    h[0] = s as i64;
    let mut hn = 1usize;
    while hn > 0 {
        let k = h[0];
        hn -= 1;
        if hn > 0 {
            h[0] = h[hn];
            sift_down(h, hn);
        }
        let dd = k / 1048576;
        let u = (k % 1048576) as usize;
        if dd <= best[u] {
            for e in 0..d {
                let v = dst[u * d + e] as usize;
                let nd = dd + wt[u * d + e];
                if best[v] < 0 || nd < best[v] {
                    best[v] = nd;
                    h[hn] = nd * 1048576 + v as i64;
                    sift_up(h, hn);
                    hn += 1;
                }
            }
        }
    }
    let mut sum = 0i64;
    for x in best.iter() { if *x >= 0 { sum += *x; } }
    sum
}

fn main() {
    let v: usize = std::env::args().nth(1).map_or(20000, |s| s.parse().unwrap());
    let d: usize = std::env::args().nth(2).map_or(8, |s| s.parse().unwrap());
    let r: usize = std::env::args().nth(3).map_or(20, |s| s.parse().unwrap());
    let mut dst = vec![0i64; v * d];
    let mut wt = vec![0i64; v * d];
    let mut x: i64 = 12345;
    for u in 0..v {
        for e in 0..d {
            x = (x * 1103515245 + 12345) % 2147483648;
            dst[u * d + e] = (x / 16) % (v as i64);
            x = (x * 1103515245 + 12345) % 2147483648;
            wt[u * d + e] = (x / 16) % 100 + 1;
        }
    }
    let mut dist = vec![-1i64; v];
    let mut q = vec![0i64; v];
    let mut best = vec![-1i64; v];
    let mut h = vec![0i64; v * d + 1];
    let (mut bsum, mut dsum) = (0i64, 0i64);
    for s in 0..r {
        bsum += bfs(s, d, &dst, &mut dist, &mut q);
        dsum += dijkstra(s, d, &dst, &wt, &mut best, &mut h);
    }
    println!("chk 1 {:020}", bsum * 10000000000 + dsum);
}
