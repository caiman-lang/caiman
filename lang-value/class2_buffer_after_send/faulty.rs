// A producer builds a batch buffer, sends it to the flusher thread, then reads its length.
use std::sync::mpsc;
use std::thread;

fn main() {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let (done_tx, done_rx) = mpsc::channel::<usize>();
    let flusher = thread::spawn(move || {
        let batch = rx.recv().unwrap();
        done_tx.send(batch.len()).unwrap();
    });
    let mut batch = vec![0u8; 64];
    batch[0] = 7;
    tx.send(batch).unwrap();
    println!("producer: batch has {} bytes", batch.len());
    let n = done_rx.recv().unwrap();
    flusher.join().unwrap();
    println!("flushed {}", n);
}
