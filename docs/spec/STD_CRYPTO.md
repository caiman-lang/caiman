# std/crypto: SHA-256, HMAC-SHA-256, random bytes, constant-time compare and wipe through the system libcrypto (lane 317)

Status: current
Area: spec
Covers: std/crypto/caiman.toml, std/crypto/crypto.cm, std/crypto/cm_crypto.c, prototype/tests/crypto_ffi.rs, prototype/tests/crypto_ffi/app/main.cm, prototype/tests/crypto_wipe_375.rs, prototype/tests/crypto_wipe_375/app/main.cm, prototype/tests/crypto_wipe_375/peek/peek.cm

`std/crypto/` is a package of its own, `crypto`, not a file of package `std`: a program that imports `std` alone does not link libcrypto, and `std/caiman.toml` has no foreign section. An application imports it with `import std.crypto.crypto;`, names the package in its manifest (`depends = ["crypto"]`) and declares `Foreign[Crypto]` on every function that calls it. Decision record: DECISIONS 117.317 (B-982, BANKING_FRAMEWORK 2.2). The library is OpenSSL's libcrypto as installed on the build host (checked with OpenSSL 3.6.5); no cryptographic primitive is written in Caiman or C in this repository, and the choice of library, and any vendoring or installation of another one, is the owner's decision (B-732).

## 1. The functions

All results that can fail are `Result[CryptoError, Bytes]`. `enum CryptoError { InvalidLength, Unavailable }` has an `Error` impl (code `"crypto"`, not retryable, not personal). `InvalidLength` is a size the library cannot take; `Unavailable` is a failure reported by the library.

| Function | Result | Notes |
|---|---|---|
| `sha256(data: borrow Bytes)` | `Result[CryptoError, Bytes]`, 32 bytes | any length, including none |
| `hmac_sha256(key: borrow Bytes, data: borrow Bytes)` | `Result[CryptoError, Bytes]`, 32 bytes | any key length, including none; a key above 2,147,483,647 bytes is `InvalidLength` |
| `random_bytes(n: Int)` | `Result[CryptoError, Bytes]`, `n` bytes | from the OS-seeded generator of the library; `n` below 0 or above 1,048,576 is `InvalidLength`; `n` of 0 is `Ok` with length 0; `Unavailable` if the library reports failure |
| `ct_equal(a: borrow Bytes, b: borrow Bytes)` | `Bool` | different lengths are false at once, so a length is not secret; equal lengths are compared by the library's `CRYPTO_memcmp` |
| `wipe(buf: var Bytes)` | nothing | overwrites the whole capacity of the buffer (`bytes_cap` bytes, every byte it can hold, not only the filled part) with zero through `OPENSSL_cleanse`; the length and the capacity are kept; a block can be larger than the capacity, and its tail past the capacity (which this buffer never wrote) is not touched and not claimed |
| `secret_new(cap: Int)` | `Result[CryptoError, Bytes]`, empty, capacity `cap` | `cap` below 1 or above 1,048,576 is `InvalidLength`; plain Caiman, no `Foreign[Crypto]` effect |
| `secret_append(buf: var Bytes, src: borrow Bytes)` | `Bool` | appends all of `src` and answers true, or changes nothing and answers false when the length of `buf` plus the length of `src` is above its capacity; the capacity never changes; plain Caiman, no `Foreign[Crypto]` effect |

The first five carry `Foreign[Crypto]`; `secret_new` and `secret_append` do not, since they call nothing foreign. The raw declarations (`cr_sha256_raw`, `cr_hmac_sha256_raw`, `cr_random_fill_raw`, `cr_ct_equal_raw`, `cr_wipe_raw`) are private and not in `exposes`; `--foreign-audit` lists exactly those five, each `stand-in=no`, each with a `reason:` that states what C reads and writes and that it keeps nothing. Private helpers carry the prefix `cr_` because a private name of an imported file still clashes with a same-named function of the importing program (E1402).

`wipe` is the caller's duty: Caiman frees a block without zeroing it, so a secret held in a `Bytes` is wiped by calling `wipe` before the last use ends. It fills the room between the length and the capacity with zero bytes (every push stays within the capacity, so the buffer does not move), lets `cm_wipe` cleanse the `bytes_cap` bytes, and cuts the length back; its cost is O(capacity) steps in Caiman, paid once per secret. Passing a `Bytes` by value, returning it, binding `var t = s`, or sending it over a channel (`send(ch, s)` / `recv(ch)`) moves the same buffer rather than copying it (its capacity is preserved, `wipe` in the receiver wipes the buffer completely, and reusing the moved-from name is rejected with `E0102`). Because `wipe` takes a `var` parameter, a secret held inside a struct field (`unique type Holder { key: Bytes }`) cannot be wiped in place: `wipe(h.key)` is rejected with `E0113` (not a bare `var` binding or `var` parameter) and `E0110` (a unique field read is a borrow, not a move), so the struct must be destructured out first (`let Holder { key } = h; var k = key; wipe(k);`). A copy made earlier — an explicit `clone` helper (built over `bytes_copy` or `bytes_push_copy`, since `Bytes` has no `.clone()` method, `E1401`), `bytes_copy`, `bytes_push_copy`, or a `Str` made from it (`str_from_bytes`) — leaves a separate, unwiped block. To hold a key, make the buffer with `secret_new` and put every byte in with `secret_append`: the buffer then never grows, so no old block with a copy of the secret is left behind (section 5). The `src` of each `secret_append` is itself a copy of the secret and needs its own `wipe`.

## 2. The shim

`std/crypto/cm_crypto.c` has five functions with only stable parameter types and an `int64_t` or `int32_t` result: a count of at least 0, `-1` for a size the library cannot take (an output buffer under 32 bytes, a key or a count above `INT_MAX`) and `-2` for a library failure. It allocates nothing, has no global state and keeps no pointer. Besides `EVP_sha256`, which names the digest, it calls only `EVP_Digest`, `HMAC`, `RAND_bytes`, `CRYPTO_memcmp` and `OPENSSL_cleanse`. A size that does not fit the library's `int` argument is refused and never truncated. An empty `Bytes` can arrive as a null pointer; the library refuses a null key, so the shim passes the address of one local byte with the length 0. The shim symbols have no prototype in the library header, so the compiler cannot check the generated prototypes against them (FFI_DESIGN section 18, D3): the tests are the check.

## 3. Example

The application below is run by the test `c4_application_imports_std_crypto_and_prints_the_vectors` under `--run-c`, plain and under ASan and UBSan, and its output is `main.expected` (the SHA-256 of "abc", the RFC 4231 case 2 MAC, `16`, `true`, `false`, and twelve hexadecimal zeros after `wipe`). Hexadecimal integer literals (`0x...`, B-1093) are used for nibble constants while `hex` formats runtime `Bytes` digests into 64-character lowercase hex strings for display.

`prototype/tests/crypto_ffi/app/main.cm`

```
import std.crypto.crypto;

fn hexd(d: Int): Str {
    if d < 0x0a { int_str(d) } else if d == 0x0a { "a" } else if d == 0x0b { "b" } else if d == 0x0c { "c" } else if d == 0x0d { "d" } else if d == 0x0e { "e" } else { "f" }
}

fn hex(b: borrow Bytes): Str {
    var s = "";
    var i = 0;
    while i < bytes_len(b) {
        let v = widen(bytes_get(b, i));
        s = s + hexd(v / 0x10) + hexd(v % 0x10);
        i = i + 1;
    }
    s
}

fn show(r: Result[CryptoError, Bytes]): Str {
    match r {
        Ok(b) => hex(b),
        Err(e) => "error",
    }
}

pub fn main() with Foreign[Crypto] {
    print(show(sha256(bytes_from_str("abc"))));
    print(show(hmac_sha256(bytes_from_str("Jefe"), bytes_from_str("what do ya want for nothing?"))));
    match random_bytes(16) {
        Ok(r) => print(bytes_len(r)),
        Err(e) => print(-1),
    }
    print(ct_equal(bytes_from_str("secret"), bytes_from_str("secret")));
    print(ct_equal(bytes_from_str("secret"), bytes_from_str("Secret")));
    var key = bytes_from_str("secret");
    wipe(key);
    print(show(Ok(key)));
}
```

A second user is the audit log reference application (lane 383, B-1111; docs/design/AUDIT_LOG_DESIGN.md section 4): `examples/apps/audit_log/sha/` is a package of its own (`depends = ["std", "crypto"]`) because a manifest that names `crypto` cannot sit in a folder whose files do not import it (E1507 for a program that never loads the package: the both-engine tests of `std/audit.cm` stay in the parent folder without a manifest). Its one file that calls `sha256`, `audit_sha.cm`, computes `SHA-256(prev ++ body)` over exactly the bytes the pure module `std/audit.cm` hands out and gives the digest back; `std/audit.cm` itself never imports this package, so it keeps running in the interpreter. Every function on that path carries `Foreign[Crypto]`, and the program is built with the shim `std/crypto/cm_crypto.c` and `-lcrypto` (`examples/apps/audit_log/build.sh`; `--run-c` does this by itself).

## 4. Tests

The functions have no interpreter stand-in (a stand-in for a hash would be hand-written cryptography), so they are tested on the C engine: `caiman-proto test --engine c std/crypto/crypto.cm`. A default `caiman-proto test` reports a unit that reaches such a function as `c-only`. The `test` blocks of `crypto.cm` compare the exact bytes of four published SHA-256 vectors (the empty message, "abc", the 56-byte two-block message, one million "a") and four RFC 4231 HMAC-SHA-256 vectors (cases 1, 2, 3 and 6), the MAC with an empty key and empty data, the size rules and distinctness of `random_bytes`, a bit-count bound for 4096 random bytes, `ct_equal` at the first, a middle and the last byte, and `wipe`, `secret_new` and `secret_append` (their units are `secret_new(32) is empty with capacity 32`, `secret_new: bad capacities are InvalidLength and the limit is Ok`, and the units named in section 5). `prototype/tests/crypto_ffi.rs` runs them plain and under ASan and UBSan with leak detection, shows that a changed vector fails, pins the status codes of the shim with a C driver built with the sanitizers, and pins two refused misuses of a raw declaration (`tests/crypto_ffi/fail/`: one buffer passed as `borrow` and `var` in one call is E0118; a `var Str` parameter is E1505).

## 5. Where a secret can survive

Each way a secret can stay in memory after a `wipe`, with one of two words: *closed* (a test shows it) or *not closed* (the reason). The tests are in `std/crypto/crypto.cm` (units, run by `caiman-proto test --engine c`) and in `prototype/tests/crypto_wipe_375.rs`, which runs `prototype/tests/crypto_wipe_375/app/main.cm`: it fills buffers with 0xAA, cuts them back, wipes them and reads every byte of the capacity of the live buffer back through `peek`, a test-only foreign function in `prototype/tests/crypto_wipe_375/peek/` that is given the capacity of its own live buffer and never reads a freed block.

| # | Case | Status | Shown by, or why not |
|---|---|---|---|
| 1 | bytes between the length and the capacity (left by `bytes_clear`, `bytes_truncate` or `bytes_with_cap`) | closed | `c1_wipe_zeroes_the_whole_capacity_plain_sanitized_and_optimized` reads back all capacity bytes as zero for capacities 0, 1, 7, 8, 9, 16, 32, 64 and 4096, after a clear, a truncate and with the length equal to the capacity, plain, under ASan and UBSan with leak detection, with `-O2` and with `-O3`; the units `wipe of a cleared or cut buffer keeps its length and capacity` and `wipe of a secret buffer keeps its length and capacity` show that the length and the capacity are kept |
| 2 | the old block that growth leaves behind (pushing past capacity on a plain buffer moves the data to a new block or extends it in place via `realloc` for `>= 1 MiB`, DECISIONS 118.23, while old freed pages remain unwiped either way) | closed for a buffer made by `secret_new` and filled only through `secret_append`; not closed otherwise | closed: `secret_new` buffers remain `<= 1 MiB` (1,048,576 bytes) and never grow — `secret_append` refuses pushes past capacity, so the capacity and the bytes stay in the same block (units `secret_append fills to the capacity and then refuses without a change` and `secret_append: a source larger than the room changes nothing, even when some room is left`). Not closed: a plain buffer grown before the secret entered it, and any push past the capacity done with a builtin (`bytes_push_be`, `bytes_push_copy`) instead of `secret_append` (the unit `contrast: a push past the capacity of a plain buffer moves it to a larger block` shows growth leaves old freed pages unwiped — whether copied or `realloc`-resized, the exposure is unchanged and no later `wipe` can reach them). |
| 3 | the block when it is freed (the owner's end of the buffer) | closed when `wipe` was the last write before the drop; not closed on a path that skips it, or that writes the buffer again after it | closed: after `wipe` the capacity of the buffer is zero (case 1), so it is still zero when the owner's end of the buffer begins, provided `wipe` was the last write to the buffer before the drop. A secret held in a struct field (`unique type Holder { key: Bytes }`) cannot be wiped in place (`wipe(h.key)` fails with `E0113`/`E0110`) and must be destructured out first (`let Holder { key } = h; var k = key; wipe(k);`). Not closed: a path that drops or returns from the scope without calling `wipe` (an early `return`, the `?` operator, an `Err` return value, or a stop of the program) leaves the buffer unwiped unless `wipe` ran beforehand (`b1430_early_return_leaves_buffer_unwiped_probe` in `prototype/tests/crypto_wipe_375.rs`). The pool, libc and the host allocator are not claimed, and no test reads a freed block |
| 4 | a copy (`clone`, `bytes_copy`, `bytes_push_copy`, a `Str` made from it) | not closed | passing a `Bytes` by value, returning it, binding `var t = s`, or sending it over a channel (`send` / `recv`) moves the same buffer rather than copying it (capacity preserved and wiped completely by `wipe`, `E0102` on reuse of the moved name); `wipe` reaches only the one block it is given, while copying operations (`clone` helpers — `Bytes` has no `.clone()` method, `E1401` — `bytes_copy`, `bytes_push_copy`, and a `Str` made with `str_from_bytes`) leave a separate unwiped block that the library does not know exists (`b1429_str_and_move_vs_copy_probe` in `prototype/tests/crypto_wipe_375.rs`) |
| 5 | memory outside the library (swap, core dumps, registers, stack copies, another process) | not closed | core dumps, swap, registers, stack copies, and other processes are outside the library: not covered and not claimed |

The wipe is not deletable by the optimizer on the code that runs: `c3_shim_object_calls_the_cleanse_function_and_nothing_deletable` compiles `cm_crypto.c` with `-O2` and `-O3`, shows that the object imports `OPENSSL_cleanse` and none of `memset`, `bzero` or `explicit_bzero`, and shows the `-O2` body of `cm_wipe` calling it; `c3_emitted_c_calls_the_shim_after_the_zero_fill` shows in the C that `--emit-c` writes that the shim call comes after the zero fill and the cut of the length after the call. The read-back shows that the capacity is zero (it reads nothing past it), not which of the two steps made it so.

Lane 381 (B-1088): an application that wants the keyed table hash of `std/stream.cm` draws its key with `random_bytes(24)`, or derives it from an operator secret with the first 24 bytes of `hmac_sha256`, then passes the bytes to `se_key_from_bytes` and `wipe`s them (`docs/spec/STD_STREAM.md` section 11; `prototype/tests/stream_381/app/main.cm`). `std/stream.cm` itself imports nothing from this package.

## 6. Not provided

- A wipe when a buffer is freed, for every `Bytes` or for a marked secret type: it needs a hook in the release of a block (the runtime) or a marker for secret bytes (a `Classified` payload of `Bytes`, B-984). If a marker exists, a runtime lane can wipe on free for that type only, and case 3 above changes.
- Signatures, encryption, key derivation, key storage and rotation, an HSM or PKCS#11 path, and TLS: they need handles or the owner's library choice, or are a different piece of work.
- A streaming hash or MAC: it needs an opaque handle (FFI stage F2), and one-shot calls are enough for the first uses.
- SHA-512 and every other digest.
- The constant-time property of `ct_equal` is the library's documented behaviour. It is not measured here and not claimed here, and the length of the compared buffers is not secret.
- No claim of review by a person, certification or speed is made: this is a boundary and a correctness task, and the tests above are its only evidence.
