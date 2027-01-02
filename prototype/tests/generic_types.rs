//! Instantiating a data type should behave like writing its concrete fields by hand.
mod common;
use std::{fs, process::Command};

fn run(name: &str, source: &str, args: &[&str]) -> Result<String, String> {
    let path = common::private_dir(&std::env::temp_dir(), "generic_types").join(format!("{name}.cm"));
    fs::write(&path, source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .args(args)
        .arg(&path)
        .output()
        .unwrap();
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

#[test]
fn specializations_are_shared_and_c_identifiers_are_portable() {
    let source = r#"
struct Page[T] { first: T }
enum Answer[E, T] { Good(T), Bad(E) }
fn page[T](x: T): Page[T] { Page[T] { first: x } }
fn read(x: Answer[Bool, Page[Int]]): Int {
    match x { Good(p) => p.first, Bad(_) => 0 }
}
fn main() {
    let p: Page[Int] = page[Int](42);
    print(read(Answer[Bool, Page[Int]]::Good(p)));
}
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("page", source, args).unwrap().trim(), "42");
    }
    for args in [&["--emit-c"][..], &["--emit-c", "--from-mir"]] {
        let c = run("page", source, args).unwrap();
        assert!(c.contains("S_Page__Int"));
        assert!(!c.contains('$'));
    }
}

#[test]
fn generic_trait_and_impl() {
    let source = r#"
struct Value[T] { inner: T }
trait Get[T] { fn fetch(borrow self): T; }
impl[T] Get[T] for Value[T] { fn fetch(borrow self): T { self.inner } }
fn main() { let x = Value[Int] { inner: 42 }; print(x.fetch()); }
"#;
    assert_eq!(run("get", source, &[]).unwrap().trim(), "42");
}

#[test]
fn checks_apply_after_substitution() {
    for (i, (src, code)) in [
        ("struct Boxed[F[_]] { x: Int }", "E0601"),
        ("struct Unused[T] { x: Missing }", "E1402"),
        ("enum Unused[T] { Has(Missing) }", "E1402"),
        ("resource type Foo[T] closes Missing { n: T, on_unwind(self) { discard self.close(); } }", "E0501"),
        (
            "trait Readable {} struct Boxed[T: Readable] { x: T } fn fail(x: Boxed[Int]) {}",
            "E0601",
        ),
        ("struct Boxed[T: Send] { x: T } fn fail(x: Boxed[Cell[Int]]) {}", "E0401"),
        ("trait Show {} impl[T] Show for Vec[T] {} impl Show for Vec[Int] {}", "E0603"),
        (
            "trait Show {} struct Pair[A,B] { a: A, b: B } impl[X] Show for Pair[X,Int] {} impl[Y] Show for Pair[Bool,Y] {}",
            "E0603",
        ),
        ("resource type Ticket[T] closes Err { field: T }", "E0805"),
        ("struct Boxed[T] { x: T } fn bad(x: Boxed[Bytes]) {}", "E0109"),
        ("unique type Bag[T] { xs: Vec[T] } fn bad(x: borrow Bag[Bytes]) {}", "E0111"),
        ("struct Inf[T] { x: Inf[Option[T]] } fn bad(x: Inf[Int]) {}", "E0108"),
        (
            "trait Test {} struct A[T] { x: T } impl[T] Test for A[T] {} impl Test for A[Int] {}",
            "E0603",
        ),
    ]
    .iter()
    .enumerate()
    {
        let err = run(&format!("bad{i}"), &format!("{src}\nfn main() {{}}"), &["--emit-c"]).unwrap_err();
        assert!(err.contains(code), "{code}: {err}");
    }
}

#[test]
fn constructors_in_generic_bodies_also_specialize() {
    let src = r#"
struct X[T] { x: T }
fn do_it[T](a: T): T { let x = X[T] { x: a }; x.x }
fn main() { print(do_it[Int](1)); print(do_it[Bool](true)); }
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("local", src, args).unwrap().trim(), "1\ntrue");
    }
}
