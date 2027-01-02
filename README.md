# Caiman

Status: current
Area: authority
Covers: prototype/src, runtime, std, broker/broker.cm, docs/design/ARCHITECTURE.md, docs/TOUR.md, docs/SETUP.md, docs/BUILD_FROM_SOURCE_WORKBOOK.md, tools/check_tour.sh

**Status: Pre-alpha. Under active development: not stable, not audited, not production-ready. This commit carries no version tag and no release.**

Caiman is a strict systems and backend language with no tracing garbage collector. It has algebraic data types with exhaustive `match`, closures and fused iterator pipelines, effects in every signature (`with Net, Disk, Clock, Suspend`), lexical arenas, linear `resource type` handles, compile-time `Classified[T]` taint firewalls and stackless coroutines (*riverflows*). The compiler is written in Rust and lowers verified MIR to C11 for `gcc` or `clang`.

> **Name disambiguation:** Caiman (`caiman-lang/caiman`) is unrelated to `CaImAn` (the Python calcium-imaging neuroscience package) and unrelated to `cucapra/caiman` (an academic GPU-scheduling research language).

## Install: build from source

No installer exists on this commit. There is no `.msi`, `.pkg`, `.deb`, `.rpm`, Homebrew formula or `install.sh` in the repository, and nothing has been published. Native installers are planned (`DECISIONS.md` round 125.1). Today the way in is one command:

| Host | Command | Standing (`DECISIONS.md` 118.64) |
|---|---|---|
| macOS Apple Silicon | `cargo build --release --manifest-path prototype/Cargo.toml --bin caiman` | tier 1, blocks a merge |
| Linux arm64 | the same command | tier 1 |
| Linux x86_64 | the same command | tier 1, pending: the train gate still records `x86_64-linux no-evidence` |
| Windows x86_64 (MSYS2 or WSL2) | the same command, with the workbook | tier 2: builds, no native evidence |

The prerequisites are Rust, a C11 compiler, OpenSSL, zlib, SQLite headers and `python3`. `docs/SETUP.md` lists the versions and `docs/BUILD_FROM_SOURCE_WORKBOOK.md` walks through six operating systems.

## Quickstart

```bash
export PATH="$PWD/prototype/target/release:$PATH"

caiman new hello --template cli   # writes caiman.toml, src/main.cm and a README
cd hello
caiman test --seed 42             # inline test blocks, on the interpreter and on C
caiman build --release            # MIR -> C11 -> native binary, ./main
./main
```

```text
created cli project at hello (3 files)
test result: ok. 1 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 1 units, engines interp+c (cc -O0), 0.34s
checksum -726802817402974013
```

The duration on the `test result` line varies from run to run. The other templates are `ddd-service`, `grpc-service` and `c-lib`.

Two subcommands are servers over stdio, so they wait for a request instead of finishing:

```bash
caiman lsp   # Language Server Protocol 3.17 over stdio
caiman mcp   # Model Context Protocol over stdio, no network
```

`caiman lsp` answers an LSP `initialize` request with its capabilities; `caiman mcp` answers an MCP `initialize` request with its tool list. `caiman --help` lists the subcommands, and `caiman explain E0107` prints the rule behind an error code. `docs/TOUR.md` is a tour of the language and of the command-line tool.

## Four proofs, compiled and run by `bash tools/check_tour.sh`

Each block below is a complete program, and the comment line above it is the marker that `tools/check_tour.sh` reads: `run` requires exit status 0, `fail CODE` requires a non-zero exit with that code in the output. The script runs every block of this file, of `docs/TOUR.md` and of `docs/runbooks/*.md`.

### 1. A fused `std/iter` pipeline over a million elements that adds no allocation

<!-- caiman-check: run $CAIMAN run $PROG -->
```caiman
// The stages of std/iter fuse into one loop: no iterator object, no
// intermediate collection.
import std.iter;

pub fn main() {
    let n = 1000000;
    let total = (0..n)
        .map(x => x * 2)
        .filter(x => x % 3 == 0)
        .sum();
    print(total);
    print(n);
}
```

This prints `333333666666` and `1000000`: one million elements, doubled, kept when divisible by three, summed. Both engines, the interpreter and the compiled C, print the same two lines. Measured on this tree, on an x86_64 Linux host with a release build of the C engine: the run-time counters of this program (`CAIMAN_STATS=1`) are identical to those of a program that only prints the same two lines (`allocs=7`, `alloc_grow=0`, `bytes_new=0`, `steps=1`). The seven allocations are six start-up blocks and the `main` frame, in both programs, so the pipeline itself allocates nothing. The design is `docs/spec/STD_ITER_PAR.md`.

### 2. A linear `resource type` in a `with` scope

<!-- caiman-check: run $CAIMAN run $PROG -->
```caiman
enum AppError { Refused }
impl Error for AppError { code: "E_DOC", retryable: false, personal: false }

// A linear handle: it must be closed on every path, or bound in a `with` scope.
resource type Doc closes AppError {
    fd: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_doc(n: Int): Result[AppError, Doc] {
    Ok(Doc { fd: n })
}

fn read_fd(n: Int): Result[AppError, Int] {
    with d = open_doc(n)? {
        Ok(d.fd)
    }
}

pub fn main() {
    print(read_fd(7));
}
```

This prints `Ok(7)`: the `with` scope closes `d` on every exit, including the `?`. Bind it with `let` instead and the program does not compile:

<!-- caiman-check: fail E0107 $CAIMAN check $PROG -->
```caiman
enum AppError { Refused }
impl Error for AppError { code: "E_DOC", retryable: false, personal: false }

resource type Doc closes AppError {
    fd: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_doc(n: Int): Result[AppError, Doc] {
    Ok(Doc { fd: n })
}

fn read_fd(n: Int): Result[AppError, Int] {
    let d = open_doc(n)?;
    Ok(d.fd)
}

pub fn main() {
    print(read_fd(7));
}
```

```text
error[E0107]: resource `d` goes out of scope without being closed at line 14
help: call `d.close()` before the block ends, or move it; or bind it in a `with` scope (`with r = ... { ... }`)
```

### 3. A `Classified[Str]` firewall for personal data

<!-- caiman-check: run $CAIMAN run $PROG -->
```caiman
import std.classified;

// `classify` wraps the value, and the wrapper is erased at run time, so nothing
// can print it by accident. Masked display is the explicit `cls_mask_last` call.
pub fn main() {
    let pan = classify("4111111111111111");
    print(cls_mask_last(pan, 4));
}
```

This prints `****1111`. Send the wrapper to `print` instead and the program does not compile:

<!-- caiman-check: fail E0406 $CAIMAN check $PROG -->
```caiman
import std.classified;

pub fn main() {
    let pan = classify("4111111111111111");
    print(pan);
}
```

```text
error[E0406]: `Classified[String]` holds a Classified wrapper, so it cannot reach `print` at line 5
help: show it masked with `cls_mask_full` or `cls_mask_last` from std/classified.cm
```

### 4. A C11 library with no `main`

<!-- caiman-check: run $CAIMAN build --emit-c-lib --out-dir $OUT $PROG -->
```caiman
// `caiman build --emit-c-lib --out-dir <dir>` writes <stem>.c and <stem>.h with no
// `main`; `caiman build --lib -o <dir>/libcaiman.a` links the static archive.
@export(symbol: "caiman_add")
pub fn caiman_add(a: Int, b: Int): Int {
    a + b
}

@export(symbol: "caiman_hash_text")
pub fn caiman_hash_text(s: borrow Str): Int {
    str_hash64(s)
}
```

The emitted header declares `int64_t caiman_add(int64_t a, int64_t b)`, `int64_t caiman_hash_text(const char* s, size_t s_n)`, `cm_runtime_init` and `cm_runtime_shutdown`. `caiman build --lib -o <dir>/libcaiman.a` writes an archive whose exported symbols are exactly those four. The emitted C compiles with `cc -std=c11 -c` with no Caiman include path, and it uses a hosted C library (`stdio`, `stdlib`, `unistd`), so "freestanding" here means no `main` and no Caiman headers, not no libc.

## Maturity and platform tiers

| Item | State on this commit |
|---|---|
| Version | `prototype/Cargo.toml` says `version = "0.0.0"`; `caiman --version` prints `caiman 0.1.0`; `git tag -l 'v*'` is empty, so no release exists. `v0.1.0-alpha.1` is the planned first tagged pre-release (`DECISIONS.md` 125.1), not a published one |
| Installers | none: no `.msi`, `.pkg`, `.deb`, `.rpm`, Homebrew formula or `install.sh`; `caiman doctor` is not in the binary |
| Security | no external audit of the compiler, the parser or the runtime (`docs/SECURITY.md`); sanitizers and differential tests run in the project gate |
| Performance | only what `docs/measurements/` records, each with its host and its interval; this page makes no speed claim |

| Platform | Tier | Evidence |
|---|---|---|
| `aarch64-macos` (Apple Silicon, `kqueue`) | tier 1, blocks a merge | native runs on the Mac (`bash tools/macos_check.sh`); a `macos-15` job in `.github/workflows/pr.yml` |
| `aarch64-linux-gnu` (`epoll`, `io_uring` opt-in) | tier 1 | the Linux arm64 VM (`tools/container/run.sh`); an `ubuntu-24.04-arm` job in `pr.yml` |
| `x86_64-linux-gnu` (`epoll`) | tier 1, pending | an `ubuntu-24.04` job in `pr.yml`; `AGENTS.md` still records `x86_64-linux no-evidence` for the train gate |
| `x86_64-windows-gnu` | tier 2 | cross-builds only; the IOCP back end has no native Windows evidence |
| anything else | tier 3 | no project evidence |

Every job in `.github/workflows/pr.yml` carries `if: github.repository == 'caiman-lang/caiman'`, so those jobs run on the public repository only.

## Current limits (read first)

- **Pre-alpha surface**: the syntax, the standard library packages and the C ABI details may change before the first tagged release.
- **Not security-audited**, and the PII and linear-resource checks are compiler checks, not a proof of absence of leaks in every program.
- **The command-line tool is young**: `caiman new` scaffolds four templates, and the tour and this page cover the subcommands they use.

## Documentation

- Tour of the language and of the CLI: `docs/TOUR.md`
- Setup and the build-from-source workbook: `docs/SETUP.md`, `docs/BUILD_FROM_SOURCE_WORKBOOK.md`
- Production runbooks: `docs/runbooks/INDEX.md`
- Core architecture and guarantees (`G1` to `G8`): `docs/design/ARCHITECTURE.md`
- Language and standard library specifications: `docs/spec/`
- Technical Architecture Decision Record: `DECISIONS.md`, indexed in `DECISIONS_INDEX.md`
- Contributing, security policy, code of conduct: `docs/CONTRIBUTING.md`, `docs/SECURITY.md`, `docs/CODE_OF_CONDUCT.md`

## License

Licensed under the Apache License, Version 2.0 (`LICENSE`, `NOTICE`).
