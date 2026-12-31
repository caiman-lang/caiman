# Caiman

Status: current
Area: user-facing
Covers: prototype/src, runtime, std, broker/broker.cm, docs/design/ARCHITECTURE.md, docs/TOUR.md, docs/SETUP.md

**Status: Pre-alpha (`pre-0.1`, unversioned). Under active development — not stable, not audited, and not production-ready.**

Caiman is a strict, zero-tracing-GC systems and backend programming language that compiles through MIR to freestanding C11 (`gcc`/`clang`), combining algebraic data types, exhaustive pattern matching, explicit effect tracking (`with Net, Disk, Clock, Suspend`), lexical arenas, linear resources (`resource type`), compile-time `Classified[T]` PII taint firewalls, and stackless coroutines (*riverflows*).

> **Name disambiguation:** Caiman (`caiman-lang/caiman`) is unrelated to `CaImAn` (the Python calcium-imaging neuroscience package) and unrelated to `cucapra/caiman` (an academic GPU-scheduling research language).

## Platform tiers (pre-alpha)

| Platform | Tier | Current CI / Gate state |
|---|---|---|
| `aarch64-macos` (Apple Silicon, `kqueue`) | Tier 1 | Native + GitHub Actions `macos-15` (`ASan + UBSan + LSan`) |
| `aarch64-linux-gnu` (`epoll`, opt-in `io_uring`) | Tier 1 | GitHub Actions `ubuntu-24.04-arm` (`ASan + UBSan + LSan`) |
| `x86_64-linux-gnu` (`epoll`, opt-in `io_uring`) | Tier 1 | GitHub Actions `ubuntu-24.04` (`gcc` & `clang` conformance + differential suite) |
| `x86_64-windows-gnu` | Tier 2 | Cross-build target (`IOCP` runtime backend in progress) |

## Current limits (read first)

- **Pre-alpha surface**: syntax, standard library packages, and C ABI details may change before `v0.1.0`.
- **Remaining language items in flight**: closures/iterators (`std/iter`), user-defined generic data types, compile-time dependency injection (`@wire`), and `caiman lsp` are specified in `docs/design/` and landing across active pre-alpha streams.
- **Not security-audited**: while differential tests and sanitizers (`ASan`, `UBSan`, `LSan`) run in CI, no external cryptographic or parser security audit has been performed (see `docs/SECURITY.md`).

## Try it (macOS Apple Silicon or Linux)

Requires Rust (`cargo`), a C11 compiler (`clang` or `gcc`), OpenSSL, zlib, SQLite headers, and `python3` (see `docs/SETUP.md`).

```bash
cd prototype && cargo build --release
./target/release/caiman-proto examples/result_try.cm            # run in reference interpreter
./target/release/caiman-proto --run-c --from-mir examples/result_try.cm  # compile MIR -> C11 -> native binary & run
```

## Documentation & Architecture ADR

- Language tour & setup: `docs/TOUR.md`, `docs/SETUP.md`
- Core architecture & guarantees (`G1`–`G8`): `docs/design/ARCHITECTURE.md`
- Language & standard library specifications: `docs/spec/`
- Technical Architecture Decision Record (ADR): `DECISIONS.md` (indexed in `DECISIONS_INDEX.md`). Commit SHAs cited in entries predating the public cut refer to the private development archive.
- Contributing & security policy: `docs/CONTRIBUTING.md`, `docs/SECURITY.md`, `docs/CODE_OF_CONDUCT.md`

## License

Licensed under the Apache License, Version 2.0 (`LICENSE`, `NOTICE`).
