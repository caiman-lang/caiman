# STD_MAP: the growable keyed map in std/data.cm (lane 305, B-970)

Status: current
Area: spec
Covers: std/data.cm

Decision: DECISIONS 117.305 (lane 305; FULL_SCOPE phase 2, 117.32; backlog B-970). The `mi_` table (Int to Int) and the `hk_` table (a key type with `Hash`, `Eq` and `Encode`, or `Bytes`, to Int) keep their fixed layouts and their functions. This page adds the functions that let a long-running program grow a table under a hard limit, walk an `hk_` table and drop idle keys. Values stay `Int`; a struct value per key is an index into a `Vec`, as the example shows. A typed `Map[K, V]` needs generic structs and is a backlog row.

## 1. The caller pattern

A callee cannot assign a `var` parameter (E0112), so a table grows at the caller: when a put answers false and the capacity is below the limit, the caller replaces the table with a bigger copy and puts again. From `examples/hk_grow_accounts.cm`, the program that runs it on both engines:

```
            var stored = hk_put(m, kb, t * 65536 + slot);
            if !stored && hk_capacity(m) < limit {
                m = hk_grown(m, hk_next_cap(m, limit));
                regrows = regrows + 1;
                stored = hk_put(m, kb, t * 65536 + slot);
            }
```

The same for `mi_`, from `prototype/tests/testing/std/map_305_mi.cm`, with the refusal at the limit visible:

```
        if !mi_put(m, mkey(i), mval(i)) {
            if mi_capacity(m) < limit {
                m = mi_grown(m, mi_next_cap(m, limit));
                check mi_put(m, mkey(i), mval(i));
            } else {
                refused = refused + 1;
            }
        }
```

At the limit a new key is refused (`put` answers false and the table is unchanged); an existing key is still updated. The limit is the caller's choice and bounds the memory: a program fed by a network parser must not let a request decide the table size.

## 2. Functions

| Function | Answers | Edge cases (each is a test in `map_305_mi.cm`, `map_305_hk_fixed.cm` or `map_305_hk_var.cm`) |
|---|---|---|
| `mi_next_cap(m, limit)`, `hk_next_cap(m, limit)` | double the capacity, at least 4, never above `limit` | the limit wins when it is below 4 or the capacity is already at it; a caller that checks `capacity < limit` first never sees a smaller answer than the capacity |
| `mi_grown(m, new_max)`, `hk_grown(m, new_max)` | a new table with the same entries in the same order (and, for `hk_`, the same key width), capacity `new_max` | `new_max` below the entry count raises the capacity to the count, so every entry is kept; `m` is not changed; an empty table grows to an empty table; removed entries are not copied |
| `hk_capacity(m)` | the capacity | `mi_capacity` already exists |
| `hk_key_at(m, i)` | the key of entry `i` as the stored encoded bytes (a copy) | `i` outside 0 to `hk_len(m)` minus 1 answers an empty `Bytes` and never stops the program |
| `hk_value_at(m, i)` | the value of entry `i` | `i` outside the range answers 0 |
| `hk_set_at(m, i, v)` | nothing; sets the value of entry `i` | `i` outside the range does nothing |
| `mi_retain_ge(m, min_value)`, `hk_retain_ge(m, min_value)` | the count of entries removed: every entry whose value is below `min_value` | a second call with the same cutoff answers 0; a cutoff at or below every value removes nothing; a cutoff above every value empties the table and it takes new keys afterwards; the capacity is kept |

Entry numbers 0 to `len` minus 1 are in entry order. After a remove (and so after `*_retain_ge`) the order changes as `mi_remove` already documents: the last entry takes the freed place. `hk_key_at` gives the encoded key, not the key value: for a `Bytes` key it is the key bytes; for a struct it is what its `Encode` wrote.

`hk_grown` reuses the hash stored with each entry, so it needs no key type. For a table of key width 0 it sizes the new buffer for the keys of a full table at the average key length, so the puts after a regrow do not grow (and copy) the buffer a second time.

## 3. Eviction

The value of a key is the caller's last-seen time (any Int that rises with time). To drop the keys idle for more than a window, the caller passes the cutoff `now - window`. When the value also carries other data, the example packs `last_seen * 65536 + slot` and passes `(t - window) * 65536`; it walks the entries first to free their slots, then evicts (from `examples/hk_grow_accounts.cm`):

```
            let cutoff = (t - window) * 65536;
            var e = 0;
            var idle = 0;
            while e < hk_len(m) {
                let v = hk_value_at(m, e);
                if v < cutoff {
```

and later `let gone = hk_retain_ge(m, cutoff);`, which the example checks equals the count it found while walking.

## 4. Cost and memory

`hk_grown` and `mi_grown` are O(entries) per regrow and O(1) amortised per insert at doubling; `*_retain_ge` is one pass, O(1) per removal. The program `prototype/tests/map_grow_305.rs` builds C (gcc -O0 with ASan and UBSan) and reads `peak_live_bytes` (docs/spec/STATS_JSON.md): at 100,000 keys from capacity 4 the peak is 1.50 times the final table for `mi_` and for `hk_` of key width 8, and 1.55 times for key width 0; with a limit of 1,000 the peak is the same for 5,000 and for 50,000 keys. The numbers with their provenance are in `lanes/done/305-HANDOFF.md`. No time is measured and no speed is claimed.

## 5. Not here

A typed `Map[K, V]` with struct values (needs generic structs), values other than `Int`, shrink on eviction (`hk_grown` with a smaller `new_max` is the caller's choice), eviction by a timer (the program passes its own clock value), and a `Set` over `hk_` are backlog rows.
