// --verify N with --partitions or --keys (lane 260, A3): one connection produces N requests, each planned
// by keys::plan_request, fetches every partition back and checks, per partition, that the offsets run
// 0, 1, 2, ... with no gap, that the records (key and value) come back in produce order, and that the
// count equals the expected count. The N = 1 partition line has the base fields only; with more than one
// partition the new fields are appended (see README). A broker that answers partitions other than 0 is
// unverified until lanes 258 and 259.
use crate::keys::{plan_request, KeyStream, Rec};
use crate::wire_parts::{fetch_body_part, parse_produce_parts, produce_body_parts};
use crate::{build_batch, fnv, parse_fetch_for, value, walk_batches, BConn, FNV_BASIS, R};
use std::collections::HashMap;

// The flags of a --verify run with --partitions / --keys.
#[derive(Clone, Copy)]
pub struct Params {
    pub requests: usize,
    pub records: usize,
    pub size: usize,
    pub partitions: usize,
    pub keys: usize,
    pub seed: u64,
}

// A record as the check sees it: key and value.
pub type Item = (Option<Vec<u8>>, Vec<u8>);
// A fetched record: offset, key, value.
pub type Got = (i64, Option<Vec<u8>>, Vec<u8>);

#[derive(Debug, PartialEq)]
pub struct PartResult {
    pub partition: usize,
    pub expected: usize,
    pub fetched: usize,
    // Records whose offset is not their position (offsets must run 0, 1, 2, ... with no gap).
    pub offset_errors: u64,
    // Records that are unknown or come back before a record that was produced earlier.
    pub order_violations: u64,
}

impl PartResult {
    pub fn count_mismatch(&self) -> bool {
        self.expected != self.fetched
    }

    pub fn order_fault(&self) -> bool {
        self.offset_errors > 0 || self.order_violations > 0
    }
}

// Checks one partition: `expected` in produce order against what the broker returned.
pub fn check_partition(partition: usize, expected: &[Item], got: &[Got]) -> PartResult {
    let mut at: HashMap<&Item, Vec<usize>> = HashMap::new();
    for (i, it) in expected.iter().enumerate() {
        at.entry(it).or_default().push(i);
    }
    let (mut offset_errors, mut order_violations) = (0u64, 0u64);
    let mut next = 0usize; // first expected position a later record may still take
    for (i, (off, key, val)) in got.iter().enumerate() {
        if *off != i as i64 {
            offset_errors += 1;
        }
        let item: Item = (key.clone(), val.clone());
        let slot = at.get(&item).and_then(|v| {
            let j = v.partition_point(|&q| q < next);
            v.get(j).copied()
        });
        match slot {
            Some(q) => next = q + 1,
            None => order_violations += 1,
        }
    }
    PartResult { partition, expected: expected.len(), fetched: got.len(), offset_errors, order_violations }
}

pub struct Report {
    pub parts: Vec<PartResult>,
}

impl Report {
    pub fn order_fault_partitions(&self) -> Vec<usize> {
        self.parts.iter().filter(|r| r.order_fault()).map(|r| r.partition).collect()
    }

    pub fn count_mismatch_partitions(&self) -> Vec<usize> {
        self.parts.iter().filter(|r| r.count_mismatch()).map(|r| r.partition).collect()
    }

    // 0 only when no produce error, no fetch error, and every partition is clean.
    pub fn exit_status(&self, produce_errors: u64, fetch_error: &str) -> i32 {
        let clean = produce_errors == 0
            && fetch_error.is_empty()
            && self.order_fault_partitions().is_empty()
            && self.count_mismatch_partitions().is_empty();
        if clean { 0 } else { 1 }
    }

    fn mismatches(&self) -> u64 {
        self.parts.iter().map(|r| r.offset_errors + r.order_violations).sum()
    }
}

// Reads partition `partition` back through `fetch(offset)`, which returns a Fetch v4 reply body (without the
// correlation id) for that offset; a reply that names another partition is an error. The loop ends as the base verify loop does: empty data, no new
// record, or the high watermark reached.
pub fn read_partition(partition: usize, fetch: &mut dyn FnMut(i64) -> R<Vec<u8>>) -> Result<Vec<Got>, (Vec<Got>, String)> {
    let mut got: Vec<Got> = Vec::new();
    let mut off = 0i64;
    loop {
        let resp = fetch(off).map_err(|e| (std::mem::take(&mut got), e))?;
        let (err, hw, data) = parse_fetch_for(&resp, partition as i32).map_err(|e| (std::mem::take(&mut got), e))?;
        if err != 0 {
            return Err((got, format!("fetch error code {err} at offset {off}")));
        }
        if data.is_empty() {
            break;
        }
        let before = got.len();
        if let Err(e) = walk_batches(data, |o, k, v| got.push((o, k.map(|k| k.to_vec()), v.to_vec()))) {
            return Err((got, e));
        }
        if got.len() == before {
            break;
        }
        off = got.last().unwrap().0 + 1;
        if off >= hw {
            break;
        }
    }
    Ok(got)
}

// What each partition should hold after `requests` requests, in produce order.
pub fn expected_by_partition(partitions: usize, keys: usize, seed: u64, requests: usize, records: usize) -> Vec<Vec<Rec>> {
    let mut ks = if keys > 0 { Some(KeyStream::new(seed, 0, keys)) } else { None };
    let mut per: Vec<Vec<Rec>> = vec![Vec::new(); partitions];
    for k in 0..requests {
        for (p, recs) in plan_request(partitions, ks.as_mut(), k as u64, (k * records) as u64, records) {
            per[p].extend(recs);
        }
    }
    per
}

fn items(recs: &[Rec], size: usize) -> Vec<Item> {
    recs.iter().map(|r| (r.key.clone(), value(r.g, size))).collect()
}

// Fetches every partition with `fetch(partition, offset)` and checks it against the expectation.
pub fn evaluate(
    expected: &[Vec<Rec>],
    size: usize,
    fetch: &mut dyn FnMut(usize, i64) -> R<Vec<u8>>,
) -> (Report, Vec<Vec<Got>>, String) {
    let mut parts = Vec::new();
    let mut all = Vec::new();
    let mut fetch_error = String::new();
    for (p, recs) in expected.iter().enumerate() {
        let got = match read_partition(p, &mut |off| fetch(p, off)) {
            Ok(g) => g,
            Err((g, e)) => {
                if fetch_error.is_empty() {
                    fetch_error = format!("partition {p}: {e}");
                }
                g
            }
        };
        parts.push(check_partition(p, &items(recs, size), &got));
        all.push(got);
    }
    (Report { parts }, all, fetch_error)
}

fn num_list(v: &[usize]) -> String {
    v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")
}

// The JSON line: the base fields, and with more than one partition the appended partition fields.
fn json_line(
    prm: &Params,
    produce_errors: u64,
    fetch_error: &str,
    report: &Report,
    got: &[Vec<Got>],
    expected: &[Vec<Rec>],
) -> String {
    let Params { requests, records, size, keys, .. } = *prm;
    let (mut h_exp, mut h_got) = (FNV_BASIS, FNV_BASIS);
    for recs in expected {
        for r in recs {
            fnv(&mut h_exp, &value(r.g, size));
        }
    }
    let mut fetched = 0usize;
    for part in got {
        for (_, _, v) in part {
            fnv(&mut h_got, v);
        }
        fetched += part.len();
    }
    let expected_n = requests * records;
    let mut line = format!(
        "{{\"mode\":\"verify\",\"tool\":\"loadgen2\",\"requests\":{requests},\"records\":{records},\"size\":{size},\"produce_errors\":{produce_errors},\"fetch_error\":\"{}\",\"records_expected\":{expected_n},\"records_fetched\":{fetched},\"mismatches\":{},\"checksum_fetched\":\"{h_got:016x}\",\"checksum_expected\":\"{h_exp:016x}\"",
        fetch_error.replace('"', "'"),
        report.mismatches()
    );
    if report.parts.len() > 1 {
        let per: Vec<String> = report
            .parts
            .iter()
            .map(|r| {
                format!(
                    "{{\"p\":{},\"expected\":{},\"fetched\":{},\"offset_errors\":{},\"order_violations\":{}}}",
                    r.partition, r.expected, r.fetched, r.offset_errors, r.order_violations
                )
            })
            .collect();
        line.push_str(&format!(
            ",\"partitions\":{},\"keys\":{keys},\"order_fault_partitions\":[{}],\"count_mismatch_partitions\":[{}],\"per_partition\":[{}]",
            report.parts.len(),
            num_list(&report.order_fault_partitions()),
            num_list(&report.count_mismatch_partitions()),
            per.join(",")
        ));
    }
    line.push('}');
    line
}

// The --verify path for --partitions / --keys. Returns the exit status.
pub fn run(port: u16, prm: &Params) -> i32 {
    let Params { requests, records, size, partitions, keys, seed } = *prm;
    let mut c = match BConn::open(port) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("verify: {e}");
            return 1;
        }
    };
    let mut ks = if keys > 0 { Some(KeyStream::new(seed, 0, keys)) } else { None };
    let mut next_base = vec![0i64; partitions]; // expected base offset of the next batch, per partition
    let mut produce_errors = 0u64;
    'produce: for k in 0..requests {
        let plan = plan_request(partitions, ks.as_mut(), k as u64, (k * records) as u64, records);
        let parts: Vec<(i32, Vec<u8>)> = plan
            .iter()
            .map(|(p, recs)| {
                let vals: Vec<Vec<u8>> = recs.iter().map(|r| value(r.g, size)).collect();
                let it = recs.iter().zip(vals.iter()).map(|(r, v)| (r.key.as_deref(), v.as_slice()));
                (*p as i32, build_batch(it))
            })
            .collect();
        let reply = match c.call(0, 3, &produce_body_parts(&parts)).and_then(|b| parse_produce_parts(&b)) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("verify: produce request {k}: {e}");
                produce_errors += 1;
                break 'produce;
            }
        };
        let want: Vec<(i32, i64)> = plan.iter().map(|(p, _)| (*p as i32, next_base[*p])).collect();
        let got: Vec<(i32, i64)> = reply.iter().map(|&(p, err, base)| (p, if err == 0 { base } else { -1 })).collect();
        if got != want {
            eprintln!("verify: produce request {k} gave {reply:?}, wanted bases {want:?}");
            produce_errors += 1;
            break 'produce;
        }
        for (p, recs) in &plan {
            next_base[*p] += recs.len() as i64;
        }
    }
    let expected = expected_by_partition(partitions, keys, seed, requests, records);
    let (report, got, fetch_error) = if produce_errors == 0 {
        evaluate(&expected, size, &mut |p, off| c.call(1, 4, &fetch_body_part(p as i32, off, 1 << 20)))
    } else {
        (Report { parts: Vec::new() }, vec![Vec::new(); partitions], String::new())
    };
    println!("{}", json_line(prm, produce_errors, &fetch_error, &report, &got, &expected));
    report.exit_status(produce_errors, &fetch_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{put_str, TOPIC};

    const PARTS: usize = 8;
    const SIZE: usize = 40;

    // A synthetic broker: serves Fetch v4 replies for partition logs held in memory.
    fn fake_fetch(logs: &[Vec<Item>], p: usize, off: i64) -> R<Vec<u8>> {
        let log = &logs[p];
        let from = (off as usize).min(log.len());
        let end = (from + 50).min(log.len());
        let mut recs = Vec::new();
        if end > from {
            let it = log[from..end].iter().map(|(k, v)| (k.as_deref(), v.as_slice()));
            recs = build_batch(it);
            recs[0..8].copy_from_slice(&(from as i64).to_be_bytes()); // baseOffset
        }
        let mut b = Vec::new();
        b.extend_from_slice(&0i32.to_be_bytes()); // throttle
        b.extend_from_slice(&1i32.to_be_bytes());
        put_str(&mut b, TOPIC);
        b.extend_from_slice(&1i32.to_be_bytes());
        b.extend_from_slice(&(p as i32).to_be_bytes());
        b.extend_from_slice(&0i16.to_be_bytes()); // error
        b.extend_from_slice(&(log.len() as i64).to_be_bytes()); // high watermark
        b.extend_from_slice(&(log.len() as i64).to_be_bytes()); // last stable offset
        b.extend_from_slice(&0i32.to_be_bytes()); // aborted transactions
        b.extend_from_slice(&(recs.len() as i32).to_be_bytes());
        b.extend_from_slice(&recs);
        Ok(b)
    }

    fn fixture() -> (Vec<Vec<Rec>>, Vec<Vec<Item>>) {
        let expected = expected_by_partition(PARTS, 1000, 1, 20, 50);
        assert!(expected.iter().all(|v| v.len() > 10), "fixture needs enough records in every partition");
        let logs = expected.iter().map(|v| items(v, SIZE)).collect();
        (expected, logs)
    }

    // Check C4, clean half: the same fixture without faults reports none and exit 0.
    #[test]
    fn clean_fixture_reports_nothing() {
        let (expected, logs) = fixture();
        let (report, got, fetch_error) = evaluate(&expected, SIZE, &mut |p, off| fake_fetch(&logs, p, off));
        assert_eq!(fetch_error, "");
        assert_eq!(report.order_fault_partitions(), Vec::<usize>::new());
        assert_eq!(report.count_mismatch_partitions(), Vec::<usize>::new());
        assert_eq!(report.exit_status(0, &fetch_error), 0);
        assert_eq!(got.iter().map(|g| g.len()).sum::<usize>(), 20 * 50);
    }

    // Check C4: a swapped pair in partition 2 and a missing record in partition 5.
    #[test]
    fn swapped_pair_and_missing_record_are_reported_exactly() {
        let (expected, mut logs) = fixture();
        logs[2].swap(3, 4);
        logs[5].remove(7);
        let (report, _got, fetch_error) = evaluate(&expected, SIZE, &mut |p, off| fake_fetch(&logs, p, off));
        assert_eq!(fetch_error, "");
        assert_eq!(report.order_fault_partitions(), vec![2]);
        assert_eq!(report.count_mismatch_partitions(), vec![5]);
        assert_eq!(report.parts[2].order_violations, 1);
        assert_eq!(report.parts[2].offset_errors, 0);
        assert!(!report.parts[2].count_mismatch());
        assert!(report.parts[5].count_mismatch());
        assert!(!report.parts[5].order_fault());
        assert_eq!((report.parts[5].expected, report.parts[5].fetched), (expected[5].len(), expected[5].len() - 1));
        assert_ne!(report.exit_status(0, &fetch_error), 0);
        let line = json_line(&Params { requests: 20, records: 50, size: SIZE, partitions: PARTS, keys: 1000, seed: 1 }, 0, &fetch_error, &report, &vec![Vec::new(); PARTS], &expected);
        assert!(line.contains("\"order_fault_partitions\":[2],\"count_mismatch_partitions\":[5]"), "{line}");
    }

    #[test]
    fn offset_gap_is_an_offset_error() {
        let recs = vec![(None, b"a".to_vec()), (None, b"b".to_vec())];
        let got: Vec<Got> = vec![(0, None, b"a".to_vec()), (2, None, b"b".to_vec())];
        let r = check_partition(0, &recs, &got);
        assert_eq!((r.offset_errors, r.order_violations, r.count_mismatch()), (1, 0, false));
        assert!(r.order_fault());
    }

    #[test]
    fn a_fetch_error_code_fails_the_run() {
        let (expected, logs) = fixture();
        let (report, _got, fetch_error) = evaluate(&expected, SIZE, &mut |p, off| {
            let mut b = fake_fetch(&logs, p, off)?;
            // error code of the partition: after throttle(4) topics(4) name(2+6) parts(4) index(4)
            b[4 + 4 + 2 + TOPIC.len() + 4 + 4 + 1] = 3;
            Ok(b)
        });
        assert!(fetch_error.contains("fetch error code"), "{fetch_error}");
        assert_ne!(report.exit_status(0, &fetch_error), 0);
    }

    // B-959: a reply that names another partition than the one asked fails the run.
    #[test]
    fn a_reply_for_another_partition_fails_the_run() {
        let (expected, logs) = fixture();
        let (report, _got, fetch_error) = evaluate(&expected, SIZE, &mut |p, off| fake_fetch(&logs, (p + 1) % PARTS, off));
        assert!(fetch_error.contains("fetch reply names partition 1, asked for 0"), "{fetch_error}");
        assert_ne!(report.exit_status(0, &fetch_error), 0);
    }

    #[test]
    fn n1_line_has_base_fields_only() {
        let expected = expected_by_partition(1, 5, 1, 3, 4);
        let logs: Vec<Vec<Item>> = expected.iter().map(|v| items(v, SIZE)).collect();
        let (report, got, e) = evaluate(&expected, SIZE, &mut |p, off| fake_fetch(&logs, p, off));
        let line = json_line(&Params { requests: 3, records: 4, size: SIZE, partitions: 1, keys: 5, seed: 1 }, 0, &e, &report, &got, &expected);
        assert!(!line.contains("partitions"), "{line}");
        assert!(line.contains("\"mismatches\":0"), "{line}");
        assert_eq!(report.exit_status(0, &e), 0);
    }
}
