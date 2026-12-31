// Golden test (lane 260 step 1): the request bytes of the base loadgen2 (records 10, size 100, seed 1,
// offset 0) must not change when no new flag is given. The .bin files were written by the base code
// (commit f7c900a0) with `GOLDEN_WRITE=1 cargo test golden_write`; they are never rewritten afterwards.
use super::*;

const BATCH: &[u8] = include_bytes!("../tests/golden/batch.bin");
const PRODUCE_BODY: &[u8] = include_bytes!("../tests/golden/produce_body.bin");
const FETCH_BODY: &[u8] = include_bytes!("../tests/golden/fetch_body.bin");
const PRODUCE_FRAME: &[u8] = include_bytes!("../tests/golden/produce_frame.bin");

fn values() -> Vec<Vec<u8>> {
    (0..10).map(|i| value(i as u64, 100)).collect()
}

fn base_cfg() -> Cfg {
    Cfg {
        workload: Workload::Produce,
        conns: 1,
        warmup: 0,
        requests: 1,
        pipeline: 1,
        records: 10,
        size: 100,
        prepop: 0,
        fetch_max_bytes: 1 << 20,
        sample_every: 10,
        seed: 1,
        partitions: 1,
        keys: 0,
    }
}

#[test]
fn golden_write() {
    if env::var("GOLDEN_WRITE").is_err() {
        return;
    }
    let batch = make_batch(&values());
    let body = produce_body(&batch);
    let mut frame = Vec::new();
    append_frame(&mut frame, 0, 3, 0, &body);
    fs::write("tests/golden/batch.bin", &batch).unwrap();
    fs::write("tests/golden/produce_body.bin", &body).unwrap();
    fs::write("tests/golden/fetch_body.bin", fetch_body(0, 1 << 20)).unwrap();
    fs::write("tests/golden/produce_frame.bin", &frame).unwrap();
}

#[test]
fn golden_make_batch() {
    assert_eq!(make_batch(&values()), BATCH);
}

#[test]
fn golden_produce_body() {
    assert_eq!(produce_body(BATCH), PRODUCE_BODY);
}

#[test]
fn golden_fetch_body() {
    assert_eq!(fetch_body(0, 1 << 20), FETCH_BODY);
}

#[test]
fn golden_produce_frame_and_template() {
    let mut frame = Vec::new();
    append_frame(&mut frame, 0, 3, 0, PRODUCE_BODY);
    assert_eq!(frame, PRODUCE_FRAME);
    // The per-connection template of connection 0 (what the timed path sends) is the same frame.
    let conn = Conn::new(0, 0, &base_cfg(), None);
    assert_eq!(conn.template, PRODUCE_FRAME);
}
