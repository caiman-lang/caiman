//! Constant patterns, module-qualified types and non-consuming tag tests.
mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn program(src: &str) -> PathBuf {
    let dir = common::private_dir(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scratch/match_const_switch")
            .as_path(),
        "case",
    );
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = dir.join(
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string(),
    );
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("main.cm");
    fs::write(&path, src).unwrap();
    path
}

fn run(path: &Path, flags: &[&str], ok: bool) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_caiman-proto"));
    cmd.args(flags).arg(path);
    let o = common::output_within(&mut cmd, common::scaled(120), "pattern test").unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.success(), ok, "{flags:?} {path:?}: {err}");
    if ok {
        String::from_utf8(o.stdout).unwrap()
    } else {
        err.into_owned()
    }
}

fn parity(path: &Path, expected: &str) {
    for flags in [
        &[][..],
        &["--run-mir"],
        &["--run-c"],
        &["--run-c", "--from-mir"],
    ] {
        assert_eq!(run(path, flags, true).trim(), expected, "{flags:?}");
    }
}

#[test]
fn byte_static_and_integer_cases() {
    let p = program(
        r#"
        static CODE: UInt8 = b'C';
        fn classify(x: UInt8): Int = match x { CODE => 1, 0x42 => 2, b'\n' => 3, 255 => 4, _ => 0 };
        pub fn main() { print(classify(67), classify(66), classify(10), classify(255), classify(0)); }
    "#,
    );
    parity(&p, "1 2 3 4 0");
    for flags in [&["--emit-c"][..], &["--emit-c", "--from-mir"]] {
        let c = run(&p, flags, true);
        assert!(
            c.contains("case 67:") && c.contains("case 255:"),
            "{flags:?}"
        );
    }
}

#[test]
fn boundaries_and_diagnostics() {
    for (ty, lit, code) in [
        ("UInt8", "256", "E0505"),
        ("UInt8", "-1", "E0505"),
        ("Int8", "-129", "E0505"),
        ("Int8", "128", "E0505"),
        ("Int", "b'C', 67", "E1408"),
        ("Int", "CODE, 67", "E1408"),
    ] {
        let arms = lit.replace(", ", " => 1, ");
        let p = program(&format!("static CODE: Int = 67; fn f(x: {ty}): Int = match x {{ {arms} => 1, _ => 0 }}; pub fn main() {{ print(f(0)); }}"));
        let e = run(&p, &[], false);
        assert!(e.contains(code), "{lit}: {e}");
    }
    for lit in ["b''", "b'hi'", "b'猫'", "b'\\xFF'", "b'c"] {
        let e = run(
            &program(&format!("pub fn main() {{ print({lit}); }}")),
            &[],
            false,
        );
        assert!(e.contains("byte literal"), "{lit}: {e}");
    }
}

#[test]
fn nested_is_reads_only() {
    parity(
        Path::new("tests/testing/redteam_tw9/rt1_07a_nested_is_borrow_e0115.cm"),
        "false",
    );
    parity(
        Path::new("tests/testing/redteam_tw9/rt1_07b_nested_is_owned_e0102.cm"),
        "0",
    );
}

#[test]
fn nested_package_rules() {
    let e = run(
        Path::new("tests/testing/redteam_tw9/rt1_04_pkg/app/main.cm"),
        &[],
        false,
    );
    for code in ["E1501", "E0506"] {
        assert!(e.contains(code), "{e}");
    }
}

#[test]
fn qualified_names_and_statics() {
    let p = program(
        r#"
        import left;
        import right;
        fn get(x: left.Pair): Int { let left.Pair { v } = x; v }
        fn number(x: right.Mode): Int = match x { right.Mode::On => 1, right.Mode::Off => 0 };
        fn choose(x: Int): Int = match x { left.CODE => 7, right.CODE => 8, _ => 9 };
        pub fn main() {
            let y: right.Pair = right.Pair { v: 3 };
            print(get(left.Pair { v: 2 }), y.v, number(right.Mode::On), choose(11), choose(12));
        }
    "#,
    );
    for (file, code) in [("left.cm", 11), ("right.cm", 12)] {
        fs::write(
            p.with_file_name(file),
            format!("struct Pair {{ v: Int }} enum Mode {{ On, Off }} static CODE: Int = {code};"),
        )
        .unwrap();
    }
    parity(&p, "2 3 1 7 8");
}

#[test]
fn signed_cases_and_literal_is() {
    let p = program(
        r#"
        fn c(x: Int8): Int { match x { -128 => 1, -2 => 2, 0 => 3, 127 => 4, _ => 0 } }
        fn read(x: UInt8): Bool = x is b'X';
        pub fn main() { print(c(-128), c(-2), c(0), c(127), c(-1), read(88)); }
    "#,
    );
    parity(&p, "1 2 3 4 0 true");
}

#[test]
fn nested_is_reuses_live_payload() {
    let p = program(
        r#"
        unique enum OuterErr { Bad(Bytes), Other }
        impl Error for OuterErr { code: "E_OUT", retryable: false, personal: false }
        fn inspect(r: borrow Result[OuterErr, Bytes]): Bool { r is Err(OuterErr::Bad(_)) }
        pub fn main() {
            let r: Result[OuterErr, Bytes] = Err(OuterErr::Bad(bytes_new(4)));
            print(inspect(r));
            if r is Err(OuterErr::Bad(_)) { print(1); }
            match r {
                Ok(b) => print(bytes_len(b)),
                Err(e) => match e { OuterErr::Bad(b) => print(bytes_len(b)), OuterErr::Other => print(0) },
            }
        }
    "#,
    );
    parity(&p, "true\n1\n4");
}

#[test]
fn qualified_bounds_impl_and_arena() {
    let p = program(
        r#"
        import show;
        import other;
        impl show.Show for show.Point { fn show(borrow self): Int { self.x } }
        fn cost[T: show.Show](x: borrow T): Int { x.show() }
        pub fn main() {
            let p = show.Point { x: 7 };
            print(cost(p));
            arena a { let n = other.Point.new_in(a, x: 5); print(n.x); }
        }
    "#,
    );
    for file in ["show.cm", "other.cm"] {
        fs::write(
            p.with_file_name(file),
            "trait Show { fn show(borrow self): Int; }\nstruct Point { x: Int }",
        )
        .unwrap();
    }
    parity(&p, "7\n5");
}

#[test]
fn qualified_names_are_checked() {
    for name in ["unknown.Pair", "stuff.Missing", "stuff.CODE"] {
        let p = program(&format!(
            "import stuff;\nfn f(x: {name}) {{ print(x); }} pub fn main() {{}}"
        ));
        fs::write(
            p.with_file_name("stuff.cm"),
            "struct Pair { v: Int } static CODE: Int = 7;",
        )
        .unwrap();
        assert!(run(&p, &[], false).contains("E1402"), "{name}");
    }
}
