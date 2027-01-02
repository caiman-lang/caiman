# Reproduce the graph, weather and C library measurements

Status: current
Area: benchmarks
Covers: bench/repro/run_dijkstra_repro.sh, bench/repro/run_1brc_repro.sh, bench/repro/run_clib_footprint.sh

2027-01-01 · First edition · Supersedes nothing

Caiman v0.1.0-alpha.1 is pre-alpha and has yet to undergo an external security audit.

Run one command to check an answer and measure the native program that produced it.
From a Git checkout with the repository Rust toolchain, Bash, Python 3.9+, a C11
compiler, ar, strip and nm, try the small inputs first. The library check also
requires address, undefined behavior and leak sanitizers. On macOS the scripts
select the repository's Homebrew LLVM wrapper. Leave `CC` unset to use that wrapper.

```sh
bench/repro/run_dijkstra_repro.sh --quick --json graph.json
bench/repro/run_1brc_repro.sh --quick --json weather.json
bench/repro/run_clib_footprint.sh --quick --json library.json
```

Each command prints a Markdown table. The optional `--json FILE` writes the
same fields after all checks succeed. Use a new file for each run and check the
exit status before reading it. Generated sources, input data and executables
live in a temporary directory. Each script builds the release driver through
Cargo. The integration suite supplies the current build via `CAIMAN_PROTO`.
Use a clean checkout and the default driver for published measurements.
The commit identifies the checkout and the binary hashes identify the actual builds.

## What each answer checks

* **Shortest paths.** Consecutive offsets in a compressed sparse row (CSR)
  table delimit a vertex's edges. A binary heap holds tentative distances.
  Quick mode compares four searches on 512 vertices with the interpreter and
  an independent checksum. Full mode checks 64 searches on 8,192 vertices
  against a reference checksum. A runtime counter checks that the search
  loop makes no heap allocations. Two separate probes reserve the same
  64 MiB heap. One writes only what the search needs, the other touches every
  4 KiB. A gap below 32 MiB in peak resident memory fails the demand-zero
  check. These probes stay outside the timing samples.
* **Weather scan.** The scan reads 64 KiB at a time into an arena. A record
  such as `A;-03.8` ends in a newline. The checksum includes minimum, sum,
  count and maximum per station, preserving the exact mean as a fraction in
  tenths. The interpreter uses simulated storage, so it receives complete
  records in batches. The driver merges the subtotals and the interpreter
  computes the final checksum. The native program reads the real file.
  Quick mode generates 50,000 records with seed 314159. Full mode repeats
  that block and takes a final prefix for 1,000,000 rows by default. Use
  `bench/repro/run_1brc_repro.sh --rows 1000013` to exercise a partial block.
  Allow eight bytes of disk per row, up to one billion rows.
* **C library.** The driver uses `--emit-c-lib` to emit a header and C source.
  It strips the object before archiving it, checks the archive's external
  definitions with nm and links a small C host against it. The host calls the
  exported scorer 100,000 times after checking negative and zero inputs. The
  archive and stripped host sizes exclude the separate sanitizer build.
  Quick and full modes use the same inputs with different sample counts.

Here is the library's scoring rule as a standalone example. It prints 22.

```cm
fn score(x: Int): Int {
    if x < 0 { 0 } else { x * 3 + 7 }
}

pub fn main() {
    print(score(5));
}
```

## Read the report

The compiler emits C11. Use the recorded toolchain and flags when citing a
result, for example C via gcc -O2 with `-ffp-contract=off`. Each sample
includes process startup, computation and shutdown with runtime statistics.
Generation, compilation, interpreter checks and sanitizer runs are excluded.
The median uses nine quick or seventeen full runs. For independent runs the
second and eighth sorted times, or the fifth and thirteenth in full mode,
give a distribution-free confidence interval with at least 95% coverage for
the median. Shared load can correlate samples. Treat times as descriptive
and prioritize instruction counts when available and allocation invariants.
This kit measures no instruction counts. Cross-language comparisons require
paired native runs on quiet hardware.

`peak_rss_kb` is the largest child high-water mark in KiB across timed runs.
`CAIMAN_STATS_JSON` names a fresh file for each run. A missing record or any
buffer growth (`alloc_grow != 0`) fails the command. Initial allocations and
buffer growth are different counters. The library leak check uses LeakSanitizer.
The broker hash identifies the checkout's reference source. These workloads
run directly on the host and use no broker or container images.
