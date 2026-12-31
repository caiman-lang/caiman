// Tier D fanin, Rust twin (k OS threads, one sync_channel(1)). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: k n
use std::sync::mpsc::sync_channel;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let k: i64 = a.get(1).map_or(1, |s| s.parse().unwrap());
    let n: i64 = a.get(2).map_or(250000, |s| s.parse().unwrap());
    let (tx, rx) = sync_channel::<i64>(1);
    let mut hs = Vec::new();
    for j in 0..k {
        let t = tx.clone();
        hs.push(std::thread::spawn(move || { for m in 1..=n { t.send(j * n + m).unwrap(); } }));
    }
    drop(tx);
    let mut sum = 0i64;
    for _ in 0..k * n { sum += rx.recv().unwrap(); }
    for h in hs { h.join().unwrap(); }
    println!("chk 1 {:020}", sum);
}
