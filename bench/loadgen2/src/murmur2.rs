// murmur2 as in Kafka's Utils.murmur2 (seed 0x9747b28c, m 0x5bd1e995, r 24, little-endian 4-byte blocks,
// tail mixing of 3, 2, 1 bytes, final avalanche), and toPositive. Lane 260; DECISIONS 116.250. That this
// is the Java default partitioner's hash is background from recall, unverified; the vectors in the tests
// were fixed by two independent ports (Python and Java) in the lane's goal file.

const SEED: u32 = 0x9747_b28c;
const M: u32 = 0x5bd1_e995;
const R: u32 = 24;

// Signed 32-bit result, like the Java int.
pub fn murmur2(data: &[u8]) -> i32 {
    let len = data.len();
    let mut h: u32 = SEED ^ (len as u32);
    for block in data.chunks_exact(4) {
        let mut k = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M);
        h ^= k;
    }
    let tail = &data[len & !3..];
    if tail.len() == 3 {
        h ^= (tail[2] as u32) << 16;
    }
    if tail.len() >= 2 {
        h ^= (tail[1] as u32) << 8;
    }
    if !tail.is_empty() {
        h ^= tail[0] as u32;
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;
    h as i32
}

// Kafka's Utils.toPositive: clears the sign bit.
pub fn to_positive(h: i32) -> u32 {
    (h & 0x7fff_ffff) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    // (key, signed murmur2); the values are the thresholds of check C2 of lane 260.
    const VECTORS: [(&str, i32); 6] = [
        ("21", -973932308),
        ("foobar", -790332482),
        ("a-little-bit-long-string", -985981536),
        ("a-little-bit-longer-string", -1486304829),
        ("lkjh234lh9fiuh90y23oiuhsafujhadof229phr9h19h89h8", -58897971),
        ("abc", 479470107),
    ];

    #[test]
    fn vectors_v1_to_v6() {
        for (key, want) in VECTORS {
            assert_eq!(murmur2(key.as_bytes()), want, "murmur2({key:?})");
        }
    }

    #[test]
    fn to_positive_of_vectors() {
        for (key, want) in VECTORS {
            let got = to_positive(murmur2(key.as_bytes()));
            assert_eq!(got, (want as u32) & 0x7fff_ffff, "toPositive of {key:?}");
            assert!(got <= i32::MAX as u32);
        }
        assert_eq!(to_positive(-973932308), 1173551340);
        assert_eq!(to_positive(479470107), 479470107);
        assert_eq!(to_positive(i32::MIN), 0);
        assert_eq!(to_positive(-1), i32::MAX as u32);
    }
}
