// Keys and partition choice for --keys K and --partitions N (lane 260; DECISIONS 116.250; design
// docs/design/BROKER_PARTITIONS_GROUPS.md R8). Key j is the ASCII bytes of `key-<j>`; record keys are drawn
// from the loadgen2 xorshift seeded by --seed, so the same flags give the same keys and partitions on every
// run. A keyed record goes to toPositive(murmur2(key)) mod N; without keys a request goes to partition
// (request number) mod N. The match with the Java default partitioner is unverified background.
use crate::murmur2::{murmur2, to_positive};

// The bytes of key j.
pub fn key_bytes(j: u64) -> Vec<u8> {
    format!("key-{j}").into_bytes()
}

// Partition of a keyed record over n partitions (n > 0).
pub fn partition_of(key: &[u8], n: usize) -> usize {
    to_positive(murmur2(key)) as usize % n
}

// The seeded draw of key numbers 0..keys. `salt` separates the streams of different connections.
pub struct KeyStream {
    state: u64,
    keys: u64,
}

impl KeyStream {
    pub fn new(seed: u64, salt: u64, keys: usize) -> KeyStream {
        let state = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (salt.wrapping_add(1).wrapping_mul(0xD1B5_4A32_D192_ED03))) | 1;
        KeyStream { state, keys: keys.max(1) as u64 }
    }

    pub fn next_key(&mut self) -> Vec<u8> {
        key_bytes(crate::xorshift(&mut self.state) % self.keys)
    }
}

// One record of a planned request: global record index g (its value is value(g, size)) and its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    pub g: u64,
    pub key: Option<Vec<u8>>,
}

// What one request carries: the records of each partition it has records for, in partition order.
pub type Plan = Vec<(usize, Vec<Rec>)>;

// Plans request number `k` of `records` records whose global indices start at `base_g`. With a key stream
// every record is keyed and goes to its hash partition; without one the whole request goes to partition
// k mod n and its records carry null keys.
pub fn plan_request(n: usize, ks: Option<&mut KeyStream>, k: u64, base_g: u64, records: usize) -> Plan {
    match ks {
        None => vec![((k % n as u64) as usize, (0..records).map(|i| Rec { g: base_g + i as u64, key: None }).collect())],
        Some(ks) => {
            let mut per: Vec<Vec<Rec>> = vec![Vec::new(); n];
            for i in 0..records {
                let key = ks.next_key();
                per[partition_of(&key, n)].push(Rec { g: base_g + i as u64, key: Some(key) });
            }
            per.into_iter().enumerate().filter(|(_, v)| !v.is_empty()).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_format() {
        assert_eq!(key_bytes(0), b"key-0");
        assert_eq!(key_bytes(999), b"key-999");
    }

    // Check C3: the spread of key-0 .. key-999 over 8 partitions, fixed in the goal file.
    #[test]
    fn spread_key0_to_key999_over_8() {
        let mut counts = [0usize; 8];
        for j in 0..1000u64 {
            counts[partition_of(&key_bytes(j), 8)] += 1;
        }
        assert_eq!(counts, [132, 134, 123, 123, 111, 126, 150, 101]);
        assert_eq!(counts.iter().sum::<usize>(), 1000);
        let single = [(0u64, 1usize), (1, 0), (2, 6), (3, 3), (4, 1)];
        for (j, want) in single {
            assert_eq!(partition_of(&key_bytes(j), 8), want, "key-{j}");
        }
    }

    fn sequence(seed: u64) -> Vec<(Vec<u8>, usize)> {
        let mut ks = KeyStream::new(seed, 0, 1000);
        (0..200)
            .map(|_| {
                let key = ks.next_key();
                let p = partition_of(&key, 8);
                (key, p)
            })
            .collect()
    }

    #[test]
    fn same_seed_same_sequence_other_seed_other_sequence() {
        assert_eq!(sequence(1), sequence(1));
        assert_ne!(sequence(1), sequence(2));
        let mut other_salt = KeyStream::new(1, 1, 1000);
        let first: Vec<Vec<u8>> = (0..50).map(|_| other_salt.next_key()).collect();
        let base: Vec<Vec<u8>> = sequence(1).into_iter().take(50).map(|(k, _)| k).collect();
        assert_ne!(first, base);
    }

    #[test]
    fn plan_without_keys_is_round_robin_by_request() {
        for k in 0..10u64 {
            let plan = plan_request(4, None, k, k * 5, 5);
            assert_eq!(plan.len(), 1);
            assert_eq!(plan[0].0, (k % 4) as usize);
            assert_eq!(plan[0].1.len(), 5);
            assert!(plan[0].1.iter().all(|r| r.key.is_none()));
            assert_eq!(plan[0].1[0].g, k * 5);
        }
    }

    #[test]
    fn plan_with_keys_splits_by_hash_in_partition_order() {
        let mut ks = KeyStream::new(1, 0, 1000);
        let plan = plan_request(8, Some(&mut ks), 0, 100, 200);
        let total: usize = plan.iter().map(|(_, v)| v.len()).sum();
        assert_eq!(total, 200);
        assert!(plan.windows(2).all(|w| w[0].0 < w[1].0));
        for (p, recs) in &plan {
            assert!(recs.windows(2).all(|w| w[0].g < w[1].g), "produce order kept inside a partition");
            for r in recs {
                assert_eq!(partition_of(r.key.as_ref().unwrap(), 8), *p);
            }
        }
    }
}
