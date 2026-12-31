// gap g17 (B-1013, lane 426): NaN bits on this host, Rust side (the interpreter is Rust). Not run by test_gaps.py; see docs/design/FLOAT_BITS.md.
// Build and run: rustc -C opt-level=0 g17_nan_bits.rs -o /tmp/g17r0 && /tmp/g17r0   (and opt-level=3); one line per expression, same as g17_nan_bits.c.
use std::hint::black_box;

fn show(n: u32, name: &str, x: f64) {
    println!("{} {} {:016x}", n, name, x.to_bits());
}

fn main() {
    let vz: f64 = black_box(0.0);
    let vm: f64 = black_box(-1.0);
    show(1, "0.0/0.0 constant", 0.0_f64 / 0.0_f64);
    show(2, "0.0/0.0 volatile zero", 0.0_f64 / vz);
    show(3, "-(0.0/0.0) constant", -(0.0_f64 / 0.0_f64));
    show(4, "inf-inf constant", f64::INFINITY - f64::INFINITY);
    show(5, "sqrt(-1.0)", vm.sqrt());
    show(6, "library f64::NAN", f64::NAN);
}
