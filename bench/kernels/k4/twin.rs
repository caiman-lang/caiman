// K4 read-and-pick, Rust twin of k4/kernel_a.cm, kernel_b.cm, kernel_c.cm (frozen; same records, same fold,
// same output lines). Modes:
//   a : read the whole file into a Vec<u8>, pick the fields into a result Vec<u8>, drop the file buffer.
//   b : read in 1 MiB chunks into one reused buffer, pick straight into the result Vec<u8>.
//   c : read the whole file into a Vec<u8>, pick and fold without a result buffer (views).
// Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64 -o k4_twin twin.rs
// Args: <path> <a|b|c> [verify]. With verify (modes a and b): fold the result buffer as "chk 2" too.
use std::env;
use std::fs::File;
use std::io::Read;

const M: u64 = 1_000_000_007;
const REC: usize = 64;
const PICK: usize = 12; // 4-byte key + 8-byte value
const CHUNK: usize = 1 << 20;

fn fold(cs: u64, key: u64, value: u64) -> u64 {
    let a = cs * 1_000_003 + key;
    let b = a % M;
    let c = b * 1_000_003 + value % M;
    c % M
}

/// Fold the picked fields of a block of records, in record order.
fn fold_records(cs: &mut u64, recs: &[u8]) {
    for r in recs.chunks_exact(REC) {
        let key = u32::from_be_bytes(r[0..4].try_into().unwrap()) as u64;
        let value = u64::from_be_bytes(r[4..12].try_into().unwrap());
        *cs = fold(*cs, key, value);
    }
}

fn pick_into(result: &mut [u8], rp: &mut usize, recs: &[u8]) {
    for r in recs.chunks_exact(REC) {
        result[*rp..*rp + 4].copy_from_slice(&r[0..4]);
        result[*rp + 4..*rp + PICK].copy_from_slice(&r[4..12]);
        *rp += PICK;
    }
}

fn fold_result(result: &[u8]) -> u64 {
    let mut back = 0u64;
    for p in result.chunks_exact(PICK) {
        let key = u32::from_be_bytes(p[0..4].try_into().unwrap()) as u64;
        let value = u64::from_be_bytes(p[4..12].try_into().unwrap());
        back = fold(back, key, value);
    }
    back
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: k4_twin <path> <a|b|c> [verify]");
        std::process::exit(2);
    }
    let verify = args.get(3).map(|s| s == "verify").unwrap_or(false);
    let mut file = File::open(&args[1]).expect("cannot open input");
    let size = file.metadata().expect("cannot stat input").len() as usize;
    let nrec = size / REC;
    let mut cs = 0u64;

    match args[2].as_str() {
        "a" => {
            let mut result = vec![0u8; nrec * PICK];
            {
                let mut big = vec![0u8; size];
                file.read_exact(&mut big).expect("read failed");
                let mut rp = 0usize;
                fold_records(&mut cs, &big);
                pick_into(&mut result, &mut rp, &big);
            }
            println!("chk 1 {:020}", cs);
            if verify {
                println!("chk 2 {:020}", fold_result(&result));
            }
        }
        "b" => {
            let mut result = vec![0u8; nrec * PICK];
            let mut chunk = vec![0u8; CHUNK];
            let mut rp = 0usize;
            let mut left = size;
            while left > 0 {
                let want = left.min(CHUNK);
                file.read_exact(&mut chunk[..want]).expect("read failed");
                fold_records(&mut cs, &chunk[..want]);
                pick_into(&mut result, &mut rp, &chunk[..want]);
                left -= want;
            }
            println!("chk 1 {:020}", cs);
            if verify {
                println!("chk 2 {:020}", fold_result(&result));
            }
        }
        "c" => {
            let mut big = vec![0u8; size];
            file.read_exact(&mut big).expect("read failed");
            fold_records(&mut cs, &big);
            println!("chk 1 {:020}", cs);
        }
        other => {
            eprintln!("unknown mode {}", other);
            std::process::exit(2);
        }
    }
}
