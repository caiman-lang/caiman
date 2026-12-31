//! Lane 568 (DECISIONS 117.568; B-1563, B-1564): the manifest reader (`parse_toml` in prototype/src/pkg.rs), through the binary.
//! B-1563: a key written twice in one section of a manifest is an error that names the key, the section and the line (the
//! same key in two different sections stays valid). B-1564: a `#` inside a double-quoted value is part of the value, a `#`
//! outside one starts a comment, and an unterminated list names its key. Each case is a copy of `examples/ffi_libm/` with
//! its manifest replaced, run through the binary: exit 2, the text on stderr, `caiman.toml` named, stdout empty. Trees are
//! written under the git-ignored `scratch/manifest_keys_568/<test>/` at the repository root.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// The manifest of `examples/ffi_libm/` (checked by `libm_tree`): the cases below add or replace lines of it.
const BASE: &str = "package = \"ffi_libm\"\nlayer = 2\n[foreign.Libm]\nlink = \"m\"\nheader = \"math.h\"\n";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

fn run(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn copy_dir(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())) {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), &dest).unwrap();
        }
    }
}

/// An empty `scratch/manifest_keys_568/<name>/` holding a copy of `examples/ffi_libm/` as `pkg/`, whose manifest says
/// `manifest`. Returns the root (the working directory of the run).
fn libm_tree(name: &str, manifest: &str) -> PathBuf {
    let root = repo().join("scratch").join("manifest_keys_568").join(name);
    let _ = std::fs::remove_dir_all(&root);
    let pkg = root.join("pkg");
    std::fs::create_dir_all(&pkg).unwrap_or_else(|e| panic!("cannot create {}: {e}", pkg.display()));
    copy_dir(&repo().join("examples/ffi_libm"), &pkg);
    let path = pkg.join("caiman.toml");
    let shipped = std::fs::read_to_string(&path).unwrap();
    assert!(shipped.lines().filter(|l| !l.starts_with('#')).eq(BASE.lines()), "the example manifest changed: {shipped}");
    std::fs::write(&path, manifest).unwrap();
    root
}

fn expected() -> String {
    std::fs::read_to_string(repo().join("examples/ffi_libm/main.expected")).expect("examples/ffi_libm/main.expected")
}

/// The run of the example under `manifest` stops with exit 2 and every phrase of `wants` on stderr; the program does not run.
fn refused(name: &str, manifest: &str, wants: &[&str]) {
    let root = libm_tree(name, manifest);
    let out = run(&["pkg/main.cm"], &root);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{name}: {}", report(&out));
    for w in wants {
        assert!(err.contains(w), "{name}: wanted `{w}`\n{}", report(&out));
    }
    assert!(err.contains("caiman.toml"), "{name}: the manifest is not named\n{}", report(&out));
    assert!(out.stdout.is_empty(), "{name}: the program ran\n{}", report(&out));
    let _ = std::fs::remove_dir_all(&root);
}

/// The run of the example under `manifest` reads it and prints the example's bytes.
fn accepted(name: &str, manifest: &str) {
    let root = libm_tree(name, manifest);
    let out = run(&["pkg/main.cm"], &root);
    assert_eq!(out.status.code(), Some(0), "{name}: {}", report(&out));
    assert_eq!(text(&out.stdout), expected(), "{name}: {}", report(&out));
    let _ = std::fs::remove_dir_all(&root);
}

/// D1: one case per key kind; each text holds the key, the section and `appears twice`, with the line of the second one.
#[test]
fn repeated_key_is_refused_with_the_key_the_section_and_the_line() {
    // (case name, manifest, phrases)
    let cases: Vec<(&str, String, Vec<&str>)> = vec![
        ("link", BASE.replace("link = \"m\"\n", "link = \"m\"\nlink = [\"m\"]\n"), vec!["line 5:", "`link` of `[foreign.Libm]` appears twice"]),
        (
            "c_sources",
            BASE.replace("header = \"math.h\"\n", "c_sources = [\"a.c\"]\nheader = \"math.h\"\nc_sources = [\"b.c\"]\n"),
            vec!["line 7:", "`c_sources` of `[foreign.Libm]` appears twice"],
        ),
        ("header", format!("{BASE}header = \"math.h\"\n"), vec!["line 6:", "`header` of `[foreign.Libm]` appears twice"]),
        ("package", format!("package = \"other\"\n{BASE}"), vec!["line 2:", "`package` appears twice"]),
        ("depends", format!("depends = [\"a\"]\ndepends = [\"b\"]\n{BASE}"), vec!["line 2:", "`depends` appears twice"]),
        ("stack_mb", format!("stack_mb = 8\nstack_mb = 16\n{BASE}"), vec!["line 2:", "`stack_mb` appears twice"]),
        ("limits", format!("{BASE}[limits]\nmax_exposed = 3\nmax_exposed = 4\n"), vec!["line 8:", "`limits.max_exposed` appears twice"]),
    ];
    for (name, manifest, wants) in &cases {
        refused(&format!("repeated_{name}"), manifest, wants);
    }
}

/// D1: a repeated key is found past a comment line, past a blank line, and when the second one has spaces around the `=`.
#[test]
fn repeated_key_is_found_past_comments_and_spacing() {
    let manifest = BASE.replace("link = \"m\"\n", "link = \"m\"\n# a comment\n\n   link   =   [ \"m\" ]   # again\n");
    refused("repeated_spacing", &manifest, &["line 7:", "`link` of `[foreign.Libm]` appears twice"]);
}

/// D1: the same key name in two different sections is not a repeat, and a repeated section marker keeps its own text.
#[test]
fn repeated_key_name_in_two_foreign_sections_is_accepted() {
    let two = format!("{BASE}[foreign.Other]\nlink = \"m\"\nheader = \"math.h\"\n");
    accepted("repeated_two_sections", &two);
}

#[test]
fn repeated_section_marker_keeps_the_base_text() {
    // the second section copies the keys of the first (the usual way to write it twice): the repeated header is the error, not a key
    let manifest = format!("{BASE}[foreign.Libm]\nlink = \"m\"\nheader = \"math.h\"\n");
    refused("repeated_section", &manifest, &["section `[foreign.Libm]` appears twice"]);
    // the second section holds a key the first does not: the same error
    let manifest = format!("{BASE}[foreign.Libm]\nc_sources = [\"a.c\"]\n");
    refused("repeated_section_new_key", &manifest, &["section `[foreign.Libm]` appears twice"]);
}

/// D2: a `#` inside a double-quoted value is part of the value: `link = ["m#x"]` is now a library-name error (not an
/// unterminated list), and `header = "a#b.h"` is a valid header.
#[test]
fn quoted_hash_stays_in_the_value() {
    refused(
        "quoted_hash_link",
        &BASE.replace("link = \"m\"\n", "link = [\"m#x\"]\n"),
        &["`link` of `[foreign.Libm]` must be a library name"],
    );
    accepted("quoted_hash_header", &BASE.replace("header = \"math.h\"\n", "header = \"a#b.h\"\n"));
}

/// D2: a `#` outside a quoted string still starts a comment, right after the closing quote too.
#[test]
fn quoted_hash_outside_a_string_starts_a_comment() {
    accepted("quoted_hash_comment", &BASE.replace("link = \"m\"\n", "link = \"m\" # math\n"));
    accepted("quoted_hash_after_quote", &BASE.replace("link = \"m\"\n", "link = \"m\"# math\n"));
    accepted("quoted_hash_list_comment", &BASE.replace("link = \"m\"\n", "link = [\n  \"m\", # math\n]\n"));
}

/// D3: an unterminated list names the key it belongs to and keeps the phrase `unterminated list` at the start of the text.
#[test]
fn unterminated_list_names_the_key() {
    refused(
        "unterminated_foreign",
        &BASE.replace("link = \"m\"\n", "link = [\"m\"\n"),
        &["line 4: unterminated list: no `]` closes the value of `foreign.Libm.link`"],
    );
    // a list that is not closed runs on to the next `]`, so it is the last line of the file that can be unterminated
    refused("unterminated_top", "package = \"ffi_libm\"\ndepends = [\"a\"\n", &["line 2: unterminated list: no `]` closes the value of `depends`"]);
}
