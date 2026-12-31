//! Tests of the seeded simulator (N4). The default (unseeded) mode is covered by the tests in
//! `main.rs` and `interp.rs`, which must keep passing unchanged.

use crate::interp::SimConfig;
use crate::{run_source_seeded, trace_hash};

const PRODUCER_CONSUMER: &str = include_str!("../examples/producer_consumer.cm");
const DISK_WRITE: &str = include_str!("../examples/disk_write.cm");

fn seeded(src: &str, seed: u64) -> crate::interp::RunOutput {
    run_source_seeded(src, SimConfig::new(seed)).expect("front end accepts the example")
}

fn with(seed: u64, f: impl FnOnce(&mut SimConfig)) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    f(&mut cfg);
    cfg
}

#[test]
fn same_seed_gives_identical_trace_and_hash_in_one_process() {
    let a = seeded(PRODUCER_CONSUMER, 1);
    let b = seeded(PRODUCER_CONSUMER, 1);
    assert_eq!(a.error, None, "{:?}", a.trace);
    assert_eq!(a.trace, b.trace);
    assert_eq!(trace_hash(&a.trace), trace_hash(&b.trace));
}

#[test]
fn different_seeds_give_at_least_five_distinct_hashes_over_eight_seeds() {
    let mut hashes: Vec<u64> = (1..=8).map(|s| trace_hash(&seeded(PRODUCER_CONSUMER, s).trace)).collect();
    hashes.sort();
    hashes.dedup();
    assert!(hashes.len() >= 5, "only {} distinct hashes", hashes.len());
}

#[test]
fn loss_is_off_unless_asked_for() {
    // Loss is off unless asked for: no drop events without `loss_permille`.
    let out = seeded(PRODUCER_CONSUMER, 3);
    assert!(!out.trace.iter().any(|l| l.contains("dropped")), "{:?}", out.trace);
}

#[test]
fn loss_drops_messages_and_the_drops_are_in_the_trace() {
    let out = run_source_seeded(PRODUCER_CONSUMER, with(3, |c| c.loss_permille = 500)).unwrap();
    let drops = out.trace.iter().filter(|l| l.contains("fault: riverflow 1 message to channel 0 dropped")).count();
    assert!(drops >= 1, "{:?}", out.trace);
    // Dropped messages never arrive, so the consumer cannot finish: the run halts with a deadlock.
    if drops == 3 {
        assert!(out.error.as_deref().unwrap_or("").starts_with("deadlock"), "{:?}", out.error);
    }
}

#[test]
fn delayed_messages_are_marked_and_time_advances_to_them() {
    let delayed = (1..=8).any(|s| {
        let out = seeded(PRODUCER_CONSUMER, s);
        out.trace.iter().any(|l| l.contains("delayed") && l.contains("tick(s)"))
            && out.trace.iter().any(|l| l.contains("clock advances to tick"))
    });
    assert!(delayed, "no seed in 1..=8 delays a message and advances the clock");
}

#[test]
fn synced_write_always_survives_and_unsynced_one_depends_on_the_seed() {
    let mut kept_two = false;
    let mut lost_two = false;
    for seed in 1..=32 {
        let out = seeded(DISK_WRITE, seed);
        assert_eq!(out.error, None, "seed {}: {:?}", seed, out.trace);
        let synced = out.trace.iter().any(|l| l.contains("syncs the disk"));
        let durable = out
            .trace
            .iter()
            .rev()
            .find(|l| l.contains("durable ["))
            .expect("the run ends with a disk state")
            .clone();
        let has_one = durable.ends_with("durable [1]") || durable.contains("durable [1,") ;
        if synced {
            assert!(has_one, "seed {}: synced record lost: {}", seed, durable);
        }
        if durable.contains("durable [1, 2") {
            kept_two = true;
        } else if synced {
            lost_two = true;
        }
    }
    assert!(kept_two, "no seed keeps the unsynced record");
    assert!(lost_two, "no seed loses the unsynced record after the sync");
}

#[test]
fn power_cut_faults_are_in_the_trace() {
    let out = seeded(DISK_WRITE, 4);
    assert!(out.trace.iter().any(|l| l.contains("fault: power lost at tick")), "{:?}", out.trace);
    assert!(out.trace.iter().any(|l| l.contains("fault: unsynced write")), "{:?}", out.trace);
}

#[test]
fn torn_write_persists_only_a_prefix() {
    const TEARABLE: &str = "pub fn main() with Disk {\n    disk_write(\"abcdef\");\n    disk_write(\"ghijkl\")\n}\n";
    let mut torn_seen = false;
    for seed in 1..=32 {
        let out = run_source_seeded(TEARABLE, with(seed, |c| c.torn = true)).unwrap();
        if let Some(line) = out.trace.iter().find(|l| l.contains("torn to")) {
            torn_seen = true;
            let kept = line.rsplit("torn to ").next().unwrap();
            assert!(kept == "\"abc\"" || kept == "\"ghi\"", "{}", line);
        }
    }
    assert!(torn_seen, "no seed in 1..=32 tears a write");
}

#[test]
fn disk_builtins_need_the_disk_effect() {
    let errs = crate::run_source("pub fn main() { disk_sync() }").expect_err("must not run");
    assert!(errs[0].starts_with("error[E0301]:"), "{:?}", errs);
    assert!(errs[0].contains("`Disk`"), "{:?}", errs);
}

#[test]
fn now_is_seed_determined_and_skewed_per_riverflow() {
    const CLOCKS: &str = "fn tick_twice() with Clock { print(now()) }\n\
        pub fn main() with Clock { tick_twice(); tick_twice(); print(now()) }\n";
    let a = run_source_seeded(CLOCKS, with(5, |c| c.max_skew = 50)).unwrap();
    let b = run_source_seeded(CLOCKS, with(5, |c| c.max_skew = 50)).unwrap();
    assert_eq!(a.trace, b.trace);
    let c = run_source_seeded(CLOCKS, with(6, |c| c.max_skew = 50)).unwrap();
    assert_ne!(a.trace, c.trace);
}
