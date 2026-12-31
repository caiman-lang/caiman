//! SHA-256 (FIPS 180-4), written out so the prototype keeps its empty dependency list (lane 340, DECISIONS 117.340 D4).
//! It hashes the vendored C sources that `caiman.lock` pins (pkg.rs). The check is not a signature: it detects a changed file.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be,
    0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa,
    0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85,
    0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
    0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f,
    0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const H0: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

/// One 64-byte block into the state.
fn compress(h: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (i, c) in block.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
        *x = x.wrapping_add(y);
    }
}

/// The SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = H0;
    let mut blocks = data.chunks_exact(64);
    for b in &mut blocks {
        compress(&mut h, b);
    }
    // The tail, then 0x80, zeros, and the message length in bits as 8 big-endian bytes, in one or two blocks.
    let rest = blocks.remainder();
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    tail[n - 8..n].copy_from_slice(&(data.len() as u64).wrapping_mul(8).to_be_bytes());
    for b in tail[..n].chunks_exact(64) {
        compress(&mut h, b);
    }
    let mut out = [0u8; 32];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The lowercase hexadecimal form of a digest (64 characters).
pub fn hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The digest of `data` as 64 lowercase hex characters, the form `sha256sum` prints.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&sha256(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn nist_empty() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn nist_abc() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn nist_448_bit_message() {
        let m = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(m.len() * 8, 448);
        assert_eq!(sha256_hex(m), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    }

    #[test]
    fn nist_one_million_a() {
        let m = vec![b'a'; 1_000_000];
        assert_eq!(sha256_hex(&m), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn nist_896_bit_message() {
        let m = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        assert_eq!(sha256_hex(m), "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1");
    }

    #[test]
    fn hex_is_64_lowercase_digits() {
        let h = hex(&[0xAB; 32]);
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    }

    /// A deterministic byte stream (xorshift64), so a failure names a file that can be rebuilt.
    fn bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 24) as u8
            })
            .collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("scratch").join("sha256_tests").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// `sha256sum` output lines for `files`, as (hex, name).
    fn oracle(dir: &PathBuf, files: &[String]) -> Option<Vec<(String, String)>> {
        let out = Command::new("sha256sum").args(files).current_dir(dir).output().ok()?;
        assert!(out.status.success(), "sha256sum failed: {}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8(out.stdout).unwrap();
        Some(text.lines().map(|l| {
            let (h, n) = l.split_once("  ").expect("sha256sum line");
            (h.to_string(), n.to_string())
        }).collect())
    }

    /// Differential test against the `sha256sum` command (skipped with a note when it is absent): at least 1000 random files
    /// of lengths 0 to 130 and 191 to 193 (every length around a block and a padding boundary), then one of 16 MiB.
    #[test]
    fn matches_sha256sum_on_random_files() {
        if Command::new("sha256sum").arg("--version").output().is_err() {
            eprintln!("note: sha256sum is not installed; the differential test is skipped");
            return;
        }
        let dir = scratch("random");
        let mut names = Vec::new();
        let mut want = Vec::new();
        let lens: Vec<usize> = (0..=130).chain(191..=193).collect();
        for (li, len) in lens.iter().enumerate() {
            for k in 0..8u64 {
                let data = bytes(li as u64 * 100 + k + 1, *len);
                let name = format!("f{len}_{k}");
                std::fs::write(dir.join(&name), &data).unwrap();
                want.push(sha256_hex(&data));
                names.push(name);
            }
        }
        assert!(names.len() >= 1000, "{} files", names.len());
        let mut diffs = 0;
        for (chunk_n, chunk_w) in names.chunks(200).zip(want.chunks(200)) {
            let got = oracle(&dir, chunk_n).unwrap();
            for ((h, n), (name, mine)) in got.iter().zip(chunk_n.iter().zip(chunk_w)) {
                assert_eq!(n, name);
                if h != mine {
                    eprintln!("DIFF {name}: sha256sum {h}, ours {mine}");
                    diffs += 1;
                }
            }
        }
        assert_eq!(diffs, 0, "{diffs} differences from sha256sum");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matches_sha256sum_on_a_16_mib_file() {
        if Command::new("sha256sum").arg("--version").output().is_err() {
            eprintln!("note: sha256sum is not installed; the differential test is skipped");
            return;
        }
        let dir = scratch("big");
        let data = bytes(7, 16_777_216);
        std::fs::write(dir.join("big"), &data).unwrap();
        let got = oracle(&dir, &["big".to_string()]).unwrap();
        assert_eq!(got[0].0, sha256_hex(&data));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Prints the time to hash a 9 MB buffer (the handoff's number); no threshold.
    #[test]
    fn time_to_hash_9_mb() {
        let data = bytes(9, 9_000_000);
        let t = std::time::Instant::now();
        let h = sha256_hex(&data);
        eprintln!("sha256 of 9000000 bytes: {:?} ({} release build only counts)", t.elapsed(), &h[..8]);
    }
}
