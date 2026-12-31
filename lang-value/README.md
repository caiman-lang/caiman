# lang-value: the L-experiment programs (DECISIONS.md 43.1)

Status: current
Area: other
Covers: lang-value/class1_net_without_effect, lang-value/class2_buffer_after_send, lang-value/class3_open_file_early_return, lang-value/class4_scheduling_dependent_test, lang-value/class5_memory_growth

Run from `prototype/` after `cargo build` (Caiman) and from `scratch/lv/cargo` after copying each `faulty.rs` into `src/bin/classN.rs` (Rust).

- class1: `caiman-proto ../lang-value/class1_net_without_effect/faulty.cm` (E0301); `cargo build --bin class1 && ./target/debug/class1`
- class2: `caiman-proto ../lang-value/class2_buffer_after_send/faulty.cm` (E0102); `cargo build --bin class2` (E0382)
- class3: `caiman-proto ../lang-value/class3_open_file_early_return/faulty.cm` (E0107); `cargo build --bin class3 && ./target/debug/class3`
- class4: `caiman-proto --seed 1 ../lang-value/class4_scheduling_dependent_test/faulty.cm` (FAIL, exit 1; the default run passes); `cargo build --bin class4 && ./target/debug/class4` (FAIL in some runs)
- class5: `caiman-proto ../lang-value/class5_memory_growth/faulty.cm` (second look: `arena a budget 1000000`, stops at request 16 with `arena budget exceeded`, exit 1); Rust: `cargo build --bin class5 && ./target/debug/class5` (accepted; grows silently, prints `handled 300 requests`)
