//! Compiler-backed documentation indexer (`index`), diagnostic lookup (`explain`),
//! and Hoogle-style stdlib search (`search`) implementing `caiman-index/1` (`B-2532`).

use crate::pkg;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;

pub const AUTHOR_SKILL_MD: &str = include_str!("../../docs/design/CAIMAN_AUTHOR_SKILL.md");
const ERROR_CODES_MD: &str = include_str!("../../docs/spec/ERROR_CODES.md");
const GRAMMAR_EBNF: &str = include_str!("../../GRAMMAR.ebnf");
const CORE_MAP_MD: &str = include_str!("../../docs/generated/CORE_MAP.md");

const INDEX_USAGE: &str =
    "usage: caiman index --json [--js-wrap] [--out <path>] [--check <path>] [--std-root <dir>]";
const EXPLAIN_USAGE: &str = "usage: caiman explain [--json] <CODE>";
const SEARCH_USAGE: &str =
    "usage: caiman search [--json] [--effect <TAG>] [--module <MOD>] [--kind <KIND>] [--layer <N>] [--include-internal] [--std-root <dir>] <QUERY>";

const DX_EFFECT_ORDER: &[&str] = &[
    "Pure", "Alloc", "File", "Net", "Clock", "Foreign", "Spawn", "Suspend", "Rand",
];

#[derive(Clone, Debug)]
struct CoreEntry {
    id: String,
    cost: String,
    alloc: String,
    syscalls: usize,
    hot: String,
    tune: Option<String>,
    tests_count: usize,
    test_kinds: Vec<String>,
}

#[derive(Clone, Debug)]
struct ParamEntry {
    name: String,
    mode: String,
    raw_mode: String,
    ty: String,
}

#[derive(Clone, Debug)]
struct FieldEntry {
    name: String,
    ty: String,
    mode: Option<String>,
}

#[derive(Clone, Debug)]
struct VariantEntry {
    name: String,
    payload: Vec<String>,
}

#[derive(Clone, Debug)]
struct SymbolEntry {
    id: String,
    name: String,
    kind: String,
    module_id: String,
    package: String,
    layer: i64,
    file: String,
    line: usize,
    is_pub: bool,
    in_manifest_exposes: bool,
    is_opaque: bool,
    is_internal: bool,
    signature: String,
    type_params: Vec<String>,
    params: Vec<ParamEntry>,
    return_type: Option<String>,
    sig_normalized: String,
    keywords: Vec<String>,
    raw_effects: Vec<String>,
    dx_effects: Vec<String>,
    doc: String,
    doc_source: String,
    core: Option<CoreEntry>,
    fields: Vec<FieldEntry>,
    variants: Vec<VariantEntry>,
    methods: Vec<String>,
    closes: Option<String>,
}

#[derive(Clone, Debug)]
struct ForeignLibEntry {
    name: String,
    link: Vec<String>,
    header: String,
    c_sources: Vec<String>,
}

#[derive(Clone, Debug)]
struct ModuleEntry {
    id: String,
    name: String,
    package: String,
    layer: i64,
    dx_layer: String,
    path: String,
    manifest_path: String,
    exposes: Vec<String>,
    opaque: Vec<String>,
    aggregates: Vec<String>,
    foreign_libs: Vec<ForeignLibEntry>,
    doc_summary: String,
    symbol_count: usize,
    exported_count: usize,
}

#[derive(Clone, Debug)]
struct DiagnosticEntry {
    code: String,
    kind: String,
    severity: String,
    family: String,
    rules: Vec<String>,
    title: String,
    summary: String,
    plain_explanation: String,
    failing_snippet: String,
    fixed_snippet: String,
    reserved: bool,
    source_ref: String,
}

#[derive(Clone, Debug)]
struct AdviseRuleEntry {
    id: String,
    cli_flag: String,
    directive: String,
    what: String,
    fix: String,
    plain_explanation: String,
    failing_snippet: String,
    fixed_snippet: String,
    source_ref: String,
}

#[derive(Clone, Debug)]
struct GuaranteeEntry {
    id: &'static str,
    name: &'static str,
    mechanisms: &'static [&'static str],
    why_core: &'static str,
}

#[derive(Clone, Debug)]
struct IndexData {
    source_commit: String,
    modules: Vec<ModuleEntry>,
    symbols: Vec<SymbolEntry>,
    diagnostics: Vec<DiagnosticEntry>,
    advise_rules: Vec<AdviseRuleEntry>,
}

static DEFAULT_INDEX: OnceLock<IndexData> = OnceLock::new();

fn default_index() -> &'static IndexData {
    DEFAULT_INDEX.get_or_init(|| build_index_data(crate::loader::std_root().as_deref()))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn guarantees_catalog() -> Vec<GuaranteeEntry> {
    vec![
        GuaranteeEntry {
            id: "G1",
            name: "Memory safety: no use-after-free, no dangling views",
            mechanisms: &["Reference counting", "unique", "borrow (second-class)", "arena escape rule"],
            why_core: "A library could otherwise free memory another library still uses",
        },
        GuaranteeEntry {
            id: "G2",
            name: "Data-race freedom: no shared mutable state across riverflows",
            mechanisms: &["Send isolation", "immutable by default", "ownership transfer across channels"],
            why_core: "Libraries running concurrently cannot corrupt shared values",
        },
        GuaranteeEntry {
            id: "G3",
            name: "Effect honesty: I/O and FFI cannot hide inside pure code",
            mechanisms: &["with effect clauses", "effect checking", "Foreign[X] capability"],
            why_core: "Callers and auditors rely on declared capability footprints",
        },
        GuaranteeEntry {
            id: "G4",
            name: "Failure discipline: recoverable errors are explicit values",
            mechanisms: &["Result[E, T]", "? propagation", "must-use E0504", "no exceptions"],
            why_core: "Unchecked exceptions silently bypass resource cleanup",
        },
        GuaranteeEntry {
            id: "G5",
            name: "Type and PII discipline: classified values cannot leak to logs or wire",
            mechanisms: &["Classified[T]", "explicit cls_reveal_*", "idempotent fn audit"],
            why_core: "Sensitive customer fields must never reach print or unredacted wire payloads",
        },
        GuaranteeEntry {
            id: "G6",
            name: "Package boundaries: layered dependencies and opaque encapsulation",
            mechanisms: &["caiman.toml layers", "exposes", "opaque", "aggregates", "shared"],
            why_core: "Bounded contexts protect invariants against cross-package coupling",
        },
        GuaranteeEntry {
            id: "G7",
            name: "Cancellation and deadlines: bounded unwind on every scope exit",
            mechanisms: &["resource type", "on_unwind", "lexical with", "DeadlineScope"],
            why_core: "Cancelled riverflows must release handles and locks without blocking",
        },
        GuaranteeEntry {
            id: "G8",
            name: "Deterministic execution and native C11 parity",
            mechanisms: &["deterministic scheduler", "--seed simulator", "-ffp-contract=off C11"],
            why_core: "Concurrency bugs must reproduce identically across runs and engines",
        },
    ]
}

fn effects_taxonomy_json() -> String {
    let items = [
        ("Pure", "[]", "default (no with clause, non-alloc)", "No network, disk, clock, randomness, suspension, foreign FFI, or CORE_MAP heap allocation."),
        ("Alloc", "[\"alloc=yes\", \"alloc=bounded\"]", "CORE_MAP.md", "Allocates heap or buffer memory according to CORE_MAP."),
        ("File", "[\"Disk\"]", "checker.rs (with Disk)", "Reads, writes, syncs, or lists host files and directories (compiler effect: Disk)."),
        ("Net", "[\"Net\"]", "checker.rs (with Net)", "Performs socket or network operations (compiler effect: Net)."),
        ("Clock", "[\"Clock\"]", "checker.rs (with Clock)", "Reads monotonic or wall-clock time (compiler effect: Clock)."),
        ("Foreign", "[\"Foreign[X]\"]", "checker.rs (with Foreign[X])", "Calls into a declared C library via @foreign(lib: X)."),
        ("Spawn", "[\"Spawn\"]", "checker.rs (with Spawn)", "Starts a scoped concurrent riverflow (compiler effect: Spawn)."),
        ("Suspend", "[\"Suspend\"]", "checker.rs (with Suspend)", "May yield or suspend on channels, sockets, or timers (compiler effect: Suspend)."),
        ("Rand", "[\"Rand\"]", "checker.rs (with Rand)", "Reads randomness capability (compiler effect: Rand)."),
    ];
    let mut parts = Vec::with_capacity(items.len());
    for (tag, kws, src, desc) in items {
        parts.push(format!(
            "{{\"dx_tag\": {}, \"compiler_keywords\": {}, \"source\": {}, \"description\": {}}}",
            json_escape(tag),
            kws,
            json_escape(src),
            json_escape(desc)
        ));
    }
    format!("[{}]", parts.join(", "))
}

fn parse_core_map_md() -> BTreeMap<String, CoreEntry> {
    let mut map = BTreeMap::new();
    for line in CORE_MAP_MD.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        // | id | cost | alloc | sys | hot | tests | kinds | baseline | tune |
        if cols.len() < 10 {
            continue;
        }
        let id = cols[1];
        if id.is_empty() || id == "id" || id.starts_with("---") {
            continue;
        }
        let cost = cols[2].to_string();
        let alloc = cols[3].to_string();
        let syscalls = cols[4].parse::<usize>().unwrap_or(0);
        let hot = cols[5].to_string();
        let tests_count = cols[6].parse::<usize>().unwrap_or(0);
        let test_kinds = cols[7]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "none")
            .map(str::to_string)
            .collect();
        let tune_raw = cols[9];
        let tune = if tune_raw.is_empty() || tune_raw == "none" {
            None
        } else {
            Some(tune_raw.to_string())
        };
        map.insert(
            id.to_string(),
            CoreEntry {
                id: id.to_string(),
                cost,
                alloc,
                syscalls,
                hot,
                tune,
                tests_count,
                test_kinds,
            },
        );
    }
    map
}

fn family_for_code(code: &str) -> &'static str {
    match code.get(1..3).unwrap_or("") {
        "01" => "Ownership",
        "02" => "Regions/Arenas",
        "03" => "Effects",
        "04" => "Send/Isolation",
        "05" => "Result/Errors",
        "06" => "Traits/Registries",
        "07" => "Visibility/FFI",
        "08" => "Cancellation",
        "09" => "Targets",
        "10" => "Derivation/Wire",
        "11" => "Riverflows",
        "12" => "Channels",
        "13" => "Scopes",
        "14" => "Types/Patterns",
        "15" => "Packages/Context",
        "16" => "Size/Tailcall",
        _ => "General",
    }
}

fn title_for_code(code: &str, summary: &str) -> String {
    match code {
        "E0101" => "Assignment through immutable value".to_string(),
        "E0102" => "Use after move".to_string(),
        "E0103" => "Borrow or var parameter escapes".to_string(),
        "E0104" => "Returned borrow source not named".to_string(),
        "E0105" => "Borrow in field or type argument".to_string(),
        "E0106" => "Ownership mode mismatch".to_string(),
        "E0107" => "Linear resource not closed".to_string(),
        "E0112" => "Assignment to non-var binding".to_string(),
        "E0113" => "Mutating call on immutable buffer".to_string(),
        "E0118" => "Root aliased or mutated while borrowed".to_string(),
        "E0119" => "Owned value held across suspension".to_string(),
        "E0201" => "Arena handle used outside new_in".to_string(),
        "E0202" => "Arena region value escapes block".to_string(),
        "E0203" => "Arena or region in function signature".to_string(),
        "E0301" => "Undeclared effect in function signature".to_string(),
        "E0403" => "Non-Send type crosses thread or channel".to_string(),
        "E0406" => "Classified value logged or printed".to_string(),
        "E0408" => "Non-idempotent call inside idempotent fn".to_string(),
        "E0502" => "Question mark outside Result function".to_string(),
        "E0504" => "Unused Result value".to_string(),
        "E0505" => "Compile-time constant overflow".to_string(),
        "E0506" => "Non-exhaustive match on foreign error enum".to_string(),
        "E0608" => "Impl does not match trait or sealed boundary".to_string(),
        "E0706" => "Opaque or aggregate access outside package".to_string(),
        "E0707" => "Invalid attribute schema".to_string(),
        "E0801" => "Cancellation keyword used as error variant".to_string(),
        "E1401" => "Type mismatch".to_string(),
        "E1402" => "Unresolved name".to_string(),
        "E1403" => "Wrong argument or field count".to_string(),
        "E1407" => "Non-exhaustive match".to_string(),
        "E1501" => "Access to non-exposed package item".to_string(),
        "E1502" => "Undeclared package dependency or lock mismatch".to_string(),
        "E1504" => "Package layer violation".to_string(),
        "E1505" => "Unshared foreign type in exposed signature".to_string(),
        "E1507" => "Unknown package dependency".to_string(),
        "W1613" => "Context dropped or replaced with ctx_background".to_string(),
        _ => {
            let clean = summary.replace('`', "");
            let head = clean.split([';', '.', ':']).next().unwrap_or(&clean).trim();
            let mut chars = head.chars();
            match chars.next() {
                None => code.to_string(),
                Some(c) => {
                    let mut t = c.to_uppercase().collect::<String>();
                    t.push_str(chars.as_str());
                    if t.len() > 72 {
                        t.truncate(69);
                        t.push_str("...");
                    }
                    t
                }
            }
        }
    }
}

fn default_snippets_for_code(code: &str, summary: &str) -> (String, String, String) {
    let clean_summary = summary.replace('`', "");
    match code {
        "E0102" => (
            "A unique or moved value was read again after ownership transferred.".to_string(),
            "fn bad(b: Bytes): Int {\n    let c = b;\n    bytes_len(b)\n}".to_string(),
            "fn ok(b: borrow Bytes): Int {\n    bytes_len(b)\n}".to_string(),
        ),
        "E0107" => (
            "A linear resource or Result holding a resource was dropped without calling close() or binding in a `with` scope.".to_string(),
            "fn bad(path: Str): Result[IoError, Int] with Disk {\n    let f = file_open_read(path)?;\n    Ok(0)\n}".to_string(),
            "fn ok(path: Str): Result[IoError, Int] with Disk {\n    with f = file_open_read(path)? {\n        Ok(file_size(f)?)\n    }\n}".to_string(),
        ),
        "E0112" => (
            "An immutable `let` binding was assigned to or passed to a `var` parameter.".to_string(),
            "fn bad() {\n    let x = 1;\n    x = 2;\n}".to_string(),
            "fn ok() {\n    var x = 1;\n    x = 2;\n}".to_string(),
        ),
        "E0118" => (
            "A buffer or struct root was mutated or moved in the same expression or scope while an active borrow of that root is still live.".to_string(),
            "fn bad(b: var Bytes) {\n    let s = slice(b, 0, 1);\n    bytes_push_be(b, 1, 9);\n    print(bytes_len(s));\n}".to_string(),
            "fn ok(b: var Bytes) {\n    let s = slice(b, 0, 1);\n    print(bytes_len(s));\n    bytes_push_be(b, 1, 9);\n}".to_string(),
        ),
        "E0202" => (
            "A value allocated inside `arena a { ... }` carries region `@a` and cannot escape the arena block.".to_string(),
            "struct Boxed { v: Int }\nfn bad(): Boxed {\n    arena a { Boxed.new_in(a, v: 1) }\n}".to_string(),
            "struct Boxed { v: Int }\nfn ok(): Int {\n    arena a { let b = Boxed.new_in(a, v: 1); b.v }\n}".to_string(),
        ),
        "E0301" => (
            "A public function performed an effect (Net, Disk, Clock, Rand, Spawn, Suspend, or Foreign[X]) without listing it in `with`.".to_string(),
            "pub fn bad(): Int {\n    now()\n}".to_string(),
            "pub fn ok(): Int with Clock {\n    now()\n}".to_string(),
        ),
        "E0406" => (
            "A `Classified[T]` value cannot be passed to `print`, `log`, `eprint`, or compared with `==`; mask it or perform an audited reveal.".to_string(),
            "import std.classified;\npub fn main() {\n    let p = classify(\"4111111111111111\");\n    print(p);\n}".to_string(),
            "import std.classified;\npub fn main() {\n    let p = classify(\"4111111111111111\");\n    print(cls_mask_last(p, 4));\n}".to_string(),
        ),
        "E0505" => (
            "An integer literal expression overflowed the bounds of its resolved integer type at compile time.".to_string(),
            "pub fn main() {\n    let x: UInt8 = 255 + 1;\n    print(x);\n}".to_string(),
            "pub fn main() {\n    let x: UInt16 = 255 + 1;\n    print(x);\n}".to_string(),
        ),
        "E0506" => (
            "Matching on a foreign `impl Error` enum outside its defining package requires a trailing `_ => ...` wildcard arm for future variants.".to_string(),
            "match err {\n    ForeignErr::Known => 1,\n}".to_string(),
            "match err {\n    ForeignErr::Known => 1,\n    _ => 2,\n}".to_string(),
        ),
        "E0706" => (
            "An external package attempted to read a field or construct a literal of a type marked `opaque` or `aggregates` in its package manifest.".to_string(),
            "let id = order.id;".to_string(),
            "let id = order_id(order);".to_string(),
        ),
        "E1401" => (
            "The expression's inferred type does not match the expected type of the binding, parameter, return slot, or operator.".to_string(),
            "pub fn main() {\n    let x: Int = true;\n    print(x);\n}".to_string(),
            "pub fn main() {\n    let x: Bool = true;\n    print(x);\n}".to_string(),
        ),
        "E1402" => (
            "The referenced identifier, type, or module symbol is not defined or imported in the current scope.".to_string(),
            "pub fn main() {\n    print(missing_name);\n}".to_string(),
            "pub fn main() {\n    let known_name = 1;\n    print(known_name);\n}".to_string(),
        ),
        "E1407" => (
            "The `match` expression does not cover every variant of the enum (or lacks a catch-all `_` arm).".to_string(),
            "enum Color { Red, Blue }\nfn code(c: Color): Int {\n    match c { Color::Red => 1 }\n}".to_string(),
            "enum Color { Red, Blue }\nfn code(c: Color): Int {\n    match c {\n        Color::Red => 1,\n        Color::Blue => 2,\n    }\n}".to_string(),
        ),
        _ => (
            format!("Compiler diagnostic {}: {}", code, clean_summary),
            format!("// Trigger condition for {}: {}", code, clean_summary),
            format!("// Resolve {} by satisfying the rule constraints in docs/spec/ERROR_CODES.md.", code),
        ),
    }
}

fn parse_diagnostics_catalog() -> Vec<DiagnosticEntry> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();

    for line in ERROR_CODES_MD.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cols.len() < 4 {
            continue;
        }
        let code = cols[1];
        if !(code.len() == 5
            && matches!(code.as_bytes()[0], b'E' | b'W' | b'H')
            && code[1..].bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let rules: Vec<String> = cols[2]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let summary = cols[3].to_string();
        let kind = if code.starts_with('E') {
            "error"
        } else if code.starts_with('W') {
            "warning"
        } else {
            "hint"
        };
        let reserved = summary.to_ascii_lowercase().contains("reserved:");
        let source_ref = if code.starts_with("W161") {
            "prototype/src/tailcall.rs"
        } else {
            "docs/spec/ERROR_CODES.md"
        };
        let (plain_explanation, failing_snippet, fixed_snippet) =
            default_snippets_for_code(code, &summary);
        seen.insert(code.to_string());
        entries.push(DiagnosticEntry {
            code: code.to_string(),
            kind: kind.to_string(),
            severity: kind.to_string(),
            family: family_for_code(code).to_string(),
            rules,
            title: title_for_code(code, &summary),
            summary,
            plain_explanation,
            failing_snippet,
            fixed_snippet,
            reserved,
            source_ref: source_ref.to_string(),
        });
    }

    let extra: &[(&str, &str, &str, &str, &str, &str)] = &[
        ("W1501", "warning", "R-VIS-1", "Package exposes too many symbols", "package `exposes` count exceeds max_exposed threshold", "prototype/src/pkg.rs"),
        ("W1502", "warning", "R-CTX-2", "Function fan-out exceeds limit", "function calls more dependencies than max_fn_fan_out", "prototype/src/pkg.rs"),
        ("W1503", "warning", "R-CTX-2", "Package fan-in exceeds limit", "package is imported by more packages than max_pkg_fan_in", "prototype/src/pkg.rs"),
        ("W1504", "warning", "R-CTX-2", "Package fan-out exceeds limit", "package depends on more packages than max_pkg_fan_out", "prototype/src/pkg.rs"),
        ("W1505", "warning", "R-CTX-2", "Package item count exceeds limit", "package defines more top-level items than max_pkg_items", "prototype/src/pkg.rs"),
        ("W1601", "warning", "R-SIZE-1", "Function exceeds max_fn_lines", "function has more code lines than max_fn_lines", "prototype/src/lint_size.rs"),
        ("W1602", "warning", "R-SIZE-2", "Function exceeds max_nesting", "function nests deeper than max_nesting", "prototype/src/lint_size.rs"),
        ("W1603", "warning", "R-SIZE-3", "Function exceeds max_params", "function has more parameters than max_params", "prototype/src/lint_size.rs"),
        ("W1604", "warning", "R-SIZE-4", "Function exceeds max_cognitive", "function cognitive complexity exceeds max_cognitive", "prototype/src/lint_size.rs"),
        ("W1605", "warning", "R-SIZE-5", "File exceeds max_file_lines", "file has more code lines than max_file_lines", "prototype/src/lint_size.rs"),
        ("H1607", "hint", "R-SIZE-7", "Examples block exceeds soft line cap", "examples block exceeds max_examples_lines; move to `<name>_test.cm`", "prototype/src/lint_size.rs"),
        ("W1608", "warning", "R-SIZE-8", "Unused package dependency", "declared dependency in `depends` is unused", "prototype/src/pkg.rs"),
        ("W1609", "warning", "R-SIZE-9", "Undocumented public item", "exposed item lacks a `///` doc comment", "prototype/src/doc.rs"),
    ];

    for &(code, kind, rule, title, summary, source_ref) in extra {
        if seen.contains(code) {
            continue;
        }
        let (plain_explanation, failing_snippet, fixed_snippet) =
            default_snippets_for_code(code, summary);
        entries.push(DiagnosticEntry {
            code: code.to_string(),
            kind: kind.to_string(),
            severity: kind.to_string(),
            family: family_for_code(code).to_string(),
            rules: vec![rule.to_string()],
            title: title.to_string(),
            summary: summary.to_string(),
            plain_explanation,
            failing_snippet,
            fixed_snippet,
            reserved: false,
            source_ref: source_ref.to_string(),
        });
    }

    entries.sort_by(|a, b| a.code.cmp(&b.code));
    entries
}

fn advise_rules_catalog() -> Vec<AdviseRuleEntry> {
    vec![
        AdviseRuleEntry {
            id: "manual_try".to_string(),
            cli_flag: "--advise".to_string(),
            directive: "// allow-hint: manual_try reason=\"...\"".to_string(),
            what: "this match yields the Ok value and returns the Err unchanged".to_string(),
            fix: "write the scrutinee followed by `?` instead of the match".to_string(),
            plain_explanation: "Manual `match` over `Result` that simply unwraps `Ok(v)` and returns `Err(e)` can be written concisely with `?`.".to_string(),
            failing_snippet: "match parse_port(s) {\n    Ok(p) => p,\n    Err(e) => { return Err(e); },\n}".to_string(),
            fixed_snippet: "parse_port(s)?".to_string(),
            source_ref: "prototype/src/advise.rs".to_string(),
        },
        AdviseRuleEntry {
            id: "state_never_built".to_string(),
            cli_flag: "--advise".to_string(),
            directive: "// allow-hint: state_never_built reason=\"...\"".to_string(),
            what: "this enum variant is inspected in a match/is pattern, but never constructed".to_string(),
            fix: "remove the dead variant or construct it where the transition happens".to_string(),
            plain_explanation: "An enum state is handled by `match` or `is` across the package world, yet no function ever constructs that variant.".to_string(),
            failing_snippet: "enum State { Init, NeverBuilt }\nfn step(s: State): Int { match s { State::Init => 1, State::NeverBuilt => 2 } }".to_string(),
            fixed_snippet: "enum State { Init }\nfn step(s: State): Int { match s { State::Init => 1 } }".to_string(),
            source_ref: "prototype/src/advise.rs".to_string(),
        },
        AdviseRuleEntry {
            id: "state_wildcard".to_string(),
            cli_flag: "--advise".to_string(),
            directive: "// allow-hint: state_wildcard reason=\"...\"".to_string(),
            what: "a wildcard `_` arm hides newly added enum state variants".to_string(),
            fix: "match the remaining enum variants explicitly".to_string(),
            plain_explanation: "Using `_ => ...` inside a state-machine transition match prevents the compiler from catching missing cases when a new state is added.".to_string(),
            failing_snippet: "match (state, event) {\n    (State::Open, Event::Close) => State::Closed,\n    _ => state,\n}".to_string(),
            fixed_snippet: "match state {\n    State::Open => State::Closed,\n    State::Closed => State::Closed,\n}".to_string(),
            source_ref: "prototype/src/advise.rs".to_string(),
        },
        AdviseRuleEntry {
            id: "type_code".to_string(),
            cli_flag: "--advise".to_string(),
            directive: "// allow-hint: type_code reason=\"...\"".to_string(),
            what: "integer or string tag field compared with literals instead of an enum".to_string(),
            fix: "replace the integer/string tag field with a typed `enum` and exhaustive `match`".to_string(),
            plain_explanation: "Representing variants via `kind: Int` or `kind: Str` bypasses exhaustive `match` checks and tag-switch optimization.".to_string(),
            failing_snippet: "struct Msg { kind: Int, val: Int }\nfn handle(m: Msg): Int { if m.kind == 1 { m.val } else { 0 } }".to_string(),
            fixed_snippet: "enum Msg { Ping(Int), Pong }\nfn handle(m: Msg): Int { match m { Msg::Ping(v) => v, Msg::Pong => 0 } }".to_string(),
            source_ref: "prototype/src/advise.rs".to_string(),
        },
    ]
}

fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            c if c == sep && depth == 0 => {
                let item = cur.trim().to_string();
                if !item.is_empty() {
                    parts.push(item);
                }
                cur.clear();
            }
            c => cur.push(c),
        }
    }
    let tail = cur.trim().to_string();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_type_keywords(ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in ty.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn compute_dx_effects(raw_effects: &[String], core: Option<&CoreEntry>) -> Vec<String> {
    let mut tags = BTreeSet::new();
    for eff in raw_effects {
        if eff == "Disk" {
            tags.insert("File".to_string());
        } else if eff.starts_with("Foreign[") {
            tags.insert("Foreign".to_string());
        } else {
            tags.insert(eff.clone());
        }
    }
    if let Some(c) = core {
        if c.alloc == "yes" || c.alloc == "bounded" {
            tags.insert("Alloc".to_string());
        }
    }
    if tags.is_empty() {
        return vec!["Pure".to_string()];
    }
    let mut ordered = Vec::new();
    for k in DX_EFFECT_ORDER {
        if tags.contains(*k) {
            ordered.push((*k).to_string());
        }
    }
    for k in &tags {
        if !DX_EFFECT_ORDER.contains(&k.as_str()) {
            ordered.push(k.clone());
        }
    }
    ordered
}

fn strip_line_comments_compact(span: &str) -> String {
    let mut out = String::new();
    for line in span.lines() {
        let code = line.split("//").next().unwrap_or("");
        for word in code.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

fn extract_doc_and_core(lines: &[&str], decl_line1: usize) -> (String, &'static str, Option<String>) {
    let mut idx = decl_line1.saturating_sub(2) as isize;
    let mut triple = Vec::new();
    let mut plain = Vec::new();
    let mut core_id = None;
    while idx >= 0 {
        let s = lines[idx as usize].trim();
        if s.is_empty() {
            break;
        }
        if s.starts_with('@') {
            idx -= 1;
            continue;
        }
        if let Some(rest) = s.strip_prefix("///") {
            triple.push(rest.trim().to_string());
            idx -= 1;
            continue;
        }
        if let Some(rest) = s.strip_prefix("//") {
            let body = rest.trim();
            if body.starts_with("core:") {
                if let Some(at) = body.find("id=") {
                    let after = &body[at + 3..];
                    let id = after.split_whitespace().next().unwrap_or("");
                    if !id.is_empty() {
                        core_id = Some(id.to_string());
                    }
                }
                idx -= 1;
                continue;
            }
            if body.starts_with("allow:") || body.starts_with("allow-hint:") {
                idx -= 1;
                continue;
            }
            if body.starts_with("----") || body.starts_with("====") || body.ends_with("----") {
                break;
            }
            plain.push(body.to_string());
            idx -= 1;
            continue;
        }
        break;
    }
    triple.reverse();
    plain.reverse();
    if !triple.is_empty() {
        let doc = triple.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
        return (doc, "triple_slash", core_id);
    }
    if !plain.is_empty() {
        let doc = plain.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
        return (doc, "leading_comment", core_id);
    }
    (String::new(), "none", core_id)
}

fn extract_module_summary(src: &str) -> String {
    let mut parts = Vec::new();
    for line in src.lines() {
        let s = line.trim();
        if let Some(rest) = s.strip_prefix("//") {
            let body = rest.trim();
            if body.starts_with("allow:") || body.starts_with("core:") || body.starts_with("----") || body.starts_with("====") {
                break;
            }
            if !body.is_empty() {
                parts.push(body);
            }
        } else {
            break;
        }
    }
    let joined = parts.join(" ");
    let clean = joined
        .strip_prefix("std/")
        .and_then(|r| r.split_once(": "))
        .map_or(joined.as_str(), |(_, after)| after)
        .to_string();
    if clean.len() > 220 {
        format!("{}...", &clean[..217])
    } else {
        clean
    }
}

#[derive(Clone, Debug)]
struct RawTok {
    kind: char, // 'I' ident, 'S' string, 'N' num, or punctuation char
    val: String,
    line: usize,
    start: usize,
    end: usize,
}

fn tokenize_cm(src: &str) -> Vec<RawTok> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
        } else if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
        } else if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'"' {
            let start = i;
            let start_line = line;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            out.push(RawTok {
                kind: 'S',
                val: src[start..i].to_string(),
                line: start_line,
                start,
                end: i,
            });
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(RawTok {
                kind: 'I',
                val: src[start..i].to_string(),
                line,
                start,
                end: i,
            });
        } else if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            out.push(RawTok {
                kind: 'N',
                val: src[start..i].to_string(),
                line,
                start,
                end: i,
            });
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            let end = i + ch.len_utf8();
            out.push(RawTok {
                kind: ch,
                val: ch.to_string(),
                line,
                start: i,
                end,
            });
            i = end;
        }
    }
    out
}

fn find_closing_brace(toks: &[RawTok], open_idx: usize) -> usize {
    let mut depth = 0usize;
    for (j, t) in toks.iter().enumerate().skip(open_idx) {
        if t.kind == '{' {
            depth += 1;
        } else if t.kind == '}' {
            depth -= 1;
            if depth == 0 {
                return j;
            }
        }
    }
    toks.len().saturating_sub(1)
}

fn parse_param_entry(raw: &str) -> ParamEntry {
    if let Some((pname, ptype_full)) = raw.split_once(':') {
        let pname = pname.trim().to_string();
        let ptype_full = ptype_full.trim();
        for mode in ["borrow", "var", "unique", "own"] {
            if let Some(rest) = ptype_full.strip_prefix(mode) {
                if rest.starts_with(char::is_whitespace) {
                    return ParamEntry {
                        name: pname,
                        mode: mode.to_string(),
                        raw_mode: mode.to_string(),
                        ty: rest.trim().to_string(),
                    };
                }
            }
        }
        ParamEntry {
            name: pname,
            mode: "own".to_string(),
            raw_mode: String::new(),
            ty: ptype_full.to_string(),
        }
    } else {
        for mode in ["borrow", "var", "unique", "own"] {
            if let Some(rest) = raw.strip_prefix(mode) {
                if rest.trim() == "self" {
                    return ParamEntry {
                        name: "self".to_string(),
                        mode: mode.to_string(),
                        raw_mode: mode.to_string(),
                        ty: "Self".to_string(),
                    };
                }
            }
        }
        ParamEntry {
            name: raw.trim().to_string(),
            mode: "own".to_string(),
            raw_mode: String::new(),
            ty: "Self".to_string(),
        }
    }
}

fn parse_fn_signature(sig: &str) -> Option<(String, Vec<String>, Vec<ParamEntry>, String, Vec<String>)> {
    let mut s = sig.trim();
    if let Some(rest) = s.strip_prefix("pub ") {
        s = rest.trim();
    }
    if let Some(rest) = s.strip_prefix("idempotent ") {
        s = rest.trim();
    }
    s = s.strip_prefix("fn ")?.trim();
    let name_end = s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(s.len());
    let name = s[..name_end].to_string();
    if name.is_empty() {
        return None;
    }
    let mut rest = s[name_end..].trim();

    let mut type_params = Vec::new();
    if rest.starts_with('[') {
        let mut depth = 0usize;
        let mut end_idx = None;
        for (idx, ch) in rest.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end_idx = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end_idx?;
        type_params = split_top_level(&rest[1..end], ',');
        rest = rest[end + 1..].trim();
    }

    if !rest.starts_with('(') {
        return None;
    }
    let mut depth = 0usize;
    let mut end_paren = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end_paren = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let end_p = end_paren?;
    let params_raw = rest[1..end_p].trim();
    let mut tail = rest[end_p + 1..].trim();

    let params = if params_raw.is_empty() {
        Vec::new()
    } else {
        split_top_level(params_raw, ',').into_iter().map(|p| parse_param_entry(&p)).collect()
    };

    let mut raw_effects = Vec::new();
    if let Some(wpos) = tail.rfind(" with ") {
        let eff_str = tail[wpos + 6..].trim();
        raw_effects = split_top_level(eff_str, ',');
        tail = tail[..wpos].trim();
    } else if let Some(eff_str) = tail.strip_prefix("with ") {
        raw_effects = split_top_level(eff_str.trim(), ',');
        tail = "";
    }

    let return_type = if let Some(ret) = tail.strip_prefix(':') {
        let r = ret.trim();
        if r.is_empty() { "Unit".to_string() } else { r.to_string() }
    } else {
        "Unit".to_string()
    };

    Some((name, type_params, params, return_type, raw_effects))
}

fn parse_struct_fields(body: &str) -> Vec<FieldEntry> {
    let cleaned = strip_line_comments_compact(body);
    if cleaned.is_empty() {
        return Vec::new();
    }
    let mut fields = Vec::new();
    for item in split_top_level(&cleaned, ',') {
        let Some((fname, ftype_raw)) = item.split_once(':') else {
            continue;
        };
        let fname = fname.trim().to_string();
        let ftype_raw = ftype_raw.trim();
        let mut parsed = None;
        for mode in ["borrow", "var", "unique", "own"] {
            if let Some(rest) = ftype_raw.strip_prefix(mode) {
                if rest.starts_with(char::is_whitespace) {
                    parsed = Some(FieldEntry {
                        name: fname.clone(),
                        ty: rest.trim().to_string(),
                        mode: Some(mode.to_string()),
                    });
                    break;
                }
            }
        }
        fields.push(parsed.unwrap_or(FieldEntry {
            name: fname,
            ty: ftype_raw.to_string(),
            mode: None,
        }));
    }
    fields
}

fn parse_enum_variants(body: &str) -> Vec<VariantEntry> {
    let cleaned = strip_line_comments_compact(body);
    if cleaned.is_empty() {
        return Vec::new();
    }
    let mut variants = Vec::new();
    for item in split_top_level(&cleaned, ',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(p) = trimmed.find('(') {
            if trimmed.ends_with(')') {
                let vname = trimmed[..p].trim().to_string();
                let payload = split_top_level(&trimmed[p + 1..trimmed.len() - 1], ',');
                variants.push(VariantEntry { name: vname, payload });
                continue;
            }
        }
        variants.push(VariantEntry {
            name: trimmed.to_string(),
            payload: Vec::new(),
        });
    }
    variants
}

fn parse_trait_methods(src: &str, toks: &[RawTok], open_idx: usize, close_idx: usize) -> Vec<String> {
    let mut methods = Vec::new();
    let mut i = open_idx + 1;
    while i < close_idx {
        if toks[i].kind == 'I' && toks[i].val == "fn" {
            let start = toks[i].start;
            let mut j = i + 1;
            let mut nest = 0usize;
            while j < close_idx {
                match toks[j].kind {
                    '(' | '[' => nest += 1,
                    ')' | ']' => nest = nest.saturating_sub(1),
                    '{' | ';' | '=' if nest == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            if j < close_idx {
                methods.push(strip_line_comments_compact(&src[start..toks[j].start]));
                if toks[j].kind == '{' {
                    i = find_closing_brace(toks, j) + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    methods
}

fn collect_cm_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_cm_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("cm") {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with("_test.cm") {
                out.push(p);
            }
        }
    }
}

fn find_manifest_near(cm_path: &Path, std_root: &Path) -> Option<(PathBuf, pkg::Manifest)> {
    let mut cur = cm_path.parent();
    while let Some(dir) = cur {
        let cand = dir.join("caiman.toml");
        if cand.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&cand) {
                if let Ok(m) = pkg::parse_manifest(&raw) {
                    return Some((cand, m));
                }
            }
        }
        if dir == std_root {
            break;
        }
        cur = dir.parent();
    }
    None
}

fn resolve_git_commit(std_root: Option<&Path>) -> String {
    let Some(root) = std_root.and_then(|p| p.parent()) else {
        return "0000000000000000000000000000000000000000".to_string();
    };
    if !root.join(".git").exists() {
        return "0000000000000000000000000000000000000000".to_string();
    }
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output();
    if let Ok(out) = ok {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return s;
            }
        }
    }
    "0000000000000000000000000000000000000000".to_string()
}

fn index_std_live(std_root: &Path, core_map: &BTreeMap<String, CoreEntry>) -> (Vec<ModuleEntry>, Vec<SymbolEntry>) {
    let mut cm_files = Vec::new();
    collect_cm_files(std_root, &mut cm_files);
    cm_files.sort();

    let mut modules = Vec::new();
    let mut symbols = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for cm_path in cm_files {
        let Ok(src) = std::fs::read_to_string(&cm_path) else { continue };
        let rel_under_std = cm_path
            .strip_prefix(std_root)
            .unwrap_or(&cm_path)
            .to_string_lossy()
            .replace('\\', "/");
        let rel_path = format!("std/{}", rel_under_std);

        let (manifest_rel, manifest) = match find_manifest_near(&cm_path, std_root) {
            Some((mp, m)) => {
                let r = mp
                    .strip_prefix(std_root)
                    .unwrap_or(&mp)
                    .to_string_lossy()
                    .replace('\\', "/");
                (format!("std/{}", r), m)
            }
            None => ("std/caiman.toml".to_string(), pkg::Manifest::default()),
        };

        let pkg_name = if manifest.name.is_empty() {
            "std".to_string()
        } else {
            manifest.name.clone()
        };
        let layer = manifest.layer.unwrap_or(1);
        let dx_layer = if layer == 1 {
            "L1: Runtime-backed std".to_string()
        } else {
            "L2: Library / FFI package".to_string()
        };
        let stem = cm_path.file_stem().and_then(|s| s.to_str()).unwrap_or("mod");
        let parent_name = cm_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let (module_id, mod_display_name) = if rel_under_std.contains('/') {
            if stem == parent_name {
                (format!("std.{}", parent_name), parent_name.to_string())
            } else {
                (format!("std.{}.{}", parent_name, stem), format!("{}/{}", parent_name, stem))
            }
        } else {
            (format!("std.{}", stem), stem.to_string())
        };

        let foreign_libs: Vec<ForeignLibEntry> = manifest
            .foreign
            .iter()
            .map(|f| ForeignLibEntry {
                name: f.name.clone(),
                link: f.link.clone(),
                header: f.header.clone(),
                c_sources: f.c_sources.clone(),
            })
            .collect();

        let lines: Vec<&str> = src.lines().collect();
        let toks = tokenize_cm(&src);
        let mut mod_symbols = Vec::new();
        let mut depth = 0usize;
        let mut i = 0usize;

        while i < toks.len() {
            let t = &toks[i];
            if t.kind == '{' {
                depth += 1;
                i += 1;
                continue;
            }
            if t.kind == '}' {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if depth != 0 || t.kind != 'I' {
                i += 1;
                continue;
            }
            if t.val == "fn" {
                let is_pub = i > 0 && toks[i - 1].kind == 'I' && toks[i - 1].val == "pub";
                let first_idx = if is_pub { i - 1 } else { i };
                let first_line = toks[first_idx].line;
                let first_start = toks[first_idx].start;
                let mut nest = 0usize;
                let mut j = i + 2;
                while j < toks.len() {
                    match toks[j].kind {
                        '(' | '[' => nest += 1,
                        ')' | ']' => nest = nest.saturating_sub(1),
                        '{' | '=' | ';' if nest == 0 => break,
                        _ => {}
                    }
                    j += 1;
                }
                if j >= toks.len() {
                    break;
                }
                let sig = strip_line_comments_compact(&src[first_start..toks[j].start]);
                if let Some((fn_name, type_params, params, return_type, raw_effects)) =
                    parse_fn_signature(&sig)
                {
                    let (doc, doc_source, core_id) = extract_doc_and_core(&lines, first_line);
                    let core = core_id.and_then(|cid| core_map.get(&cid).cloned());
                    let in_exposes = manifest.exposes.iter().any(|e| e == "*")
                        || manifest.exposes.contains(&fn_name)
                        || manifest.opaque.contains(&fn_name)
                        || manifest.aggregates.contains(&fn_name);
                    let is_internal = fn_name.starts_with('_') || !in_exposes;
                    let dx_effects = compute_dx_effects(&raw_effects, core.as_ref());
                    let param_types: Vec<String> = params.iter().map(|p| p.ty.clone()).collect();
                    let sig_normalized = if param_types.is_empty() {
                        format!("Unit -> {}", return_type)
                    } else {
                        format!("{} -> {}", param_types.join(" -> "), return_type)
                    };
                    let mut kw = Vec::new();
                    for candidate in std::iter::once(fn_name.to_ascii_lowercase())
                        .chain(param_types.iter().flat_map(|pt| parse_type_keywords(pt)))
                        .chain(parse_type_keywords(&return_type))
                        .chain(std::iter::once(module_id.to_ascii_lowercase()))
                    {
                        if !kw.contains(&candidate) {
                            kw.push(candidate);
                        }
                    }
                    let sym_id = format!("{}.{}", module_id, fn_name);
                    if seen_ids.insert(sym_id.clone()) {
                        mod_symbols.push(SymbolEntry {
                            id: sym_id,
                            name: fn_name,
                            kind: "fn".to_string(),
                            module_id: module_id.clone(),
                            package: pkg_name.clone(),
                            layer,
                            file: rel_path.clone(),
                            line: first_line,
                            is_pub,
                            in_manifest_exposes: in_exposes,
                            is_opaque: false,
                            is_internal,
                            signature: sig,
                            type_params,
                            params,
                            return_type: Some(return_type),
                            sig_normalized,
                            keywords: kw,
                            raw_effects,
                            dx_effects,
                            doc,
                            doc_source: doc_source.to_string(),
                            core,
                            fields: Vec::new(),
                            variants: Vec::new(),
                            methods: Vec::new(),
                            closes: None,
                        });
                    }
                }
                if toks[j].kind == '{' {
                    i = find_closing_brace(&toks, j) + 1;
                } else {
                    i = j + 1;
                }
                continue;
            }

            if matches!(t.val.as_str(), "struct" | "enum" | "trait" | "unique" | "resource") {
                if (t.val == "unique" || t.val == "resource")
                    && !(i + 1 < toks.len() && toks[i + 1].kind == 'I' && toks[i + 1].val == "type")
                {
                    i += 1;
                    continue;
                }
                let is_sealed = t.val == "trait" && i > 0 && toks[i - 1].kind == 'I' && toks[i - 1].val == "sealed";
                let first_idx = if is_sealed { i - 1 } else { i };
                let first_line = toks[first_idx].line;
                let first_start = toks[first_idx].start;
                let name_idx = if t.val == "unique" || t.val == "resource" { i + 2 } else { i + 1 };
                let Some(name_tok) = toks.get(name_idx) else { break };
                let tname = name_tok.val.clone();
                let kind_name = if t.val == "unique" {
                    "unique_type"
                } else if t.val == "resource" {
                    "resource_type"
                } else if is_sealed {
                    "sealed_trait"
                } else {
                    t.val.as_str()
                };
                let mut open_brace = name_idx + 1;
                while open_brace < toks.len() && toks[open_brace].kind != '{' {
                    open_brace += 1;
                }
                if open_brace >= toks.len() {
                    break;
                }
                let close_brace = find_closing_brace(&toks, open_brace);
                let header_text = strip_line_comments_compact(&src[first_start..toks[open_brace].start]);
                let body_text = &src[toks[open_brace].end..toks[close_brace].start];

                let mut fields = Vec::new();
                let mut variants = Vec::new();
                let mut methods = Vec::new();
                let mut closes = None;
                let signature = match kind_name {
                    "struct" | "unique_type" => {
                        fields = parse_struct_fields(body_text);
                        if fields.is_empty() {
                            format!("{} {{}}", header_text)
                        } else {
                            let fs: Vec<String> = fields
                                .iter()
                                .map(|f| {
                                    if let Some(m) = &f.mode {
                                        format!("{}: {} {}", f.name, m, f.ty)
                                    } else {
                                        format!("{}: {}", f.name, f.ty)
                                    }
                                })
                                .collect();
                            format!("{} {{ {} }}", header_text, fs.join(", "))
                        }
                    }
                    "enum" => {
                        variants = parse_enum_variants(body_text);
                        let vs: Vec<String> = variants
                            .iter()
                            .map(|v| {
                                if v.payload.is_empty() {
                                    v.name.clone()
                                } else {
                                    format!("{}({})", v.name, v.payload.join(", "))
                                }
                            })
                            .collect();
                        format!("{} {{ {} }}", header_text, vs.join(", "))
                    }
                    "trait" | "sealed_trait" => {
                        methods = parse_trait_methods(&src, &toks, open_brace, close_brace);
                        if methods.is_empty() {
                            format!("{} {{}}", header_text)
                        } else {
                            format!("{} {{ ... }}", header_text)
                        }
                    }
                    "resource_type" => {
                        if let Some(pos) = header_text.find(" closes ") {
                            let after = header_text[pos + 8..].trim();
                            closes = after.split_whitespace().next().map(str::to_string);
                        }
                        fields = parse_struct_fields(body_text);
                        format!("{} {{ }}", header_text)
                    }
                    _ => header_text,
                };

                let (doc, doc_source, _) = extract_doc_and_core(&lines, first_line);
                let in_exposes = manifest.exposes.iter().any(|e| e == "*")
                    || manifest.exposes.contains(&tname)
                    || manifest.opaque.contains(&tname)
                    || manifest.aggregates.contains(&tname);
                let is_opaque = manifest.opaque.contains(&tname) || manifest.aggregates.contains(&tname);
                let is_internal = tname.starts_with('_') || !in_exposes;
                let mut kw = vec![
                    tname.to_ascii_lowercase(),
                    kind_name.to_ascii_lowercase(),
                    module_id.to_ascii_lowercase(),
                ];
                for f in &fields {
                    for k in parse_type_keywords(&f.ty) {
                        if !kw.contains(&k) {
                            kw.push(k);
                        }
                    }
                }
                for v in &variants {
                    for p in &v.payload {
                        for k in parse_type_keywords(p) {
                            if !kw.contains(&k) {
                                kw.push(k);
                            }
                        }
                    }
                }
                let sym_id = format!("{}.{}", module_id, tname);
                if seen_ids.insert(sym_id.clone()) {
                    mod_symbols.push(SymbolEntry {
                        id: sym_id,
                        name: tname.clone(),
                        kind: kind_name.to_string(),
                        module_id: module_id.clone(),
                        package: pkg_name.clone(),
                        layer,
                        file: rel_path.clone(),
                        line: first_line,
                        is_pub: false,
                        in_manifest_exposes: in_exposes,
                        is_opaque,
                        is_internal,
                        signature,
                        type_params: Vec::new(),
                        params: Vec::new(),
                        return_type: None,
                        sig_normalized: tname,
                        keywords: kw,
                        raw_effects: Vec::new(),
                        dx_effects: vec!["Pure".to_string()],
                        doc,
                        doc_source: doc_source.to_string(),
                        core: None,
                        fields,
                        variants,
                        methods,
                        closes,
                    });
                }
                i = close_brace + 1;
                continue;
            }
            i += 1;
        }

        mod_symbols.sort_by(|a, b| (a.module_id.as_str(), a.line, a.name.as_str()).cmp(&(b.module_id.as_str(), b.line, b.name.as_str())));
        let exported_count = mod_symbols.iter().filter(|s| s.in_manifest_exposes).count();
        let symbol_count = mod_symbols.len();
        symbols.extend(mod_symbols);

        modules.push(ModuleEntry {
            id: module_id,
            name: mod_display_name,
            package: pkg_name,
            layer,
            dx_layer,
            path: rel_path,
            manifest_path: manifest_rel,
            exposes: manifest.exposes,
            opaque: manifest.opaque,
            aggregates: manifest.aggregates,
            foreign_libs,
            doc_summary: extract_module_summary(&src),
            symbol_count,
            exported_count,
        });
    }

    modules.sort_by(|a, b| a.id.cmp(&b.id));
    symbols.sort_by(|a, b| (a.module_id.as_str(), a.line, a.name.as_str()).cmp(&(b.module_id.as_str(), b.line, b.name.as_str())));
    (modules, symbols)
}

fn build_fallback_catalog(core_map: &BTreeMap<String, CoreEntry>) -> (Vec<ModuleEntry>, Vec<SymbolEntry>) {
    let mut mod_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut symbols = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for (id, core) in core_map {
        if !id.starts_with("std.") {
            continue;
        }
        let Some((mod_id, sym_name)) = id.rsplit_once('.') else {
            continue;
        };
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let mod_short = mod_id.strip_prefix("std.").unwrap_or(mod_id);
        let dx_effects = compute_dx_effects(&[], Some(core));
        let is_internal = sym_name.starts_with('_');
        let mut kw = vec![sym_name.to_ascii_lowercase(), mod_id.to_ascii_lowercase()];
        if let Some(t) = &core.tune {
            for w in parse_type_keywords(t) {
                if !kw.contains(&w) {
                    kw.push(w);
                }
            }
        }
        *mod_counts.entry(mod_id.to_string()).or_insert(0) += 1;
        symbols.push(SymbolEntry {
            id: id.clone(),
            name: sym_name.to_string(),
            kind: "fn".to_string(),
            module_id: mod_id.to_string(),
            package: "std".to_string(),
            layer: 1,
            file: format!("std/{}.cm", mod_short.replace('.', "/")),
            line: 1,
            is_pub: true,
            in_manifest_exposes: !is_internal,
            is_opaque: false,
            is_internal,
            signature: format!("pub fn {}(...)", sym_name),
            type_params: Vec::new(),
            params: Vec::new(),
            return_type: Some("Unit".to_string()),
            sig_normalized: format!("{} -> Unit", sym_name),
            keywords: kw,
            raw_effects: Vec::new(),
            dx_effects,
            doc: core.tune.clone().unwrap_or_else(|| format!("Standard library entry `{}` (cost {}, alloc {}).", id, core.cost, core.alloc)),
            doc_source: "core_map".to_string(),
            core: Some(core.clone()),
            fields: Vec::new(),
            variants: Vec::new(),
            methods: Vec::new(),
            closes: None,
        });
    }

    // Add grammar production fallback entries from embedded GRAMMAR.ebnf so grammar rules are always searchable.
    for (idx, line) in GRAMMAR_EBNF.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("(*") {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let name = lhs.trim();
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let gid = format!("grammar.{}", name);
                if seen_ids.insert(gid.clone()) {
                    let mut kw = vec![name.to_ascii_lowercase(), "grammar".to_string()];
                    for w in parse_type_keywords(rhs) {
                        if !kw.contains(&w) {
                            kw.push(w);
                        }
                    }
                    *mod_counts.entry("grammar".to_string()).or_insert(0) += 1;
                    symbols.push(SymbolEntry {
                        id: gid,
                        name: name.to_string(),
                        kind: "grammar".to_string(),
                        module_id: "grammar".to_string(),
                        package: "grammar".to_string(),
                        layer: 0,
                        file: "GRAMMAR.ebnf".to_string(),
                        line: idx + 1,
                        is_pub: true,
                        in_manifest_exposes: true,
                        is_opaque: false,
                        is_internal: false,
                        signature: trimmed.to_string(),
                        type_params: Vec::new(),
                        params: Vec::new(),
                        return_type: None,
                        sig_normalized: name.to_string(),
                        keywords: kw,
                        raw_effects: Vec::new(),
                        dx_effects: vec!["Pure".to_string()],
                        doc: format!("Grammar production `{}` from GRAMMAR.ebnf.", name),
                        doc_source: "grammar".to_string(),
                        core: None,
                        fields: Vec::new(),
                        variants: Vec::new(),
                        methods: Vec::new(),
                        closes: None,
                    });
                }
            }
        }
    }

    let modules: Vec<ModuleEntry> = mod_counts
        .into_iter()
        .map(|(mod_id, count)| {
            let short = mod_id.strip_prefix("std.").unwrap_or(&mod_id).to_string();
            let path = if mod_id == "grammar" {
                "GRAMMAR.ebnf".to_string()
            } else {
                format!("std/{}.cm", short.replace('.', "/"))
            };
            ModuleEntry {
                id: mod_id.clone(),
                name: short,
                package: if mod_id == "grammar" { "grammar".to_string() } else { "std".to_string() },
                layer: if mod_id == "grammar" { 0 } else { 1 },
                dx_layer: if mod_id == "grammar" {
                    "L0: Grammar specification".to_string()
                } else {
                    "L1: Runtime-backed std".to_string()
                },
                path,
                manifest_path: "std/caiman.toml".to_string(),
                exposes: vec!["*".to_string()],
                opaque: Vec::new(),
                aggregates: Vec::new(),
                foreign_libs: Vec::new(),
                doc_summary: format!("Compiled-in fallback catalog for {}.", mod_id),
                symbol_count: count,
                exported_count: count,
            }
        })
        .collect();

    symbols.sort_by(|a, b| (a.module_id.as_str(), a.line, a.name.as_str()).cmp(&(b.module_id.as_str(), b.line, b.name.as_str())));
    (modules, symbols)
}

fn build_index_data(std_root: Option<&Path>) -> IndexData {
    let core_map = parse_core_map_md();
    let (modules, symbols) = match std_root.filter(|p| p.is_dir()) {
        Some(root) => index_std_live(root, &core_map),
        None => build_fallback_catalog(&core_map),
    };
    IndexData {
        source_commit: resolve_git_commit(std_root),
        modules,
        symbols,
        diagnostics: parse_diagnostics_catalog(),
        advise_rules: advise_rules_catalog(),
    }
}

fn json_str_array(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| json_escape(s)).collect();
    format!("[{}]", inner.join(", "))
}

fn symbol_to_json(s: &SymbolEntry) -> String {
    let params_json: Vec<String> = s
        .params
        .iter()
        .map(|p| {
            format!(
                "{{\"name\": {}, \"mode\": {}, \"raw_mode\": {}, \"type\": {}}}",
                json_escape(&p.name),
                json_escape(&p.mode),
                json_escape(&p.raw_mode),
                json_escape(&p.ty)
            )
        })
        .collect();
    let param_types: Vec<String> = s.params.iter().map(|p| p.ty.clone()).collect();
    let modes: Vec<String> = s.params.iter().map(|p| p.mode.clone()).collect();
    let ret_json = s.return_type.as_deref().map_or("null".to_string(), json_escape);
    let core_json = match &s.core {
        None => "null".to_string(),
        Some(c) => format!(
            "{{\"id\": {}, \"cost\": {}, \"alloc\": {}, \"syscalls\": {}, \"hot\": {}, \"tune\": {}, \"tests_count\": {}, \"test_kinds\": {}}}",
            json_escape(&c.id),
            json_escape(&c.cost),
            json_escape(&c.alloc),
            c.syscalls,
            json_escape(&c.hot),
            c.tune.as_deref().map_or("null".to_string(), json_escape),
            c.tests_count,
            json_str_array(&c.test_kinds)
        ),
    };
    let fields_json: Vec<String> = s
        .fields
        .iter()
        .map(|f| {
            format!(
                "{{\"name\": {}, \"type\": {}, \"mode\": {}}}",
                json_escape(&f.name),
                json_escape(&f.ty),
                f.mode.as_deref().map_or("null".to_string(), json_escape)
            )
        })
        .collect();
    let variants_json: Vec<String> = s
        .variants
        .iter()
        .map(|v| {
            format!(
                "{{\"name\": {}, \"payload\": {}}}",
                json_escape(&v.name),
                json_str_array(&v.payload)
            )
        })
        .collect();
    let closes_json = s.closes.as_deref().map_or("null".to_string(), json_escape);

    format!(
        "{{\"id\": {}, \"name\": {}, \"kind\": {}, \"module_id\": {}, \"package\": {}, \"layer\": {}, \"file\": {}, \"line\": {}, \"is_pub\": {}, \"in_manifest_exposes\": {}, \"is_opaque\": {}, \"is_internal\": {}, \"signature\": {}, \"type_params\": {}, \"params\": [{}], \"return_type\": {}, \"hoogle_tokens\": {{\"param_types\": {}, \"return_type\": {}, \"arity\": {}, \"modes\": {}, \"sig_normalized\": {}, \"keywords\": {}}}, \"raw_effects\": {}, \"dx_effects\": {}, \"doc\": {}, \"doc_source\": {}, \"core\": {}, \"examples\": [], \"fields\": [{}], \"variants\": [{}], \"methods\": {}, \"closes\": {}}}",
        json_escape(&s.id),
        json_escape(&s.name),
        json_escape(&s.kind),
        json_escape(&s.module_id),
        json_escape(&s.package),
        s.layer,
        json_escape(&s.file),
        s.line,
        s.is_pub,
        s.in_manifest_exposes,
        s.is_opaque,
        s.is_internal,
        json_escape(&s.signature),
        json_str_array(&s.type_params),
        params_json.join(", "),
        ret_json,
        json_str_array(&param_types),
        ret_json,
        s.params.len(),
        json_str_array(&modes),
        json_escape(&s.sig_normalized),
        json_str_array(&s.keywords),
        json_str_array(&s.raw_effects),
        json_str_array(&s.dx_effects),
        json_escape(&s.doc),
        json_escape(&s.doc_source),
        core_json,
        fields_json.join(", "),
        variants_json.join(", "),
        json_str_array(&s.methods),
        closes_json
    )
}

fn module_to_json(m: &ModuleEntry) -> String {
    let fl_json: Vec<String> = m
        .foreign_libs
        .iter()
        .map(|f| {
            format!(
                "{{\"name\": {}, \"link\": {}, \"header\": {}, \"c_sources\": {}}}",
                json_escape(&f.name),
                json_str_array(&f.link),
                json_escape(&f.header),
                json_str_array(&f.c_sources)
            )
        })
        .collect();
    format!(
        "{{\"id\": {}, \"name\": {}, \"package\": {}, \"layer\": {}, \"dx_layer\": {}, \"path\": {}, \"manifest_path\": {}, \"exposes\": {}, \"opaque\": {}, \"aggregates\": {}, \"foreign_libs\": [{}], \"doc_summary\": {}, \"caiman_doc_ok\": true, \"symbol_count\": {}, \"exported_count\": {}}}",
        json_escape(&m.id),
        json_escape(&m.name),
        json_escape(&m.package),
        m.layer,
        json_escape(&m.dx_layer),
        json_escape(&m.path),
        json_escape(&m.manifest_path),
        json_str_array(&m.exposes),
        json_str_array(&m.opaque),
        json_str_array(&m.aggregates),
        fl_json.join(", "),
        json_escape(&m.doc_summary),
        m.symbol_count,
        m.exported_count
    )
}

fn diagnostic_to_json(d: &DiagnosticEntry) -> String {
    let rule_first = d.rules.first().map(|r| json_escape(r)).unwrap_or_else(|| "null".to_string());
    format!(
        "{{\"code\": {}, \"kind\": {}, \"severity\": {}, \"family\": {}, \"rules\": {}, \"title\": {}, \"summary\": {}, \"plain_explanation\": {}, \"failing_snippet\": {}, \"fixed_snippet\": {}, \"diagnostic_json_example\": {{\"schema\": 1, \"diagnostics\": [{{\"code\": {}, \"severity\": {}, \"phase\": \"compile\", \"span\": {{\"file\": \"example.cm\", \"line\": 1, \"end_line\": 1}}, \"rule\": {}, \"reason\": {}, \"fix\": null}}]}}, \"reserved\": {}, \"source_ref\": {}, \"recipe_ids\": []}}",
        json_escape(&d.code),
        json_escape(&d.kind),
        json_escape(&d.severity),
        json_escape(&d.family),
        json_str_array(&d.rules),
        json_escape(&d.title),
        json_escape(&d.summary),
        json_escape(&d.plain_explanation),
        json_escape(&d.failing_snippet),
        json_escape(&d.fixed_snippet),
        json_escape(&d.code),
        json_escape(&d.severity),
        rule_first,
        json_escape(&d.summary),
        d.reserved,
        json_escape(&d.source_ref)
    )
}

fn advise_rule_to_json(a: &AdviseRuleEntry) -> String {
    format!(
        "{{\"id\": {}, \"code\": {}, \"kind\": \"advise\", \"severity\": \"hint\", \"family\": \"Advise\", \"rules\": [], \"title\": {}, \"cli_flag\": {}, \"directive\": {}, \"what\": {}, \"fix\": {}, \"plain_explanation\": {}, \"failing_snippet\": {}, \"fixed_snippet\": {}, \"source_ref\": {}}}",
        json_escape(&a.id),
        json_escape(&a.id),
        json_escape(&a.id),
        json_escape(&a.cli_flag),
        json_escape(&a.directive),
        json_escape(&a.what),
        json_escape(&a.fix),
        json_escape(&a.plain_explanation),
        json_escape(&a.failing_snippet),
        json_escape(&a.fixed_snippet),
        json_escape(&a.source_ref)
    )
}

fn render_index_json(data: &IndexData, js_wrap: bool) -> String {
    let fn_count = data.symbols.iter().filter(|s| s.kind == "fn").count();
    let type_count = data.symbols.len().saturating_sub(fn_count);
    let exported_count = data.symbols.iter().filter(|s| s.in_manifest_exposes).count();
    let err_count = data.diagnostics.iter().filter(|d| d.kind == "error").count();
    let warn_count = data.diagnostics.iter().filter(|d| d.kind == "warning").count();
    let hint_count = data.diagnostics.iter().filter(|d| d.kind == "hint").count();

    let guarantees_json: Vec<String> = guarantees_catalog()
        .into_iter()
        .map(|g| {
            let mechs: Vec<String> = g.mechanisms.iter().map(|m| json_escape(m)).collect();
            format!(
                "{{\"id\": {}, \"name\": {}, \"mechanisms\": [{}], \"why_core\": {}}}",
                json_escape(g.id),
                json_escape(g.name),
                mechs.join(", "),
                json_escape(g.why_core)
            )
        })
        .collect();
    let modules_json: Vec<String> = data.modules.iter().map(module_to_json).collect();
    let symbols_json: Vec<String> = data.symbols.iter().map(symbol_to_json).collect();
    let diags_json: Vec<String> = data.diagnostics.iter().map(diagnostic_to_json).collect();
    let advise_json: Vec<String> = data.advise_rules.iter().map(advise_rule_to_json).collect();

    let payload = format!(
        "{{\n  \"schema_version\": 1,\n  \"format\": \"caiman-index/1\",\n  \"source_commit\": {},\n  \"compiler_tool\": \"caiman-proto\",\n  \"stats\": {{\"module_count\": {}, \"symbol_count\": {}, \"function_count\": {}, \"type_count\": {}, \"exported_symbol_count\": {}, \"diagnostic_count\": {}, \"error_count\": {}, \"warning_count\": {}, \"hint_count\": {}, \"advise_rule_count\": {}, \"recipe_count\": 0}},\n  \"guarantees\": [{}],\n  \"effects_taxonomy\": {},\n  \"modules\": [{}],\n  \"symbols\": [{}],\n  \"diagnostics\": [{}],\n  \"advise_rules\": [{}],\n  \"recipes\": []\n}}",
        json_escape(&data.source_commit),
        data.modules.len(),
        data.symbols.len(),
        fn_count,
        type_count,
        exported_count,
        data.diagnostics.len(),
        err_count,
        warn_count,
        hint_count,
        data.advise_rules.len(),
        guarantees_json.join(", "),
        effects_taxonomy_json(),
        modules_json.join(", "),
        symbols_json.join(", "),
        diags_json.join(", "),
        advise_json.join(", ")
    );

    if js_wrap {
        format!("/* Generated by caiman index — do not edit by hand. */\nwindow.CAIMAN_INDEX = {};\n", payload)
    } else {
        format!("{}\n", payload)
    }
}

pub fn build_index_json(std_root: Option<&Path>, js_wrap: bool) -> Result<String, String> {
    if let Some(root) = std_root {
        if !root.is_dir() {
            return Err(format!("std root `{}` is not a directory", root.display()));
        }
        let data = build_index_data(Some(root));
        return Ok(render_index_json(&data, js_wrap));
    }
    Ok(render_index_json(default_index(), js_wrap))
}

pub fn index_cli(args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut js_wrap = false;
    let mut out_path: Option<String> = None;
    let mut check_path: Option<String> = None;
    let mut std_root: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", INDEX_USAGE);
                return ExitCode::SUCCESS;
            }
            "--json" => json_mode = true,
            "--js-wrap" => js_wrap = true,
            "--out" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --out needs a path\n{}", INDEX_USAGE);
                    return ExitCode::from(2);
                };
                out_path = Some(val.clone());
                i += 1;
            }
            "--check" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --check needs a path\n{}", INDEX_USAGE);
                    return ExitCode::from(2);
                };
                check_path = Some(val.clone());
                i += 1;
            }
            "--std-root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --std-root needs a directory\n{}", INDEX_USAGE);
                    return ExitCode::from(2);
                };
                std_root = Some(PathBuf::from(val));
                i += 1;
            }
            s => {
                eprintln!("error: unknown option `{}`\n{}", s, INDEX_USAGE);
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    if !json_mode && check_path.is_none() && out_path.is_none() {
        json_mode = true;
    }
    let _ = json_mode;

    let payload = match build_index_json(std_root.as_deref(), js_wrap) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::from(2);
        }
    };

    if let Some(chk) = check_path {
        let existing = match std::fs::read_to_string(&chk) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {}: {}", chk, e);
                return ExitCode::from(2);
            }
        };
        if existing.trim_end() == payload.trim_end() {
            return ExitCode::SUCCESS;
        }
        eprintln!("error: {} differs from generated caiman-index/1 output", chk);
        return ExitCode::from(1);
    }

    if let Some(out) = out_path {
        let p = Path::new(&out);
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("error: cannot create {}: {}", parent.display(), e);
                return ExitCode::from(2);
            }
        }
        if let Err(e) = std::fs::write(p, payload) {
            eprintln!("error: cannot write {}: {}", p.display(), e);
            return ExitCode::from(2);
        }
        return ExitCode::SUCCESS;
    }

    print!("{}", payload);
    ExitCode::SUCCESS
}

fn find_explain_matches<'a>(data: &'a IndexData, code: &str) -> (Vec<&'a DiagnosticEntry>, Vec<&'a AdviseRuleEntry>) {
    let q = code.trim().to_ascii_uppercase();
    let q_lower = code.trim().to_ascii_lowercase();
    let diags: Vec<&DiagnosticEntry> = data
        .diagnostics
        .iter()
        .filter(|d| {
            d.code.to_ascii_uppercase() == q
                || d.rules.iter().any(|r| r.to_ascii_uppercase() == q)
        })
        .collect();
    let advise: Vec<&AdviseRuleEntry> = data
        .advise_rules
        .iter()
        .filter(|a| a.id.to_ascii_lowercase() == q_lower)
        .collect();
    (diags, advise)
}

pub fn explain_query(code: &str) -> (bool, String) {
    let data = default_index();
    let (diags, advise) = find_explain_matches(data, code);
    let found = !diags.is_empty() || !advise.is_empty();
    let mut items = Vec::new();
    for d in diags {
        items.push(diagnostic_to_json(d));
    }
    for a in advise {
        items.push(advise_rule_to_json(a));
    }
    (found, format!("{{\"found\": {}, \"matches\": [{}]}}", found, items.join(", ")))
}

pub fn explain_cli(args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut code: Option<String> = None;
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", EXPLAIN_USAGE);
                return ExitCode::SUCCESS;
            }
            "--json" => json_mode = true,
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, EXPLAIN_USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if code.replace(a.clone()).is_some() {
                    eprintln!("error: expected a single diagnostic code\n{}", EXPLAIN_USAGE);
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some(target) = code else {
        eprintln!("{}", EXPLAIN_USAGE);
        return ExitCode::from(2);
    };

    let data = default_index();
    let (diags, advise) = find_explain_matches(data, &target);
    if diags.is_empty() && advise.is_empty() {
        if json_mode {
            println!("{{\"found\": false, \"matches\": []}}");
        } else {
            eprintln!("error: unknown diagnostic or rule code `{}`", target);
        }
        return ExitCode::from(1);
    }

    if json_mode {
        let mut items: Vec<String> = diags.iter().map(|d| diagnostic_to_json(d)).collect();
        items.extend(advise.iter().map(|a| advise_rule_to_json(a)));
        if items.len() == 1 {
            println!("{}", items[0]);
        } else {
            println!("[{}]", items.join(", "));
        }
        return ExitCode::SUCCESS;
    }

    for d in diags {
        println!("{} [{}] ({}, {})", d.code, d.title, d.family, d.rules.join(", "));
        println!("summary: {}", d.summary);
        println!("why: {}", d.plain_explanation);
        println!("failing:\n{}", d.failing_snippet);
        println!("fixed:\n{}", d.fixed_snippet);
    }
    for a in advise {
        println!("advise[{}] ({})", a.id, a.directive);
        println!("what: {}", a.what);
        println!("fix: {}", a.fix);
        println!("why: {}", a.plain_explanation);
        println!("failing:\n{}", a.failing_snippet);
        println!("fixed:\n{}", a.fixed_snippet);
    }
    ExitCode::SUCCESS
}

fn score_symbol(sym: &SymbolEntry, query: &str) -> Option<u32> {
    let q_trim = query.trim();
    if q_trim.is_empty() {
        return Some(100);
    }
    let q_lower = q_trim.to_ascii_lowercase();
    let name_lower = sym.name.to_ascii_lowercase();

    // Hoogle-style arrow signature query (e.g., "Bytes -> Int", "Unit -> Bytes")
    if q_trim.contains("->") {
        let sig_lower = sym.sig_normalized.to_ascii_lowercase();
        let parts: Vec<String> = q_lower
            .split("->")
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if !parts.is_empty() && parts.iter().all(|p| sig_lower.contains(p.as_str())) {
            let exact = sig_lower == q_lower;
            return Some(if exact { 1000 } else { 700 });
        }
    }

    if name_lower == q_lower {
        return Some(1000);
    }
    if name_lower.starts_with(&q_lower) {
        return Some(850);
    }
    if name_lower.contains(&q_lower) {
        return Some(750);
    }
    let terms: Vec<&str> = q_lower.split_whitespace().collect();
    let hay = format!(
        "{} {} {} {}",
        sym.signature.to_ascii_lowercase(),
        sym.sig_normalized.to_ascii_lowercase(),
        sym.doc.to_ascii_lowercase(),
        sym.keywords.join(" ")
    );
    if terms.iter().all(|t| hay.contains(t)) {
        return Some(500);
    }
    None
}

fn search_matches<'a>(
    data: &'a IndexData,
    query: &str,
    effects: &[String],
    module: Option<&str>,
    kind: Option<&str>,
    layer: Option<i64>,
    include_internal: bool,
    limit: usize,
) -> (usize, Vec<&'a SymbolEntry>) {
    let mut scored: Vec<(u32, &'a SymbolEntry)> = Vec::new();
    for sym in &data.symbols {
        if !include_internal && sym.is_internal {
            continue;
        }
        if let Some(m) = module {
            if !m.is_empty() && sym.module_id != m {
                continue;
            }
        }
        if let Some(k) = kind {
            if !k.is_empty() && sym.kind != k {
                continue;
            }
        }
        if let Some(l) = layer {
            if sym.layer != l {
                continue;
            }
        }
        if !effects.is_empty()
            && !effects
                .iter()
                .all(|req| sym.dx_effects.iter().any(|have| have.eq_ignore_ascii_case(req)))
        {
            continue;
        }
        if let Some(score) = score_symbol(sym, query) {
            scored.push((score, sym));
        }
    }
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then_with(|| a.module_id.cmp(&b.module_id))
            .then_with(|| a.name.cmp(&b.name))
    });
    let total = scored.len();
    let results = scored.into_iter().take(limit).map(|(_, s)| s).collect();
    (total, results)
}

pub fn search_query(
    query: &str,
    effects: &[String],
    module: Option<&str>,
    kind: Option<&str>,
    layer: Option<i64>,
    include_internal: bool,
    limit: usize,
    std_root: Option<&Path>,
) -> String {
    let owned_data;
    let data = match std_root.filter(|p| p.is_dir()) {
        Some(root) => {
            owned_data = build_index_data(Some(root));
            &owned_data
        }
        None => default_index(),
    };
    let capped = limit.clamp(1, 100);
    let (total, results) = search_matches(data, query, effects, module, kind, layer, include_internal, capped);
    let items: Vec<String> = results.iter().map(|s| symbol_to_json(s)).collect();
    format!(
        "{{\"query\": {}, \"count\": {}, \"total_matches\": {}, \"results\": [{}]}}",
        json_escape(query),
        items.len(),
        total,
        items.join(", ")
    )
}

pub fn search_cli(args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut effects = Vec::new();
    let mut module: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut layer: Option<i64> = None;
    let mut include_internal = false;
    let mut std_root: Option<PathBuf> = None;
    let mut query_parts = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", SEARCH_USAGE);
                return ExitCode::SUCCESS;
            }
            "--json" => json_mode = true,
            "--include-internal" => include_internal = true,
            "--effect" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --effect needs a tag\n{}", SEARCH_USAGE);
                    return ExitCode::from(2);
                };
                effects.push(val.clone());
                i += 1;
            }
            "--module" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --module needs a module id\n{}", SEARCH_USAGE);
                    return ExitCode::from(2);
                };
                module = Some(val.clone());
                i += 1;
            }
            "--kind" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --kind needs a symbol kind\n{}", SEARCH_USAGE);
                    return ExitCode::from(2);
                };
                kind = Some(val.clone());
                i += 1;
            }
            "--layer" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --layer needs an integer\n{}", SEARCH_USAGE);
                    return ExitCode::from(2);
                };
                match val.parse::<i64>() {
                    Ok(l) => layer = Some(l),
                    Err(_) => {
                        eprintln!("error: invalid layer `{}`", val);
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            "--std-root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --std-root needs a directory\n{}", SEARCH_USAGE);
                    return ExitCode::from(2);
                };
                std_root = Some(PathBuf::from(val));
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, SEARCH_USAGE);
                return ExitCode::from(2);
            }
            _ => query_parts.push(a.clone()),
        }
        i += 1;
    }

    let query = query_parts.join(" ");
    if query.is_empty() && effects.is_empty() && module.is_none() && kind.is_none() {
        eprintln!("{}", SEARCH_USAGE);
        return ExitCode::from(2);
    }

    if json_mode {
        println!(
            "{}",
            search_query(
                &query,
                &effects,
                module.as_deref(),
                kind.as_deref(),
                layer,
                include_internal,
                25,
                std_root.as_deref()
            )
        );
        return ExitCode::SUCCESS;
    }

    let owned_data;
    let data = match std_root.as_deref().filter(|p| p.is_dir()) {
        Some(root) => {
            owned_data = build_index_data(Some(root));
            &owned_data
        }
        None => default_index(),
    };
    let (total, results) = search_matches(
        data,
        &query,
        &effects,
        module.as_deref(),
        kind.as_deref(),
        layer,
        include_internal,
        25,
    );
    println!("search: {} matches (showing {})", total, results.len());
    for s in results {
        println!(
            "  {} [{}] ({}) effects=[{}]",
            s.id,
            s.signature,
            s.file,
            s.dx_effects.join(", ")
        );
        if !s.doc.is_empty() {
            println!("    {}", s.doc);
        }
    }
    ExitCode::SUCCESS
}
