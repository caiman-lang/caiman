# Build-from-source workbook

Status: current
Area: platform
Covers: prototype/Cargo.toml, runtime/tests/run.sh, tools/cheap_steps.sh

Four hands-on labs that build Caiman from source on six OS environments: macOS Apple Silicon, Debian/Ubuntu,
Fedora/RHEL, Arch, Alpine musl, and Windows (MSYS2 MinGW-w64 or WSL2). Every lab has copy-paste commands, one
expected-result line, and a troubleshooting table.

Read [SETUP.md](SETUP.md) first for the short version; this workbook is the long one.

## 0. What exists today, and how to read the marks

- **No installer is published.** `.msi`, `.pkg`, a Homebrew tap, `.deb`, `.rpm`, `install.sh` and `install.ps1`
  are planned (`DECISIONS.md` round 125.1, specified in
  [design/PUBLIC_DISTRIBUTION_INSTALLERS_AND_SOURCE_WORKBOOK_SPEC.md](design/PUBLIC_DISTRIBUTION_INSTALLERS_AND_SOURCE_WORKBOOK_SPEC.md)).
  On this commit `.github/workflows/release.yml` builds relocatable `.tar.gz` archives for three targets and
  publishes nothing; there is no `tools/packaging/`, no `install` target, and no staging script. Build from source.
- **`caiman doctor` does not exist.** The `caiman` binary on this commit has no `doctor` subcommand. The host
  dependency check is `bash tools/check_deps.sh` (also `task doctor`).
- **No `std/caiman.lock` ships.** `caiman build` reads a package's `caiman.lock` when the file is present
  (`prototype/src/sdk_build.rs`); `std/` has none on this commit.

Notation:

- **Verified here** means the command ran on the authoring host (Linux x86_64, EndeavourOS, gcc 16.2.1,
  rustc 1.95.0) and the stated result was observed.
- **(unverified)** means the command was not run; the OS it applies to is named in the same row or sentence.

### Platform standing (`docs/plans/VERIFICATION_PLAN.md` section 2.5, `DECISIONS.md` 118.64)

| Target | Standing | What the project has on this commit |
|---|---|---|
| `aarch64-macos` | tier 1 (blocks a merge) | native runs on the Mac; `tools/macos_check.sh` |
| `aarch64-linux-gnu` | tier 1 | the Linux arm64 VM; `tools/container/run.sh` |
| `x86_64-linux-gnu` | tier 1, pending | `.github/workflows/pr.yml` has an `ubuntu-24.04` job that builds, tests and runs `runtime/tests/run.sh`; per `AGENTS.md` each train's `Gate:` line still says `x86_64-linux no-evidence` until work item P4 provides the x86_64 runner, so nothing here claims x86_64 merge evidence |
| `x86_64-windows-gnu` | tier 2 (builds) | cross-built with `zig cc`; `bash tools/zig_cross_check.sh --windows` is a reduced probe only, never tier 1 evidence |
| Alpine musl | not in the tier table | nothing; the rows below are (unverified) |
| WSL2 | not in the tier table | a WSL2 host is an x86_64 Linux host; the Linux rows apply, with no WSL2 evidence |

## Lab 1 — Host C11 and Rust prerequisites

Caiman compiles verified MIR to C11 through `cc` (`prototype/src/sdk_build.rs`), and the C runtime tests need a
compiler with ASan, UBSan and TSan (`runtime/tests/run.sh`). `std` packages declare their own C dependencies in
their `caiman.toml` (`[foreign.X]` with `link` and `header`), so OpenSSL and SQLite headers are needed only by the
programs that import those packages.

### Pinned versions

| Tool | Pin | Source |
|---|---|---|
| Rust | `1.95.0`, profile `minimal`, components `rustfmt`, `clippy` | `rust-toolchain.toml`, `mise.toml` |
| gcc | `>= 14` recommended; the pinned image uses 16.2 | `tools/check_deps.sh`, `tools/container/Containerfile` |
| clang (macOS wrapper) | `>= 19`; the baseline was set with clang 23 | `tools/macos/bin/cc` |
| python3 | `>= 3.12` (`mise.toml` pins 3.13) | `tools/check_deps.sh` |
| node | 24 (pipeline tools only) | `mise.toml`, `tools/check_deps.sh` |
| zig | `0.17.1`, optional (cross-builds, `caiman build --target`) | `mise.toml`, `prototype/src/sdk_build.rs` |
| valgrind | `>= 3.27` on Linux (pinned image 3.27.1) | `tools/check_deps.sh`, `tools/container/Containerfile` |
| sqlite3 CLI | `3.53.4` exact; anything else is a WARN | `tools/check_deps.sh`, `tools/container/Containerfile` |
| OpenSSL, zlib | OpenSSL 3 (`openssl@3` on macOS); zlib headers probed | `tools/check_deps.sh`, `.github/workflows/pr.yml` |

### Per-OS commands

| OS | Standing | Commands | Status |
|---|---|---|---|
| macOS Apple Silicon | tier 1 | see block A | (unverified) on macOS; the block is the project's own CI setup |
| Debian/Ubuntu | tier 1 (`x86_64-linux-gnu`, `aarch64-linux-gnu`) | see block B | (unverified) on Debian/Ubuntu; the package list is the project's own |
| Fedora/RHEL | not in the tier table | see block C | (unverified): derived from the package names of that distribution |
| Arch | not in the tier table | see block D | (unverified) as a whole; the gcc, valgrind, openssl, zlib and pkgconf names are the hints in `tools/check_deps.sh` |
| Alpine musl | not in the tier table | see block E | (unverified): derived from the package names of that distribution |
| Windows MSYS2 MinGW-w64 / WSL2 | tier 2 for `x86_64-windows-gnu`; WSL2 is not a tier | see block F | (unverified): no native Windows build is verified by the project |

Block A — macOS Apple Silicon:

```bash
xcode-select --install
brew install llvm openssl@3 sqlite coreutils python3
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
export CAIMAN_MACOS_CLANG="$(brew --prefix llvm)/bin/clang"
export PATH="$PWD/tools/macos/bin:$(brew --prefix coreutils)/libexec/gnubin:$(brew --prefix llvm)/bin:$(brew --prefix sqlite)/bin:$(brew --prefix openssl@3)/bin:$PATH"
export CPATH="$(brew --prefix openssl@3)/include:$(brew --prefix sqlite)/include:${CPATH:-}"
export LIBRARY_PATH="$(brew --prefix openssl@3)/lib:$(brew --prefix sqlite)/lib:${LIBRARY_PATH:-}"
export PKG_CONFIG_PATH="$(brew --prefix openssl@3)/lib/pkgconfig:$(brew --prefix sqlite)/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
```

Block B — Debian/Ubuntu:

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends build-essential gcc clang llvm pkg-config \
  libssl-dev zlib1g-dev libsqlite3-dev valgrind python3 git
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

Block C — Fedora/RHEL:

```bash
sudo dnf install -y gcc clang llvm pkgconf-pkg-config openssl-devel zlib-devel sqlite-devel valgrind python3 git
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

Block D — Arch:

```bash
sudo pacman -S --needed base-devel gcc clang llvm pkgconf openssl zlib sqlite valgrind python git
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

Block E — Alpine musl:

```bash
sudo apk add build-base clang llvm pkgconf openssl-dev zlib-dev sqlite-dev valgrind python3 git
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

Block F — Windows, in an MSYS2 UCRT64 shell (WSL2: run block B inside WSL2):

```bash
pacman -S --needed mingw-w64-ucrt-x86_64-gcc mingw-w64-ucrt-x86_64-clang \
  mingw-w64-ucrt-x86_64-openssl mingw-w64-ucrt-x86_64-zlib mingw-w64-ucrt-x86_64-sqlite3 \
  mingw-w64-ucrt-x86_64-pkgconf python git
rustup toolchain install 1.95.0
```

### Check the host

```bash
bash tools/check_deps.sh          # or: task doctor
```

**Expected result:** one `OK`, `WARN` or `MISSING` line per tool, then `summary: 0 missing, N warnings` and a
`suggested fixes:` block; exit status 0 when nothing is `MISSING` (1 with `--strict` when there is any `WARN`).
Verified here: `summary: 0 missing, 4 warnings`, exit 0.

### Troubleshooting (Lab 1)

| Symptom | Cause | Fix |
|---|---|---|
| `WARN sqlite3 <version> (docs/SETUP.md pins 3.53.4; 3.54+ changes one pragma_authorizer expectation)` (this host: 3.50.6) | the distribution's sqlite differs from the pin | keep going for ordinary work; for the full test corpus use the pinned image (`tools/container/Containerfile` builds 3.53.4 from the official tarball) |
| `WARN valgrind 3.25.1 (pinned VM uses 3.27.1; older versions may fail with gcc 16 / modern glibc)` | valgrind older than 3.27 | `sudo pacman -Syu valgrind` / `sudo apt install -y valgrind`, or run inside `tools/container/run.sh` |
| `WARN rustc <other> (expected 1.95.0)` | a different toolchain is active | `rustup toolchain install 1.95.0`; `rust-toolchain.toml` pins it for rustup and mise |
| `MISSING cc (macos) ... not executable (Homebrew LLVM clang required for ASan/LSan)` | Homebrew LLVM is absent | `brew install llvm`, or set `CAIMAN_MACOS_CLANG` |
| every aarch64 compile stops at `.aeabi_subsection` | gcc 16 with an older assembler | take binutils from the same source as gcc 16, as `tools/container/Containerfile` does |

## Lab 2 — Build the compiler and the SDK binary

`prototype/Cargo.toml` declares two binaries: `caiman` (the SDK CLI) and `caiman-proto` (the compiler driver).
`[dependencies]` is empty, so the build needs no crates from the network.

```bash
export CARGO_BUILD_JOBS=3 RUST_TEST_THREADS=3
cargo build --release --manifest-path prototype/Cargo.toml --bin caiman
cargo build --release --manifest-path prototype/Cargo.toml --bins
./prototype/target/release/caiman --version
```

**Expected result:** `Finished \`release\` profile [optimized] target(s)`, and `caiman 0.1.0`. Verified here.

### Zero warnings

The project requires 0 warnings:

```bash
CARGO_BUILD_JOBS=3 RUST_TEST_THREADS=3 RUSTFLAGS="-D warnings" \
  cargo check --manifest-path prototype/Cargo.toml --all-targets
```

**Expected result:** exit 0 with no warning line. (unverified) on this host: not run here.

### Laptop and shared-host tuning

| Knob | Where it applies | Source |
|---|---|---|
| `CARGO_BUILD_JOBS=3` | cargo builds on a shared host | the project's lane-runner convention |
| `RUST_TEST_THREADS=3` | `cargo test` on a shared host | the project's lane-runner convention |
| `RT_JOBS=N` | `runtime/tests/run.sh`; defaults to `nproc`, capped at 8 | `runtime/tests/run.sh` |
| `--jobs N` | `tools/macos_check.sh` | `tools/macos_check.sh` |

### Offline and vendored builds

`prototype/Cargo.toml` has an empty `[dependencies]` and `prototype/Cargo.lock` holds one package, so on this
commit there is nothing to vendor:

```bash
cargo build --release --offline --manifest-path prototype/Cargo.toml --bin caiman
cargo vendor --manifest-path prototype/Cargo.toml vendor
```

**Expected result:** the `--offline` build finishes; `cargo vendor` prints
`There is no dependency to vendor in this project.` and creates no directory. Verified here. The toolchain itself
must already be installed locally (`rustup toolchain install 1.95.0`) for an offline build.

When a dependency is added later, the vendored layout is the usual one; this is the `.cargo/config.toml` snippet
as text, not a file this repository ships:

```toml
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
```

### Staging the relocatable layout

No `install` target or staging script ships. The loader already resolves the layout
(`prototype/src/loader.rs`): `--std-root` / `--runtime-root`, then `CAIMAN_STD_ROOT` / `CAIMAN_RUNTIME_ROOT`,
then `<exe dir>/../share/caiman/std` and `<exe dir>/../share/caiman/runtime`, then the developer checkout. A
staged `std` must contain `caiman.toml` with `package = "std"`; a staged `runtime` must contain `rt.h` or
`rt_main.h`. Copying is manual:

```bash
prefix="$HOME/.caiman"
mkdir -p "$prefix/bin" "$prefix/share/caiman/editors"
cp prototype/target/release/caiman "$prefix/bin/"
cp -R std runtime "$prefix/share/caiman/"
cp -R editors/vscode "$prefix/share/caiman/editors/"
cp LICENSE NOTICE "$prefix/share/caiman/"
cd /tmp && "$prefix/bin/caiman" --version
```

**Expected result:** `caiman 0.1.0` with no `CAIMAN_STD_ROOT` and no `CAIMAN_RUNTIME_ROOT` set. Verified here:
a binary staged under a temporary `<prefix>` ran `caiman run` and `caiman build --release` on a program outside
the checkout, exit 0, with both variables unset. The prefix is a choice; these are the usual ones:

| OS | Prefix | Status |
|---|---|---|
| macOS Apple Silicon | `$HOME/.caiman` or `/opt/caiman` | (unverified) |
| Debian/Ubuntu | `$HOME/.caiman` or `/opt/caiman` | (unverified) |
| Fedora/RHEL | `$HOME/.caiman` or `/opt/caiman` | (unverified) |
| Arch | `$HOME/.caiman` or `/opt/caiman` | (unverified) as a prefix; the staging itself was verified on this Arch-based host with a temporary prefix |
| Alpine musl | `$HOME/.caiman` or `/opt/caiman` | (unverified) |
| Windows MSYS2 / WSL2 | `$HOME/.caiman` in the UCRT64 shell; WSL2 uses the Linux row | (unverified) |

### Cross-builds

`caiman build --target <triple>` requires `zig` on PATH and runs `zig cc -target <triple>`
(`prototype/src/sdk_build.rs`). `bash tools/zig_cross_check.sh` cross-builds Linux x86_64, Linux arm64 and a
reduced Windows probe; its own header says this is tier 2 cross-build evidence only, never tier 1 native
execution. (unverified) here: `zig` is not installed on the authoring host.

### Troubleshooting (Lab 2)

| Symptom | Cause | Fix |
|---|---|---|
| `error: toolchain '1.95.0' is not installed` | rustup has no pinned toolchain | `rustup toolchain install 1.95.0` |
| a warning line under `RUSTFLAGS="-D warnings"` | the gate requires 0 warnings | fix the warning; do not relax the flag |
| `cannot run \`cc\`: ...` | `caiman build` needs a C compiler on PATH | install one, or set `CC` (`prototype/src/sdk_build.rs` reads `CC`, then `AR` for `--lib`) |
| `cross-compilation for target \`...\` requires \`zig cc -target ...\`, but \`zig\` was not found on PATH` | `--target` needs zig | install zig 0.17.1, or drop `--target` |
| a `.caiman-cache/` directory appears next to the build output | `caiman build` caches generated C and objects | leave it out of commits (`CAIMAN_CACHE_DIR` moves it) |
| `cargo vendor` prints `There is no dependency to vendor in this project.` | zero dependencies on this commit | nothing to do; `--offline` already works |

## Lab 3 — Troubleshooting guide

### 3.1 OpenSSL, SQLite and zlib headers

Nothing in the Caiman build reads `OPENSSL_DIR`, and the compiler does not call `pkg-config`: neither name occurs
in `prototype/` or `runtime/` on this commit (only the distribution spec names `OPENSSL_DIR`; `tools/check_deps.sh`
does use `pkg-config` to probe openssl and zlib). What decides is whether `cc` finds the header a package names and
can link the libraries it lists:

| Package | `link` | `header` |
|---|---|---|
| `std/tls` | `["ssl", "crypto"]` | `openssl/ssl.h` |
| `std/crypto` | `crypto` | `openssl/evp.h` |
| `std/auth` | `crypto` | `openssl/evp.h` |
| `std/kms` | `crypto` | `openssl/evp.h` |
| `std/uds_tls` | `["ssl", "crypto"]` | `openssl/ssl.h` |
| `std/sqlite` | `sqlite3` | `sqlite3.h` |

`std/caiman.toml` declares no `[foreign.X]` section, so a program that imports none of these packages builds
without those headers. No `std` package declares zlib on this commit; a package of your own can declare
`[foreign.Zlib] link = "z" header = "zlib.h"`.

So the fix for a missing header is to make `cc` find it: `CPATH` and `LIBRARY_PATH` (what
`tools/macos_check.sh` and `.github/workflows/pr.yml` set on macOS), and `PKG_CONFIG_PATH` for the tools that do
use pkg-config (`tools/check_deps.sh` probes openssl and zlib through pkg-config).

### 3.2 Apple clang and LeakSanitizer

Apple's clang has no LeakSanitizer on Apple Silicon: every `ASAN_OPTIONS=detect_leaks=1` run prints
`detect_leaks is not supported on this platform` and checks nothing. That message means the wrong compiler, not a
host limit (`AGENTS.md`, `tools/macos/bin/cc`). Homebrew LLVM has it:

```bash
brew install llvm
export CAIMAN_MACOS_CLANG="$(brew --prefix llvm)/bin/clang"
export PATH="$PWD/tools/macos/bin:$PATH"     # tools/macos/bin/cc is the wrapper
```

`tools/macos/bin/cc` refuses a clang older than 19 (`CAIMAN_MIN_MACOS_CLANG` overrides the minimum) and adds
`-isystem tools/macos/include`, which holds macOS-only `zlib.h` and `stdlib.h` wrappers. (unverified) on macOS.

### 3.3 `CAIMAN_STD_ROOT` and `CAIMAN_RUNTIME_ROOT`

Resolution order (`prototype/src/loader.rs`): the `--std-root` / `--runtime-root` flags, then the environment
variables, then `<exe dir>/../share/caiman/{std,runtime}`, then the developer checkout. A staged or installed
toolchain needs neither variable. When the std directory cannot be found, the message is:

```
error: <file>: import std.data not found: the toolchain's std directory is missing (set CAIMAN_STD_ROOT to it)
```

Verified here for both a bare binary with no `share/caiman` next to it and a bogus `CAIMAN_STD_ROOT`.

### 3.4 Other failure modes seen in this repository

| Symptom | Cause | Fix | Source |
|---|---|---|---|
| `error[E1501]: the manifest std/caiman.toml says \`package = "std"\`, but package std is the toolchain's` | a program inside a checkout that has its own `std/` above it, built by a staged or installed toolchain | build with the checkout's own binary, or move the program out of the checkout | `prototype/src/loader.rs`; reproduced here |
| hundreds of false failures in a test run | the run was sandboxed: the tests bind loopback ports, use the temporary directory and call `git init` | run outside the sandbox; restore any rewritten generated file with `git checkout --` | `AGENTS.md` |
| `SKIP <test> (exit 77, ...)`, then `RUNTIME TESTS: SKIP (exit 77)` | a test could not run on this host; a skip is not a pass | read the `SKIP:` lines in `scratch/runtime_tests/<test>.log`; the reactor tests want a soft descriptor limit of at least 20000 (`ulimit -Sn 20000`) | `runtime/tests/run.sh` |
| a timing test fails on a loaded host | `host_c` n4, the 2500 ms ASan idle-scheduler bound and `test_sigterm_lsan` are load-sensitive | rerun that one step alone on a quiet host; never loosen the bound | `AGENTS.md` |
| `WARN gcc ... (gcc >= 14 recommended; primary host uses 16.2)` | an older gcc | install gcc 14 or newer with its sanitizer runtimes | `tools/check_deps.sh` |
| a stale `CAIMAN_STD_ROOT` from another checkout | the variable outranks the staged layout | unset it, or point it at the toolchain's own `std` | `prototype/src/loader.rs` |
| `BOARD.md is stale` inside a lane worktree | `BOARD.md` is written by the train | pass `--lane NNN` to `tools/cheap_steps.sh`; never run `board.py --write` in a lane | `tools/cheap_steps.sh` |

## Lab 4 — Verify

### 4.1 The C runtime suite

```bash
bash runtime/tests/run.sh                      # everything
RT_FILTER=test_hdr RT_JOBS=2 bash runtime/tests/run.sh   # one test, fewer jobs
```

It builds `runtime/tests/test_*.c` with gcc (or `CC`) under ASan+UBSan and again without sanitizers, twice on
Linux (the linux rt_os and the portable one), and writes binaries and logs to `scratch/runtime_tests/`. It needs
`timeout` and `xargs`.

**Expected result:** one `PASS`, `FAIL` or `SKIP` line per run and a final `RUNTIME TESTS: PASS` (exit 0);
`RUNTIME TESTS: FAIL` exits 1; `RUNTIME TESTS: SKIP (exit 77)` is a skip, not a pass. Verified here for one
filter: `RT_FILTER=test_hdr RT_JOBS=2 bash runtime/tests/run.sh` printed four `PASS` lines and
`RUNTIME TESTS: PASS`, exit 0. The full suite was not run on the authoring host.

### 4.2 The cheap gate steps

```bash
bash tools/cheap_steps.sh
```

One line per step, then `CHEAP: PASS` or `CHEAP: FAIL` (exit 1 on any FAIL); logs in `scratch/cheap/`. It needs a
built `caiman-proto` for two steps (`CAIMAN_BIN`, else `prototype/target/debug`, else `prototype/target/release`).
`--list` prints the steps, `--only a,b` reruns named steps, `--lane NNN` is lane mode, `--matrix` and `--leaks`
add the heavy steps. (unverified) here: not run on the authoring host.

### 4.3 Both engines on one program

```bash
./prototype/target/release/caiman check examples/guide/02_numbers.cm
./prototype/target/release/caiman run   examples/guide/02_numbers.cm          # interpreter
./prototype/target/release/caiman build --release examples/guide/02_numbers.cm -o /tmp/num
/tmp/num                                                                       # native C11
./prototype/target/release/caiman run --c examples/guide/02_numbers.cm        # cached native binary
```

**Expected result:** all three runs print the same nine lines, starting `3 -3 1 -1` and ending
`Ok(123) Err(ConvertError::Format) -45`, and `caiman check` exits 0. Verified here.

`python3 tools/engines_agree.py BIN FILE.cm...` compares the interpreter, the MIR executor and C of
`caiman-proto` on the same files. (unverified) here: not run.

### 4.4 Editor and MCP

`editors/vscode` is a zero-dependency extension: `package.json` sets `main` to `./out/extension.js`, which is
committed, and contributes the `caiman` language, the TextMate grammar, and the setting `caiman.lsp.path`
(default `caiman`). It starts the language server as `<caiman.lsp.path> lsp --stdio --root <workspace>`. No
`tsconfig.json` is tracked, so `npm run compile` (`tsc -p ./`) has no project file on this commit; load the
committed `out/extension.js` as it is. (unverified): the extension was not loaded in an editor here.

`caiman mcp` is a stdio JSON-RPC 2.0 server (`protocolVersion` `2024-11-05`) with the usage
`caiman mcp [--root <dir>] [--std-root <dir>]`:

```bash
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"probe","version":"0"}}}' \
  | ./prototype/target/release/caiman mcp --root "$PWD"
```

**Expected result:** one JSON line with `"protocolVersion":"2024-11-05"` and
`"serverInfo":{"name":"caiman","version":"0.1.0-proto"}`. Verified here. A client configuration names the same
command (`caiman mcp --root <workspace>`); the client-side wiring is (unverified).

### 4.5 Sandbox rule

Run the test suites outside an agent sandbox: the tests bind loopback ports, use the temporary directory and call
`git init`, and a sandboxed run gives hundreds of false failures (`AGENTS.md`).

### Troubleshooting (Lab 4)

| Symptom | Cause | Fix |
|---|---|---|
| `FAIL <test> (build, see scratch/runtime_tests/<test>.build.log)` | the compile step failed | read the build log; the runtime tests compile with `-Wall -Wextra -Werror` |
| `note: no built caiman-proto at ...` from `tools/cheap_steps.sh` | two steps need a binary | `cd prototype && cargo build`, or set `CAIMAN_BIN` |
| `caiman run --c` and `caiman build` disagree with `caiman run` | one engine changed | run `python3 tools/engines_agree.py` on the file and report the difference |
| the editor cannot start the server | `caiman.lsp.path` points at a missing binary | set it to the staged path, for example `$HOME/.caiman/bin/caiman` |

## 5. Not shipped or not verified on this commit

| Item | State |
|---|---|
| `.msi`, `.pkg`, Homebrew tap, `.deb`, `.rpm`, `install.sh`, `install.ps1` | planned (`DECISIONS.md` 125.1); none exists, none is published |
| unsigned pre-alpha `.pkg` and its quarantine note | planned; when it is published the note belongs in [SETUP.md](SETUP.md) |
| `caiman doctor` | not in the binary; `bash tools/check_deps.sh` is the host check |
| an `install` target or staging script | none; Lab 2 stages by hand |
| `std/caiman.lock` | absent |
| native Windows build | not verified; tier 2 evidence is a `zig cc` cross-build |
| Alpine musl, WSL2, Fedora/RHEL | no project evidence; the rows above are (unverified) |
| x86_64 merge evidence | `x86_64-linux no-evidence` until work item P4 |
