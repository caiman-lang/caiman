//! Lane 539 (DECISIONS 117.539, B-226, 116.157 V3 and V5): a type in a manifest's `opaque` or `aggregates` list is a name only
//! outside its package (R-VIS-6): a literal, an arena literal, `decode`, a field read or write, a destructuring, a variant or a
//! variant pattern of it in another package, or in the default package, is E0706 on every command; the owner keeps every form.
//! C1 `refuses_*`: each form of the lane refuses on the plain run (the form tests), and the literal and the field read refuse on every
//! command (the command tests). `twin_*`: the same programs without a key print what they print on the base.
//! C2 `accepts_*`: the owner's own uses, naming, holding, printing and comparing stay accepted.
//! C3 `aggregate_*` and `keys_*`: the aggregate rule (D5) and the manifest keys (D4).
//! Generated trees go to `scratch/packages_539/<test name>/` at the repository root (git-ignored) and are removed by each test.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run(args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

/// The output of a run, both streams, without the rule tags (` (R-VIS-6)`): the plain run's printer drops them from a diagnostic, and
/// `test` and `bench` print a front-end error as it comes.
fn untagged(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(" (R-") {
        out.push_str(&rest[..i]);
        match rest[i..].find(')') {
            Some(j) => rest = &rest[i + j + 1..],
            None => {
                rest = &rest[i..];
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn both(o: &Output) -> String {
    untagged(&format!("{}{}", text(&o.stdout), text(&o.stderr)))
}

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

/// A tree directory that is removed when the test ends, whether or not it passed.
struct Tree(PathBuf);

impl std::ops::Deref for Tree {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tree_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("packages_539").join(name)
}

fn path_of(p: &Path) -> String {
    p.to_str().expect("a UTF-8 path").to_string()
}

// ---------- the probe tree: package `bank` (layer 2) with the types, package `app` (layer 3) that uses them ----------

const BANK_SRC: &str = "struct Account { id: Int, balance: Int }\n\
enum Status { Active(Int), Closed }\n\
pub fn open(id: Int): Account { Account { id: id, balance: 0 } }\n\
pub fn funded(id: Int, b: Int): Account { Account { id: id, balance: b } }\n\
pub fn balance(a: borrow Account): Int { a.balance }\n\
pub fn active(n: Int): Status { Status::Active(n) }\n\
pub fn closed(): Status { Status::Closed }\n\
pub fn status_of(a: borrow Account): Status { if a.balance > 0 { Status::Active(a.balance) } else { Status::Closed } }\n\
pub fn code(s: Status): Int { match s { Status::Active(n) => n, Status::Closed => 0 } }\n";
const BANK_EXPOSES: &str = "\"Account\", \"Status\", \"open\", \"funded\", \"balance\", \"active\", \"closed\", \"status_of\", \"code\"";
const KEY: &str = "opaque = [\"Account\", \"Status\"]\n";
const APP_TOML: &str = "package = \"app\"\nlayer = 3\ndepends = [\"bank\"]\nexposes = [\"main\"]\n";

fn bank_toml(key: &str, exposes: &str) -> String {
    format!("package = \"bank\"\nlayer = 2\ndepends = []\n{key}exposes = [{exposes}]\n")
}

/// The probe tree with `key` lines in bank's manifest.
fn tree(name: &str, key: &str) -> Tree {
    let dir = tree_dir(name);
    write_file(&dir.join("bank/caiman.toml"), &bank_toml(key, BANK_EXPOSES));
    write_file(&dir.join("bank/bank.cm"), BANK_SRC);
    write_file(&dir.join("app/caiman.toml"), APP_TOML);
    Tree(dir)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// `app/main.cm`, run plain.
    Main,
    /// `solo.cm` in the tree root, a file with no manifest (the default package).
    Solo,
    /// `app/main.cm` with the violation in a `test` block, run by `caiman-proto test`.
    Test,
}

/// One form of F2: the items and the body of `main` (a `/*V*/ ` marker puts `// V` at the end of its line, the line the error
/// names), the type, the words of the error, and what the program prints when the type is not opaque.
struct Form {
    kind: Kind,
    items: &'static str,
    body: &'static str,
    ty: &'static str,
    want: &'static str,
    out: &'static str,
}


fn mark(raw: &str) -> String {
    raw.lines().map(|l| if l.contains("/*V*/") { format!("{} // V", l.replace("/*V*/ ", "")) } else { l.to_string() }).collect::<Vec<_>>().join("\n") + "\n"
}

fn source(f: &Form) -> String {
    let raw = match f.kind {
        Kind::Test => format!("import bank.bank;\n{}\npub fn main() {{ print(1); }}\ntest \"t\" {{\n{}\n}}\n", f.items, f.body),
        _ => format!("import bank.bank;\n{}\npub fn main() {{\n{}\n}}\n", f.items, f.body),
    };
    mark(&raw)
}

/// The 1-based line of the marker.
fn marked_line(src: &str) -> usize {
    src.lines().position(|l| l.ends_with("// V")).expect("a marked line") + 1
}

fn entry_of(dir: &Path, k: Kind) -> PathBuf {
    match k {
        Kind::Solo => dir.join("solo.cm"),
        _ => dir.join("app/main.cm"),
    }
}

fn go(k: Kind, path: &str) -> Output {
    if k == Kind::Test {
        run(&["test", path])
    } else {
        run(&[path])
    }
}

/// A form with the key is refused: exit 1, the E0706 line names the type, bank, the form, the package of the use, and the line and file.
fn refuses_form(name: &str, f: &Form) {
    let dir = tree(name, KEY);
    let src = source(f);
    let entry = entry_of(&dir, f.kind);
    write_file(&entry, &src);
    let path = path_of(&entry);
    let o = go(f.kind, &path);
    let all = both(&o);
    assert_eq!(o.status.code(), Some(1), "the program is refused: {}", report(&o));
    let pkg = if f.kind == Kind::Solo { "main" } else { "app" };
    let head = format!("error[E0706]: `{}` is opaque outside package `bank`: {} in package `{}`", f.ty, f.want, pkg);
    let tail = format!("at line {} of {}", marked_line(&src), path);
    assert!(all.lines().any(|l| l.contains(&head) && l.ends_with(&tail)), "`{head} ... {tail}` is in the output: {}", report(&o));
}

/// The same program without a key is accepted and prints what it prints on the base (the twin of the refusal).
fn twin_form(name: &str, f: &Form) {
    let dir = tree(name, "");
    let entry = entry_of(&dir, f.kind);
    write_file(&entry, &source(f));
    let o = go(f.kind, &path_of(&entry));
    assert_eq!(o.status.code(), Some(0), "without a key the program is accepted: {}", report(&o));
    if f.kind == Kind::Test {
        assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
    } else {
        assert_eq!(text(&o.stdout), f.out, "{}", report(&o));
    }
}

macro_rules! forms {
    ($($refuses:ident, $twin:ident, $f:expr;)*) => {
        $(
            #[test]
            fn $refuses() {
                refuses_form(stringify!($refuses), &$f);
            }

            #[test]
            fn $twin() {
                twin_form(stringify!($twin), &$f);
            }
        )*
    };
}

const ACC: &str = "Account";
const STA: &str = "Status";

forms! {
    // An arm written on the `match` line keeps that line, whatever its body is.
    refuses_arm_on_the_match_line_with_a_block_body, twin_arm_on_the_match_line_with_a_block_body, Form { kind: Kind::Main, items: "", body: "let s = active(3);\nlet x = /*V*/ match s { Status::Active(n) => {\nlet k = n + 1;\nk\n}, _ => 0 };\nprint(x);", ty: STA, want: "a pattern of variant `Active`", out: "4\n" };
    // Construction (7).
    refuses_literal, twin_literal, Form { kind: Kind::Main, items: "", body: "let a = /*V*/ Account { id: 1, balance: 5 };\nprint(balance(a));", ty: ACC, want: "a literal", out: "5\n" };
    refuses_literal_in_a_helper, twin_literal_in_a_helper, Form { kind: Kind::Main, items: "fn mk(i: Int, b: Int): Account { /*V*/ Account { id: i, balance: b } }", body: "print(balance(mk(1, 9)));", ty: ACC, want: "a literal", out: "9\n" };
    refuses_arena_literal, twin_arena_literal, Form { kind: Kind::Main, items: "", body: "arena sc budget 4096 {\nlet a = /*V*/ Account.new_in(sc, id: 3, balance: 4);\nprint(balance(a));\n}", ty: ACC, want: "an arena literal", out: "4\n" };
    refuses_decode, twin_decode, Form { kind: Kind::Main, items: "", body: "let r = /*V*/ decode[Account](raw_input(\"id=1;balance=999\"));\nmatch r { Ok(a) => print(balance(a)), Err(_) => print(0) }", ty: ACC, want: "a `decode`", out: "999\n" };
    // B-1965: `decode` into a wrapper struct with a struct/enum field is now refused by `types.rs` (E1401) even without `opaque`.
    refuses_variant_with_a_payload, twin_variant_with_a_payload, Form { kind: Kind::Main, items: "", body: "print(code(/*V*/ Status::Active(5)));", ty: STA, want: "a variant `Active`", out: "5\n" };
    refuses_unit_variant_as_a_value, twin_unit_variant_as_a_value, Form { kind: Kind::Main, items: "", body: "print(code(/*V*/ Status::Closed));", ty: STA, want: "a variant `Closed`", out: "0\n" };
    // Field reads (9).
    refuses_read_of_a_let, twin_read_of_a_let, Form { kind: Kind::Main, items: "", body: "let a = funded(1, 5);\nprint(/*V*/ a.balance);", ty: ACC, want: "a read of field `balance`", out: "5\n" };
    refuses_read_of_a_call_result, twin_read_of_a_call_result, Form { kind: Kind::Main, items: "", body: "print(/*V*/ open(7).id);", ty: ACC, want: "a read of field `id`", out: "7\n" };
    refuses_read_through_a_plain_struct, twin_read_through_a_plain_struct, Form { kind: Kind::Main, items: "struct W { a: Account, k: Int }", body: "let w = W { a: funded(1, 5), k: 1 };\nprint(/*V*/ w.a.balance + w.k);", ty: ACC, want: "a read of field `balance`", out: "6\n" };
    refuses_read_through_an_option_payload, twin_read_through_an_option_payload, Form { kind: Kind::Main, items: "", body: "let o = Some(funded(4, 8));\nmatch o {\nSome(a) => print(/*V*/ a.balance),\nNone => print(1),\n}", ty: ACC, want: "a read of field `balance`", out: "8\n" };
    refuses_read_through_a_vec_index, twin_read_through_a_vec_index, Form { kind: Kind::Main, items: "", body: "let v = [open(1), open(2)];\nprint(/*V*/ v[1].id);", ty: ACC, want: "a read of field `id`", out: "2\n" };
    refuses_read_of_a_generic_result, twin_read_of_a_generic_result, Form { kind: Kind::Main, items: "fn first[T](x: T, y: T): T { x }", body: "print(/*V*/ first(open(3), open(4)).id);", ty: ACC, want: "a read of field `id`", out: "3\n" };
    refuses_read_through_a_borrow_parameter, twin_read_through_a_borrow_parameter, Form { kind: Kind::Main, items: "fn peek(a: borrow Account): Int {\n/*V*/ a.id * 10\n}", body: "print(peek(open(2)));", ty: ACC, want: "a read of field `id`", out: "20\n" };
    refuses_read_of_self_in_the_users_impl, twin_read_of_self_in_the_users_impl, Form { kind: Kind::Main, items: "trait Show { fn show(borrow self): Int; }\nimpl Show for Account {\nfn show(borrow self): Int { /*V*/ self.balance + 100 }\n}", body: "let a = open(1);\nprint(a.show());", ty: ACC, want: "a read of field `balance`", out: "100\n" };
    refuses_read_in_a_receiver_chain, twin_read_in_a_receiver_chain, Form { kind: Kind::Main, items: "trait Show { fn show(borrow self): Int; }\nimpl Show for Int { fn show(borrow self): Int { 5 } }", body: "let a = open(7);\nprint(/*V*/ a.id.show());", ty: ACC, want: "a read of field `id`", out: "5\n" };
    // Field writes (4).
    refuses_write_of_a_var, twin_write_of_a_var, Form { kind: Kind::Main, items: "", body: "var a = open(1);\n/*V*/ a.balance = 7;\nprint(balance(a));", ty: ACC, want: "a write of field `balance`", out: "7\n" };
    refuses_write_through_a_var_parameter, twin_write_through_a_var_parameter, Form { kind: Kind::Main, items: "fn bump(a: var Account) {\n/*V*/ a.balance = 1;\n}", body: "var a = open(0);\nbump(a);\nprint(balance(a));", ty: ACC, want: "a write of field `balance`", out: "1\n" };
    refuses_write_of_a_vec_element, twin_write_of_a_vec_element, Form { kind: Kind::Main, items: "", body: "var v = [open(1), open(2)];\n/*V*/ v[1].id = 40;\nprint(balance(v[1]));", ty: ACC, want: "a write of field `id`", out: "0\n" };
    refuses_write_through_a_path, twin_write_through_a_path, Form { kind: Kind::Main, items: "struct W { a: Account, k: Int }", body: "var w = W { a: funded(1, 2), k: 1 };\n/*V*/ w.a.balance = 55;\nprint(balance(w.a));", ty: ACC, want: "a write of field `balance`", out: "55\n" };
    // Destructuring (2).
    refuses_destructuring, twin_destructuring, Form { kind: Kind::Main, items: "", body: "let /*V*/ Account { id, balance } = funded(3, 4);\nprint(id + balance);", ty: ACC, want: "a destructuring", out: "7\n" };
    refuses_destructuring_with_rest, twin_destructuring_with_rest, Form { kind: Kind::Main, items: "", body: "let /*V*/ Account { id, .. } = funded(3, 4);\nprint(id);", ty: ACC, want: "a destructuring", out: "3\n" };
    // Variant patterns (8).
    refuses_qualified_arms, twin_qualified_arms, Form { kind: Kind::Main, items: "", body: "let s = active(5);\nprint(match s {\n/*V*/ Status::Active(n) => n,\nStatus::Closed => 0,\n});", ty: STA, want: "a pattern of variant `Active`", out: "5\n" };
    refuses_unqualified_arms, twin_unqualified_arms, Form { kind: Kind::Main, items: "", body: "let s = active(5);\nprint(match s {\n/*V*/ Active(n) => n,\nClosed => 0,\n});", ty: STA, want: "a pattern of variant `Active`", out: "5\n" };
    refuses_is, twin_is, Form { kind: Kind::Main, items: "", body: "let s = active(4);\nif /*V*/ s is Status::Active(n) { print(n); } else { print(0); }", ty: STA, want: "a pattern of variant `Active`", out: "4\n" };
    refuses_is_not, twin_is_not, Form { kind: Kind::Main, items: "fn f(s: Status): Int {\nif /*V*/ s is not Status::Active(n) { return 0; }\nn + 6\n}", body: "print(f(active(6)));", ty: STA, want: "a pattern of variant `Active`", out: "12\n" };
    refuses_while_is, twin_while_is, Form { kind: Kind::Main, items: "", body: "var s = active(2);\nwhile /*V*/ s is Status::Active(n) {\nprint(n);\ns = closed();\n}", ty: STA, want: "a pattern of variant `Active`", out: "2\n" };
    refuses_nested_pattern, twin_nested_pattern, Form { kind: Kind::Main, items: "", body: "let o = Some(active(3));\nprint(match o {\nSome(/*V*/ Status::Active(n)) => n,\nSome(Status::Closed) => 0,\nNone => 1,\n});", ty: STA, want: "a pattern of variant `Active`", out: "3\n" };
    refuses_nested_row_then_a_catch_all_binder, twin_nested_row_then_a_catch_all_binder, Form { kind: Kind::Main, items: "", body: "let o = Some(active(2));\nprint(match o {\nSome(/*V*/ Status::Active(n)) => n,\nother => 3,\n});", ty: STA, want: "a pattern of variant `Active`", out: "2\n" };
    refuses_literal_sub_pattern, twin_literal_sub_pattern, Form { kind: Kind::Main, items: "", body: "let s = active(3);\nlet r = match s {\n/*V*/ Status::Active(1) => 7,\nStatus::Active(n) => n,\nStatus::Closed => 0,\n};\nprint(r);", ty: STA, want: "a pattern of variant `Active`", out: "3\n" };
    refuses_literal_sub_pattern_on_the_match_line, twin_literal_sub_pattern_on_the_match_line, Form { kind: Kind::Main, items: "", body: "let s = active(3);\nlet r = /*V*/ match s { Status::Active(1) => 1,\n_ => 0,\n};\nprint(r);", ty: STA, want: "a pattern of variant `Active`", out: "0\n" };
    refuses_or_pattern, twin_or_pattern, Form { kind: Kind::Main, items: "", body: "let s = active(1);\nprint(match s {\n/*V*/ Status::Active(_) | Status::Closed => 1,\n});", ty: STA, want: "a pattern of variant `Active`", out: "1\n" };
    // The default package (2) and a `test` block (1).
    refuses_default_package_literal, twin_default_package_literal, Form { kind: Kind::Solo, items: "", body: "let a = /*V*/ Account { id: 1, balance: 77 };\nprint(balance(a));", ty: ACC, want: "a literal", out: "77\n" };
    refuses_default_package_decode, twin_default_package_decode, Form { kind: Kind::Solo, items: "", body: "let r = /*V*/ decode[Account](raw_input(\"id=1;balance=555\"));\nmatch r { Ok(a) => print(balance(a)), Err(_) => print(0) }", ty: ACC, want: "a `decode`", out: "555\n" };
    refuses_read_in_a_test_block, twin_read_in_a_test_block, Form { kind: Kind::Test, items: "", body: "let a = open(1);\ncheck /*V*/ a.id == 1;", ty: ACC, want: "a read of field `id`", out: "" };
}

// ---------- C1 command tests: the literal and the field read on every command ----------

const LIT: Form = Form { kind: Kind::Main, items: "", body: "let a = /*V*/ Account { id: 1, balance: 5 };\nprint(balance(a));", ty: ACC, want: "a literal", out: "5\n" };
const READ: Form = Form { kind: Kind::Main, items: "", body: "let a = funded(1, 5);\nprint(/*V*/ a.balance);", ty: ACC, want: "a read of field `balance`", out: "5\n" };

/// The plain run's first E0706 line of `f`'s program (the program is refused with exit 1), and the entry path.
fn plain_line(name: &str, f: &Form) -> (Tree, String, String) {
    let dir = tree(name, KEY);
    let entry = entry_of(&dir, f.kind);
    write_file(&entry, &source(f));
    let path = path_of(&entry);
    let o = run(&[&path]);
    assert_eq!(o.status.code(), Some(1), "the plain run refuses the program: {}", report(&o));
    let line = text(&o.stderr).lines().find(|l| l.starts_with("error[E0706]")).unwrap_or("").to_string();
    assert!(line.contains(f.ty) && line.contains(f.want) && line.contains("`bank`"), "the plain run's line: {}", report(&o));
    (dir, path, line)
}

/// Every command refuses the program with the plain run's line and exit 1.
fn refuses_on(name: &str, f: &Form, flag: &[&str]) {
    let (_dir, path, want) = plain_line(name, f);
    let mut args: Vec<&str> = flag.to_vec();
    args.push(&path);
    let o = run(&args);
    assert_eq!(o.status.code(), Some(1), "`{}` refuses like the plain run: {}", flag.join(" "), report(&o));
    assert!(both(&o).contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
    if flag == ["--emit-c"] {
        assert!(!text(&o.stdout).contains("int main"), "no C is printed: {}", report(&o));
    }
}

macro_rules! on_command {
    ($($name:ident, $f:expr, [$($flag:expr),*];)*) => {
        $(
            #[test]
            fn $name() {
                refuses_on(stringify!($name), &$f, &[$($flag),*]);
            }
        )*
    };
}

on_command! {
    refuses_plain_run_literal, LIT, [];
    refuses_run_c_literal, LIT, ["--run-c"];
    refuses_emit_c_literal, LIT, ["--emit-c"];
    refuses_emit_mir_literal, LIT, ["--emit-mir"];
    refuses_run_mir_literal, LIT, ["--run-mir"];
    refuses_doc_literal, LIT, ["doc"];
    refuses_audit_literal, LIT, ["--audit"];
    refuses_plain_run_read, READ, [];
    refuses_run_c_read, READ, ["--run-c"];
    refuses_emit_c_read, READ, ["--emit-c"];
    refuses_emit_mir_read, READ, ["--emit-mir"];
    refuses_run_mir_read, READ, ["--run-mir"];
    refuses_doc_read, READ, ["doc"];
    refuses_audit_read, READ, ["--audit"];
}

/// The literal only in the written `main` (line 3) beside a valid test block or bench row: `test` and `bench` refuse it too (D8).
fn refuses_main_only(name: &str, tail: &str, cmd: &[&str]) {
    let dir = tree(name, KEY);
    let entry = dir.join("app/main.cm");
    write_file(&entry, &format!("import bank.bank;\npub fn main() {{\nlet a = Account {{ id: 1, balance: 5 }};\nprint(balance(a));\n}}\n{tail}\n"));
    let path = path_of(&entry);
    let plain = run(&[&path]);
    assert_eq!(plain.status.code(), Some(1), "the plain run refuses main: {}", report(&plain));
    let want = text(&plain.stderr).lines().find(|l| l.starts_with("error[E0706]")).unwrap_or("").to_string();
    assert!(want.contains("a literal"), "{}", report(&plain));
    let mut args: Vec<&str> = cmd.to_vec();
    args.push(&path);
    let o = run(&args);
    assert_eq!(o.status.code(), Some(1), "the command refuses like the plain run: {}", report(&o));
    assert!(both(&o).contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
}

#[test]
fn refuses_test_literal_only_in_main() {
    refuses_main_only("refuses_test_literal_only_in_main", "test \"valid\" { check 1 == 1; }", &["test"]);
}

#[test]
fn refuses_bench_literal_only_in_main() {
    refuses_main_only("refuses_bench_literal_only_in_main", "fn id(n: Int): Int { n }\nbench id { 1; }", &["bench"]);
}

#[test]
fn refuses_bench_literal_in_a_row() {
    let dir = tree("refuses_bench_literal_in_a_row", KEY);
    let entry = dir.join("app/main.cm");
    write_file(&entry, "import bank.bank;\npub fn main() { print(1); }\nfn id(n: Int): Int { n }\nbench id {\n{ let a = Account { id: 1, balance: 2 }; balance(a) };\n}\n");
    let path = path_of(&entry);
    let o = run(&["bench", &path]);
    let all = both(&o);
    assert_eq!(o.status.code(), Some(1), "bench refuses the row: {}", report(&o));
    let head = "error[E0706]: `Account` is opaque outside package `bank`: a literal in package `app`";
    assert!(all.lines().any(|l| l.contains(head) && l.ends_with(&format!("at line 5 of {path}"))), "the row's literal is named: {}", report(&o));
}

// ---------- C2 accepts_*: what stays accepted ----------

/// The owner's own uses of every form (no `Vec` of records), a second module of bank, and the `Vec` forms.
const FULL_BANK: &str = concat!("struct Account { id: Int, balance: Int }\n",
    "enum Status { Active(Int), Closed }\n",
    "trait Show { fn show(borrow self): Int; }\n",
    "impl Show for Account { fn show(borrow self): Int { self.balance + 100 } }\n",
    "pub fn open(id: Int): Account { Account { id: id, balance: 0 } }\n",
    "fn kind(s: Status): Int {\n",
    "    match s {\n",
    "        Status::Active(n) => n,\n",
    "        Status::Closed => 0,\n",
    "    }\n",
    "}\n",
    "fn kind_bare(s: Status): Int {\n",
    "    match s {\n",
    "        Active(n) => n + 1,\n",
    "        Closed => 0,\n",
    "    }\n",
    "}\n",
    "fn tag(s: Status): Int {\n",
    "    if s is Status::Active(n) { n } else { 0 }\n",
    "}\n",
    "fn tag_not(s: Status): Int {\n",
    "    if s is not Status::Active(n) { return 0; }\n",
    "    n + 6\n",
    "}\n",
    "pub fn exercise(): Int {\n",
    "    let a = Account { id: 1, balance: 5 };\n",
    "    var b = Account { id: 2, balance: 6 };\n",
    "    b.balance = b.balance + 1;\n",
    "    let r = decode[Account](raw_input(\"id=3;balance=40\"));\n",
    "    let d = match r { Ok(x) => x.balance, Err(_) => 0 };\n",
    "    let sum = a.id + b.id + d;\n",
    "    let Account { id, balance } = b;\n",
    "    let s = Status::Active(id + balance);\n",
    "    let c = a.show();\n",
    "    let n = kind(s) + kind_bare(Status::Active(1)) + tag(Status::Active(2)) + tag_not(Status::Active(3)) + kind(Status::Closed);\n",
    "    var total = 0;\n",
    "    arena sc budget 4096 {\n",
    "        let z = Account.new_in(sc, id: 3, balance: 4);\n",
    "        total = z.balance + z.id;\n",
    "    }\n",
    "    sum + n + c + total\n",
    "}\n",
    "pub fn exercise_vec(): Int {\n",
    "    let v = [open(1), open(2)];\n",
    "    var w = [open(3), open(4)];\n",
    "    w[1].id = 40;\n",
    "    v[1].id + w[1].id\n",
    "}\n",
    "struct W { a: Account, k: Int }\n",
    "trait Tally { fn tally(borrow self): Int; }\n",
    "impl Tally for Int { fn tally(borrow self): Int { 5 } }\n",
    "fn first[T](x: T, y: T): T { x }\n",
    "fn peek(a: borrow Account): Int { a.id * 10 }\n",
    "fn bump(a: var Account) { a.balance = a.balance + 1; }\n",
    "pub fn exercise_more(): Int {\n",
    "let w0 = W { a: Account { id: 1, balance: 5 }, k: 1 };\n",
    "let r1 = w0.a.balance + w0.k;\n",
    "var w = W { a: Account { id: 1, balance: 2 }, k: 1 };\n",
    "w.a.balance = 55;\n",
    "let r2 = w.a.balance;\n",
    "let o = Some(Account { id: 4, balance: 8 });\n",
    "let r3 = match o { Some(a) => a.balance, None => 1 };\n",
    "let r4 = first(open(3), open(4)).id;\n",
    "let r5 = peek(open(2));\n",
    "var b = open(0);\n",
    "bump(b);\n",
    "let r6 = b.balance;\n",
    "let a7 = open(7);\n",
    "let r7 = a7.id.tally();\n",
    "var s = Status::Active(2);\n",
    "var r8 = 0;\n",
    "while s is Status::Active(n) { r8 = r8 + n; s = Status::Closed; }\n",
    "let o2 = Some(Status::Active(3));\n",
    "let r9 = match o2 { Some(Status::Active(n)) => n, Some(Status::Closed) => 0, None => 1 };\n",
    "let o3 = Some(Status::Active(2));\n",
    "let r10 = match o3 { Some(Status::Active(n)) => n, other => 3 };\n",
    "let t = Status::Active(1);\n",
    "let r11 = match t { Status::Active(_) | Status::Closed => 1 };\n",
    "r1 + r2 + r3 + r4 + r5 + r6 + r7 + r8 + r9 + r10 + r11\n",
    "}\n"
);
const FULL_UTIL: &str = concat!("import bank.bank;\n",
    "pub fn util_total(): Int {\n",
    "    let a = Account { id: 5, balance: 6 };\n",
    "    let s = Status::Active(a.id);\n",
    "    match s {\n",
    "        Status::Active(n) => n + a.balance,\n",
    "        Status::Closed => 0,\n",
    "    }\n",
    "}\n");
const FULL_EXPOSES: &str = "\"open\", \"exercise\", \"exercise_vec\", \"exercise_more\", \"util_total\", \"Account\", \"Status\", \"Show\"";

/// The full tree: bank with a second module, and an entry file of app with `main` as given.
fn full_tree(name: &str, key: &str, main: &str) -> (Tree, String) {
    let dir = tree_dir(name);
    write_file(&dir.join("bank/caiman.toml"), &bank_toml(key, FULL_EXPOSES));
    write_file(&dir.join("bank/bank.cm"), FULL_BANK);
    write_file(&dir.join("bank/util.cm"), FULL_UTIL);
    write_file(&dir.join("app/caiman.toml"), APP_TOML);
    let entry = dir.join("app/main.cm");
    write_file(&entry, &format!("import bank.bank;\nimport bank.util;\npub fn main() {{ {main} }}\n"));
    (Tree(dir), path_of(&entry))
}

fn accepted(o: &Output, out: &str) {
    assert_eq!(o.status.code(), Some(0), "the program is accepted: {}", report(o));
    assert_eq!(text(&o.stdout), out, "{}", report(o));
}

#[test]
fn accepts_owner_uses_every_form() {
    let (_t, path) = full_tree("accepts_owner_uses_every_form", KEY, "print(exercise());");
    accepted(&run(&[&path]), "177\n");
}

#[test]
fn accepts_owner_uses_the_remaining_forms() {
    let (_t, path) = full_tree("accepts_owner_uses_the_remaining_forms", KEY, "print(exercise_more());");
    accepted(&run(&[&path]), "106\n");
}

#[test]
fn accepts_owner_uses_the_vec_forms() {
    let (_t, path) = full_tree("accepts_owner_uses_the_vec_forms", KEY, "print(exercise_vec());");
    accepted(&run(&[&path]), "42\n");
}

#[test]
fn accepts_a_second_module_of_the_owner() {
    let (_t, path) = full_tree("accepts_a_second_module_of_the_owner", KEY, "print(util_total());");
    accepted(&run(&[&path]), "11\n");
}

#[test]
fn accepts_the_owners_test_block() {
    let dir = tree_dir("accepts_the_owners_test_block");
    let _t = Tree(dir.clone());
    write_file(&dir.join("bank/caiman.toml"), &bank_toml(KEY, "\"open\", \"Account\", \"Status\""));
    write_file(&dir.join("bank/bank.cm"), &format!("{OWNER_TEST_BANK}"));
    let o = run(&["test", &path_of(&dir.join("bank/bank.cm"))]);
    assert_eq!(o.status.code(), Some(0), "the owner's test block builds and matches: {}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}

const OWNER_TEST_BANK: &str = concat!(
    "struct Account { id: Int, balance: Int }\n",
    "enum Status { Active(Int), Closed }\n",
    "pub fn open(id: Int): Account { Account { id: id, balance: 0 } }\n",
    "fn kind(s: Status): Int { match s { Status::Active(n) => n, Status::Closed => 0 } }\n",
    "test \"bank builds and matches its own\" {\nlet a = Account { id: 9, balance: 1 };\ncheck a.id == 9;\ncheck kind(Status::Active(4)) == 4;\n}\n"
);

/// A tree for the app-side pins: bank with a trait, a payload variant and the exposed functions of the probe tree.
const PIN_BANK: &str = concat!(
    "struct Account { id: Int, balance: Int }\n",
    "enum Status { Active(Int), Closed }\n",
    "trait Show { fn show(borrow self): Int; }\n",
    "impl Show for Account { fn show(borrow self): Int { self.balance + 100 } }\n",
    "pub fn open(id: Int): Account { Account { id: id, balance: 0 } }\n",
    "pub fn balance(a: borrow Account): Int { a.balance }\n",
    "pub fn code(s: Status): Int { match s { Status::Active(n) => n, Status::Closed => 0 } }\n",
    "pub fn active(n: Int): Status { Status::Active(n) }\n"
);

/// The pin tree with `key` and `exposes` in bank's manifest and `app` as the entry file.
fn pin_tree(name: &str, key: &str, exposes: &str, app: &str) -> (Tree, String) {
    let dir = tree_dir(name);
    write_file(&dir.join("bank/caiman.toml"), &bank_toml(key, exposes));
    write_file(&dir.join("bank/bank.cm"), PIN_BANK);
    write_file(&dir.join("app/caiman.toml"), APP_TOML);
    let entry = dir.join("app/main.cm");
    write_file(&entry, app);
    (Tree(dir), path_of(&entry))
}

const PIN_EXPOSES: &str = "\"open\", \"Account\", \"Status\", \"Show\", \"balance\", \"code\", \"active\"";

#[test]
fn accepts_app_holds_moves_returns_and_stores() {
    let (_t, path) = pin_tree("accepts_app_holds_moves_returns_and_stores", KEY, PIN_EXPOSES, HOLD_APP);
    accepted(&run(&[&path]), "1\n0\n0\n1\ntrue\ntrue\n");
}

const HOLD_APP: &str = concat!("import bank.bank;\n",
    "struct W { a: Account, k: Int }\n",
    "enum Mine { Wrap(Account), Nothing }\n",
    "fn pass(a: Account): Account { a }\n",
    "fn unwrap_mine(m: Mine): Int {\n",
    "    match m {\n",
    "        Mine::Wrap(a) => 1,\n",
    "        Mine::Nothing => 0,\n",
    "    }\n",
    "}\n",
    "pub fn main() {\n",
    "    let w = W { a: open(4), k: 1 };\n",
    "    let v = [open(1), open(2)];\n",
    "    let o = Some(open(3));\n",
    "    let b = pass(open(8));\n",
    "    print(unwrap_mine(Mine::Wrap(b)));\n",
    "    print(unwrap_mine(Mine::Nothing));\n",
    "    match o { Some(a) => print(balance(a)), None => print(0) }\n",
    "    print(w.k);\n",
    "    print(open(1) == open(1));\n",
    "    print(open(1) != open(2));\n",
    "}\n");

#[test]
fn accepts_naming_a_listed_type_that_exposes_does_not_list() {
    // D4: a listed name is an exposed name, so `Account` may be named in app's signatures and in bank's exposed `open`.
    let app = "import bank.bank;\nfn keep(a: Account): Account { a }\npub fn main() {\nlet x: Account = keep(open(1));\nprint(balance(x));\n}\n";
    let (_t, path) = pin_tree("accepts_naming_a_listed_type_that_exposes_does_not_list", KEY, "\"open\", \"balance\"", app);
    accepted(&run(&[&path]), "0\n");
}

#[test]
fn accepts_print_log_and_equality_of_an_opaque_value() {
    let app = "import bank.bank;\npub fn main() {\nlet a = open(1);\nprint(a);\nlog(a);\nprint(open(1) == open(1));\nprint(open(1) != open(2));\n}\n";
    let (_t, path) = pin_tree("accepts_print_log_and_equality_of_an_opaque_value", KEY, PIN_EXPOSES, app);
    accepted(&run(&[&path]), "Account { id: 1, balance: 0 }\ntrue\ntrue\n");
}

#[test]
fn accepts_a_match_with_only_a_wildcard() {
    let app = "import bank.bank;\npub fn main() {\nlet s = active(3);\nprint(match s { _ => 9 });\n}\n";
    let (_t, path) = pin_tree("accepts_a_match_with_only_a_wildcard", KEY, PIN_EXPOSES, app);
    accepted(&run(&[&path]), "9\n");
}

#[test]
fn accepts_an_exposed_trait_method_on_an_opaque_value() {
    let app = "import bank.bank;\npub fn main() {\nlet a = open(1);\nprint(a.show());\n}\n";
    let (_t, path) = pin_tree("accepts_an_exposed_trait_method_on_an_opaque_value", KEY, PIN_EXPOSES, app);
    accepted(&run(&[&path]), "100\n");
}

#[test]
fn accepts_aggregates_alone_while_app_builds_a_status() {
    let app = "import bank.bank;\npub fn main() {\nprint(code(Status::Active(5)));\n}\n";
    let (_t, path) = pin_tree("accepts_aggregates_alone_while_app_builds_a_status", "aggregates = [\"Account\"]\n", PIN_EXPOSES, app);
    accepted(&run(&[&path]), "5\n");
}

#[test]
fn accepts_a_name_in_exposes_and_in_opaque() {
    let app = "import bank.bank;\npub fn main() {\nprint(balance(open(1)));\n}\n";
    let (_t, path) = pin_tree("accepts_a_name_in_exposes_and_in_opaque", "opaque = [\"Account\"]\n", PIN_EXPOSES, app);
    accepted(&run(&[&path]), "0\n");
}

// ---------- C3 aggregate_* and keys_* ----------

fn aggregate_tree(name: &str, bank: &str, key: &str, app: &str) -> (Tree, String, String) {
    let dir = tree_dir(name);
    write_file(&dir.join("bank/caiman.toml"), &bank_toml(key, "\"open\", \"balance\", \"Account\", \"Customer\", \"CustomerId\""));
    let bank_path = dir.join("bank/bank.cm");
    write_file(&bank_path, bank);
    write_file(&dir.join("app/caiman.toml"), APP_TOML);
    let entry = dir.join("app/main.cm");
    write_file(&entry, app);
    (Tree(dir), path_of(&entry), path_of(&bank_path))
}

const AGG_BANK: &str = "struct CustomerId { raw: Int }\nstruct Customer { cid: CustomerId }\nstruct Account { id: CustomerId, balance: Int }\npub fn open(id: Int): Account { Account { id: CustomerId { raw: id }, balance: 3 } }\npub fn balance(a: borrow Account): Int { a.balance }\n";
const AGG_APP: &str = "import bank.bank;\npub fn main() {\nprint(balance(open(4)));\n}\n";

#[test]
fn aggregate_outside_literal_is_e0706() {
    let app = "import bank.bank;\npub fn main() {\nlet a = Account { id: 1, balance: 2 };\nprint(balance(a));\n}\n";
    let bank = "struct Customer { cid: Int }\nstruct CustomerId { raw: Int }\nstruct Account { id: Int, balance: Int }\npub fn open(id: Int): Account { Account { id: id, balance: 0 } }\npub fn balance(a: borrow Account): Int { a.balance }\n";
    let (_t, path, _) = aggregate_tree("aggregate_outside_literal_is_e0706", &bank, "aggregates = [\"Account\"]\n", app);
    let o = run(&[&path]);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(both(&o).contains("error[E0706]: `Account` is opaque outside package `bank`: a literal in package `app`"), "{}", report(&o));
}

#[test]
fn aggregate_holding_an_aggregate_is_refused_at_its_declaration() {
    let bank = "struct Customer { cid: Int }\nstruct Account { id: Int, holder: Customer }\npub fn open(id: Int): Account { Account { id: id, holder: Customer { cid: id } } }\npub fn balance(a: borrow Account): Int { a.id }\n";
    let (_t, path, bank_path) = aggregate_tree("aggregate_holding_an_aggregate_is_refused_at_its_declaration", bank, "aggregates = [\"Account\", \"Customer\"]\n", AGG_APP);
    let o = run(&[&path]);
    assert_eq!(o.status.code(), Some(2), "{}", report(&o));
    let want = format!("error[E0706]: aggregate `Account` holds aggregate `Customer` by value through field `holder` at line 2 of {bank_path}");
    assert!(both(&o).contains(&want), "`{want}` is in the output: {}", report(&o));
}

#[test]
fn aggregate_accepted_tree_prints_the_same_on_three_engines() {
    let (_t, path, _) = aggregate_tree("aggregate_accepted_tree_prints_the_same_on_three_engines", AGG_BANK, "aggregates = [\"Account\"]\n", AGG_APP);
    let plain = run(&[&path]);
    accepted(&plain, "3\n");
    for flag in ["--run-c", "--run-mir"] {
        let o = run(&[flag, &path]);
        assert_eq!(o.status.code(), Some(0), "`{flag}` accepts: {}", report(&o));
        assert_eq!(text(&o.stdout), text(&plain.stdout), "`{flag}` prints the interpreter's line: {}", report(&o));
    }
}

fn keys_tree(name: &str, key: &str) -> (Tree, String) {
    let t = tree(name, key);
    let entry = t.join("app/main.cm");
    write_file(&entry, "import bank.bank;\npub fn main() {\nprint(balance(open(1)));\n}\n");
    let path = path_of(&entry);
    (t, path)
}

#[test]
fn keys_a_name_the_package_does_not_define_is_e1506() {
    let (_t, path) = keys_tree("keys_a_name_the_package_does_not_define_is_e1506", "opaque = [\"Nope\"]\n");
    let o = run(&[&path]);
    assert_eq!(o.status.code(), Some(2), "{}", report(&o));
    let want = "error[E1506]: package `bank` lists `Nope` in `opaque`, which is not a struct or enum it defines";
    assert!(both(&o).contains(want), "`{want}` is in the output: {}", report(&o));
}

#[test]
fn keys_a_function_name_in_aggregates_is_e1506() {
    let (_t, path) = keys_tree("keys_a_function_name_in_aggregates_is_e1506", "aggregates = [\"open\"]\n");
    let o = run(&[&path]);
    assert_eq!(o.status.code(), Some(2), "{}", report(&o));
    let want = "error[E1506]: package `bank` lists `open` in `aggregates`, which is not a struct or enum it defines";
    assert!(both(&o).contains(want), "`{want}` is in the output: {}", report(&o));
}

#[test]
fn keys_a_string_value_is_refused_at_load_naming_the_key() {
    let (_t, path) = keys_tree("keys_a_string_value_is_refused_at_load_naming_the_key", "opaque = \"Account\"\n");
    let o = run(&[&path]);
    assert_eq!(o.status.code(), Some(2), "{}", report(&o));
    let all = both(&o);
    assert!(all.contains("manifest key `opaque` takes a list of names"), "the key and the list are named: {}", report(&o));
    assert!(!all.contains("unknown or mistyped manifest key"), "{}", report(&o));
}
