// Request bodies and one reply parser for several partitions of TOPIC (lane 260). The one-partition
// builders in main.rs (produce_body, fetch_body) stay as they are; these are used only with --partitions
// or --keys. Whether a broker answers partitions other than 0 is unverified until lanes 258 and 259.
use crate::keys::{plan_request, KeyStream};
use crate::{append_frame, build_batch, put_str, value, Rd, R, TOPIC};

// Requests in the ring of a keyed connection; the keys repeat every RING requests (a load shape, not a
// key-distribution test; --verify plans every request from the full stream).
const RING: usize = 16;

// Where the partition index of a one-partition Produce frame sits: the 21 header bytes (size, api, version,
// correlation id, client id), the body prefix (transactional id, acks, timeout, topic count), the topic
// name, then the partition count; the index follows.
const PARTITION_OFFSET: usize = 21 + (2 + 2 + 4 + 4) + (2 + TOPIC.len()) + 4;

// Partition of send number k (counted from 0) of connection `cid` without keys: k + cid mod n, so
// connections start on different partitions.
pub fn partition_for(cid: usize, k: usize, n: usize) -> i32 {
    ((cid + k) % n) as i32
}

// Overwrites the partition index of a one-partition Produce frame made by `ring_frames`, as the
// correlation id is overwritten per send.
pub fn patch_partition(frame: &mut [u8], partition: i32) {
    frame[PARTITION_OFFSET..PARTITION_OFFSET + 4].copy_from_slice(&partition.to_be_bytes());
}

// The Produce frames connection `cid` sends in turn with --partitions / --keys (correlation id 0, patched
// per request). Without keys: ONE frame for partition 0; the frames of the n partitions differ only in the
// partition index, so the connection patches it per send (`partition_for`), which keeps the memory of a
// connection at one frame whatever n is. With keys: RING requests drawn from the seeded key stream of the
// connection, each split into one batch per partition it has records for.
pub fn ring_frames(cid: usize, n: usize, keys: usize, seed: u64, records: usize, size: usize) -> Vec<Vec<u8>> {
    let mut ks = if keys > 0 { Some(KeyStream::new(seed, cid as u64, keys)) } else { None };
    let len = if keys > 0 { RING } else { 1 };
    (0..len)
        .map(|_| {
            let plan = plan_request(n, ks.as_mut(), 0, (cid * records) as u64, records);
            let parts: Vec<(i32, Vec<u8>)> = plan
                .iter()
                .map(|(p, recs)| {
                    let vals: Vec<Vec<u8>> = recs.iter().map(|r| value(r.g, size)).collect();
                    let it = recs.iter().zip(vals.iter()).map(|(r, v)| (r.key.as_deref(), v.as_slice()));
                    (*p as i32, build_batch(it))
                })
                .collect();
            let mut frame = Vec::new();
            append_frame(&mut frame, 0, 3, 0, &produce_body_parts(&parts));
            frame
        })
        .collect()
}

// Produce v3 body with one batch per listed partition (acks = all), in the given order.
pub fn produce_body_parts(parts: &[(i32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::with_capacity(parts.iter().map(|(_, b)| b.len() + 8).sum::<usize>() + 64);
    body.extend_from_slice(&(-1i16).to_be_bytes()); // transactional id: null
    body.extend_from_slice(&(-1i16).to_be_bytes()); // acks = all
    body.extend_from_slice(&5000i32.to_be_bytes()); // timeout
    body.extend_from_slice(&1i32.to_be_bytes());
    put_str(&mut body, TOPIC);
    body.extend_from_slice(&(parts.len() as i32).to_be_bytes());
    for (p, batch) in parts {
        body.extend_from_slice(&p.to_be_bytes());
        body.extend_from_slice(&(batch.len() as i32).to_be_bytes());
        body.extend_from_slice(batch);
    }
    body
}

// Fetch v4 body for one partition of TOPIC.
pub fn fetch_body_part(partition: i32, offset: i64, max_bytes: i32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(-1i32).to_be_bytes()); // replica id
    body.extend_from_slice(&0i32.to_be_bytes()); // max wait
    body.extend_from_slice(&1i32.to_be_bytes()); // min bytes
    body.extend_from_slice(&max_bytes.to_be_bytes());
    body.push(0u8); // isolation level
    body.extend_from_slice(&1i32.to_be_bytes());
    put_str(&mut body, TOPIC);
    body.extend_from_slice(&1i32.to_be_bytes());
    body.extend_from_slice(&partition.to_be_bytes());
    body.extend_from_slice(&offset.to_be_bytes());
    body.extend_from_slice(&max_bytes.to_be_bytes());
    body
}

// Produce v3 reply (without the correlation id): (partition index, error code, base offset) of every
// partition in the reply, in reply order.
pub fn parse_produce_parts(body: &[u8]) -> R<Vec<(i32, i16, i64)>> {
    let mut r = Rd { b: body, p: 0 };
    let mut out = Vec::new();
    let nt = r.i32()?;
    for _ in 0..nt.max(0) {
        r.skip_str()?;
        let np = r.i32()?;
        for _ in 0..np.max(0) {
            let idx = r.i32()?;
            let err = r.i16()?;
            let base = r.i64()?;
            r.i64()?; // log append time
            out.push((idx, err, base));
        }
    }
    r.i32()?; // throttle time
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fetch_body, produce_body};

    #[test]
    fn one_partition_zero_matches_the_base_builders() {
        let batch = vec![7u8; 30];
        assert_eq!(produce_body_parts(&[(0, batch.clone())]), produce_body(&batch));
        assert_eq!(fetch_body_part(0, 12, 1 << 20), fetch_body(12, 1 << 20));
    }

    #[test]
    fn produce_body_lists_each_partition_in_order() {
        let body = produce_body_parts(&[(1, vec![1; 3]), (5, vec![2; 4])]);
        let mut r = Rd { b: &body, p: 0 };
        r.i16().unwrap();
        r.i16().unwrap();
        r.i32().unwrap();
        assert_eq!(r.i32().unwrap(), 1);
        r.skip_str().unwrap();
        assert_eq!(r.i32().unwrap(), 2);
        assert_eq!((r.i32().unwrap(), r.nbytes().unwrap()), (1, &[1u8; 3][..]));
        assert_eq!((r.i32().unwrap(), r.nbytes().unwrap()), (5, &[2u8; 4][..]));
    }

    #[test]
    fn ring_without_keys_visits_every_partition_once() {
        let ring = ring_frames(0, 4, 0, 1, 5, 20);
        assert_eq!(ring.len(), 1);
        let mut seen = Vec::new();
        for k in 0..4 {
            let mut f = ring[0].clone();
            patch_partition(&mut f, partition_for(0, k, 4));
            // frame: size(4) api(2) ver(2) corr(4) cid(2+7) then the body; partition index follows the topic.
            let body = &f[4 + 2 + 2 + 4 + 2 + 7..];
            let mut r = Rd { b: body, p: 0 };
            r.i16().unwrap();
            r.i16().unwrap();
            r.i32().unwrap();
            r.i32().unwrap();
            r.skip_str().unwrap();
            assert_eq!(r.i32().unwrap(), 1);
            seen.push(r.i32().unwrap());
        }
        assert_eq!(seen, vec![0, 1, 2, 3]);
        // A different connection starts on a different partition.
        assert_eq!(partition_for(1, 0, 4), 1);
        assert_eq!(partition_for(5, 0, 4), 1);
    }

    // The ring as lane 260 built it (one frame per partition without keys): the oracle for the one-frame form.
    fn old_ring_frames(cid: usize, n: usize, records: usize, size: usize) -> Vec<Vec<u8>> {
        (0..n)
            .map(|i| {
                let plan = plan_request(n, None, (cid + i) as u64, (cid * records) as u64, records);
                let parts: Vec<(i32, Vec<u8>)> = plan
                    .iter()
                    .map(|(p, recs)| {
                        let vals: Vec<Vec<u8>> = recs.iter().map(|r| value(r.g, size)).collect();
                        let it = recs.iter().zip(vals.iter()).map(|(r, v)| (r.key.as_deref(), v.as_slice()));
                        (*p as i32, build_batch(it))
                    })
                    .collect();
                let mut frame = Vec::new();
                append_frame(&mut frame, 0, 3, 0, &produce_body_parts(&parts));
                frame
            })
            .collect()
    }

    // The frame send number k of connection cid puts on the wire: the one frame with its partition patched.
    fn frame_for(base: &[u8], cid: usize, k: usize, n: usize) -> Vec<u8> {
        let mut f = base.to_vec();
        patch_partition(&mut f, partition_for(cid, k, n));
        f
    }

    #[test]
    fn one_frame_with_patched_partition_equals_the_old_ring() {
        for cid in [0usize, 1, 5] {
            for n in [1usize, 2, 3, 8, 64] {
                let old = old_ring_frames(cid, n, 5, 20);
                let new = ring_frames(cid, n, 0, 1, 5, 20);
                assert_eq!(new.len(), 1, "n={n}");
                for k in 0..200 {
                    let got = frame_for(&new[0], cid, k, n);
                    if got != old[k % n] {
                        let at = got.iter().zip(&old[k % n]).position(|(a, b)| a != b);
                        panic!("cid={cid} n={n} k={k}: first differing byte {at:?}");
                    }
                }
            }
        }
        let n = 65535;
        let old = old_ring_frames(0, n, 5, 20);
        let new = ring_frames(0, n, 0, 1, 5, 20);
        assert_eq!(new.len(), 1);
        for k in [0usize, 1, n - 1, n, 70000] {
            assert!(frame_for(&new[0], 0, k, n) == old[k % n], "n={n} k={k}");
        }
    }

    #[test]
    fn partition_index_is_patched_at_the_documented_place() {
        let mut f = ring_frames(0, 4, 0, 1, 5, 20).remove(0);
        patch_partition(&mut f, 0x0102_0304);
        assert_eq!(&f[PARTITION_OFFSET..PARTITION_OFFSET + 4], &[1, 2, 3, 4]);
    }

    #[test]
    fn many_partitions_without_keys_hold_one_frame() {
        let one = ring_frames(0, 1, 0, 1, 100, 100)[0].len();
        let held: usize = ring_frames(0, 65535, 0, 1, 100, 100).iter().map(|f| f.len()).sum();
        assert!(held <= 2 * one, "held {held} bytes, one frame is {one}");
    }

    #[test]
    fn ring_with_keys_has_fixed_length_and_is_reproducible() {
        let a = ring_frames(0, 8, 1000, 1, 100, 20);
        assert_eq!(a.len(), RING);
        assert_eq!(a, ring_frames(0, 8, 1000, 1, 100, 20));
        assert_ne!(a, ring_frames(0, 8, 1000, 2, 100, 20));
    }

    #[test]
    fn parses_a_two_partition_reply() {
        let mut b = Vec::new();
        b.extend_from_slice(&1i32.to_be_bytes());
        put_str(&mut b, TOPIC);
        b.extend_from_slice(&2i32.to_be_bytes());
        for (idx, err, base) in [(1i32, 0i16, 40i64), (3, 3, -1)] {
            b.extend_from_slice(&idx.to_be_bytes());
            b.extend_from_slice(&err.to_be_bytes());
            b.extend_from_slice(&base.to_be_bytes());
            b.extend_from_slice(&(-1i64).to_be_bytes());
        }
        b.extend_from_slice(&0i32.to_be_bytes());
        assert_eq!(parse_produce_parts(&b).unwrap(), vec![(1, 0, 40), (3, 3, -1)]);
    }
}
