// Tier D ping-pong, Rust twin (two OS threads, sync_channel(1)). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
use std::sync::mpsc::sync_channel;
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(1000000, |s| s.parse().unwrap());
    let (atx, arx) = sync_channel::<i64>(1);
    let (btx, brx) = sync_channel::<i64>(1);
    let h = std::thread::spawn(move || { for _ in 0..n { let v = arx.recv().unwrap(); btx.send(v + 1).unwrap(); } });
    let mut sum = 0i64;
    for i in 0..n { atx.send(i).unwrap(); sum += brx.recv().unwrap(); }
    h.join().unwrap();
    println!("chk 1 {:020}", sum);
}
