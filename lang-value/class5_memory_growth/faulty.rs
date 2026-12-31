// A request handler keeps each request's 64 KiB reply buffer in a Vec that is never trimmed.
// Retained memory grows with traffic: 300 requests hold about 19 MB.
use std::sync::{Arc, Mutex};
use std::thread;

struct Audit {
    parked: Vec<Vec<u8>>,
}

fn handle_requests(n: usize, audit: Arc<Mutex<Audit>>) {
    for _ in 0..n {
        let reply = vec![0u8; 65536];
        audit.lock().unwrap().parked.push(reply);
    }
}

fn main() {
    let audit = Arc::new(Mutex::new(Audit { parked: Vec::new() }));
    let a2 = Arc::clone(&audit);
    thread::spawn(move || handle_requests(300, a2)).join().unwrap();
    println!("handled 300 requests; parked {} buffers", audit.lock().unwrap().parked.len());
}
