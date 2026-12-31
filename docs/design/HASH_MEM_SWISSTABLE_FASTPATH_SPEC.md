# Hash, memory-range and SwissTable fast path (B-2392)

Status: current
Area: stdlib
Covers: std/data.cm, runtime/rt_bytes.h, prototype/src/types.rs, prototype/src/checker.rs, prototype/src/mir_hir.rs, prototype/src/mir_lower.rs, prototype/src/allocs.rs, prototype/src/interp.rs, prototype/src/cgen_mir.rs, prototype/src/cgen.rs

**Date:** 2026-12-27. **Supersedes:** none. **Base:** `9929f756f` (origin/main). **Item:** B-2392 (draft, depends on B-1013; gated after the active code waves). **Related:** B-2373, B-2391 (`docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md`), B-2374.

This is a design for one implementation wave. Nothing here is built. Every claim about the current code names a `file:line` on the base commit. Predictions in section 9 are registered before any measurement (DECISIONS 87.2) and are judgement credences, not measured results.

Glossary for the owner: a *hash* turns a key into a number that picks a table slot. *Word-at-a-time* means reading 8 bytes per step instead of 1. *Wrapping* arithmetic keeps the low 64 bits of a result instead of stopping on overflow. A *SwissTable* is a hash table that keeps one small *control byte* per slot (empty, or a 7-bit fingerprint of the key's hash), so a lookup reads mostly control bytes and touches the full key only when the fingerprint matches. *Backward-shift deletion* removes a key by sliding later keys of the same run back one slot, so no "deleted" markers pile up.

## 1. What the code does today (audit on `9929f756f`)

| # | Finding | Where |
|---|---|---|
| F1 | `impl Hash for Str` copies the text into a new heap `Bytes` on every call: `_bytes_hash(bytes_from_str(own(self)))`. One allocation, one copy and one free per hash. `impl Ord for Str` makes two such copies per comparison (out of scope here; noted for a follow-up). | `std/data.cm:1420-1422`; `std/data.cm:1356-1358` |
| F2 | `_bytes_hash` reads one byte per step and calls `hash_mix`, which does three `%` by constants plus a multiply and two adds, all overflow-checked. The result is kept below 2^31, so a 64-bit table index can never use more than 31 bits of it. | `std/data.cm:1376-1385`, `std/data.cm:1290-1296` |
| F3 | Every `hk_put`, `hk_get`, `hk_has` and `hk_remove` encodes the key into a fresh `bytes_with_cap(16)` scratch buffer (`_hk_enc`). Lookups therefore allocate. | `std/data.cm:1506-1510`, `:1570-1599`, `:1651-1658` |
| F4 | `_hk_wr` copies key bytes one at a time. Its comment says `bytes_copy` needs a unique destination, but that is stale: `bytes_copy` takes a mutable destination (`BArg::Mut`) and `bytes_buffer` accepts a `var` parameter. The runtime copy is already `memmove`. | `std/data.cm:1497-1504`; `prototype/src/types.rs:8681`, `:9850-9860`; `runtime/rt_bytes.h:397-403` |
| F5 | **Correction to the B-2392 note.** `bd_eq_range` is not a byte loop. It checks the ranges and then calls the builtin `bytes_eq`, which is one `memcmp`. | `std/data.cm:561-567`; `runtime/rt_bytes.h:405-410` |
| F6 | Probing uses signed modulo by the slot count `s`, even though `s` is always a power of two: `(i + 1) % s` (one `sdiv` per probe step). `_mi_home` adds two more `%` and a `/`. | `std/data.cm:325-336` (`:331`), `:354`, `:396`, `:426`, `:1533`, `:1557`, `:1612`, `:1640`, `:1698`, `:1719`, `:1776`, `:1812` |
| F7 | An insert probes twice. `_hk_put` and `mi_put` first run a lookup, then probe again from the home slot to find an empty slot. | `std/data.cm:1538-1563`, `:381-404` |
| F8 | There is no wrapping arithmetic. R-RES-5 names `wrapping_*` as the explicit variants, but no builtin of that name exists (`git grep wrapping_` finds 0 hits in `prototype/src`). `widen` of a `UInt64` above 2^63-1 stops the program. A hex literal above `Int`'s maximum is a compile error (E0505), so 64-bit constants must be written as signed decimals. | `docs/spec/CORE_CALCULUS.md:295`; `docs/design/DATA_MODEL.md:48`; `prototype/src/interp.rs:5094-5100`; `docs/spec/SYNTAX.md:71` |
| F9 | `impl Hash for UInt64` calls `widen`, so hashing any `UInt64` at or above 2^63 stops the program today (a latent bug). | `std/data.cm:1414-1416` with F8 |
| F10 | Shifts can already express rotation and logical shift. `<<` drops the bits that leave the width (no trap), `>>` is arithmetic on signed values, and the C backend shifts through `uint64_t`. | `prototype/src/interp.rs:5315-5326`; `prototype/src/cgen_mir.rs:4700-4703` |
| F11 | `bytes_get_be(b, off, 8)` with a constant width splits into a `Check(Bounds{Get, n=8})` that PV-1 can delete, and reads a word with the top bit set as a two's-complement `Int` on both engines. The `_rd8` comment that says the engines disagree is stale. `bytes_get_i64` does not split. | `prototype/src/mir_lower.rs:2777-2786`; `prototype/src/interp.rs:5088-5093`; `std/data.cm:9-13` |
| F12 | In the C backend a `Check(Bounds)` emits nothing: the runtime function checks its own range. PV-1 deletes checks in MIR, which changes the MIR executor's operation counts; the C code rechecks anyway. | `prototype/src/cgen_mir.rs:3697-3700`; `prototype/src/mir_opt.rs:1013-1130` |
| F13 | **Who calls the maps.** `hk_*` has no call site outside `std/data.cm` in the repository (`git grep -E '\bhk_(get|put|has)\('` over `*.cm` finds none). `mi_*` is used by `std/audit.cm` (`:494`, `:664`, `:671`). `std/http.cm`, `std/jsondecode.cm`, `std/csv.cm` and `std/jsonstream.cm` make no hash or map call at all. `std/stream.cm` has its own key table (`_se_home`, `& mask` probing, a keyed universal hash) whose bytes are stored in CMSNAP01 snapshots, so changing it is a snapshot format change. | `std/stream.cm:443-456`, `:470-500`; `std/streamstore.cm:533-546` |
| F14 | No persisted format holds `mi_` or `hk_` bytes: `std/streamstore.cm` stores only the stream engine state, and `std/audit.cm` rebuilds its `mi_` set in memory. So a new table layout needs no migration. | grep of `std/*.cm` for `mi_new`, `hk_new` |

**What F13 means for the expected gains.** B-2392 describes the gain as language-wide (HTTP, JSON, Protobuf, stream). Read against the code, that is not yet true. The direct gains are in `Str` and `Bytes` hashing, `mi_` (one std consumer), `hk_` (no consumer yet), and in every future aggregation or join: `std/cspark`, 1BRC and routers that adopt `hk_`. HTTP and JSON decoding gain nothing from this item until they use a table. Section 9 predicts 0 change for them.

## 2. Complexity budget: +0 keywords, +0 contextual words, +0 error codes

The ratchet is `tools/complexity_ratchet.py` over `tools/layers/complexity_counts.tsv`. The prompt for this session names `tools/complexity_audit.py`, which does not exist. The ratchet counts reserved keywords (30/35), contextual words (13; a debt that may not grow), grammar productions (127), error codes (99/120), warning codes (15/40) and directive words (1). It does not count builtins or std functions.

| Counter | Change | Why |
|---|---|---|
| reserved_keywords | +0 | No syntax. |
| contextual_words | +0 | No new word in `tools/layers/contextual_words.txt`. |
| grammar_productions | +0 | Builtins are calls. |
| error_codes | +0 | Reused: E1401 (wrong type), E1403 (wrong argument count), E1409 (`bytes_copy` with one binding as both buffers, R-BYT-3), E0113 (a destination that is not a `var` name), and the run-time `bytes index out of range` of R-BYT-1 (written E1410 in std comments). |
| warning_codes | +0 | No lint. |
| builtins (not ratcheted) | +5 | `wrapping_add`, `wrapping_sub`, `wrapping_mul`, `bytes_hash64`, `str_hash64`. |
| std functions (not ratcheted) | +7 public | `u64_rotl`, `u64_shr`, `hash_partition`, `hk_find_slice`, `hk_find_int`, `hk_upsert_slice`, `hk_upsert_int`. |

### 2.1 Names: what the item asked for and what this design adopts

DECISIONS outranks the item text (AGENTS.md, precedence), and the simplicity doctrine allows one name per operation. Where the item's names clash with a name already decided, or duplicate an existing builtin, this design keeps the existing name and records the conflict here for the owner.

| Asked for (B-2392 note) | Adopted | Reason |
|---|---|---|
| `u64_wrap_add`, `u64_wrap_sub`, `u64_wrap_mul` | builtins `wrapping_add`, `wrapping_sub`, `wrapping_mul` | R-RES-5 (`docs/spec/CORE_CALCULUS.md:295`) and `docs/design/DATA_MODEL.md:48` already name `wrapping_*` as the core intrinsics that "CRC and hashing code needs". A second name per operation is refused by the doctrine. |
| `u64_rotl` | std function `u64_rotl(x: Int, r: Int): Int` in pure Caiman | No decided name exists. Rotation is a shift pair (F10), so it needs no builtin; gcc and clang fold the idiom into one `ror`/`rol` instruction. |
| `bytes_copy_into(dst: var Bytes, ...)` | the existing builtin `bytes_copy(dst, doff, src, soff, n)` | Same contract (R-BYT-1, R-BYT-3); it already accepts a `var` destination (F4) and already copies with `memmove`. |
| `bytes_eq_range(a: borrow Bytes, ...)` | the existing builtin `bytes_eq(a, ao, b, bo, n)` | Same contract (R-BYT-2): strict ranges (out of range stops with `bytes index out of range`), then `memcmp` (F5). `bd_eq_range` stays as the lenient form that answers `false` for a bad range. |
| `bytes_hash64(borrow Bytes, off, len): Int` | new builtin, same name | No existing equivalent. |
| `str_hash64(borrow Str): Int` | new builtin, same name | `Str` has no zero-copy byte access (R-TXT-1: `len` only), so this cannot be written in Caiman without an allocation. |

> [!IMPORTANT]
> Owner decision O1: accept the adopted names (recommended), or add the four literal names as one-line std wrappers. Wrappers cost nothing at run time, but they add four names that mean the same as existing ones.

### 2.2 Why the wrapping builtins take `Int` and not `UInt64`

The design does all hash arithmetic on the 64-bit two's-complement pattern of `Int`. For `+`, `-` and `*`, the low 64 bits of that pattern are exactly the `UInt64` result modulo 2^64. This avoids the two conversions the language does not have: `widen` refuses a `UInt64` above 2^63-1 (F8), and there is no bit-cast from `Int` to `UInt64`. The `Hash` trait returns `Int` (`std/data.cm:1286-1288`), and words come from `bytes_get_be(b, p, 8)` as `Int` (F11). So `Int` is the only type that needs no conversion at either end. Overloads for the other widths are listed in R-RES-5 but are not in this wave.

## 3. New builtins: exact contracts

All five are pure (no effect, no allocation, no suspension) and therefore idempotent: the same arguments give the same result. They are `Send`-neutral (scalars or a borrow).

### 3.1 `wrapping_add(a: Int, b: Int): Int`, `wrapping_sub(a: Int, b: Int): Int`, `wrapping_mul(a: Int, b: Int): Int`

- **Meaning:** the low 64 bits of the exact result, read as two's complement. These calls never stop the program.
- **Checker** (`prototype/src/types.rs`, the builtin table at `:8666-8710`): `(vec![BArg::Int, BArg::Int], Ty::Int)`. A non-`Int` argument is E1401, a wrong count E1403.
- **Interpreter** (`prototype/src/interp.rs`, next to `"widen"` at `:5095`): `Value::Int(((a as i64).wrapping_add(b as i64)) as i128)`, and the same with `wrapping_sub` and `wrapping_mul`. The `i64` wrapping operations give the same bit pattern as `u64` ones.
- **MIR** (`prototype/src/mir_lower.rs:2770-2790`): the default path gives `Rvalue::Builtin { checked: false }` with **no** `Check(Overflow)` before it. No change to `split_bounds` or `split_overflow`.
- **C** (`prototype/src/cgen_mir.rs:6544-6666` and `prototype/src/cgen.rs:9239-9345`): emit inline `(int64_t)((uint64_t)(a) OP (uint64_t)(b))`. This is the same cast pattern the backend already uses for `<<` (`cgen_mir.rs:4702`). Unsigned arithmetic is defined modulo 2^64 in C11. Converting a `uint64_t` above `INT64_MAX` back to `int64_t` is implementation-defined in C11 and is modular on gcc, clang and MinGW, which the backend already relies on. If a strictly conforming form is ever needed, the helper is `u <= INT64_MAX ? (int64_t)u : (int64_t)(u - 9223372036854775808u) - INT64_MAX - 1`, which compilers fold to nothing.
- **No 128-bit products.** The design uses only the low half of a 64x64 multiply (`mul` on aarch64, `imul` on x86_64). No `__uint128_t`, no `_umul128` and no 32x32 fallback are needed on `aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu` or `x86_64-windows-gnu` (MinGW, tier 2).
- **Registration lists:** `prototype/src/checker.rs:136-165` (builtin name list), `prototype/src/mir_hir.rs:429-445` (`builtin_ret`: `Int`), `prototype/src/allocs.rs` (no-allocation class), `docs/spec/STD_BUILTINS.md` (new rule R-INT-W1 next to R-BYT-8), and `docs/spec/CHECK_PRIMITIVES.md` section 1 (a `wrapping_*` call carries no `Check`).

### 3.2 `bytes_hash64(b: borrow Bytes, off: Int, len: Int): Int`

- **Meaning:** CH64 (section 4) of the `len` bytes of `b` that start at `off`.
- **Range rule:** the same as `slice` and `crc32c`: `0 <= off <= bytes_len(b)` and `0 <= len <= bytes_len(b) - off`. Otherwise the program stops with `bytes index out of range`, which is R-BYT-1 and E1410 in std's wording. There is no partial read and no read outside the range.
- **Checker:** `(vec![BArg::Read, BArg::Int, BArg::Int], Ty::Int)`. A borrowed slice is accepted (`BArg::Read`).
- **MIR:** `checked: true` (the builtin tests its own range once), and it is **not split**. It joins `bytes_copy`, `bytes_eq` and `crc32c` in the "not split" list of `docs/spec/CHECK_PRIMITIVES.md:47`. One O(1) check per call replaces the per-byte checks of the loop it replaces. PV-1 needs no new rule.
- **Interpreter:** `span(name, data.len(), off, len)?` (the helper `crc32c` uses at `interp.rs:5102-5106`), then `ch64(&data[r]) as i64 as i128`.
- **C runtime** (`runtime/rt_bytes.h`, next to `rt_bytes_eq` at `:405`):

```c
// core: id=runtime.rt_bytes.rt_hash64 cost=On alloc=no syscalls=0 hot=none tune=word-at-a-time CH64 v1
static inline uint64_t rt_ch64_rotl(uint64_t x, int r) { return (x << r) | (x >> (64 - r)); }
static inline int64_t rt_hash64_raw(const uint8_t* p, int64_t n) {
    const uint64_t K0 = 0x9E3779B97F4A7C15u, K1 = 0xC2B2AE3D27D4EB4Fu, K2 = 0x165667B19E3779F9u;
    uint64_t h = K2 ^ ((uint64_t)n * K0);
    int64_t i = 0;
    for (; n - i >= 8; i += 8) {
        const uint8_t* q = p + i;   /* big-endian by definition; gcc/clang fold this into load + bswap */
        uint64_t w = ((uint64_t)q[0] << 56) | ((uint64_t)q[1] << 48) | ((uint64_t)q[2] << 40) | ((uint64_t)q[3] << 32)
                   | ((uint64_t)q[4] << 24) | ((uint64_t)q[5] << 16) | ((uint64_t)q[6] << 8) | (uint64_t)q[7];
        h = rt_ch64_rotl(h ^ (w * K1), 31) * K0;
    }
    if (i < n) {
        uint64_t t = 0;
        for (int64_t k = i; k < n; k++) t = (t << 8) | p[k];
        h = rt_ch64_rotl(h ^ (t * K2), 27) * K0;
    }
    h ^= h >> 33; h *= 0xFF51AFD7ED558CCDu; h ^= h >> 33; h *= 0xC4CEB9FE1A85EC53u; h ^= h >> 33;
    return (int64_t)h;
}
// core: id=runtime.rt_bytes.rt_bytes_hash64 cost=On alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_bytes_hash64(rt_bytes b, int64_t off, int64_t n) {
    rt_bytes_chk(b, off, n);
    return rt_hash64_raw(n == 0 ? (const uint8_t*)"" : b.p + off, n);
}
```

  The source reads bytes and assembles the word itself. It never loads a host word, so the result does not depend on the host's byte order, and it has no alignment requirement (UBSan-clean). `b.p` may be `NULL` when `n == 0`, which is why the empty case uses a literal.

### 3.3 `str_hash64(s: borrow Str): Int`

- **Meaning:** `str_hash64(s) == bytes_hash64(bytes_from_str(s), 0, len(s))` for every `s`. This is a law and gets an `examples` row. Zero allocations.
- **Checker:** `(vec![BArg::Str], Ty::Int)`. `BArg::Str` already accepts a `borrow Str` (lane 458, `prototype/src/types.rs:8767-8772`), so `str_hash64(self)` works inside `impl Hash for Str` without `own(self)`.
- **Interpreter:** `ch64(s.as_bytes())`. **C:** `rt_hash64_raw((const uint8_t*)s.p, (int64_t)s.n)` (the `rt_str` layout is in `runtime/rt_types.h:23`). It cannot fail.

## 4. CH64 v1: the hash function (normative)

CH64 is a non-cryptographic 64-bit hash. Each 8-byte word goes through one round modelled on xxHash64's (multiply, rotate, multiply). The words are read big-endian, a tail of 0 to 7 bytes is folded in, and murmur3's `fmix64` is the finalizer. The design brief was: bit-identical on every engine and platform, no out-of-range read, no 128-bit arithmetic, and about 1 byte per cycle on short keys.

### 4.1 Constants

| Name | Bit pattern | `Int` literal to write in `.cm` |
|---|---|---|
| K0 | `0x9E3779B97F4A7C15` | `-7046029254386353131` |
| K1 | `0xC2B2AE3D27D4EB4F` | `-4417276706812531889` |
| K2 | `0x165667B19E3779F9` | `1609587929392839161` |
| F1 | `0xFF51AFD7ED558CCD` | `-49064778989728563` |
| F2 | `0xC4CEB9FE1A85EC53` | `-4265267296055464877` |

### 4.2 Definition, as the pure-Caiman reference (the oracle that tests compare against)

```
static CH_K0: Int = -7046029254386353131;
static CH_K1: Int = -4417276706812531889;
static CH_K2: Int = 1609587929392839161;
static CH_F1: Int = -49064778989728563;
static CH_F2: Int = -4265267296055464877;

// Logical right shift of the 64-bit pattern of x; k in 1..63 (0 or 64 and above stop with `shift out of range`).
// core: id=std.data.u64_shr cost=O1 alloc=no syscalls=0 hot=none tune=none
fn u64_shr(x: Int, k: Int): Int {
    (x >> k) & ((-1 << (64 - k)) ^ -1)
}

// Rotation left of the 64-bit pattern of x; r in 1..63 (0 or 64 and above stop with `shift out of range`).
// core: id=std.data.u64_rotl cost=O1 alloc=no syscalls=0 hot=none tune=none
fn u64_rotl(x: Int, r: Int): Int {
    (x << r) | ((x >> (64 - r)) & ((-1 << r) ^ -1))
}

fn _ch64_fmix(h0: Int): Int {
    var h = h0 ^ u64_shr(h0, 33);
    h = wrapping_mul(h, CH_F1);
    h = h ^ u64_shr(h, 33);
    h = wrapping_mul(h, CH_F2);
    h ^ u64_shr(h, 33)
}

// The reference of bytes_hash64; the builtin must give the same Int for every input.
fn _ch64_ref(b: borrow Bytes, off: Int, n: Int): Int {
    var h = CH_K2 ^ wrapping_mul(n, CH_K0);
    var p = off;
    let end = off + n;
    while end - p >= 8 {
        h = wrapping_mul(u64_rotl(h ^ wrapping_mul(bytes_get_be(b, p, 8), CH_K1), 31), CH_K0);
        p = p + 8;
    }
    let r = end - p;
    if r > 0 {
        h = wrapping_mul(u64_rotl(h ^ wrapping_mul(bytes_get_be(b, p, r), CH_K2), 27), CH_K0);
    }
    _ch64_fmix(h)
}
```

Properties a reviewer can check from the text:

1. **No out-of-range read.** The loop runs only while `end - p >= 8`, and the tail reads exactly `r` bytes, with `r` in 1..7 (`bytes_get_be` accepts widths 1 to 8, R-BYT-7). `off + n` cannot overflow because the builtin checked `off <= len(b)` and `n <= len(b) - off` first.
2. **No dependence on byte order.** Words are big-endian by definition (R-BYT-7), on both engines and on every platform.
3. **Length is part of the hash.** The seed mixes in `n`, so `"\0a"` and `"a"` hash differently even though their tail values are equal.
4. **Every step is a bijection on `h`** for a fixed input word: xor, rotate, and multiplication by an odd constant. No state is lost inside a round.
5. **Mask constants**, for reviewers: `u64_shr(x, 33)` masks with `2147483647`, `u64_rotl(x, 31)` with `2147483647`, and `u64_rotl(x, 27)` with `134217727`. With a constant count, the C backend folds the shift check (`c_ < 0 || c_ >= 64`) away.

### 4.3 Golden vectors (both engines, every tier 1 platform; computed by the reference model in Python, 20000 random inputs agree between an unsigned and an `Int`-only model)

| Input bytes | `bytes_hash64` as `Int` | Bit pattern |
|---|---|---|
| `""` | `-824098762345677140` | `0xF490368ABA8BFEAC` |
| `"a"` | `-3127330916553147056` | `0xD4997D19C7C0BD50` |
| `"abc"` | `3218236997021831387` | `0x2CA9797F728190DB` |
| `"1234567"` | `-5036129318924142111` | `0xBA1C13112698B9E1` |
| `"12345678"` | `-2593001979358468371` | `0xDC03CE70267426ED` |
| `"123456789"` | `-489918922889719827` | `0xF9337555D86A8FED` |
| `"Hamburg"` | `-7540497005965711248` | `0x975AC5ECA1846870` |
| `"Abha;-23.0"` | `-4254439303687075668` | `0xC4F531FE894588AC` |
| `"hello, caiman! 0123456789"` | `6641630198443181731` | `0x5C2BCF7A03B686A3` |
| eight bytes `0x80` | `3678830332842362089` | `0x330DD4B24A0044E9` |
| sixteen bytes `0xFF` | `2544916515381006305` | `0x23515C16524F4FE1` |
| one byte `0x00` | `-6032244981932861674` | `0xAC4929262DC25716` |
| two bytes `0x00` | `1878663733889113201` | `0x1A125AB65EDE9C71` |
| the 8 big-endian bytes of `42` | `-8887196231865825962` | (used by `hk_find_int`) |

Distribution smoke test, same model: 10000 keys of the form `station-<i>` fall into the 64 radix partitions of section 5.2 with a minimum of 121 and a maximum of 186 per partition (156 expected, so within 3 standard deviations). 4096 consecutive `Int` keys hashed with `_h64_int` fill 3226 distinct home slots of 8192 (a random function gives 3223 on average).

### 4.4 Hashes of the built-in types after this item

| Impl | New body | Note |
|---|---|---|
| `Hash for Str` | `str_hash64(self)` | 0 allocations (F1 removed). |
| `Hash for Bytes` | `bytes_hash64(self, 0, bytes_len(self))` | |
| `Hash for Int`, `Int8` to `Int64`, `UInt8` to `UInt32` | `_h64_int(widen(own(self)))` with `_h64_int(k) = _ch64_fmix(k ^ CH_K0)` | `fmix64` is a bijection, so two different `Int` keys never collide. |
| `Hash for UInt64` | `_h64_int((widen(v >> 32) << 32) \| widen(v & 4294967295))` | Fixes F9. `<<` drops bits (F10), so this rebuilds the exact bit pattern with no trap. |
| `Hash for Bool` | `_h64_int(0)` or `_h64_int(1)` | |
| `hash_mix` | unchanged | Documented as 31-bit. After this item no std table hashes through `Hash::hash` (section 5.4), so no table depends on it. A 64-bit `hash_mix` is a follow-up if a consumer ever partitions on `Hash::hash`. |

**Seeding.** `docs/design/DATA_MODEL.md:135` keeps the default hasher unkeyed and plans an opt-in `Map.seeded(seed)` for maps fed by attackers. CH64 takes a seed naturally: replace `CH_K2` in the first line with `CH_K2 ^ seed`. A seeded entry point is out of scope here. **Reversal trigger:** the first `std` table fed by keys from the network, such as an HTTP header map or a router on untrusted paths, adds `bytes_hash64_seeded` before it ships.

## 5. SwissTable v2: one `Bytes` layout for `mi_`, `hk_` (fixed width) and `_hkv_` (variable width)

### 5.1 Layout (all header numbers are 8-byte big-endian `Int`s, read with `bytes_get_be(m, at, 8)`)

```
[0,8)    n      entry count
[8,16)   S      slots: a power of two, S >= 8 and S >= 2 * M (load factor at most 1/2, unchanged)
[16,24)  M      maximum entries (fixed at creation; tables never grow in place, as today)
[24,32)  kw     key width: mi_ writes 8; hk_ fixed writes k > 0; variable mode writes 0
[32,40)  dead   dead key bytes (variable mode only; 0 otherwise)
[40,48)  tag    layout version = 2 (v1 tables have no tag; nothing persists v1, F14)
[48, 48+S+8)              CTRL: one control byte per slot, then a mirror of the first 8 (ctrl[S+i] == ctrl[i], i < 8)
[IDX, IDX+4S)             IDX = 56 + S: entry number + 1 per slot as a 4-byte big-endian unsigned (0 = no entry)
[ENT, ...)                ENT = IDX + 4S: M dense entries in insertion order (swap-remove, as today)
  mi_:            entry = key 8 | value 8                               (16 bytes; no stored hash: _h64_int is ~10 instructions)
  hk_ fixed:      entry = hash 8 | key kw | value 8                     (kw + 16 bytes; same order as v1, so hk_value_at and hk_set_at keep their offsets)
  hk_ variable:   entry = hash 8 | key offset 8 | key length 8 | value 8 (32 bytes, as v1); key bytes appended after ENT + 32M
```

`S + 8` is a multiple of 8 because `S >= 8` is a power of two, so `IDX` is 8-aligned. The index shrinks from 8 bytes per slot to 4 (`M <= S/2 <= 2^27` because a `Bytes` is at most 2^28 bytes, R-BYT-10). Memory for `mi_` at `S = 2M`: v1 is `24 + 32M` bytes, v2 is `56 + 26M` bytes, which is 19% smaller. A probe now walks 1 byte per slot instead of 8.

### 5.2 One split of the 64 hash bits, shared by every user

```
bit 63 ........ 58 | 57 .................................. 7 | 6 ...... 0
 radix partition    |  home slot: (h >> 7) & (S - 1)          |  H2 fingerprint
 (h >> 58) & 63     |  (bits 7.. upward; S <= 2^27 uses 7..33) |  control = 0x80 | (h & 0x7F)
```

- The three ranges do not overlap. Keys that share a radix partition (cspark shuffle, spill) therefore still spread evenly over the slots of a per-partition table, and keys that share a home slot still differ in their fingerprint with probability 127/128.
- The extraction works on negative `Int`s with no `UInt64`: `(h >> 58) & 63` keeps exactly bits 63..58 after the arithmetic shift, and `(h >> 7) & (S - 1)` keeps bits 7 and up.
- A spill that goes deeper (cspark, section 6 of that spec) takes the next 6 bits per level: 57..52, then 51..46, then 45..40. These stay disjoint from the slot bits for any `S <= 2^33`, which the 2^28 cap on `Bytes` guarantees.
- New public helper: `hash_partition(h: Int, bits: Int, level: Int): Int` gives `(h >> (58 - 6 * level)) & ((1 << bits) - 1)` for `bits` in 1..6 and `level` in 0..3. Any other argument answers -1; it never stops the program.

### 5.3 Control bytes

| Value | Meaning | Who writes it |
|---|---|---|
| `0x00` | empty | creation, `mi_clear`, backward shift |
| `0x7F` | tombstone (deleted) | **reserved.** v2 writers never write it; readers treat it as "occupied, not a match, keep probing"; `hk_check` and `mi_check` (test-only walkers) report it as a broken table |
| `0x80 \| (h & 0x7F)` | full, with a 7-bit fingerprint | insert, backward shift |

**Why backward shift and not tombstones.** These tables have a fixed capacity and never rehash in place. With tombstones, deleted slots would pile up under churn (for example `mi_retain_ge`, or `hk_` used as an LRU index) until every miss walks the whole table, and nothing would ever trigger a cleanup. Backward-shift deletion, which v1 already uses (`std/data.cm:415-458`), keeps probe runs exactly as long as their live keys need. `0x7F` is kept so that a later concurrent or append-only variant can adopt the standard SwissTable meaning without a layout change.

### 5.4 Which hash a table uses

| Family | `h` | Consequence |
|---|---|---|
| `mi_` (`Int` keys) | `_h64_int(k)` | Replaces `_mi_home` (F6). |
| `hk_` (any `K: Hash + Eq + Encode`) | `bytes_hash64(kb, 0, len(kb))`, where `kb` is the key's `Encode` bytes | Generic, `Int` and slice entry points compute the same `h` for the same key, so they can share one table. `Encode` already defines key identity (`bd_eq_range` on the encoded bytes, `std/data.cm:1530`). The `Hash` bound stays in the signatures so no caller changes, but the table no longer calls `K.hash()`. A user `Hash` impl of poor quality (for example the identity on a sequential id) can therefore no longer put every key in one home slot. |

### 5.5 Algorithms (normative pseudocode; `C = 48`, `I = 56 + S`)

```
probe(m, h, key_matches):            // one pass; answers the slot of a hit, or -(empty slot) - 1 for a miss
    S = hdr(8); mask = S - 1; tag = 128 | (h & 127)
    i = (h >> 7) & mask
    loop:                            // ends: the load is at most 1/2, so an empty slot exists
        c = widen(bytes_get(m, C + i))
        if c == 0:   return -i - 1
        if c == tag:
            e = bytes_get_be(m, I + 4 * i, 4) - 1
            if stored_hash_or_recompute(e) == h && key_matches(e): return i
        i = (i + 1) & mask           // no sdiv (F6)

insert at miss slot j (from the same probe; fixes F7):
    write entry n; bytes_put_be(m, I + 4j, 4, n + 1)
    set_ctrl(j, tag)                 // set_ctrl(i, c): ctrl[i] = c and, when i < 8, ctrl[S + i] = c
    n = n + 1

remove slot s (backward shift, the v1 rule moved to control bytes):
    hole = s; j = s
    loop: j = (j + 1) & mask
          c = ctrl[j]; if c == 0: break
          home = (hash_of_entry(idx[j] - 1) >> 7) & mask
          if home is not cyclically in (hole, j]:
              set_ctrl(hole, c); idx[hole] = idx[j]; hole = j
    set_ctrl(hole, 0); idx[hole] = 0
    then swap-remove the entry as today; the moved entry's slot is found with probe(its hash) and idx == last + 1
```

- `key_matches` uses `bytes_eq(m, key_at(e), src, soff, len)` for `hk_`, which is strict but safe here because both ranges are known to be valid, and a single `bytes_get_be(m, at, 8) == k` for `mi_`.
- Key bytes go in with `bytes_copy(m, at, src, soff, len)`, replacing `_hk_wr` (F4). R-BYT-3 forbids `m` as both buffers (E1409, `prototype/src/types.rs:8815-8823`), so the swap-remove of a fixed `hk_` entry keeps its small `kw + 16` scratch, as v1 does (`std/data.cm:1633-1636`). It is the only allocation on any remove path.
- `mi_clear` zeroes `S + 8` control bytes and `4S` index bytes. `mi_grown`, `hk_grown` and `*_retain_ge` keep their contracts: `hk_grown` reuses the stored hashes, and `mi_grown` recomputes `_h64_int`.

**Phase 2 (designed now, not built in this wave): SWAR group probe.** SWAR means "SIMD within a register": compare 8 control bytes at once inside one 64-bit integer. Read the 8 bytes from `ctrl[i]` as one word (`bytes_get_be(m, C + i, 8)`; the 8-byte mirror makes this valid at the wrap point). Let `x = word ^ wrapping_mul(tag, 72340172838076673)` (`0x0101010101010101`). The candidate bytes are then the set bits of `wrapping_sub(x, 72340172838076673) & (x ^ -1) & -9187201950435737472` (`0x8080808080808080`), and an empty slot shows up the same way with `tag = 0`. Lowest-set-bit extraction needs a trailing-zero count, which the language lacks; the scalar form costs ~3 instructions per extra slot. **Reversal trigger for adding phase 2:** a profile of `hk_find_slice` on the 1BRC workload shows more than 25% of its instructions in the scalar control loop at load 1/2.

### 5.6 New zero-allocation entry points (std, pure Caiman)

| Signature | Answers | Allocations |
|---|---|---|
| `hk_find_slice(m: borrow Bytes, src: borrow Bytes, off: Int, len: Int): Int` | entry index 0..n-1 of the key whose `Encode` bytes equal `src[off, off+len)`, else -1; -1 also for a bad range or a fixed width `!= len` | 0 |
| `hk_find_int(m: borrow Bytes, k: Int): Int` | entry index of the key whose 8 encoded bytes are `k` big-endian (the `Encode for Int` bytes, `std/data.cm:1434-1436`), else -1; -1 when `kw` is neither 8 nor 0 | 0 |
| `hk_upsert_slice(m: var Bytes, src: borrow Bytes, off: Int, len: Int, v: Int): Int` | entry index of the existing key (value left as it is), or of a new entry holding `v`; -1 when full or the width does not fit | 0 in fixed mode; variable mode appends key bytes into `m`'s own room (`bytes_push_copy`), which grows `m` only when its spare capacity runs out, as v1 does |
| `hk_upsert_int(m: var Bytes, k: Int, v: Int): Int` | as above for an `Int` key | 0 |

With `hk_value_at` and `hk_set_at` (`std/data.cm:1918-1940`) this gives the aggregation pattern that `std/cspark` and 1BRC need. The dense entry index is a row id into columnar accumulators, so one lookup serves any number of aggregates:

```
let e = hk_upsert_slice(groups, line, name_off, name_len, 0);   // 0 allocations
if e >= 0 { acc_min[e] = ...; acc_max[e] = ...; acc_sum[e] = ...; acc_cnt[e] = ... }
```

**The generic `hk_get[K]`, `hk_has[K]`, `hk_put[K]` and `hk_remove[K]` still make one scratch allocation per call** (`alloc=bounded`, as their `// core:` lines say today). Comparing a generic `K` with stored bytes without encoding it needs either `Decode` (`std/data.cm:2034`, listed in `docs/spec/STD_BUILTINS.md:352`) added as a bound, which breaks every user key type that has `Encode` but not `Decode`, or a caller-owned scratch parameter, which is a new signature. This is a challenge to the B-2392 note: zero allocations is met for `Int` and byte-slice keys, which are the 1BRC, cspark, router and field-name cases, and not for arbitrary `K` without an API change.

> [!IMPORTANT]
> Owner decision O2: (A) leave the generic path at one allocation (recommended; the slice and `Int` paths cover the hot callers); (B) add `Decode` to the bounds (API break); (C) add `hk_get_with(m, scratch: var Bytes, k)` (four more names). A compiler route, stack-allocating a non-escaping small `Bytes`, would fix every such call language-wide. It is the right long-term answer and belongs to a codegen item, not this one.

## 6. PV-1 and bounds: where checks stand

| Call | MIR check | Removable by PV-1 | C |
|---|---|---|---|
| `bytes_get(m, C + i)` (control byte) | `Check(Bounds{Get, n=1})` | only with a fact tying `C + i < bytes_len(m)`; the probe has none (the header is data), so it stays | the runtime checks (F12) |
| `bytes_get_be(m, I + 4i, 4)` | `Check(Bounds{Get, n=4})` | stays (same reason) | runtime |
| `bytes_hash64`, `bytes_eq`, `bytes_copy` | none (self-checking, not split) | n/a | one range check per call |
| `wrapping_*` | none | n/a | inline expression |
| `u64_rotl` and `u64_shr` with a constant count | the shift's own check, inside `Rvalue::Bin` | n/a | folded by gcc (constant count) |

The probe loop keeps 2 cheap checks per step: a compare and a never-taken branch each. That is acceptable at load 1/2, where a probe takes 1.5 steps for a hit and 2.5 for a miss on average. Proving them away would need a table-shape invariant (`S` read from the header ties `bytes_len(m) >= 56 + 5S + ...`) that PV-1 cannot express. That is a non-goal.

## 7. Test plan (Definition of done, DECISIONS 103.54)

1. **Examples and tests, on both engines:** the golden vectors of 4.3 as `examples` rows for `bytes_hash64`, `str_hash64` and `_ch64_ref` (three-way agreement: interpreter builtin, C builtin, pure-Caiman reference); the edges `len = 0`, `off = bytes_len(b)` with `len = 0`, `off + len = bytes_len(b)`, `len = 7`, `8`, `9`, `15`, `16`; and the failures `off = -1`, `len = -1`, `off + len = bytes_len(b) + 1`, each giving `bytes index out of range`. `wrapping_*` gets `MAX + 1 == MIN`, `MIN - 1 == MAX`, `MIN * -1 == MIN`, `K0 * K1` against a Rust oracle value, and E1401 and E1403 compile-fail rows that reuse the existing codes. `UInt64` hashing gets 2^63 and 2^64-1 (the F9 regression row first). For the tables: the v1 `mi_`/`hk_`/`_hkv_` example rows unchanged; the mirror invariant after every write, checked by `mi_check`; churn of 10^5 random put and remove operations at load 1/2 against a model (`Vec` plus linear search) with equal iteration order; and `hk_find_slice` and `hk_upsert_slice` with bad ranges answering -1.
2. **Bench rows:** `bytes_hash64` at 8, 16, 64 and 1024 bytes; `Str.hash` at 16 bytes; `mi_get` hit and miss at load 1/4 and 1/2; `hk_find_slice` at 10 bytes; and a parallel row (4 riverflows, one table each) for the cspark use. Baselines come from release builds only.
3. **Profile:** `caiman bench <f> --profile` once per piece, recording the top functions and allocations per operation in the handoff.
4. **Documentation:** R-INT-W1 and R-HASH-1 in `docs/spec/STD_BUILTINS.md`, the "not split" list in `docs/spec/CHECK_PRIMITIVES.md:47`, `// core:` lines for every new function, a guide example of `hk_upsert_slice`, the stale comments of F4 and F11 fixed, and this document moved to `Status: current` when the wave validates.
5. **Resource records:** `allocs = 0` per call for `str_hash64`, `bytes_hash64`, `mi_*` and the four new `hk_` entry points, enforced on the per-test record.

Tests whose output prints a hash value change in the same commit: `prototype/tests/programs/trt_130_run_eq_ord_hash.cm` (prints `hash_of` of an `Int`, a struct, a `Bytes` and a `Str`) and `prototype/tests/std/std_data_90_ok_eq_ord_hash.cm`.

## 8. Implementation order (one wave, one lane)

1. Builtins `wrapping_*`, then `bytes_hash64` and `str_hash64`, in `types.rs`, `checker.rs`, `mir_hir.rs`, `allocs.rs`, `interp.rs`, `cgen_mir.rs`, `cgen.rs` and `runtime/rt_bytes.h`, with the vectors first, failing.
2. `std/data.cm`: constants, `u64_shr`, `u64_rotl`, `_ch64_fmix`, `_ch64_ref`, `_h64_int`, the new `Hash` impls, and `hash_partition`.
3. `std/data.cm`: the v2 layout for `mi_` (with `std/audit.cm` as the consumer check), then `hk_` fixed, then variable, then the four entry points.
4. Specs and docs (section 7, item 4), and the bench and prediction rows in `bench/primitives/predictions.json` **before** the first measurement.
5. Gates, run by the implementing session (not this one) through `tools/host_lease.py`: `bash tools/macos_check.sh` (`MACOS: PASS`) and the Linux arm64 VM pre-push (`PRE-PUSH: PASS`). x86_64 stays "no-evidence" until P4.

## 9. Pre-registered predictions and reversal triggers

Instruction counts are per call, for C via gcc -O2 or Apple clang -O2 release builds on the Mac (instructions are the primary measure there, DECISIONS 118.65 ruling 4). These are **judgement credences** (80% intervals). The cost model in `bench/primitives/MODEL.md` has not been run for them. Before measuring, the implementing lane re-derives each row with that model, registers both numbers with the model's holdout error in `bench/primitives/predictions.json`, and does not change a row after results exist.

| Operation | Today: instructions / allocations | Projected: instructions (80% interval) / allocations | Basis |
|---|---|---|---|
| `Str.hash`, 16-byte text | ~800 (600-1100) / 1 | 45 (30-80) / 0 | F1+F2: copy plus 16 x `hash_mix`; then 2 rounds plus `fmix64` |
| `Bytes.hash`, 16 bytes | ~600 (450-850) / 0 | 40 (28-70) / 0 | F2 |
| `Bytes.hash`, 1 KiB | ~36k (25k-50k) / 0 | 1.4k (1.0k-2.5k) / 0 | ~35 per byte against ~11 per 8 bytes |
| `mi_get`, hit, load 1/2 | ~130 (90-200) / 0 | 55 (40-90) / 0 | `_mi_home` (3 divisions) plus `% s` per step, against `fmix64` plus control bytes |
| `mi_get`, miss, load 1/2 | ~170 (110-260) / 0 | 40 (28-70) / 0 | a miss reads control bytes only |
| `hk_get[Int]`, generic | ~400 (280-600) / 1 | ~300 (200-450) / 1 | still one scratch buffer (O2) |
| `hk_find_int` | n/a (v1 has no zero-allocation path) / 1 | 60 (45-100) / 0 | |
| `hk_find_slice`, 10-byte key | ~500 (350-750) via `bd_sub` plus `hk_get[Bytes]` / 2 | 70 (50-110) / 0 | |
| `std/http` request parse | unchanged | unchanged (+-1%) / unchanged | F13: no hash or map call |
| `std/jsondecode` decode | unchanged | unchanged (+-1%) / unchanged | F13 |
| `std/stream` `se_apply` | unchanged | unchanged (+-1%) / unchanged | its own table; not migrated in this wave |
| 1BRC per-row aggregate step (lookup plus 4 accumulators, raw Caiman) | ~1000 (700-1500) / 2 per row | 150 (100-250) / 0 per row | `hk_upsert_slice` plus columnar accumulators |

Reversal triggers (each one reverts or reopens only the piece it names):

- R1: any golden vector differs between the interpreter, `--run-mir` and C on a tier 1 platform with native evidence → block the merge (a correctness failure, not a performance one).
- R2: `Str.hash` (16 bytes) has a median above 120 instructions → re-check the inlining of `rt_hash64_raw` and the byte-swap fold before any redesign; if still above, drop the reference-loop assembly for an explicit `__builtin_bswap64` path under `#if defined(__GNUC__)`, keeping the portable form as the fallback.
- R3: `mi_get` hit regresses by more than 5% against v1 on any bench row → keep v1's `mi_` and ship v2 for `hk_` only.
- R4: the 1BRC per-row step is not at least 3x cheaper in instructions than the v1 path → reopen the design (phase 2 SWAR, or a different load factor).
- R5: any per-call resource record shows `allocs > 0` for a path listed as 0 → a failure of item 5 of the definition of done.

## 10. Out of scope

`std/stream.cm`'s table (a snapshot format change; see F13: it needs a format version 2 and a rehash of version 1 snapshots on load); `Ord for Str` copies (F1, follow-up); seeded hashing (4.4); `Float` keys (DATA_MODEL: `Float64` has no `Hash`); any change to the `Hash`, `Eq` or `Encode` traits; a stack-allocated small `Bytes` (O2).
