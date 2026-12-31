// K0 binary trees, Rust twin (lane 065, notes only). Plain Box, depth from argv (default 16).
enum Tree { Leaf, Node(Box<Tree>, i64, Box<Tree>) }
fn build(d: i64) -> Tree { if d == 0 { Tree::Leaf } else { Tree::Node(Box::new(build(d - 1)), d, Box::new(build(d - 1))) } }
fn sum(t: &Tree) -> i64 { match t { Tree::Leaf => 0, Tree::Node(l, v, r) => sum(l) + v + sum(r) } }
fn main() {
    let d: i64 = std::env::args().nth(1).map_or(16, |s| s.parse().unwrap());
    println!("chk 1 {:020}", sum(&build(d)));
}
