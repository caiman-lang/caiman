// Tier C dispatch, Rust twin with three variants chosen by the second argument: 0 closed enum + match, 1 trait objects (Box<dyn Op>), 2 fn pointers.
// Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n [mode]
#[derive(Clone, Copy)] enum Op { Add1, Mul3, Xor5, Half }
fn apply(op: Op, x: i64) -> i64 { match op { Op::Add1 => x + 1, Op::Mul3 => (x * 3) % 1000003, Op::Xor5 => x ^ 5, Op::Half => x / 2 + 7 } }
trait Apply { fn go(&self, x: i64) -> i64; }
struct A1; struct M3; struct X5; struct H;
impl Apply for A1 { fn go(&self, x: i64) -> i64 { x + 1 } }
impl Apply for M3 { fn go(&self, x: i64) -> i64 { (x * 3) % 1000003 } }
impl Apply for X5 { fn go(&self, x: i64) -> i64 { x ^ 5 } }
impl Apply for H { fn go(&self, x: i64) -> i64 { x / 2 + 7 } }
fn f_add1(x: i64) -> i64 { x + 1 }
fn f_mul3(x: i64) -> i64 { (x * 3) % 1000003 }
fn f_xor5(x: i64) -> i64 { x ^ 5 }
fn f_half(x: i64) -> i64 { x / 2 + 7 }
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n: i64 = a.get(1).map_or(10000000, |s| s.parse().unwrap());
    let mode: i64 = a.get(2).map_or(0, |s| s.parse().unwrap());
    let ops = [Op::Add1, Op::Mul3, Op::Xor5, Op::Half];
    let objs: Vec<Box<dyn Apply>> = vec![Box::new(A1), Box::new(M3), Box::new(X5), Box::new(H)];
    let fns: [fn(i64) -> i64; 4] = [f_add1, f_mul3, f_xor5, f_half];
    let mut x = 1i64;
    for i in 0..n {
        let k = (i % 4) as usize;
        x = match mode { 0 => apply(ops[k], x), 1 => objs[k].go(x), _ => fns[k](x) };
    }
    println!("chk 1 {:020}", x);
}
