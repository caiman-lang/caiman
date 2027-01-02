# Developer setup (macOS Apple Silicon & Linux)

Status: current
Area: user-facing
Covers: prototype/Cargo.toml, rust-toolchain.toml, tools/check_deps.sh, tools/cheap_steps.sh, runtime/tests/run.sh

No installer is published yet; build from source. The `.msi`, `.pkg`, Homebrew tap, `.deb`, `.rpm`, `install.sh`
and `install.ps1` packages are planned (`DECISIONS.md` round 125.1), none exists on this commit, and `caiman
doctor` is not in the binary. The long, per-OS version of everything below is
[BUILD_FROM_SOURCE_WORKBOOK.md](BUILD_FROM_SOURCE_WORKBOOK.md).

## 1. Supported development hosts and platform tiers

Tiers follow `DECISIONS.md` 118.64 and `docs/plans/VERIFICATION_PLAN.md` section 2.5.

| Host | Standing | What is verified |
|---|---|---|
| `aarch64-macos` (Apple Silicon) | tier 1, blocks a merge | native runs on the Mac: `bash tools/macos_check.sh` |
| `aarch64-linux-gnu` | tier 1 | the Linux arm64 VM: `tools/container/run.sh` |
| `x86_64-linux-gnu` | tier 1, pending | `.github/workflows/pr.yml` runs an `ubuntu-24.04` job (build, `cargo test --release --bins`, `bash runtime/tests/run.sh`); per `AGENTS.md` each train's `Gate:` line still says `x86_64-linux no-evidence` until work item P4 provides the x86_64 runner |
| `x86_64-windows-gnu` | tier 2, builds | cross-built with `zig cc`; no native Windows evidence |
| anything else (Alpine musl, WSL2 as such) | not in the tier table | no project evidence; see the workbook |

## 2. Pinned tools and quick install

- Rust `1.95.0` (`rust-toolchain.toml`, `mise.toml`).
- `gcc` 14+ (the pinned image uses 16.2) or clang; on macOS the wrapper `tools/macos/bin/cc` needs Homebrew LLVM
  clang 19+, because Apple's clang has no LeakSanitizer.
- `python3` 3.12+ (`mise.toml` pins 3.13); `valgrind` 3.27+ on Linux (the pinned image uses 3.27.1).
- `sqlite3` 3.53.4: `tools/check_deps.sh` warns on any other version, and 3.54+ changes one
  `pragma_authorizer` expectation.
- OpenSSL 3 (`openssl@3` on macOS) and zlib headers; `std` packages that link OpenSSL or SQLite declare it in
  their own `caiman.toml`.
- Optional: `zig` 0.17.1 (cross-builds), node 24 (pipeline tools), `mise` and go-task.

Ubuntu / Debian:

```bash
sudo apt-get update && sudo apt-get install -y build-essential clang llvm pkg-config \
  libssl-dev zlib1g-dev libsqlite3-dev valgrind git python3
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

macOS (Homebrew):

```bash
brew install llvm openssl@3 sqlite python3
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

## 3. Build and verify

```bash
cd prototype
cargo build --release
cargo test --release --bins
cd ..
bash runtime/tests/run.sh
bash tools/cheap_steps.sh
```

`cargo build --release` builds both binaries: `caiman` (the SDK CLI) and `caiman-proto` (the compiler driver).
From the repository root, `cargo build --release --manifest-path prototype/Cargo.toml --bin caiman` builds only
the SDK CLI; `./prototype/target/release/caiman --version` prints `caiman 0.1.0`. A program runs in the
interpreter with `caiman run <file.cm>` and as native C11 with `caiman build --release <file.cm>`.

## 4. Check the host

```bash
bash tools/check_deps.sh          # or: task doctor
```

It prints one `OK`, `WARN` or `MISSING` line per tool and ends with `summary: 0 missing, N warnings`; exit status
0 when nothing is `MISSING`.

## 5. Other systems, staging and troubleshooting

[BUILD_FROM_SOURCE_WORKBOOK.md](BUILD_FROM_SOURCE_WORKBOOK.md) has the per-OS prerequisite commands (including
Fedora/RHEL, Arch, Alpine musl and Windows MSYS2 / WSL2), the offline and vendored build, the manual staging of
`<prefix>/bin/caiman` with `<prefix>/share/caiman/{std,runtime,editors/vscode}` (no `install` target ships), the
troubleshooting guide, and the dual-engine and editor checks.
