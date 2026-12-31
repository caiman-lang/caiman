# Third-party dependencies

Status: current
Area: publication
Covers: prototype/Cargo.toml, runtime, std

- **Rust crates (`prototype/Cargo.lock`)**: zero external crates from `crates.io`; `prototype` builds with the Rust standard library only.
- **System libraries linked dynamically by native C11 builds / specific `std` packages**: C11 libc/libm/pthread, OpenSSL (`libssl`, `libcrypto`, Apache-2.0), zlib (zlib license), and SQLite3 (`libsqlite3`, public domain).
