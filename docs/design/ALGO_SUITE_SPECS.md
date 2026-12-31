# ALGO_SUITE_SPECS: specifications of the algorithm benchmark suite, tiers A to D (lane 064; additions by lane 206)

Status: current
Area: measurement
Covers: bench/algos

**Date:** 2026-10-14. **Sources:** none were opened. The lane named the Computer Language Benchmarks Game, Are We Fast Yet and classic algorithm sets from memory; this session had no web access (lanes/COMMON.md rule 3), so every definition below is written from my recollection of the public problem descriptions and is **unverified against the sites**. Where a twin reproduces a number I remember from the sites, that is noted as a consistency check (it shows the recollection and the code agree, not that the site says so). All programs are our own implementations; no code was copied. Layout: `bench/algos/tierA` to `tierD` (Caiman `.cm`, `.rs`, `.go`, and `.c` for Tier A), `bench/algos/run_suite.py` (build, check checksums, measure), `bench/algos/gaps` (probes, matrix, counts). Bars and sizes of Tier A are frozen in `docs/measurements/ALGO_SUITE_PREREGISTER.md`. Tier B bar: within 3 times of Rust (lane file; set before any run).

Output convention: one raw line `chk <tag> <20 digits>`; every variant of a program must print the same line (the runner checks it). Instruction counts are `perf stat` `instructions:u`, `CAIMAN_TRACE=off`.

## Built and measured (Caiman + Rust + Go; C for Tier A)
| id | program | fixed work | checksum | notes |
|---|---|---|---|---|
| A1 to A9 | fib, tak, ackermann, collatz, nqueens, sieve, towers, permute, fannkuch | see the pre-registration table | see there | nine programs, four variants each |
| B1 | mandelbrot | 800 x 800 grid, 50 iterations, escape at \|z\|^2 > 4 | points inside (254,099) | Float only; no PBM output |
| B2 | matmul (Int) | n = 120, A and B from formulas | sum of C[i][j] * (i + j + 1) | Bytes with 8-byte slots |
| B3 | quicksort | 200,000 LCG values (mod 2^20), Hoare partition | sum of a[i] * (i + 1) | fails if unsorted |
| B4 | k-nucleotide (simplified) | 2,000,000 LCG bases; k = 1,2,3,4,6,8 in direct count arrays | sum of count^2 | the real problem uses hash tables, strings and k up to 18 |
| C1 | dispatch | 10,000,000 applications of 4 operations chosen by i mod 4 | final value | Caiman: closed enum + match; Rust/Go also trait objects and function values (arg 2 = 1, 2). Weak checksum: the value reaches a short cycle |
| D1 | ping-pong | 1,000,000 round trips between two riverflows / threads, capacity-1 channels | sum of replies | Rust threads, Go goroutines |
| D2 | thread-ring | 503 riverflows, token of 1,000,000 hops | id of the last holder (37) | ring built by recursive spawn |

## Twins written, Caiman side blocked (twin checksums agree)
| id | program | fixed work | checksum | why Caiman cannot run it |
|---|---|---|---|---|
| B5 | binary-trees (simplified) | depths 4,6,..,14, 2^(14 - d + 4) trees per depth, build + walk | node count walked (3,123,888) | `cgen: unsupported: recursive type`: the C backend (the interpreter runs it) |
| B6 | n-body | 5 bodies, dt = 0.01, 1,000,000 steps | round(abs(energy) * 1e9), initial (169,075,164) and final | no `sqrt`, no arrays of structs, no in-place struct update |
| B7 | spectral-norm | n = 1000, 10 power iterations | round(result * 1e9); n = 100 gives 1,274,219,991 | no Float arrays, no `sqrt` |

Consistency checks (from memory, unverified against the sites): n-body energy -0.169075164 at start and -0.169087605 after 1,000 steps, spectral-norm 1.274219991 at n = 100, fannkuch-redux 228 and 16 at n = 7. The twins reproduce all three.

## Specified only (no code yet; each needs the features listed in `bench/algos/gaps/needs.tsv`)
| id | program | fixed work (to be fixed in the first lane that builds it) | checksum |
|---|---|---|---|
| B8 | fasta | 5 MB of output from the LCG of the problem (IM = 139968, IA = 3877, IC = 29573, recalled) and the two weighted alphabets | CRC-32C of the output |
| B9 | reverse-complement | the fasta output reversed and complemented, 60-column lines | CRC-32C |
| B10 | regex-redux | the 9 variant patterns on the fasta output | counts per pattern |
| B11 | pi-digits | 2,000 digits by the spigot of the problem | the digits |
| B12 | mergesort, Levenshtein, base64, CRC-32, SHA-256, BFS/Dijkstra, heap, trie | sizes fixed when built; known-answer vectors for the hashes | digest or sum |
| C2 | Richards | the AWFY configuration (6 tasks, 10,000 iterations in the suite harness, recalled) | queue and hold counts (the AWFY verification values) |
| C3 | DeltaBlue | chain and projection tests, n = 1,000 | the AWFY verification checks |
| C4 | Havlak, CD, JSON, Bounce, List, Storage | the AWFY inputs; verification values from the suite | as in the suite |
| D3 | chameneos | 6 creatures, 600,000 meetings | meetings per creature and the colour-change total |
| D4 | concurrent prime sieve | the first 2,000 primes through a daisy chain of filters | the last prime |
| D5 | Savina counting, fork-join | message count 1,000,000; 1,000 workers | the count |

## Method notes
- Instructions are deterministic for these programs, so repeated runs give identical counts; the min, median and max over paired rounds therefore coincide. Time and cycle claims are not made.
- Tier D twins are multi-threaded (Rust) or use a user-space scheduler (Go); `instructions:u` excludes the kernel, so it undercounts the thread switching cost of the Rust twin. The Tier D ratios are not a speed comparison.
- A C twin exists for Tier A only (lane file). Tier A twins use `i64` with default release arithmetic (no overflow checks); `bench/algos/rust_checked.py` re-measures the Rust twins with `-C overflow-checks=on` for context.

## Lane 206 additions (2026-10-22)
Written by lane 206 before any of these programs was measured; the same caveat applies (no source opened, AWFY definitions recalled, unverified against the suite). Shared definitions: **LCG-31** starts at x = 12345 and steps x = (x * 1103515245 + 12345) mod 2^31 before each use (as quicksort). **AWFY Random** (recalled): seed = 74755, next() sets seed = (seed * 1309 + 13849) & 65535 and returns it; consistency check: Bounce then gives 1,331 bounces per iteration, the AWFY verification value as recalled. Every twin implements the same algorithm and data layout as the Caiman source with `i64`/`int64` and its plain growable array (no library sort, heap, map or list type); Caiman keeps the body of `main` in a plain `fn run(): Int`. Expected checksums below come from a Python reference written from this table (not committed) and are fixed in the `run_suite.py` tables; full size first, then the small size.

| id | program | tier | fixed work (full; small) | checksum (full; small) |
|---|---|---|---|---|
| B5 | binary-trees | B | as above (N = 14; 6) | 3,123,888; 4,016 |
| B12a | mergesort | B | N = 500,000 values LCG-31 x mod 2^20 (5,000); top-down on half-open ranges: return when hi - lo < 2, mid = (lo + hi) / 2, sort both halves, merge into one auxiliary array of N allocated once (take the left element when left <= right), copy lo..hi back | sum of a[i] * (i + 1) over the sorted array: 87,324,988,273,586,145; 8,770,359,652,810 (equal to quicksort at the same N) |
| B12b | heap | B | the B12a values pushed one by one into a binary min-heap held in one array of N (0-based, children 2i + 1 and 2i + 2, sift up while the parent is greater), then N pops (the last element moves to the root and sifts down to the smaller child while that child is smaller) | sum over pops of value * (pop index + 1): same values as B12a |
| B12c | levenshtein | B | P = 5 pairs (3) of strings of length L = 2,000 (100) over 4 letters, letter = (x / 65536) mod 4 from one LCG-31 stream (s, then t, pair after pair); unit-cost edit distance by the two-row recurrence in one array of 2(L + 1) cells (row i uses half i mod 2) | sum of the P distances: 5,215; 165 |
| B12d | bfs-dijkstra | B | V = 20,000 vertices (500), D = 8 out-edges each (4), r = x / 16 from LCG-31: for u = 0..V - 1, for each edge e: dst[u * D + e] = r mod V, then (next step) weight = r mod 100 + 1; for each source s = 0..R - 1, R = 20 (2): BFS hop distances with an array queue, then Dijkstra with the B12b heap over keys d * 2^20 + v (capacity V * D + 1; a popped key whose d exceeds the best of v is skipped; relax when the vertex has no distance yet or nd is smaller) | (sum of BFS distances) * 10^10 + (sum of Dijkstra distances), unreached vertices count 0: 19,816,980,052,592,513; 43,930,000,144,554 |
| C5 | list (AWFY List) | C | R = 1,000 iterations (10) of tail(makeList(15), makeList(10), makeList(6)); makeList(n) is n, n - 1, .., 1; isShorterThan(x, y) walks both lists; tail(x, y, z) = if isShorterThan(y, x) then tail(tail(x.next, y, z), tail(y.next, z, x), tail(z.next, x, y)) else z (2,809 tail calls per iteration); lists are shared, never copied | sum of the lengths of the returned lists (10 per iteration): 10,000; 100. Weak: it is the AWFY verification only |
| C6 | bounce (AWFY Bounce) | C | R = 2,000 iterations (10), each with a new Random: 100 balls, x = next mod 500, y = next mod 500, xVel = next mod 300 - 150, yVel = next mod 300 - 150; 50 steps of every ball: x += xVel, y += yVel; x > 500 sets x = 500 and xVel = -abs(xVel); x < 0 sets x = 0 and xVel = abs(xVel); the same for y; a ball that hit a wall in a step counts one bounce | total bounces (1,331 per iteration): 2,662,000; 13,310 |
| C1b | dispatch_dyn | C | as C1; the four operations are four structs implementing one sealed trait, chosen through a `dyn` value made from i mod 4; twins: the C1 twins in mode 1 (Rust `Box<dyn>`, Go interface) | as C1: 406,450 (small: all variants equal) |
| C1c | dispatch_reg | C | as C1; the four operations are four functions in one `registry` keyed by i mod 4 (`call` answers an Option); twins: the C1 twins in mode 2 (Rust fn pointers, Go function values) | as C1 |
| D6 | fanin | D | k senders, k = 1, 2, 4, 8 (one table row each: fanin1 .. fanin8), each send n = 250,000 (1,000) messages into one shared channel, sender j sending j * n + 1 .. j * n + n; one receiver (main) takes k * n messages and sums them. Caiman: riverflows and one `ch_int_new(1)`; Rust: OS threads, one `std::sync::mpsc::sync_channel(1)` with a cloned sender per thread; Go: goroutines and one unbuffered channel. Reported as instructions:u per message against k; label: green scheduler against OS threads, user instructions only, not a speed claim | (k n)(k n + 1) / 2: 31,250,125,000, 125,000,250,000, 500,000,500,000, 2,000,001,000,000; small 500,500, 2,001,000, 8,002,000, 32,004,000 |

Not written (a missing feature, lane 206 probe on the lane commit): AWFY Storage needs an array inside the recursive tree (a counted recursive type takes only counted fields: E0109); a generic heap needs `Vec[T]` of a type parameter (E0111) and an `Ord` bound (E0601), so B12b and B12d use Int keys; n-body and spectral-norm need `sqrt` (g07).
