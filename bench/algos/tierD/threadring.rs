// Tier D thread-ring, Rust twin (503 OS threads, sync_channel(1)). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(1000000, |s| s.parse().unwrap());
    const R: usize = 503;
    let mut txs: Vec<SyncSender<i64>> = Vec::new();
    let mut rxs: Vec<Option<Receiver<i64>>> = Vec::new();
    for _ in 0..R { let (t, r) = sync_channel(1); txs.push(t); rxs.push(Some(r)); }
    let (rtx, rrx) = sync_channel::<i64>(1);
    for i in 0..R {
        let rx = rxs[i].take().unwrap();
        let out = txs[(i + 1) % R].clone();
        let rtx = rtx.clone();
        std::thread::spawn(move || loop {
            let t = match rx.recv() { Ok(t) => t, Err(_) => return };
            if t == 0 { rtx.send(i as i64 + 1).unwrap(); return; }
            if out.send(t - 1).is_err() { return; }
        });
    }
    txs[0].send(n).unwrap();
    println!("chk 1 {:020}", rrx.recv().unwrap());
    std::process::exit(0);
}
