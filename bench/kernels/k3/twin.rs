// K3 channel ping-pong, Rust twin of k3/kernel.cm (frozen; same exchange, same output line).
// Two variants, both printed with their label:
//   same   : single thread, two VecDeques used as the channels (baseline: no threads, no blocking).
//   mpsc   : two threads, std::sync::mpsc::sync_channel(1) in each direction (the real hand-off cost).
// Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64 -o k3_twin twin.rs
// Args: <rounds> <same|mpsc>. Rounds = round trips; 2 * rounds messages.
use std::collections::VecDeque;
use std::env;
use std::sync::mpsc::sync_channel;
use std::thread;

fn run_same(rounds: u64) -> u64 {
    let mut ping: VecDeque<u64> = VecDeque::with_capacity(1);
    let mut pong: VecDeque<u64> = VecDeque::with_capacity(1);
    let mut sum = 0u64;
    for i in 0..rounds {
        ping.push_back(i);
        let v = ping.pop_front().unwrap();
        pong.push_back(v + 1);
        let r = pong.pop_front().unwrap();
        sum += r;
    }
    sum
}

fn run_mpsc(rounds: u64) -> u64 {
    let (ping_tx, ping_rx) = sync_channel::<u64>(1);
    let (pong_tx, pong_rx) = sync_channel::<u64>(1);
    let ponger = thread::spawn(move || {
        for _ in 0..rounds {
            let v = ping_rx.recv().unwrap();
            pong_tx.send(v + 1).unwrap();
        }
    });
    let mut sum = 0u64;
    for i in 0..rounds {
        ping_tx.send(i).unwrap();
        sum += pong_rx.recv().unwrap();
    }
    ponger.join().unwrap();
    sum
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: k3_twin <rounds> <same|mpsc>");
        std::process::exit(2);
    }
    let rounds: u64 = args[1].parse().expect("rounds must be an integer");
    let sum = match args[2].as_str() {
        "same" => run_same(rounds),
        "mpsc" => run_mpsc(rounds),
        other => {
            eprintln!("unknown variant {}", other);
            std::process::exit(2);
        }
    };
    println!("chk 1 {:020}", sum);
}
