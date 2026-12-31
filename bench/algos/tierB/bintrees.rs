// Tier B bintrees, Rust twin (Box nodes). Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: n
enum Tree { Node(Box<Tree>, Box<Tree>), Leaf }
fn make(d: i64) -> Tree { if d == 0 { Tree::Leaf } else { Tree::Node(Box::new(make(d - 1)), Box::new(make(d - 1))) } }
fn check(t: &Tree) -> i64 { match t { Tree::Node(l, r) => 1 + check(l) + check(r), Tree::Leaf => 1 } }
fn main() {
    let n: i64 = std::env::args().nth(1).map_or(14, |s| s.parse().unwrap());
    let mut total = 0i64;
    let mut d = 4;
    while d <= n {
        for _ in 0..(1i64 << (n - d + 4)) { total += check(&make(d)); }
        d += 2;
    }
    println!("chk 1 {:020}", total);
}
