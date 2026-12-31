# Packages as bounded contexts (lane 018, DECISIONS 103.4)

Status: current
Area: spec
Covers: prototype/src/pkg.rs, docs/spec/ERROR_CODES.md, docs/spec/SIZE_LINTS.md

**Status:** provisional syntax, implemented in `prototype/src/pkg.rs`. **Date:** 2026-10-12.

## What the documents require
PRD 6.11: a bounded context is a first-class unit with a public contract; cross-context dependencies are declared in a context map and checked at build time; anti-corruption layers are explicit translation functions and foreign types do not cross them. PRD D13 (option B plus narrowed A): packages are the contexts, the manifest holds the map, an `aggregate` keyword adds checks inside a package, and the word `context` stays reserved for propagation (6.12). ARCHITECTURE G6 and the table row "Bounded contexts": v1 manifest, v2 rules. DECISIONS 103.4 promotes the rules to v1 and makes spaghetti a compile error.

## What this lane implements
- A package is a directory with `caiman.toml` (TOML subset): `package`, `layer`, `depends`, `exposes` (`"*"` = all), `shared`, `stack_mb` (lane 393, below), `opaque` and `aggregates` (lane 539, below). A file belongs to the nearest manifest above it; files with none belong to the default package `main`, which is unchecked, so every existing program behaves as before. The default package is unchecked as a provider and as a user: it may name any item of any package it imports, and E1501 is never reported for it (lane 447, B-869, DECISIONS 117.447; a test pins it: `main_unchecked_user_*`). The one exception is a type named in `opaque` or `aggregates`: the default package is outside the type's package like any other and gets E0706 for each form below (lane 539, D2; `refuses_default_package_*`). Reading rules of the manifest (lane 568, B-1563, B-1564, DECISIONS 117.568): a key written twice in one section of `caiman.toml` or `caiman-lint.toml` is a manifest error that names the key, the section and the line (``line 5: `link` of `[foreign.Libm]` appears twice``), not a last-wins override; the same key name in two different sections is not a repeat. A `#` starts a comment unless it is inside a double-quoted value, where it is part of the value (`header = "a#b.h"`); a backslash inside a quoted value escapes the next character. A list that no `]` closes is a manifest error that names its key (``line 3: unterminated list: no `]` closes the value of `foreign.Libm.link` ``).
- Errors (family E15xx; the lane text said E06xx, but E0601 to E0607 are trait codes and E01 to E14 are all taken): E1501 non-exposed use, E1502 undeclared dependency, E1503 cycle (printed), E1504 layer violation (a package depends only on a strictly lower layer, when both declare one), E1505 an exposed signature names a non-exposed type of its package, or a foreign type (params, return, struct fields, enum payloads, nested type arguments; `shared` lists packages whose types may cross), E1506 exposes an unknown item, E1507 depends on an unknown package.
- Lints (warnings, `caiman-lint.toml` found upward from the entry file; defaults in `Limits`): W1501 exposed count (a package's own `max_exposed` under `[limits]` replaces the project limit for that package, see below), W1502 function fan-out (distinct items referenced in a body), W1503 package fan-in, W1504 package fan-out, W1505 package size.
- Size and complexity guards (lane 047, `docs/spec/SIZE_LINTS.md`): function length, nesting, parameters, cognitive complexity, file length (W/E1601 to W/E1605), configured under `[limits]` in `caiman-lint.toml` and per package in `caiman.toml`, levels allow/warn/deny, `strict = true`, `// allow: <rule> reason="..."` exceptions (E1606 without a reason), a committed baseline ratchet, `caiman-proto --lint-report`.
- `caiman-proto --emit-contexts [--dot|--json] file.cm`: package graph as text, DOT or JSON (`caiman-contexts/1`, for tools/graph.py) (declared edges with names-used counts; used but undeclared edges dashed red).
- The checks run in every CLI path that reads a file (run, `--run-c`, `--emit-c`, `--emit-c-split`, `test`, `bench`).
- Typed checks (lane 447, DECISIONS 117.447): E1505 also reads the method signatures of an exposed trait and the function type of an exposed registry (a hidden type of its own package, or a type of another package that is not in `shared`; a private trait or registry may name hidden types). Two rules need the types of the program, so they run after the type check has no errors, from the facts the checker recorded: a method call `x.show()` through a trait of another package that its package does not expose is E1501 (like the bound `T: Show`), or E1502 when `depends` does not list that package; a `match` on a `dyn` of another package's sealed trait with no last `_` is E1407 even when its arm names are also the variants of a local enum. The typed rules run wherever a command checks a loaded program: run, `--run-c`, `--emit-c`, `--emit-c-split`, `--emit-allocs`, `--emit-mono-stats` and, since lane 499 (B-1343), `test`, `bench`, `doc`, `--audit`, `--emit-mir` and `--run-mir`, with the same text and exit status; `test` and `bench` check the program they rewrite, whose units keep the lines of their sources, and the written `main` (which the rewrite replaces) on its own. `each` cells and the fix tools build programs that have no package context and do not run them. The owner of a sealed trait is its package and its manifest directory, as for E0608.

## Limits and not done
- References are resolved names (lane 158, DECISIONS 116.157): the import loader binds each name to (package, module, item), so two packages may define the same name. `import a.b;` replaces `include`: it loads a module, not transitively, and `m.name` qualifies a name. A local named `m` hides the module. Not done: `as`, import lists, re-export.
- `opaque = ["Account"]` and `aggregates = ["Account"]` (lane 539, DECISIONS 117.539, 116.157 V3; R-VIS-6): lists of structs and enums (plain, `unique` or `resource`) that the package defines; any other name is E1506, and a value that is not a list is a manifest error. When a listed type is not in the currently loaded files of a manifest directory D, E1506 checks unloaded `.cm` files belonging directly to D (excluding `*_test.cm` and child directories that own their own `caiman.toml`) for top-level struct or enum declarations without pulling unloaded modules into HIR, typechecking, or codegen (B-1966, DECISIONS 118.74); `exposes` keeps its loaded-files check so `caiman doc` sibling fallback (`117.433 D2`, B-930) continues to trigger on E1506. A listed name is an exposed name. Outside its package, and in the default package, such a type is a name only: a literal, an arena literal (`T.new_in`), a `decode` of it or of a type that holds it by value, a field read or write (any path: a plain struct's field, an `Option` payload, a `Vec` index, a call result, `self` in the user's own impl, a receiver chain), a destructuring, a variant or a variant pattern is E0706 on every command that checks a program (`test` and `bench` too, in a test block, a bench row and the written `main`). Naming the type, holding it in the user's own struct or enum, moving, storing, `print`, `log`, `==`, a `match` of only `_`, and calling exposed functions and trait methods stay accepted. `aggregates` also makes the type opaque and refuses (E0706, at its declaration) an aggregate that holds another aggregate by value, through plain structs, enum payloads and type arguments; it may hold itself.
- Deferred: identity-only references (`Id[T]`) and one aggregate per transaction (116.157 V3); the parser has no `aggregate` keyword.
- Visibility is the manifest list `exposes` and nothing else. `pub` on a function means only that its effects are declared and checked; `pub` on a struct, enum or type is a parse error (DECISIONS 116.157).
- Rule ids R-CTX-1 to R-CTX-7 are in docs/spec/ERROR_CODES.md only; docs/spec/CORE_CALCULUS.md is at its word cap.

## Which manifests a program reads (lane 390, DECISIONS 117.390)
- The loader reads the `caiman.toml` of every directory that holds a loaded file. A manifest there that cannot be read or parsed is a load error, as before.
- To resolve `depends` it also reads the manifest of the parent of each such directory (`std/caiman.toml` for `std/h2`) and of that parent's other children, but a manifest joins the program only when its package name is `depends` of a manifest already in the program, repeated until nothing more joins (the closure of `depends`). Among candidates with one name the first joins: for each parent directory, its own manifest, then its children in sorted path order. Every other neighbour adds no manifest, no lint count and no error.
- A neighbour that cannot be read or parsed is skipped. When the program then fails with E1507, the error is followed by one `help: the manifest <path> was skipped: <why>` line per skipped manifest.
- A program holds one manifest per package name: two loaded directories with `package = "X"` are `error[E1502]: package `X` is declared by two manifests that this program loads: <A> and <B>`. A same-name directory the program does not load never stands in for a loaded package, so the foreign-library (E1502), lock and fan-in checks read the manifest of the package the files belong to.
- W1503 (package fan-in) counts the manifests of the program: its loaded packages and the closure above. A package that many unrelated directories depend on does not warn from a run that loads none of those directories.

## Package std is the toolchain's (lane 351, DECISIONS 117.351 D1)
The std root is the directory `std/` of the checkout the compiler was built from (beside its `prototype/` directory, canonicalized once), or the directory that the environment variable `CAIMAN_STD_ROOT` names when the invoker sets it (a binary copied out of its build tree; the variable is read from the process environment only, never from a manifest or a source file, and it is trusted like `PATH`: whoever sets it chooses std, so it must never be taken from untrusted input). An import whose first segment is `std` resolves only to a file under that root: the upward walk from the importing file is not used for it, so an application's own `std/` directory cannot shadow the real std, and a program with no `std/` above it can import std. A manifest whose package is `std` and whose directory is not the std root is `error[E1501]` at load time, whichever way the loader reads it: the manifest of a loaded file, the parent and sibling manifests of the section above (read even when nothing depends on them), and the manifest of the nearest `std/` directory above an importer when that directory is not the root (a symbolic link is compared after canonicalization; a `std/` without such a manifest is ignored). The message names the manifest by its path relative to the program's root and says that package std is the toolchain's. The shown path of a std file (messages, emitted C, traces) is unchanged.

## A dependency is a directory
Lane 340 (DECISIONS 117.340; design: docs/design/PACKAGES_V1_DESIGN.md). v1 has no registry, no version resolution and no fetch. A dependency is a package found by the directory rule, and nothing else:
- `import a.b.c;` looks for `a/b/c.cm` from the importing file's directory upward. A file belongs to the nearest `caiman.toml` above it. So a package that sits in a directory above or beside the application is found by its path.
- `depends` of the importing package names the used package (E1502 if it is missing, E1507 if the name is no package of the program). A package depends only on a strictly lower layer (E1504); the graph has no cycle (E1503).
- The manifest has no `[dependencies]` section and no `lock` key: both are `unknown section` / `unknown or mistyped manifest key`.

The tree of `prototype/tests/packages_340/pathdep/` (tests `pathdep_*` in `prototype/tests/packages_340.rs` build it and its four failures; the test also checks that this section quotes every file):

`app/caiman.toml`
```
package = "app"
layer = 3
depends = ["geom"]
```
`app/main.cm`
```
import libs.geom.geom;
pub fn main() {
    print(geom_area(5, 5));
}
```
`libs/geom/caiman.toml`
```
package = "geom"
layer = 2
exposes = ["geom_area"]
```
`libs/geom/geom.cm`
```
pub fn geom_area(w: Int, h: Int): Int {
    w * h
}
```
`caiman-proto app/main.cm` and `caiman-proto --run-c app/main.cm` print `25`. The failures, each the first line of the message:
- the `depends` line removed: `error[E1502]: package `app` uses `geom_area` from package `geom`, which is not in its `depends``
- `depends = ["geom", "nosuch"]`: `error[E1507]` (the name `nosuch` is no package)
- both packages at layer 3: `error[E1504]`
- `geom` also depends on `app`: `error[E1503]`

## The hash lock: `caiman.lock`
Lane 340 (DECISIONS 117.340 D1 to D4). The C code a package vendors is pinned by a lock next to its `caiman.toml`, in the output format of `sha256sum`, so `sha256sum -c caiman.lock` verifies it with no Caiman at hand. The first line is exactly `# caiman-lock 1`; then one line per file, `<64 lowercase hex>`, two spaces, the path relative to the package directory with `/` separators; sorted bytewise, LF line ends, a final newline, no timestamp (two writes give the same bytes). The hash is the SHA-256 of the file's bytes. The lock of `prototype/tests/packages_340/locked/` (a shim, a second source and a `vendor/` directory of three files, one in a subdirectory), as `caiman-proto --lock-write` writes it:
```
# caiman-lock 1
8ea6d5add5e8399def5ec680828df6764db962e224fb8a7041a60fe01350ced9  other.c
48f8ad8dc32919ed381f4ec56b5745daaf5909dbe80be1b092f313f659fcdfa4  shim.c
f6a9584374786978ff5c90c5a17bad53362f51c20450d37379548424cd2b0601  vendor/lib.c
eed64cfb30d7bf8f187823c80187ffc478506b0ccfaa099714d62cbeea52bce4  vendor/lib.h
2416812098a1849578da91a718720df7c6bacd3daa297ab622c9a107acc773f0  vendor/sub/inner.h
```
- **What it covers:** every file named in a `c_sources` of the manifest and every regular file under `vendor/`, recursively. A symbolic link anywhere under `vendor/`, a symbolic link at any component of the path of a `c_sources` file (the file itself, or a directory above it, up to the package directory; a link whose target is missing counts) and one in the path of a listed file, a file that cannot be read and a file over 268435456 bytes are errors. A file name with a backslash or a control character is refused by `--lock-write` (the sha256sum format cannot carry it).
- **The rule (every path that loads a package: run, `--run-c`, `--emit-c`, `test`, `bench`):** a `c_sources` file under `vendor/` or any file under `vendor/` has to be listed and match. A missing lock (while `vendor/` holds a file), a missing entry, a changed file, a listed file that is gone, a lock entry that is neither a `c_sources` file nor under `vendor/`, and a malformed lock (wrong first line, a hash that is not 64 lowercase hex, one space instead of two, a path with `..`, an absolute path or a `.` / empty component, a duplicate, an unsorted order, CRLF, a missing final newline, a byte order mark, an empty file, text that is not UTF-8) are each `error[E1502]`, once. A `c_sources` file outside `vendor/` (the package's own shim) needs no lock; if the lock lists it, it must match. The rule in one sentence (lane 392, B-1184): every `c_sources` file is checked for links, listed or not; a file is pinned when the lock lists it; files under `vendor/` must be listed. A package with no `vendor/` file and no lock behaves as before. An in-memory world (no directory) is not checked.
- **The message** names the package, the lock file and the file, and where hashes are involved the expected and the found one, then `if the change is intended run caiman-proto --lock-write DIR and review the diff`. On a load path (run, `--run-c`, `--emit-c`, `test`, `bench`) `DIR` and the lock file are shown relative to the repository root with `/` separators, so the text is the same from any working directory and for any spelling of the program path (lane 392, B-1181); `--lock-check DIR` and `--lock-write DIR` show the directory as typed. A malformed lock is named by a clause that reads after `is malformed: `: `the file ...` for a whole-file reason and `line N: ...` for a line (B-1180).
- **Commands** (flags of the CLI, not language features): `caiman-proto --lock-write DIR` writes `DIR/caiman.lock` (a temporary file created exclusively, then a rename), prints the lines and refuses a directory with no `caiman.toml`, a symbolic link, a `c_sources` file that does not exist and an oversized file, writing nothing; `caiman-proto --lock-check DIR` runs only the check and prints `lock: ok N files` (exit 0) or the errors (exit 1).
- **What it does not do:** it is not a signature. It detects a changed or substituted file, not who changed it; a person who can edit the tree can edit the lock, so the protection is that a change shows in review as a hash diff. The check hashes a file and cc reads it a moment later: a file replaced between the two is not caught (a time-of-check to time-of-use window that matters only to someone who can already write the tree). It does not cover system libraries (`link = "ssl"`: their version is a deployment fact) or Caiman sources. The directory name is exact: `Vendor/` is not `vendor/`. Gaps of the hash lock that stay (lane 392, B-1184): an `#include` that reaches a file outside `vendor/` is not covered, because the lock can list only a `c_sources` file and a file under `vendor/` (and pins a file only when it lists it), not what cc opens; a directory called `Vendor/` (or any case other than `vendor/`) is an ordinary directory, so a file in it is pinned only if the manifest names it in `c_sources` and the lock lists it; and the change between the hash and the read by cc cannot be closed by a hash lock (it needs a copy that cc reads, or a read-only tree). The option to require every `c_sources` file to be listed once a lock exists was rejected for v1 (an edit of an own shim would be a build error until `--lock-write`); it returns as a decision if a package vendors third-party C outside `vendor/` (DECISIONS 117.340 D2 rule 2, 117.392 D2). A package that keeps its C sources in a linked directory on purpose has no way to say so yet (117.392 D1).

## `max_exposed`: the budget of one package
Lane 340 (DECISIONS 117.340 D6). A package manifest may carry `max_exposed` under `[limits]` (a positive whole number; anything else is a manifest error naming the key). W1501 uses it for that package; every other package keeps the project limit of `caiman-lint.toml` (200). `std/caiman.toml` states `max_exposed = 1000` as a backstop for the flat kernel, so a program that imports several std modules prints no W1501 for `std`. A new library that brings a foreign library, or adds about 60 items, is a nested package under `std/<dir>/` with its own manifest and `exposes` list. `tools/core_map.py` lists the files of each nested std package that carries at least one `// core:` entry, with ids `std.<file stem>.<function>`, so the `// core:` rule (every function has an entry) applies to them from the first entry on; a nested package with no entry yet is reported as a note, not a problem.

## `stack_mb`: the C stack budget of the program
Lane 393 (B-478, DECISIONS 117.393 D5). The `caiman.toml` of the package that owns the entry file may carry `stack_mb = N` at the top level (before any `[section]`): the C stack budget of the compiled program in MiB, a whole number from 1 to 1048576. Anything else (`0`, a negative number, `1048577`, a string such as `"128MiB"`, `2.5`) is the manifest error ``manifest key `stack_mb` must be a whole number of MiB from 1 to 1048576`` (exit 2, nothing emitted). Other packages may carry it; it parses and is ignored. Precedence at run time: `CAIMAN_STACK_MB` (1 or more), then `stack_mb`, then 128. The interpreter and the MIR executor read only the variable. A container memory limit below the touched stack kills the process before the budget check can report (docs/design/RUNTIME_DESIGN.md 5.1).

## Not built in v1
A registry, version resolution (semver), a fetch, a signature, a `[dependencies]` section with explicit paths, a lock of system libraries or of Caiman sources, per-package `-I` flags, a build driver. Reversal triggers are in docs/design/PACKAGES_V1_DESIGN.md.

## What a package (closed world) lets the compiler assume
1. Only exposed items are reachable from outside, so every non-exposed function has all its call sites inside the package: whole-package inlining, devirtualization and dead-code removal are sound without an LTO guess.
2. Non-exposed types never cross the boundary (E1501 + E1505), so their layout can change per package (field reordering, packing, arena placement) with no ABI constraint.
3. The package graph is acyclic and layered (E1503, E1504): a build order exists, each package can be one C unit compiled and cached on its own, and a change recompiles only dependents.
4. Declared dependencies are complete (E1502): effects, budgets and arenas can be summarized per package, and the fan-in/out numbers bound what a change can touch.
5. Not yet assumable: anything about values inside a package, except the types a manifest lists in `opaque` or `aggregates` (lane 539): outside their package they are a name only (R-VIS-6); no rule yet about one aggregate per transaction.
