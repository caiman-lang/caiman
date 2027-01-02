//! Cross-package composition. A test binding must never touch the production factory.
mod common;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn world(name: &str, expose: bool) -> PathBuf {
    let dir = common::private_dir(&std::env::temp_dir(), name);
    for (pkg, layer, role, deps, src) in [
        (
            "domain",
            3,
            "domain",
            "[]",
            r#"pub fn evolve(x: Int): Int { x + 1 }"#,
        ),
        (
            "ports",
            4,
            "ports",
            "[]",
            r#"trait Counter { fn count(borrow self): Int; }"#,
        ),
        (
            "application",
            5,
            "application",
            r#"["domain","ports"]"#,
            r#"import domain.core;
import ports.api;
@wire(lifetime:"transient")
pub fn execute(port: borrow dyn Counter, seed: Int): Receipt { Receipt { number: evolve(seed + port.count()) } }
struct Receipt { number: Int }
"#,
        ),
        (
            "adapters",
            6,
            "adapter",
            r#"["ports"]"#,
            r#"import ports.api;
struct Live { n: Int }
struct Sim { n: Int }
struct Session { n: Int }
impl Counter for Live { fn count(borrow self): Int { self.n } }
impl Counter for Sim { fn count(borrow self): Int { self.n } }
@wire(lifetime:"pooled", lazy:true) pub fn acquire(): Session { print(999999); Session { n: 9 } }
@wire(lifetime:"scoped",bind:Counter) pub fn live(s: Session): Live { Live { n: s.n } }
@wire(lifetime:"scoped") pub fn simulated(): Sim { Sim { n: 2 } }
"#,
        ),
        (
            "app",
            7,
            "app",
            r#"["ports","adapters","application"]"#,
            r#"import ports.api;
import application.logic;
import adapters.driver;
@wire_root(providers:[driver.acquire,driver.live,logic.execute]) fn process(seed: Int): Receipt;
@wire_test(base:process, replace:[Counter => driver.simulated]) fn replay(seed: Int): Receipt;
fn main() {
    var seed = 0;
    var sum = 0;
    while seed < 10000 {
        let receipt = replay(seed);
        if receipt.number != seed + 3 { print(-1); return {}; }
        sum = sum + receipt.number;
        seed = seed + 1;
    }
    print(sum);
}
"#,
        ),
    ] {
        let package = dir.join(pkg);
        fs::create_dir_all(&package).unwrap();
        let public = if pkg == "app" {
            r#"["main"]"#
        } else if !expose && pkg == "adapters" {
            r#"["live","simulated","Session","Live","Sim"]"#
        } else {
            r#"["*"]"#
        };
        fs::write(package.join("caiman.toml"),format!("package = \"{pkg}\"\nrole = \"{role}\"\nlayer = {layer}\ndepends = {deps}\nexposes = {public}\npure_domain = {}\n",pkg=="domain")).unwrap();
        let file = match pkg {
            "domain" => "core",
            "ports" => "api",
            "application" => "logic",
            "adapters" => "driver",
            _ => "main",
        };
        fs::write(package.join(format!("{file}.cm")), src).unwrap();
    }
    dir
}

fn run(dir: &Path, args: &[&str], ok: bool) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .current_dir(dir)
        .args(args)
        .arg("app/main.cm")
        .env(
            "CAIMAN_CFLAGS",
            "-O2 -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer",
        )
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("UBSAN_OPTIONS", "halt_on_error=1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.success(), ok, "{args:?}: {err}");
    if ok {
        String::from_utf8(out.stdout).unwrap()
    } else {
        err.into_owned()
    }
}

#[test]
fn substituted_port_prunes_the_pool_in_three_engines() {
    let dir = world("wire_five", true);
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        assert_eq!(run(&dir, args, true).trim(), "50025000");
    }
    for mode in ["--audit", "--emit-contexts"] {
        let report = run(&dir, &[mode, "--json"], true);
        let swapped: Vec<_> = report
            .lines()
            .filter(|l| l.contains("\"replay\"") && l.contains("\"lifetime\""))
            .collect();
        assert_eq!(swapped.len(), 2, "{report}");
        assert!(swapped.iter().any(|l| l.contains("simulated")));
        assert!(!swapped
            .iter()
            .any(|l| l.contains("acquire") || l.contains("\"live\"")));
    }
}

#[test]
fn a_private_provider_is_not_an_import() {
    let dir = world("wire_private", false);
    let out = run(&dir, &[], false);
    assert!(out.contains("E1501"), "{out}");
}
