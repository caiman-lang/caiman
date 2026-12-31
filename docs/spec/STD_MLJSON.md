# std/mljson: SHA-256-verified JSON ML model loader (< 16 KB)

Status: current
Area: stdlib
Covers: std/mljson/caiman.toml, std/mljson/loader.cm, std/mljson/pure.cm, std/mljson/decode.cm, std/mljson/decode_seq.cm, std/mljson/score.cm, tools/ml_golden_export.py, prototype/tests/mljson_parity.rs

`std/mljson` is a layer-3 standard library subpackage (`depends = ["std", "crypto"]`, `shared = ["std"]`, `exposes = ["*"]`) that verifies and decodes small (`< 16384` bytes) SHA-256-sealed JSON ML model envelopes into `std/mlscore` `Model` instances or validated sequence/conformal parameter tables. It uses `layer = 3` to satisfy package layering rule `E1504` against `std/crypto` (`layer = 2`).

## 1. Module Architecture

Because `--from-mir` C codegen (`prototype/src/cgen_mir.rs`) currently rejects programs that load `@foreign` declarations without stand-in bodies (`fn:foreign` in `std/crypto/crypto.cm`), `std/mljson` separates pure decoding/scoring from cryptographic verification:

- `std/mljson/pure.cm` (with internal helpers `decode.cm`, `decode_seq.cm`, `score.cm`): zero `Foreign[Crypto]` dependencies. Imports only `std` modules (`std.data`, `std.jsonstream`, `std.jsondecode`, `std.mlscore`, `std.num`, `std.audit`). Runs identically on both the Caiman interpreter and `--run-c --from-mir`.
- `std/mljson/loader.cm`: imports `std.crypto.crypto`, `std.audit`, `std.data`, `std.mlscore`, and `pure`. Provides SHA-256 verification (`sha256` + `ct_equal`) and `std/audit` `au_entry_seal` record sealing on `--run-c`.

All functions comply with `[limits]`: `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500` (and cognitive complexity `<= 15`, 0 lint findings under `caiman-proto --lint-report`).

## 2. JSON Envelope Schema (`caiman-mljson/1`)

- **Size limit**: strictly `< 16384` bytes (`>= 16384` returns `Err(MlJsonError::SizeLimit)` before JSON decoding or hashing; empty input returns `Err(MlJsonError::JsonSyntax)`).
- **Common fields**:
  - `"schema"`: `"caiman-mljson/1"` (required)
  - `"kind"`: `"linear" | "trees" | "crf" | "fm" | "conformal"` (required)
  - `"sha256"`: 64 lowercase ASCII hex digits (optional for `mljson_parse_pure` and sidecar-verified calls; required for `mljson_verify_embedded`)
- **Strict validation**: per-kind schemas decode with `std/jsondecode` (`jd_decode(..., 1)`), rejecting unknown keys, duplicate keys, missing required fields, wrong JSON types, `NaN`/`Inf`/overflowing numbers (`1e999`, `"NaN"`), zero `scale` divisors, invalid dimensions, and cyclic tree node indices (`left <= i` or `right <= i`).

### Model Kind Payloads

1. **`linear`**: `features` (`0..=4096`), `outputs` (`1..=256`), `link` (`"identity"`, `"sigmoid"` iff `outputs == 1`, `"softmax"` iff `outputs >= 2`), `weights` (row-major `outputs * features` floats), `bias` (`outputs` floats), optional `center` (`features` floats), optional `scale` (`features` non-zero floats). Adapts directly to `std/mlscore` `Model`.
2. **`trees`**: `features`, `outputs`, `link`, optional `compare` (`"f64"` default or `"f32"`), `base` (`outputs` floats), `trees` (array of `{"output": Int, "nodes": Int}`), `nodes` (array of `{"leaf": Bool, "val": Float, "feature"?: Int, "op"?: "lt"|"le", "left"?: Int, "right"?: Int, "miss"?: "l"|"r"}`). Adapts directly to `std/mlscore` `Model`, applying `ml_f32_round` to split thresholds when `compare == "f32"`.
3. **`crf`**: `num_labels` (`K`, `1..=64`), `num_features` (`F`, `0..=256`), `start` (`K`), `end` (`K`), `transitions` (`K * K`), `emissions` (`K * F`), optional `bias` (`K`). Scored via `mljson_crf_viterbi`.
4. **`fm`**: `features` (`F`, `1..=2048`), `rank` (`k`, `0..=64`), optional `link` (`"identity"` | `"sigmoid"`), `bias` (scalar `Float`), `weights` (`F`), `factors` (`F * k`). Scored via `mljson_fm_score`.
5. **`conformal`**: `mode` (`"regression"` | `"classification"`), `alpha` (`0 < alpha < 1`), `qhat` (`>= 0`), `num_classes` (`1` for regression, `2..=256` for classification), optional `class_thresholds` (`num_classes` non-negative floats for classification). Scored via `mljson_conformal_interval` and `mljson_conformal_set`.

## 3. SHA-256 Verification and `std/audit` Seal Hook

- **Sidecar verification** (`mljson_verify_and_parse(raw, expected_sha256)`, `mljson_verify_hex_and_parse(raw, expected_hex)`): computes `sha256(raw)` via `std/crypto` and compares against the 32-byte digest using `ct_equal`. Any 1-bit difference in payload or digest returns `Err(MlJsonError::BadHash)`. When `expected_sha256` is empty, delegates to embedded verification.
- **Embedded verification** (`mljson_verify_embedded(raw)`): locates the top-level `"sha256"` 64-byte lowercase hex string via `std/jsonstream`, replaces those 64 bytes with `'0'` (`0x30`), computes `sha256(masked)`, and checks `ct_equal` against the decoded 32-byte embedded digest.
- **Audit hook** (`mljson_audit_entry`, `mljson_audit_seal_entry`, `mljson_verify_and_audit_seal`): constructs an `AuEntry` (`std/audit`) binding the model digest tail into `input_digest`, computes `au_digest_input(prev32, au_entry_body_w(entry, label))`, hashes with `sha256`, and seals via `au_entry_seal`. Verified end-to-end with `au_vs_new(false)` and `au_feed_w`.

## 4. Public Types and APIs

- `enum MlJsonError`: `BadHash`, `SizeLimit`, `JsonSyntax`, `JsonSchema`, `BadDimension`, `InvalidNumber`, `UnsupportedKind`, `CryptoUnavailable` (no `CryptoError` exposed across package boundary, satisfying `E1505`).
- `enum MlJsonKind`: `Linear`, `Trees`, `Crf`, `Fm`, `Conformal`.
- `unique type MlJsonBundle`: validated bundle representation.
- `struct ConformalInterval { lo: Float, hi: Float }`.
- Pure APIs (`std.mljson.pure`): `mljson_parse_pure`, `mljson_to_mlscore_model`, `mljson_crf_viterbi`, `mljson_fm_score`, `mljson_conformal_interval`, `mljson_conformal_set`, `mljson_kind`, `mljson_features`, `mljson_outputs`, `mljson_parse_hex32`, `mljson_prepare_embedded_hash`, `mljson_audit_entry`, `mljson_err_from_code`.
- Crypto/Audit APIs (`std.mljson.loader`): `mljson_sha256_bytes`, `mljson_verify_and_parse`, `mljson_verify_hex_and_parse`, `mljson_verify_embedded`, `mljson_audit_seal_entry`, `mljson_verify_and_audit_seal`.

## 5. Verification and Parity Measurements

Run via `cargo test --test mljson_parity -- --nocapture` using `tools/ml_golden_export.py --seed 2382` (Python 3 stdlib reference) under ASan + UBSan + LSan (`detect_leaks=1`) and `-ffp-contract=off`:

- `t1_sha256_verify_accepts_and_rejects_under_asan_lsan`: all 10 valid `< 16 KB` sealed fixtures pass both sidecar and embedded SHA-256 verification; all 13 negative fixtures plus edge boundaries (empty input, 31-byte digest, exact `16384` bytes) return the expected `MlJsonError` variants with 0 panics and 0 sanitizer findings.
- `t2_audit_entry_seal_hook_roundtrip_and_tamper`: 5 sealed model-load audit records chain and verify cleanly through `std/audit` `au_vs_new(false)` + `au_feed_w`; 1-bit tampered audit record triggers `AU_E_HASH` (`1`); tampered model returns `BadHash` before sealing.
- `t3_pure_parity_interpreter_and_from_mir_c`: across all 10 models and 29 golden rows, Caiman interpreter and `--run-c --from-mir` produce byte-equal output; 67 exact checks (linear identity, tree margins including `compare: "f32"` and `NaN` routing, FM identity, CRF Viterbi integer label paths, Conformal intervals & classification masks) have `max_diff == 0`; 24 IEEE-754 `Float` link outputs (`sigmoid`, `softmax`, FM sigmoid, CRF score) have `max_ulp == 1` (`<= 4` ULP limit).
- `t4_malformed_and_bounds_never_panic_from_mir`: all 10 non-tamper negative fixtures and runtime dimension/NaN bounds produce identical typed errors on both interpreter and `--run-c --from-mir` with 0 panics and 0 sanitizer findings.
