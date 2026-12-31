# std/kms, std/kms_gcp, and std/kms_aws: Stage-F2 KEK/DEK envelope encryption, key-committing AEAD, bounded LRU cache, cloud KMS backends, and GDPR Art. 17 crypto-shredding

Status: current
Area: spec
Covers: std/kms/caiman.toml, std/kms/cm_kms.c, std/kms/kms_http.cm, std/kms/kms.cm, std/kms_gcp/caiman.toml, std/kms_gcp/kms_gcp.cm, std/kms_aws/caiman.toml, std/kms_aws/sigv4.cm, std/kms_aws/credentials.cm, std/kms_aws/kms_aws.cm, prototype/tests/kms_pkg.rs, prototype/tests/kms_gdpr_shredding.rs, prototype/tests/kms_aws_pkg.rs

`std/kms/` (`layer = 4`, `depends = ["std", "crypto", "tls"]`, `shared = ["std", "crypto"]`, `B-2468`..`B-2470`) and `std/kms_gcp/` (`layer = 5`, `B-2471`), verified end-to-end against `broker/s1` and `std/streamstore.cm` (`B-2472`), provide two-tier KEK/DEK envelope encryption, Stage-F2 auto-cleansed in-memory key and plaintext handles, key-committing extended-nonce AEAD (`CMKMS1`), an opt-in process-wide bounded LRU DEK cache, local and remote KMS backends (`LocalHsmMock`, `TestEnvelopeStore`, HashiCorp Vault Transit, AWS KMS SigV4, and GCP Cloud KMS over OAuth2 M2M), and GDPR Art. 17 cryptographic erasure at `+0` keywords, `+0` contextual words, and `+0` error codes.

Design and threat model: `docs/design/ENTERPRISE_AUTH_KMS_AND_CAPABILITY_AUTHZ_SPEC.md` section 6 and `docs/reviews/AUTH_KMS_THREAT_MODEL_AND_ADVERSARIAL_REVIEW.md`.

## 1. Stage-F2 handle custody and opaque configuration (`B-2468`)

- **Stage-F2 foreign resource handles (`Foreign[Kms]`):** `Dek`, `KmsClient`, `KmsSecret`, and `PlaintextBytes` are `@foreign` `resource type`s whose C closers (`cm_kms_dek_free`, `cm_kms_client_free`, `cm_kms_secret_free`, `cm_kms_pt_free`) execute `OPENSSL_cleanse` before `free` on `.close()`, `with` exit, `?` early return, and riverflow cancellation unwind:
  - Leaving any handle unclosed fails compilation with `E0107`.
  - Passing an unnamed Stage-F2 handle temporary across a `Suspend` call argument fails with `E0119` (while named `with` bindings cleanse via `on_unwind` on riverflow cancellation).
  - Sending any handle across `spawn` or `Channel` fails with `E0403` (`!Send`).
  - Storing handles in structs/`Vec`s, constructing literals, or comparing with `==` fails with `E1505`.
- **Opaque metadata types (`E0706`) with zero embedded secrets:** `KmsConfig`, `WrappedDek`, and `EncryptedPii` are `opaque` `unique type`s (`E0706` outside `std/kms`). `KmsConfig` holds zero secret tokens or cloud keys; Vault tokens and AWS secret keys enter solely through `kms_secret_from_bytes(raw: var Bytes)` (which wipes `raw` unconditionally on both `Ok` and `Err`) into `KmsSecret` -> `kms_client_open_authed`.

## 2. `CMKMS1` wire layout, nonce-reuse bounds, and branchless key commitment (`B-2468`)

All multi-byte lengths in `EncryptedPii` are big-endian, with single-frame `0 <= ct_len <= 1,048,576` (`1 MiB`, supporting `ct_len == 0` without calling `secret_new(0)`):

- **Header (`72` bytes fixed prefix):** `"CMKMS1"` (`6 B`) || `version = 1` (`1 B`) || `alg_id` (`1 B`) || `subject_key_id` (`32 B` pseudonymous, zero PII) || `kek_id_hash` (`32 B`).
- **`alg_id = 1` (`KmsAlg::Aes256GcmHkdf`, `156 B` total overhead):** `32 B` random `salt` + `32 B` `commit_tag` + `4 B` `ct_len` + `ct` + `16 B` GCM tag. `AAD = header[0..104] || context_aad`. `HKDF-SHA256(DEK, salt32, "CAIMAN-KMS-V1" || AAD, 64)` derives `enc_key = okm[0..32]` (`AES-256-GCM` with `nonce = 0`, birthday collision bound $q \approx 2^{112.5}$) and independent `commit_key = okm[32..64]` (`commit_tag = HMAC-SHA256(commit_key, AAD)`).
- **`alg_id = 2` (`KmsAlg::XChaCha20Poly1305`, `148 B` total overhead):** `24 B` random `nonce` + `32 B` `commit_tag` + `4 B` `ct_len` + `ct` + `16 B` Poly1305 tag. `AAD = header[0..96] || context_aad`. `enc_key = cm_hchacha20(DEK, nonce24[0..16])` ($q \approx 2^{80.5}$), and `commit_tag = cm_blake2b_keyed(DEK, "CAIMAN-KMS-COMMIT-V1" || AAD, 32)`.
- **Branchless constant-time verification:** `cm_kms.c` always evaluates both `CRYPTO_memcmp(commit_tag, expected_commit, 32)` and full AEAD decryption/tag verification without short-circuiting, cleanses output and subkey buffers on any failure, and returns `Err(KmsError::IntegrityFailed)`.

## 3. Process-wide bounded LRU DEK cache (`B-2469`)

- `cache_ttl_ms = 0` (the default) disables DEK caching completely.
- When enabled via `kms_config_with_cache(cfg, cache_ttl_ms, max_entries)` (`cache_ttl_ms > 0`), `cm_kms.c` maintains a mutex-synchronized process-wide LRU table bounded by `max_entries`, keyed by `(endpoint_hash, kek_id_hash, subject_key_id, sha256(wrapped_ciphertext))` (with subject eviction matching `subject_key_id` across all versions) and driven strictly by Caiman-passed `now_mono_ms = monotonic_ms()` (`--test-clock` deterministic, overflow-guarded at `INT64_MAX`).
- `kms_evict_subject`, `kms_shred_subject` (invalidating across every `KmsClient` handle on the pod), LRU capacity eviction, expired-entry checks (`now_mono_ms >= expires_at`), `KmsClient.close()`, and `term_signal()` shutdown drain each wipe 32-byte DEK slots via `OPENSSL_cleanse`.

## 4. Local test seams and remote KMS backends (`B-2468`, `B-2470`, `B-2471`)

- **`LocalHsmMock` (`--engine c`):** In-process KEK/wrap table inside `cm_kms.c` exercising real OpenSSL AEAD/KDF and `OPENSSL_cleanse` paths, including `kms_shred_subject` -> `Err(KmsError::KeyShredded)`.
- **`TestEnvelopeStore` (`--engine both`, `--seed`):** Explicitly marked non-cryptographic pure-Caiman stand-in enabling deterministic `--seed` interpreter and C fault-injection simulations.
- **HashiCorp Vault Transit & AWS KMS (`std/kms`, `layer = 4`, `B-2470`):** HTTPS `POST` over `std/http` + `std/tls` (`SSL_VERIFY_PEER`), including AWS Signature Version 4 canonical request, string-to-sign, and intermediate signing-key `OPENSSL_cleanse` verified against published AWS SigV4 vectors. HTTP `429`, `5xx`/TLS failures, and `401`/`403` map cleanly to `RateLimited`, `BackendUnavailable`, and `AuthFailed`, wiping `secret_new` TLS/HTTP/JSON buffers across both `Ok` and `Err` paths.
- **GCP Cloud KMS (`std/kms_gcp`, `layer = 5`, `B-2471`):** Layered strictly above `kms` (`4`) and `auth_client` (`4`) (`E1504`), driving `:encrypt` and `:decrypt` over TLS authenticated with `std/auth_client` OAuth2 M2M tokens; AAD mismatches and destroyed key versions map deterministically to `KmsError::IntegrityFailed` and `KmsError::KeyShredded`.

## 5. GDPR Art. 17 crypto-shredding over `broker/s1` and `CMSNAP01` (`B-2472`)

Verified in `prototype/tests/kms_gdpr_shredding.rs` without modifying `broker/s1/`:

1. **WAL, CRC-32C, sparse index, and 2-of-3 `HW` invariance:** Executing `kms_shred_subject` mutates only `std/kms`; closed and open `broker/s1` WAL segment bytes, WAL `crc32c`, Kafka v2 batch `crc32c`, sparse index entries, and 2-of-3 quorum `HW` remain byte-for-byte unchanged while unwrapping shredded records deterministically returns `Err(KmsError::KeyShredded)`.
2. **`snap.<event>` compaction non-resurrection:** Copy-forward compaction over pseudonymous Kafka record keys copies opaque `EncryptedPii` bytes verbatim across segment deletion without decrypting or resurrecting erased subject data.
3. **`CMSNAP01` (`std/streamstore.cm`) two-generation ping-pong invariant:** `ss_pick` and `ss_snap_decode` succeed unchanged after `kms_shred_subject`, and migrating an unencrypted store writes two consecutive encrypted generations (`snapshot.0` and `snapshot.1`) with `.tmp` unlinked so neither ping-pong slot retains plaintext PII.
4. **Residual operational limits:** Effective erasure remains bounded by external KMS soft-delete windows, offline key backups, cross-pod LRU eviction propagation when `cache_ttl_ms > 0`, ciphertext length/metadata visibility, and `rt_str` non-zeroing drops when callers materialize `Classified[Str]` via `kms_open_pii_str` instead of `PlaintextBytes` or `kms_open_pii_into` (`docs/reviews/AUTH_KMS_THREAT_MODEL_AND_ADVERSARIAL_REVIEW.md` section 4).

## 6. Layer-5 `std/kms_aws`: pooled `std/httpsclient` AWS KMS, SigV4 + STS, and `OPENSSL_cleanse` custody (`B-2536`)

- **Layer-5 manifest & zero-FFI isolation (`std/kms_aws/caiman.toml`):** Layered strictly above `std/kms` (`layer = 4`) and `std/httpsclient` (`layer = 3`) (`layer = 5`, `depends = ["std", "crypto", "httpsclient", "kms"]`, `E1504` on layer violations), with `0` `@foreign` declarations and `opaque = ["KmsAwsClient", "AwsIamCredentials"]` (`E0706` outside `std/kms_aws`).
- **Opaque credential custody & zero-SDK chain (`std/kms_aws/credentials.cm`):** `AwsIamCredentials` is an opaque `unique type` closed explicitly via `kms_aws_creds_close` (`OPENSSL_cleanse` / `wipe()` on `secret_key` and `session_token`), matching `std/kms_gcp`. `kms_aws_creds_new`, `kms_aws_creds_new_expiring`, and `kms_aws_creds_resolve` unconditionally `wipe()` all caller `var Bytes` secret arguments on both `Ok` and `Err`. `kms_aws_creds_resolve` resolves in order:
  1. Explicit environment inputs (`env_access_key_id` + `env_secret_key` + optional `env_session_token`).
  2. EKS IRSA Web Identity STS (`AssumeRoleWithWebIdentity` over `HttpsClient` using `https_split_deadline`, wiping JWT and response buffers).
  3. ECS Task Metadata (`ecs_full_uri` or `ecs_base_url_https` + `ecs_relative_uri`) gated by fail-closed `kms_aws_is_loopback_ecs_url` (accepts only `https://127.0.0.1[:port]/...` or `https://localhost[:port]/...`, rejecting plain `http://`, userinfo, and any non-loopback host).
  4. Shared INI credentials profile (`[default]` or `profile_name`), wiping the file buffer immediately after extracting secrets.
- **Deterministic AWS SigV4 + STS (`std/kms_aws/sigv4.cm`):** Implements `AWS4-HMAC-SHA256` canonical requests, header canonicalization/sorting (including lexicographically sorted `x-amz-security-token` when STS session tokens are present), and the 4-step `hmac_sha256` key chain (`kSecret`, `kDate`, `kRegion`, `kService`, `kSigning`, `Authorization` buffer) inside `secret_new` buffers with immediate `wipe()`.
- **Pooled `HttpsClient`, `EncryptionContext` binding, & fault mapping (`std/kms_aws/kms_aws.cm`):**
  - `kms_aws_client_open`, `kms_aws_client_open_endpoint` (HTTP/1.1), and `kms_aws_client_open_h2` (HTTP/2) open a pooled `HttpsClient` (`max_per_host = 4`, `idle_ttl_ms = 60000`, `follow_redirects = false`, mandatory X.509 + SNI verification, `https_split_deadline`), exposing `kms_aws_last_reused` (`resp.reused == true`) and explicit `kms_aws_client_close`. Both HTTP/1.1 and HTTP/2 pooled keep-alive reuse with full SigV4 + STS headers (`Authorization` + `x-amz-security-token`) and envelope seal/open are verified end-to-end.
  - `kms_aws_generate_data_key` (writing `CMWDK1` bytes to `out_wrapped_wire` and returning Stage-F2 `Dek`), `kms_aws_generate_wrapped_dek`, `kms_aws_decrypt`, `kms_aws_encrypt`, `kms_aws_seal_envelope` (`KmsAwsSealedEnvelope`), and `kms_aws_open_envelope` bind `"EncryptionContext":{"subject_key_id":"<hex32>"}`, check `subject_key_id`, `kek_id_hash`, and `KmsAlg` in constant time (`ct_equal`) before dialing KMS, and wipe base64 `Plaintext` and secret buffers via `wipe()` on `Ok`, `Err`, and cancellation.
  - Bounded cooperative jittered retries (`max_retries = 2` using `monotonic_ms()` + `yield()`) handle transient `429`/`ThrottlingException`/`5xx`/`ResponseTimeout`, while mapping `429`/`ThrottlingException` -> `RateLimited`, `400` `KMSInvalidStateException`/`DisabledException`/`NotFoundException`/`PendingDeletion` -> `KeyShredded`, `InvalidCiphertextException` or `ct_equal` mismatch -> `IntegrityFailed`, `401`/`403`/`AccessDeniedException`/`ExpiredTokenException`/`UnrecognizedClientException`/`InvalidSignatureException` -> `AuthFailed`, and transport/TLS/5xx errors -> `BackendUnavailable` (verified in `prototype/tests/kms_aws_pkg.rs`).
