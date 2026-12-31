// K5 dispatch, Rust twin of kernel_match.cm (enum + match) and of the Box<dyn> variant (sealed-style dispatch through
// a vtable). Same arithmetic and checksum line as the Caiman kernels. Build: rustc -C opt-level=3 -C target-cpu=x86-64
// --edition 2021 -o k5_twin twin.rs.
// Args: <sorted|shuffled> <N> <enum|dyn|registry>. Output: "chk 1 <20 digits>".
// registry (lane 035 S6): a dense table of three fn pointers indexed by the key, one checked lookup per call (the Caiman
// registry is the same table as a match of direct calls, with an Option result).
use std::env;
use std::hint::black_box;

#[derive(Clone, Copy)]
enum Sel {
    A,
    B(i64),
    C(i64),
}

fn apply_enum(s: Sel, acc: i64) -> i64 {
    match s {
        Sel::A => acc + 1,
        Sel::B(x) => acc + 2 * x,
        Sel::C(x) => acc + 3 * x,
    }
}

trait Op {
    fn apply(&self, x: i64, acc: i64) -> i64;
}

struct OA;
struct OB;
struct OC;

impl Op for OA {
    fn apply(&self, _x: i64, acc: i64) -> i64 {
        acc + 1
    }
}

impl Op for OB {
    fn apply(&self, x: i64, acc: i64) -> i64 {
        acc + 2 * x
    }
}

impl Op for OC {
    fn apply(&self, x: i64, acc: i64) -> i64 {
        acc + 3 * x
    }
}

// The three operations of the registry variant (the same arithmetic as the Caiman registry entries).
fn op_a(_x: i64, acc: i64) -> i64 {
    acc + 1
}
fn op_b(x: i64, acc: i64) -> i64 {
    acc + 2 * x
}
fn op_c(x: i64, acc: i64) -> i64 {
    acc + 3 * x
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: k5_twin <sorted|shuffled> <N> <enum|dyn|registry>");
        std::process::exit(2);
    }
    let shuffled = match args[1].as_str() {
        "shuffled" => true,
        "sorted" => false,
        _ => panic!("order must be sorted or shuffled"),
    };
    let n: i64 = args[2].parse().expect("N must be an integer");
    let block = (n + 2) / 3;

    let selector = |i: i64| -> i64 {
        if shuffled {
            let p = i * 2654435761 + 7;
            let q = p - (p / 2000003) * 2000003;
            q - (q / 3) * 3
        } else {
            i / block
        }
    };

    let mut acc: i64 = 0;
    match args[3].as_str() {
        "enum" => {
            let mut i: i64 = 0;
            while i < n {
                let k = selector(i);
                let s = match k {
                    0 => Sel::A,
                    1 => Sel::B(i),
                    _ => Sel::C(i),
                };
                acc = apply_enum(black_box(s), acc);
                i += 1;
            }
        }
        "dyn" => {
            let ops: Vec<Box<dyn Op>> = vec![Box::new(OA), Box::new(OB), Box::new(OC)];
            let mut i: i64 = 0;
            while i < n {
                let k = selector(i) as usize;
                let ops = black_box(&ops);
                acc = ops[k].apply(i, acc);
                i += 1;
            }
        }
        "registry" => {
            // Dense table: fn pointers, indexed by the key with a bounds check; a missing key does nothing.
            let table: [fn(i64, i64) -> i64; 3] = [op_a, op_b, op_c];
            let mut i: i64 = 0;
            while i < n {
                let k = selector(i);
                if k >= 0 && (k as usize) < table.len() {
                    acc = table[k as usize](black_box(i), acc);
                }
                i += 1;
            }
        }
        _ => panic!("variant must be enum, dyn or registry"),
    }
    println!("chk 1 {:020}", acc);
}
