# Developer setup (macOS Apple Silicon & Linux)

Status: current
Area: user-facing
Covers: prototype/Cargo.toml, runtime, std, tools/cheap_steps.sh

## 1. Supported development hosts

- **macOS (`aarch64-macos`, Apple Silicon)**: Xcode Command Line Tools + Homebrew `llvm` (for LeakSanitizer), `openssl@3`, `sqlite`, `zlib`, `python3`, and Rust `1.95.0`.
- **Linux (`x86_64-linux-gnu` and `aarch64-linux-gnu`)**: `gcc` 14+ or `clang` 18+, `libssl-dev`, `zlib1g-dev`, `libsqlite3-dev`, `valgrind`, `python3` 3.12+, and Rust `1.95.0`.
- Optional cross-compilation: `zig` `0.17.1` (`zig cc`).

## 2. Ubuntu / Debian quick install

```bash
sudo apt-get update && sudo apt-get install -y build-essential clang llvm pkg-config \
  libssl-dev zlib1g-dev libsqlite3-dev valgrind git python3
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

## 3. macOS (Homebrew) quick install

```bash
brew install llvm openssl@3 sqlite python3
curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0
```

## 4. Build and verify

```bash
cd prototype
cargo build --release
cargo test --release --bins
cd ..
bash runtime/tests/run.sh
bash tools/cheap_steps.sh
```
