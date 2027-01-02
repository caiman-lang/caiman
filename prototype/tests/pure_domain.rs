//! A pure call can transform local values, but cannot observe the host.
mod common;
use caiman_driver::run_source;
use std::fs;
use std::process::Command;

fn rejects(src: &str, code: &str) {
    let errors = run_source(src)
        .err()
        .expect("expected a diagnostic")
        .join("\n");
    assert!(errors.contains(code), "{src}\n{errors}");
}

#[test]
fn host_operations_are_not_pure_even_without_effects() {
    for op in [
        "print(1)",
        "eprint(1)",
        "log(1)",
        "arg(0)",
        "exit(0)",
        "raw_input()",
        "raw_line()",
        "channel(2)",
        "try_recv(0)",
        "cancel(0)",
        "now()",
    ] {
        rejects(
            &format!("@pure fn check() {{ {op}; }} fn main() {{}}"),
            "E0301",
        );
    }
    rejects(
        "struct Boxed[T] { x:T } @pure fn bad[T](a: Boxed[T]): Int { print(1); 1 } fn main() {}",
        "E0301",
    );
    rejects("@pure fn check() with Disk {} fn main() {}", "E0301");
    rejects("@pure(x: true) fn main() {}", "E0707");
    rejects("@pure struct Bad { x: Int } fn main() {}", "E0707");
    rejects("@pure enum Bad { X } fn main() {}", "E0707");
}

#[test]
fn follows_calls_and_trait_contracts() {
    rejects(
        "fn observe() { print(42); } fn helper() { observe(); } @pure fn main() { helper(); }",
        "E0301",
    );
    rejects("@pure trait Read { fn get(self): Int; } struct S { x: Int } impl Read for S { fn get(self): Int { print(1); self.x } } fn main() {}", "E0301");
    rejects("fn noisy(x: Int): Int { print(x); x } registry R: Registry[Int, fn(Int): Int] { 1 => noisy }; @pure fn main() { R.call(1, 3); }", "E0301");
}

fn run(name: &str, src: &str, manifest: &str, args: &[&str], ok: bool) -> String {
    let dir = common::private_dir(&std::env::temp_dir(), &format!("cm-pure-{name}"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("main.cm"), src).unwrap();
    fs::write(
        dir.join("caiman.toml"),
        format!("package = \"domain\"\nlayer = 4\n{manifest}\n"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .args(args)
        .arg(dir.join("main.cm"))
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), ok, "{text}");
    text
}

#[test]
fn opt_in_is_audited_and_preserves_local_mutation() {
    let src =
        "@pure fn evolve(x: Int): Int { var y = x; y = y + 1; y } fn main() { print(evolve(41)); }";
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        assert!(run("local", src, "", args, true).contains("42"));
    }
    let out = run("manifest", src, "pure_domain = true", &[], false);
    assert!(out.contains("E0301"), "{out}");
    let out = run(
        "audit",
        "@pure fn value(): Int { 1 } fn main() {}",
        "pure_domain = true",
        &["--audit", "--json"],
        true,
    );
    assert!(
        out.contains("pure_domain") && out.contains("@pure"),
        "{out}"
    );
}
#[test]
fn conversions_and_dynamic_dispatch_are_edges() {
    let src = r#"enum A { Bad }
impl Error for A { code: "E_A", retryable: false, personal: false }
enum B { Inner(A) }
impl Error for B { code: "E_B", retryable: false, personal: false }
impl Convert[A,B] for A { fn convert(self): B { print(1); B::Inner(self) } }
fn read(): Result[A, Int] { Err(A::Bad) }
@pure fn transform(): Result[B,Int] { let x = read()?; Ok(x) }
fn main() {}"#;
    rejects(src, "E0301");
    assert!(run_source(&src.replace("print(1);", "")).is_ok());
    rejects("trait Port { fn count(borrow self): Int; } struct X { n: Int } impl Port for X { fn count(borrow self): Int { print(1); self.n } } @pure fn read(p: borrow dyn Port): Int { p.count() } fn main() {}", "E0301");
}

#[test]
fn nonblocking_select_and_unrelated_methods() {
    rejects("@pure fn read(ch: Channel[Int]): Int { select { x <- recv(ch) => x, default => 0 } } fn main() {}", "E0301");
    let src = r#"
trait A { fn count(borrow self): Int; }
trait B { fn count(borrow self): Int; }
struct X { x: Int }
struct Y { y: Int }
impl A for X { fn count(borrow self): Int { self.x } }
impl B for Y { fn count(borrow self): Int { print(1); self.y } }
@pure fn read(x: borrow dyn A): Int { x.count() }
fn main() { print(read(X { x: 2 })); }
"#;
    assert!(run_source(src)
        .unwrap()
        .trace
        .iter()
        .any(|s| s.ends_with("prints: 2")));
}
