// Tier C list, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: r
use std::rc::Rc;

type Link = Option<Rc<Element>>;

#[allow(dead_code)]
struct Element {
    val: i64,
    next: Link,
}

fn make_list(n: i64) -> Link {
    if n == 0 { None } else { Some(Rc::new(Element { val: n, next: make_list(n - 1) })) }
}

fn next(l: &Link) -> Link {
    match l {
        Some(e) => e.next.clone(),
        None => None,
    }
}

fn is_shorter_than(x: &Link, y: &Link) -> bool {
    match y {
        None => false,
        Some(yn) => match x {
            None => true,
            Some(xn) => is_shorter_than(&xn.next, &yn.next),
        },
    }
}

fn tail(x: Link, y: Link, z: Link) -> Link {
    if is_shorter_than(&y, &x) {
        let a = tail(next(&x), y.clone(), z.clone());
        let b = tail(next(&y), z.clone(), x.clone());
        let c = tail(next(&z), x, y);
        tail(a, b, c)
    } else {
        z
    }
}

fn length(l: &Link) -> i64 {
    match l {
        Some(e) => 1 + length(&e.next),
        None => 0,
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r: i64 = a.get(1).map_or(1000, |s| s.parse().unwrap());
    let mut total = 0i64;
    for _ in 0..r {
        let res = tail(make_list(15), make_list(10), make_list(6));
        total += length(&res);
    }
    println!("chk 1 {:020}", total);
}
