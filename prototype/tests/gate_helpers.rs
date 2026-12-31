//! Lane 069: the helpers in `tests/common/mod.rs` that keep the gate from hanging (a bounded wait with a TIMEOUT
//! message, a load factor, free ports) do what they say.

use std::process::Command;
use std::time::Duration;

mod common;

#[test]
fn a_child_that_ends_in_time_gives_its_output_and_status() {
    let o = common::output_within(Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]), Duration::from_secs(30), "sh").expect("finishes");
    assert_eq!(String::from_utf8_lossy(&o.stdout), "out\n");
    assert_eq!(String::from_utf8_lossy(&o.stderr), "err\n");
    assert_eq!(o.status.code(), Some(3));
}

#[test]
fn a_child_that_does_not_end_is_killed_and_the_error_says_timeout() {
    let start = std::time::Instant::now();
    let e = common::output_within(Command::new("sleep").arg("600"), Duration::from_millis(300), "sleep 600").expect_err("must time out");
    assert!(e.starts_with("TIMEOUT: sleep 600 did not finish within"), "{e}");
    assert!(e.contains("load factor"), "{e}");
    assert!(start.elapsed() < Duration::from_secs(30), "the wait was not bounded");
}

#[test]
fn a_child_that_fills_its_pipes_does_not_deadlock_the_wait() {
    let o = common::output_within(Command::new("sh").args(["-c", "head -c 3000000 /dev/zero; head -c 3000000 /dev/zero >&2"]), Duration::from_secs(60), "pipes").expect("finishes");
    assert_eq!((o.stdout.len(), o.stderr.len()), (3_000_000, 3_000_000));
}

#[test]
fn the_load_factor_is_between_one_and_eight_and_can_be_set() {
    let f = common::load_factor();
    assert!((1..=8).contains(&f) || std::env::var("CAIMAN_TEST_LOAD_FACTOR").is_ok(), "{f}");
    assert_eq!(common::scaled(10), Duration::from_secs(10 * f));
}

#[test]
fn free_ports_are_distinct_and_below_the_ephemeral_range_when_there_is_room() {
    let ports = common::free_ports(8);
    let mut sorted = ports.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 8, "{ports:?}");
    let low: u32 = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok().and_then(|s| s.split_whitespace().next().and_then(|w| w.parse().ok())).unwrap_or(32768);
    if low > 16000 {
        assert!(ports.iter().all(|p| (15000..low).contains(&(*p as u32))), "{ports:?} (ephemeral range starts at {low})");
    }
}
