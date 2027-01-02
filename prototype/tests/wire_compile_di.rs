//! Verify dependency selection before executing any provider.
mod common;
use caiman_driver::run_source;
use std::{fs, process::Command};
fn fails(src: &str, code: &str) {
    let errors = run_source(&format!("{src}\nfn main() {{}}"))
        .err()
        .expect("expected rejection")
        .join("\n");
    assert!(errors.contains(code), "{errors}");
}

#[test]
fn graph_errors() {
    fails(
        r#"@wire(lifetime: "app") fn value(x: Int): Bool { true }
        @wire_root(providers: [value]) fn start(): Bool;"#,
        "E0601",
    );
    fails(
        r#"@wire(lifetime: "app") fn a(): Int { 1 }
        @wire(lifetime: "app") fn b(): Int { 2 }
        @wire_root(providers: [a,b]) fn start(): Int;"#,
        "E1402",
    );
    fails(
        r#"@wire(lifetime: "app") fn a(x: Bool): Int { 1 }
        @wire(lifetime: "app") fn b(x: Lazy[Error, Int]): Bool { true }
        @wire_root(providers: [a,b]) fn start(): Int;"#,
        "E1503",
    );
    fails(
        r#"@wire(lifetime: "app") fn a(x: Int): Int { x }
        @wire_root(providers: [a]) fn start(): Int;"#,
        "E1503",
    );
    fails(r#"@wire(lifetime: "never") fn a(): Int { 1 }"#, "E0707");
}
#[test]
fn lifetimes_follow_lazy_and_transient_edges() {
    for life in ["pooled", "scoped"] {
        fails(
            &format!(
                r#"@wire(lifetime:"app") fn cache(x: Bool): Str {{ "hi" }}
            @wire(lifetime:"transient") fn helper(x: Lazy[Err,Int]): Bool {{ true }}
            @wire(lifetime:"{life}") fn input(): Int {{ 42 }}
            @wire_root(providers:[cache,helper,input]) fn start(): Str;"#
            ),
            "E0202",
        );
    }
}
const PROGRAM: &str = r#"
struct Input { n: Int }
struct Number { n: Int }
@wire(lifetime:"app") fn provide(x: Input): Number { Number { n: x.n + 1 } }
@wire(lifetime:"transient") fn answer(x: Number): Int { x.n + 1 }
@wire_root(providers:[answer,provide]) fn run(x: Input): Int;
fn main() { print(run(Input { n:40 })); }
"#;
fn cli(src: &str, role: &str, flags: &[&str], ok: bool) -> String {
    let dir = common::private_dir(
        &std::env::temp_dir(),
        if src == PROGRAM {
            "wire_di"
        } else {
            "wire_swap"
        },
    );
    fs::write(dir.join("main.cm"), src).unwrap();
    fs::write(
        dir.join("caiman.toml"),
        format!("package = \"entry\"\nrole = \"{role}\"\nlayer = 7\n"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .args(flags)
        .arg(dir.join("main.cm"))
        .output()
        .unwrap();
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), ok, "{msg}");
    msg
}
#[test]
fn order_and_visibility() {
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        let out = cli(PROGRAM, "app", args, true);
        assert!(out.contains("42"), "{out}");
    }
    for args in [["--emit-contexts", "--json"], ["--audit", "--json"]] {
        let out = cli(PROGRAM, "app", &args, true);
        assert!(
            out.contains("wire") && out.contains("transient") && out.contains("provide"),
            "{out}"
        );
    }
    assert!(cli(PROGRAM, "domain", &[], false).contains("E1504"));
}

#[test]
fn partial_startup_rolls_back_only_live_resources() {
    let source = r#"enum AppErr { Broken }
impl Error for AppErr { code: "E_APP", retryable: false, personal: false }
resource type First closes AppErr { n: Int, on_unwind(self) { discard self.close(); } }
resource type Second closes AppErr { n: Int, on_unwind(self) { discard self.close(); } }
@wire(lifetime: "app") fn first(): First { First { n: 1 } }
@wire(lifetime: "app") fn second(a: borrow First, fail: Bool): Result[AppErr,Second] {
   if fail { return Err(AppErr::Broken); }
   Ok(Second { n: a.n + 1 })
}
@wire_root(providers: [second, first], app_scope: AppScope, req_scope: ReqScope)
fn start(fail: Bool): Result[AppErr, AppScope];
fn main() {
    match start(false) { Ok(app) => { print(app.second.n); discard app.close(); }, Err(_) => print(0) }
    match start(true) { Ok(app) => { discard app.close(); }, Err(_) => print(3) }
}
"#;
    let dir = common::private_dir(&std::env::temp_dir(), "wire_rollback");
    fs::write(dir.join("main.cm"), source).unwrap();
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
            .args(args)
            .arg(dir.join("main.cm"))
            .env("CAIMAN_CLOSE_TRACE", "1")
            .output()
            .unwrap();
        let trace = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{trace}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "2\n3\n");
        assert_eq!(
            trace
                .lines()
                .filter(|s| s.starts_with("close "))
                .collect::<Vec<_>>(),
            ["close Second", "close First", "close First"]
        );
    }
}

#[test]
fn request_entry_only_acquires_on_demand_and_scrubs_lease() {
    let source = r#"
import std.wire.pool;
fn make_slot(i: Int): Int { i + 11 }
fn scrub(x: Int): Int { x + 1 }
@wire(lifetime:"app")
fn pool(): Result[PoolErr,Pool[Int]] { pool_new[Int](1,make_slot,scrub) }
@wire(lifetime:"pooled",lazy:true)
fn acquire(p: borrow Pool[Int]): Result[PoolErr,Lease[Int]] with Clock, Suspend {
    print(123);
    pool_acquire[Int](p,0)
}
@wire(lifetime:"transient")
fn serve(l: borrow Lease[Int]): Result[PoolErr,Int] { Ok(own(lease_borrow[Int](l))) }
@wire_root(providers:[serve,pool,acquire]) fn start(): Result[PoolErr,AppScope];
fn handle(app: borrow AppScope, authorized: Bool): Int with Clock,Suspend {
    if !authorized { return -1; }
    match start_serve(app) { Ok(x) => x, Err(_) => -2 }
}
pub fn main() with Clock, Suspend {
    match start() {
        Ok(app) => {
            print(handle(app,false));
            print(handle(app,true));
            print(handle(app,true));
            discard app.close();
        },
        Err(_) => print(0),
    }
}
"#;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let dir = common::private_dir(&root.join("scratch"), "wire_request");
    fs::write(dir.join("main.cm"), source).unwrap();
    fs::write(dir.join("caiman.toml"),"package = \"entry\"\nlayer = 7\nrole = \"app\"\ndepends = [\"wire\",\"std\"]\nshared = [\"wire\"]\n").unwrap();
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
            .args(args)
            .arg(dir.join("main.cm"))
            .env("CAIMAN_CFLAGS", "-O2 -fsanitize=address,undefined")
            .env("ASAN_OPTIONS", "detect_leaks=1")
            .output()
            .unwrap();
        let trace = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {trace}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "-1\n123\n11\n123\n12\n"
        );
    }
}

#[test]
fn app_replacement_has_its_own_layout() {
    let src = r#"
trait Job { fn count(borrow self): Int; }
struct A { n: Int }
struct B { other: Int }
impl Job for A { fn count(borrow self): Int { self.n } }
impl Job for B { fn count(borrow self): Int { self.other } }
@wire(lifetime:"app",bind:Job) fn a(): A { print(999); A { n: 3 } }
@wire(lifetime:"app") fn b(): B { B { other: 42 } }
@wire(lifetime:"app",lazy:true) fn unused(): Bool { print(998); false }
@wire(lifetime:"transient") fn work(j: borrow dyn Job): Int { j.count() }
@wire_root(providers:[a,unused,work]) fn live(): AppScope;
@wire_test(base:live,replace:[Job => b]) fn replay(): AppScope;
fn main() { let app = replay(); print(replay_work(app)); }
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        let out = cli(src, "app", args, true);
        assert_eq!(out.trim(), "42");
    }
    let c=cli(src,"app",&["--emit-c"],true);
    assert!(!c.contains("vt->"),"test port must call its selected implementation directly");
}
