// A two-worker test: it expects worker 1's report to arrive first. The result depends on which
// thread sends first, which the OS scheduler decides.
use std::process;
use std::sync::mpsc;
use std::thread;

fn main() {
    let (tx, rx) = mpsc::channel::<i64>();
    let tx2 = tx.clone();
    let h1 = thread::spawn(move || tx.send(1).unwrap());
    let h2 = thread::spawn(move || tx2.send(2).unwrap());
    let first = rx.recv().unwrap();
    let second = rx.recv().unwrap();
    h1.join().unwrap();
    h2.join().unwrap();
    if first != 1 {
        eprintln!("FAIL: expected worker 1 first, got {} then {}", first, second);
        process::exit(1);
    }
    println!("PASS: worker 1 first");
}
