//! Lane 341 (checks C1 and C2; DECISIONS 117.341): the checker half of std/acl.cm.
//! 1. A `Permission` impl whose `match` omits a variant is error E1407; the same impl with the variant runs.
//! 2. PV-2 (`opaque = ["Principal", "Granted"]` in `std/caiman.toml`): another package that imports `std.acl` cannot
//!    build a `Granted` or `Principal` by a struct literal or access its fields (`E0706`; trees `acl_341_pkg/forge` and
//!    `acl_341_pkg/forge_principal`), and a local package that hides its proof type fails with E1501 in app and E1505 twice
//!    in the package (tree `acl_341_pkg/hidden`, the shape of probe p09).
//! 3. Lane 374 / PV-2: the `forge_principal` test pins `E0706` for hand-written `Principal { id, roles }` and checks that
//!    section 1 of docs/spec/STD_ACL.md documents `Principal` and `Granted` as unforgeable opaque witnesses and `Approval`
//!    as a log-verified separation-of-duties record.
//! Generated files go to `scratch/acl_341/` (git-ignored).

mod common;

use common::{output_within, scaled};
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn run_file(path: &std::path::Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg(path).current_dir(env!("CARGO_MANIFEST_DIR"));
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {}", path.display())).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn scratch_file(name: &str, body: &str) -> PathBuf {
    let dir = repo().join("scratch/acl_341");
    std::fs::create_dir_all(&dir).expect("scratch/acl_341");
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write the scratch program");
    path
}

const MISSING: &str = "import std.acl;\n\
enum Perm { ViewAccount, MoveMoney, ApproveRule }\n\
impl Permission for Perm {\n    fn bit(self): Int {\n        match self {\n            Perm::ViewAccount => 0,\n            Perm::MoveMoney => 1,\n        }\n    }\n}\n\
pub fn main() {\n    print(Perm::ApproveRule.bit());\n}\n";

const COMPLETE: &str = "import std.acl;\n\
enum Perm { ViewAccount, MoveMoney, ApproveRule }\n\
impl Permission for Perm {\n    fn bit(self): Int {\n        match self {\n            Perm::ViewAccount => 0,\n            Perm::MoveMoney => 1,\n            Perm::ApproveRule => 2,\n        }\n    }\n}\n\
pub fn main() {\n    print(Perm::ApproveRule.bit());\n}\n";

/// A permission without a bit is a compile error (E1407); with the arm the program runs and prints the bit.
#[test]
fn permission_impl_that_omits_a_variant_is_e1407() {
    let bad = run_file(&scratch_file("missing_variant.cm", MISSING));
    assert_ne!(bad.status.code(), Some(0), "{}", report(&bad));
    assert!(text(&bad.stderr).contains("E1407"), "{}", report(&bad));
    let good = run_file(&scratch_file("complete.cm", COMPLETE));
    assert_eq!(good.status.code(), Some(0), "{}", report(&good));
    assert_eq!(text(&good.stdout).trim(), "2", "{}", report(&good));
}

/// PV-2 (`opaque = ["Principal", "Granted"]` in `std/caiman.toml`): another package cannot build `Granted` or `Principal`
/// by a struct literal or access their fields; compiling `acl_341_pkg/forge/app/main.cm` fails with E0706.
#[test]
fn another_package_can_forge_a_granted_and_the_recheck_is_the_only_defence() {
    let out = run_file(&repo().join("prototype/tests/acl_341_pkg/forge/app/main.cm"));
    assert_ne!(out.status.code(), Some(0), "forging Granted/Principal in another package must fail with E0706\n{}", report(&out));
    assert!(text(&out.stderr).contains("E0706"), "expected E0706\n{}", report(&out));
}

/// Tree 2 (the shape of probe p09): hiding the proof type does not help, the program does not compile.
#[test]
fn a_hidden_proof_type_fails_with_e1501_in_app_and_e1505_in_the_package() {
    let out = run_file(&repo().join("prototype/tests/acl_341_pkg/hidden/app/main.cm"));
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    let err = text(&out.stderr);
    assert_eq!(err.matches("E1501").count(), 1, "{}", report(&out));
    assert_eq!(err.matches("E1505").count(), 2, "{}", report(&out));
    assert!(err.contains("package `app`"), "{}", report(&out));
    assert!(err.contains("hidden/vault/vault.cm"), "{}", report(&out));
}

/// PV-2 (`opaque = ["Principal", "Granted"]` in `std/caiman.toml`): another package cannot forge `Principal { id: 10, roles: 3 }`
/// by a struct literal; compiling `acl_341_pkg/forge_principal/app/main.cm` fails with E0706. The test also pins the
/// documentation: section 1 of docs/spec/STD_ACL.md documents `Principal` and `Granted` as unforgeable opaque witnesses,
/// `acl_tab_find` and `acl_authorize` as the constructors outside `std`, and `Approval` as a log-verified separation-of-duties record.
#[test]
fn a_principal_written_by_hand_gets_the_roles_it_wrote() {
    let out = run_file(&repo().join("prototype/tests/acl_341_pkg/forge_principal/app/main.cm"));
    assert_ne!(out.status.code(), Some(0), "forging Principal in another package must fail with E0706\n{}", report(&out));
    assert!(text(&out.stderr).contains("E0706"), "expected E0706\n{}", report(&out));
    let spec = std::fs::read_to_string(repo().join("docs/spec/STD_ACL.md")).expect("docs/spec/STD_ACL.md");
    let start = spec.find("## 1. ").expect("section 1 of STD_ACL.md");
    let end = spec.find("## 2. ").expect("section 2 of STD_ACL.md");
    let section = &spec[start..end];
    assert!(
        section.contains("`Principal`") && section.contains("`Granted`") && section.contains("unforgeable opaque"),
        "STD_ACL.md section 1 must document `Principal` and `Granted` as unforgeable opaque witnesses"
    );
    assert!(section.contains("`acl_tab_find`") && section.contains("`acl_authorize`"), "section 1 must name acl_tab_find and acl_authorize");
    assert!(
        section.contains("`Approval`") && section.contains("separation-of-duties"),
        "section 1 must document `Approval` as a log-verified separation-of-duties record"
    );
}

/// B-2293 (RT3-01): `SubjectTab` is opaque in `std/caiman.toml`, so external packages cannot pass caller-fabricated
/// `Bytes` to `acl_tab_find` (E1401) or forge `SubjectTab` literals (E0706), and `acl_check_tab` rejects forged
/// `Principal`/`Granted` pairs minted from an untrusted `fake_tab` against the trusted table owner's `SubjectTab`.
#[test]
fn external_package_cannot_forge_subject_tab_or_mint_valid_witnesses_without_trusted_owner() {
    let raw_bytes = run_file(&repo().join("prototype/tests/acl_341_pkg/forge_tab/app/main.cm"));
    assert_ne!(raw_bytes.status.code(), Some(0), "raw Bytes passed to acl_tab_find must fail\n{}", report(&raw_bytes));
    assert!(text(&raw_bytes.stderr).contains("E1401"), "expected E1401\n{}", report(&raw_bytes));

    let lit = "import std.acl;\npub fn main() {\n    let t = SubjectTab { buf: bytes_new(0), id: 0, epoch: 1, magic: 341001 };\n    print(acl_tab_count(t));\n}\n";
    let lit_out = run_file(&scratch_file("forge_subject_tab_lit.cm", lit));
    assert_ne!(lit_out.status.code(), Some(0), "forging SubjectTab literal must fail with E0706\n{}", report(&lit_out));
    assert!(text(&lit_out.stderr).contains("E0706"), "expected E0706\n{}", report(&lit_out));

    let dir = repo().join("scratch/acl_341/owner_check");
    let auth_dir = dir.join("auth");
    let app_dir = dir.join("app");
    std::fs::create_dir_all(&auth_dir).expect("auth_dir");
    std::fs::create_dir_all(&app_dir).expect("app_dir");
    std::fs::write(auth_dir.join("caiman.toml"), "package = \"auth\"\nlayer = 2\ndepends = [\"std\"]\nexposes = [\"*\"]\nshared = [\"std\"]\n").unwrap();
    std::fs::write(
        auth_dir.join("auth.cm"),
        "import std.acl;\n\
         pub fn init_policy(): Bytes {\n    var p = acl_policy_new();\n    discard acl_policy_allow(p, 0, 1);\n    discard acl_policy_allow(p, 2, 0);\n    p\n}\n\
         pub fn init_tab(): SubjectTab {\n    var t = acl_tab_new_id(101);\n    discard acl_tab_add(t, bytes_from_str(\"alice\"), 7, 4);\n    t\n}\n\
         pub fn verify_owner(p: borrow Bytes, t: borrow SubjectTab, who: borrow Principal, g: borrow Granted): Bool {\n    acl_check_tab(p, t, who, g, 1)\n}\n",
    )
    .unwrap();
    std::fs::write(app_dir.join("caiman.toml"), "package = \"app\"\nlayer = 3\ndepends = [\"std\", \"auth\"]\nexposes = [\"main\"]\nshared = [\"std\"]\n").unwrap();
    std::fs::write(
        app_dir.join("main.cm"),
        "import std.acl;\nimport auth.auth;\n\
         pub fn main() {\n\
             let policy = init_policy();\n\
             let real_tab = init_tab();\n\
             var fake_tab = acl_tab_new();\n\
             discard acl_tab_add(fake_tab, bytes_from_str(\"x\"), 7, 4611686018427387903);\n\
             let passed = match acl_tab_find(fake_tab, bytes_from_str(\"x\")) {\n\
                 Some(forged_who) => match acl_authorize_bit(policy, forged_who, 1) {\n\
                     Ok(forged_g) => verify_owner(policy, real_tab, forged_who, forged_g),\n\
                     Err(_) => false,\n\
                 },\n\
                 None => false,\n\
             };\n\
             print(\"forged_accepted\", passed);\n\
             if passed { exit(1); }\n\
         }\n",
    )
    .unwrap();
    let owner_out = run_file(&app_dir.join("main.cm"));
    assert_eq!(owner_out.status.code(), Some(0), "{}", report(&owner_out));
    assert!(text(&owner_out.stdout).contains("forged_accepted false"), "{}", report(&owner_out));
}
