# Operational runbooks index

Status: current
Area: operations
Covers: docs/runbooks, tools/check_tour.sh

Ten procedures for running Caiman services in production: graceful drain, TLS and identity rotation, the classified-value firewall and its CI gate, allocation and leak measurement, deterministic incident replay, the fenced PostgreSQL event store, overload shedding, embedding a Caiman library in a C host, wrapping a C library, and elastic actor-mesh membership.

Every runbook states what exists on this version and, in a `Not on this version` section, what is planned but absent. Nothing in these files describes an API that is not in the tree.

## The runbooks

| Id | Runbook | What it does |
|---|---|---|
| 001 | [Zero-downtime SIGTERM and GOAWAY drain](001-zero-downtime-sigterm-and-goaway-drain.md) | stop a service without cutting an in-flight HTTP/2 stream |
| 002 | [Hot TLS 1.3 and SPIFFE mTLS rotation](002-hot-tls13-and-spiffe-mtls-rotation.md) | keep a TLS 1.3 mTLS service running while its keys and peer list change |
| 003 | [GDPR/PCI PII firewall and CI audit gate](003-gdpr-pci-pii-firewall-and-ci-audit-gate.md) | keep personal and card data out of logs, and gate CI on the capability audit |
| 004 | [Arena sizing, zero-alloc loops and LSan profiling](004-arena-sizing-zero-alloc-loops-and-lsan-profiling.md) | size an arena, prove a loop allocates nothing new, and run a leak check |
| 005 | [Deterministic seed incident replay](005-deterministic-seed-incident-replay.md) | reproduce a scheduling or fault incident from its seed |
| 006 | [PostgreSQL fenced transactions, CQRS and outbox failover](006-postgres-fenced-tx-cqrs-and-outbox-failover.md) | move the writer of an event store to another process without a split brain |
| 007 | [Stampede and overload shedding in production](007-stampede-and-overload-shedding-in-production.md) | coalesce duplicate work and shed load with a rate limiter |
| 008 | [Embedding freestanding Caiman C libraries](008-embedding-freestanding-caiman-c-libs.md) | build a C11 library from Caiman and link it into a C host |
| 009 | [Wrapping C libraries with `caiman bind`](009-wrapping-c-libraries-with-caiman-bind.md) | generate, test and lock a binding for a C header |
| 010 | [Kubernetes elastic actor-mesh scaling](010-kubernetes-elastic-actor-mesh-scaling.md) | discover peers through headless DNS and quarantine poison messages |

## How the code blocks are checked

Every fenced block with the info string `caiman` or `cm` in these files is a complete program, and a marker line sits directly above it:

- `<!-- caiman-check: run <command> -->`: the command must exit 0.
- `<!-- caiman-check: fail <CODE> <command> -->`: the command must exit non-zero and its output must contain `<CODE>`.

In the command, `$PROG` is a temporary file holding the block, `$OUT` is a fresh temporary directory, `$CAIMAN` is `prototype/target/release/caiman` and `$PROTO` is `prototype/target/release/caiman-proto`. The command runs from the repository root.

Partial snippets, multi-file programs, configuration, shell commands and recorded output are in `text` or `bash` blocks and are not executed by the checker.

## Running the checker

```bash
export CARGO_BUILD_JOBS=3 RUST_TEST_THREADS=3
cargo build --release --manifest-path prototype/Cargo.toml --bins
bash tools/check_tour.sh
```

`tools/check_tour.sh` reads the markers, runs each program, and prints one line per block. It exits 0 only when every block passes.

## Reading the output of a runbook

- `Steps` is the procedure, in order, with the program or command for each step.
- `Verify` lists what to look at before calling the change done.
- `Rollback` lists how to undo it.
- `Not on this version` lists what the procedure does not cover here.

## See also

- [Recipes](../recipes/INDEX.md) for task-level programs.
- [Language audit](../spec/LANG_AUDIT.md) for the rows the CI gate in runbook 003 reads.
