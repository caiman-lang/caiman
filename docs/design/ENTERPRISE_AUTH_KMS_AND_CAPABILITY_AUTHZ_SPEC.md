# Enterprise Authentication, Capability Authorization, and KMS Envelope Encryption / Crypto-Shredding (`std/auth`, `std/authz`, `std/kms`)

Status: draft
Area: stdlib
Covers: std/caiman.toml, std/crypto/crypto.cm, std/crypto/cm_crypto.c, std/classified.cm, std/audit.cm, std/acl.cm, std/streamstore.cm, std/tls/tls.cm, std/httpnet.cm, std/jsondecode.cm, docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md, docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md

> **Authority & Syntax Note:** Governed by `DECISIONS.md` and `docs/design/ARCHITECTURE.md` (`G1`–`G8`). Code examples use current prototype Caiman syntax (`unique type`, `static`, `impl Error for E { code: ..., retryable: false, personal: false }`, `channel(cap, Block)`, `borrow T`, `var T`); `GRAMMAR.ebnf` v1 migration spellings (`unique struct`, `const`, `const code: Str`) are mechanical equivalents (`docs/spec/SYNTAX.md` §4). All unmeasured latency/throughput figures are explicitly marked `(unverified)`.

---

## 1. Glossary for the Owner

- **PASETO (`v4.local` / `v4.public`):** Platform-Agnostic Security Tokens. Unlike JWT, PASETO puts the exact cryptographic suite in the version prefix (`v4.local.` for shared-key authenticated encryption, `v4.public.` for public-key signatures) so a token header cannot trick the verifier into switching algorithms.
  - **`v4.local`:** Symmetric mode (shared secret key). Uses raw `XChaCha20` encryption plus keyed `BLAKE2b-256` authentication (Encrypt-then-MAC) over the header, nonce, ciphertext, footer, and implicit assertion. Only services that hold the symmetric key can read or forge it.
  - **`v4.public`:** Asymmetric mode (public/private key pair). Uses `Ed25519` signatures so an identity provider signs with a private key and any service verifies with the public key without sharing a secret.
- **JWT / OIDC (JSON Web Token / OpenID Connect):** A widely used three-part token format (`header.payload.signature` in URL-safe base64 without `=` padding). OIDC builds standard identity claims (`iss`, `sub`, `aud`, `exp`, `nbf`, `iat`, `jti`) and key discovery (`JWKS`) on top of JWT.
- **`alg: none` & Key Confusion Attacks:** Classic JWT parser bugs where an attacker edits the untrusted token header. In `alg: none`, the attacker sets `"alg":"none"` and strips the signature, fooling parsers that trust the header. In **key confusion**, the attacker changes `"alg":"RS256"` to `"alg":"HS256"` and signs the token using the server's *public* RSA/Ed25519 key as an HMAC symmetric secret.
- **JWKS (JSON Web Key Set):** A JSON endpoint (usually `/.well-known/jwks.json`) where an identity provider publishes its current public verification keys tagged by key ID (`kid`) so services can rotate keys without downtime.
- **OAuth2 M2M Client Credentials:** Machine-to-machine authentication (`grant_type=client_credentials`) where a backend service authenticates directly to an authorization server using a client secret or signed client assertion to obtain a short-lived access token.
- **Opaque Capability Witness:** A Caiman value whose type is listed in `opaque = [...]` in `caiman.toml`. Outside its defining package (`std/authz`), callers cannot construct it, read its fields, or mutate it (`E0706`). Functions require it as a parameter (`cap: borrow Capability`) so the compiler refuses any call path that skipped authorization.
- **RBAC / ABAC:** Role-Based Access Control (permissions tied to named roles such as `Admin` or `Auditor`) combined with Attribute-Based Access Control (runtime predicates on request attributes such as `tenant_id`, `env`, `clearance`, or `author_id != approver_id` separation of duties).
- **KEK / DEK Envelope Encryption:** Two-tier key hierarchy. A **DEK** (Data Encryption Key) encrypts actual user records; a **KEK** (Key Encryption Key) stays inside a hardware/cloud KMS (Vault, AWS KMS, GCP KMS) and only wraps (encrypts) and unwraps (decrypts) DEKs.
- **Crypto-Shredding (GDPR Art. 17):** Erasing a user's personal data in append-only logs by destroying that subject's DEK in the KMS rather than rewriting historical log files. Once the DEK is gone, the stored ciphertext becomes cryptographically unrecoverable noise.
- **WAL / `CMSNAP01`:** Write-Ahead Log (`broker/s1` immutable replicated segment files protected by CRC-32C checksums and High-Watermark offsets) and Caiman's binary snapshot frame (`std/streamstore.cm`, 80-byte header + CRC-32C + state bytes alternating across `snapshot.0` and `snapshot.1`).
- **Birthday Bound:** The collision threshold where random nonces begin repeating with significant probability (~`2^(b/2)` messages for a `b`-bit nonce). For 96-bit random `AES-256-GCM` nonces (`b = 96`), the safe ceiling is around `2^32` messages; exceeding it leaks the authentication key and plaintext XOR.

---

## 2. Scope, Language Surface Budget (`+0`) & Package Layer DAG

### 2.1 Scope & Non-Goals

**In scope:**
1. Hardened cryptographic FFI additions (`Ed25519`, `ES256`, `RS256`, `XChaCha20` + keyed `BLAKE2b-256`, `AES-256-GCM`, `XChaCha20-Poly1305`, `HKDF-SHA256`) enforcing `RT3-15` empty-slice sentinels and `OPENSSL_cleanse` on error paths.
2. `std/auth` (offline PASETO v4 + hardened JWT/OIDC verification, bounded zero-alloc claims parser, `Classified[Str]` identity protection, bounded `jti` replay ring) and `std/auth_client` (JWKS background key-ring cache and OAuth2 M2M client-credentials flow over `std/httpsclient` `B-2419`).
3. `std/authz` (`opaque` capability witnesses, RBAC + ABAC + tenant-isolation policy evaluation, fail-closed synchronous `std/audit` ACK coupling).
4. `std/kms` (KEK/DEK envelope encryption, Stage-F2 `Dek` handle with `OPENSSL_cleanse` unwind, `LocalHsmMock`/`TestEnvelopeStore`, Vault Transit, AWS KMS) and `std/kms_gcp` (GCP Cloud KMS over `std/auth_client`), plus GDPR Art. 17 crypto-shredding over `broker/s1` WAL and `CMSNAP01` snapshots.

**Non-goals:**
- No custom cryptographic math written in Caiman; all primitives delegate to OpenSSL `libcrypto` or `caiman.lock`-pinned audited C (`HChaCha20` + `BLAKE2b-256`).
- No JWT `alg: none`, JWE decryption, `jku`/`x5u` remote key fetching, or OAuth2 browser/PKCE redirect flows in v1.
- No compiler change to `Classified[T]` (`Classified[Bytes]` remains `E1401` on `main` unless `O1` is later reversed).
- No distributed consensus for per-pod `jti` replay rings (cross-pod idempotency uses `std/postgres` / `broker/s1` fencing).

### 2.2 Proof of `+0` Language Surface Budget & `G1`–`G8` Preservation

Measured against `tools/complexity_ratchet.py --print` and `tools/layers/complexity_counts.tsv` on `origin/main` (`c2640f500`):

| Metric | Current (`main`) | Cap | Delta (`std/auth`, `authz`, `kms`) | Evidence / Mechanism |
|---|---|---|---|---|
| Reserved keywords (`parser.rs` `KEYWORDS`) | `30` | `35` | **`+0`** (`30`) | Uses only existing `fn`, `pub`, `struct`, `enum`, `resource`, `impl`, `with`, `match`, `spawn`, `let`, `var`, `discard`. |
| Contextual words (`tools/layers/contextual_words.txt`) | `13` | `10` (debt) | **`+0`** (`13`) | Uses only existing `unique`, `type`, `borrow`, `own`, `closes`, `on_unwind`, `self`. |
| Loader directives (`loader.rs` `DIRECTIVES`) | `1` (`import`) | — | **`+0`** (`1`) | Standard `import std.auth;` resolution. |
| Grammar productions (`GRAMMAR.ebnf`) | `127` | — | **`+0`** (`127`) | Uses existing Stage-F1/F2 `@foreign(...)` attributes and `opaque = [...]` manifest lists. |
| Error codes (`docs/spec/ERROR_CODES.md`) | `99` | `120` | **`+0`** (`99`) | All compile-time security guarantees reuse existing `E01xx`–`E15xx` codes (§2.4). |
| Warning codes (`docs/spec/ERROR_CODES.md` + lint sources) | `15` | `40` | **`+0`** (`15`) | No new compiler lints. |
| Core guarantees `G1`–`G8` (`docs/design/ARCHITECTURE.md` §4) | `8` | `8` | **`+0` weakening** | `G1` (`unique`/`borrow`/F2 close), `G2` (`!Send` F2 handles `E0403`, single-owner riverflow cache), `G3` (explicit `Net`, `Clock`, `Suspend`, `Foreign[*]`), `G4` (`Result[E, T]` + `?`), `G5` (`Classified[Str]` non-`Loggable` `E0406`), `G6` (`opaque` + `shared` `E0706`/`E1505`), `G7` (bounded loops + F2 `on_unwind` + `E0119`), `G8` (unchanged). |

### 2.3 Package Layer DAG & `caiman.toml` Manifests

Under `prototype/src/pkg.rs` (`E1504`), a package at `layer = N` may depend only on packages at `layer < N`, and exposed signatures cannot name types from another package unless that package is listed in `shared` (`E1505`). Keeping offline verification at `layer = 3` (`std/auth`) and network clients at `layer = 4` (`std/auth_client`, `std/kms`) avoids pulling `Net`/`Tls`/`Dns` into pure verification paths (see `O4`), while placing GCP KMS in `std/kms_gcp` at `layer = 5` keeps `std/kms` free of any dependency on `std/auth_client`.

```
Layer 1:  std  (std/caiman.toml: audit, classified, acl, http, jsondecode, streamstore, sync, time)
            ├──> Layer 2: std/crypto  ([foreign.Crypto], link="crypto")
            ├──> Layer 2: std/tls     ([foreign.Tls], link=["ssl","crypto"])
            └──> Layer 2: std/dns     (B-2409, pure/UDP RFC 1035 resolver)
                    └──> Layer 3: std/httpsclient  (B-2419, depends=["std","tls","dns"], SSL_VERIFY_PEER on)
            ┌──> Layer 3: std/auth    (depends=["std","crypto"], [foreign.Auth], offline PASETO/JWT/claims/replay)
            │       ├──> Layer 4: std/auth_client  (depends=["std","crypto","httpsclient","auth"], JWKS + OAuth2 M2M)
            │       └──> Layer 4: std/authz        (depends=["std","crypto","auth"], RBAC/ABAC/tenant + AuditSink)
            └──> Layer 4: std/kms     (depends=["std","crypto","httpsclient"], [foreign.Kms], KEK/DEK + shred)
                    └──> Layer 5: std/kms_gcp      (depends=["std","kms","auth_client"], GCP Cloud KMS over M2M)
            └──> Layer >= 5 / main: Domain / Repository / Broker Apps (compose std/authz + std/kms / std/kms_gcp)
```

*(Note: If `O4` selects a unified single-package `std/auth` containing JWKS/OAuth2 HTTP clients directly, `std/auth` moves to `layer = 4` behind `std/httpsclient` at `layer = 3`, `std/authz` shifts to `layer = 5`, `std/kms` stays at `layer = 4`, and `std/kms_gcp` shifts to `layer = 5` depending on unified `std/auth` + `std/kms`.)*

Exact `caiman.toml` layout (relative to `std/`):

**`std/crypto/caiman.toml` (existing `layer = 2`, extended exports):**
```toml
package = "crypto"
layer = 2
exposes = [
    "CryptoError", "sha256", "hmac_sha256", "random_bytes", "ct_equal", "wipe",
    "secret_new", "secret_append",
    "ed25519_verify", "ecdsa_p256_verify", "rs256_verify",
    "xchacha20_xor", "blake2b256_keyed", "blake2b_keyed", "hkdf_sha256",
    "aes256_gcm_seal", "aes256_gcm_open",
    "xchacha20_poly1305_seal", "xchacha20_poly1305_open"
]
[foreign.Crypto]
link = "crypto"
header = "openssl/evp.h"
c_sources = ["cm_crypto.c", "vendor/hchacha20_blake2b.c"]
```
*(All files under `std/crypto/vendor/` — including `vendor/hchacha20_blake2b.h` and `vendor/hchacha20_blake2b.c` — are pinned by `std/crypto/caiman.lock` per `E1502`, `docs/spec/PACKAGES.md`. `cm_auth.c` and `cm_kms.c` include `"../crypto/vendor/hchacha20_blake2b.h"` and link against `std/crypto`'s compiled object symbols.)*

**`std/httpsclient/caiman.toml` (planned `B-2419`, `layer = 3`):**
```toml
package = "httpsclient"
layer = 3
depends = ["std", "tls", "dns"]
shared = ["std"]
exposes = ["HttpsClientError", "HttpsResponse", "https_pool_new", "https_get", "https_post_form", "https_post_json"]
opaque = ["HttpsPool"]
```

**`std/auth/caiman.toml` (`layer = 3`, offline verification + Stage-F2 secret handles):**
```toml
package = "auth"
layer = 3
depends = ["std", "crypto"]
shared = ["std"]
exposes = [
    "AuthError", "VerifyAlg", "VerifyKey", "PasetoLocalKey", "ClientSecret",
    "VerifiedToken", "AuthPrincipal", "ReplayRing", "VerifyPolicy",
    "verify_key_ed25519", "verify_key_es256", "verify_key_rs256_n_e", "verify_key_paseto_v4_public",
    "verify_key_alg", "paseto_local_key_from_bytes", "client_secret_from_bytes",
    "paseto_v4_public_verify", "paseto_v4_local_open",
    "jwt_verify_token", "jwt_verify_with_kid",
    "principal_from_token", "principal_sub", "principal_sub_masked", "principal_sub_same",
    "principal_sub_reveal", "principal_sub_hmac", "principal_iss", "principal_aud", "principal_tenant",
    "principal_scopes", "principal_expires_ms",
    "replay_ring_new", "replay_ring_check_and_insert",
    "verify_policy_default"
]
opaque = ["VerifyKey", "VerifiedToken", "AuthPrincipal", "ReplayRing", "VerifyPolicy"]
[foreign.Auth]
link = "crypto"
header = "openssl/evp.h"
c_sources = ["cm_auth.c"]
```

**`std/auth_client/caiman.toml` (`layer = 4`, JWKS & OAuth2 M2M over `std/httpsclient`):**
```toml
package = "auth_client"
layer = 4
depends = ["std", "crypto", "httpsclient", "auth"]
shared = ["std", "auth"]
exposes = [
    "JwksCacheConfig", "JwksClient", "OAuthClientConfig", "OAuthTokenClient",
    "jwks_cache_config_new", "jwks_cache_start", "jwks_lookup_key", "jwks_verify_jwt", "jwks_cache_stop",
    "oauth_client_config_new", "oauth_client_new", "oauth_fetch_token_into"
]
opaque = ["JwksCacheConfig", "JwksClient", "OAuthClientConfig", "OAuthTokenClient"]
```

**`std/authz/caiman.toml` (`layer = 4`, compile-time capability witnesses & fail-closed audit):**
```toml
package = "authz"
layer = 4 # Must be strictly greater than auth.layer (E1504): layer = 4 if auth = 3, or layer = 5 if auth = 4
depends = ["std", "crypto", "auth"]
shared = ["std", "auth"]
opaque = ["Capability", "AuthProof", "PolicyStore", "SubjectRegistry", "AuditSink"]

exposes = [
    "AuthzError", "EnvStage", "AuthzRequest", "AbacRule",
    "Capability", "AuthProof", "PolicyStore", "SubjectRegistry", "AuditSink",
    "authz_audit_spawn", "authz_audit_close", "authz_proof_bind",
    "authz_policy_new", "authz_policy_load_signed", "authz_policy_allow",
    "authz_policy_set_rule", "authz_policy_epoch", "authz_policy_digest",
    "authz_registry_new", "authz_registry_load_signed", "authz_registry_upsert",
    "authz_registry_set_roles", "authz_registry_epoch",
    "authz_authorize", "authz_authorize_cross_tenant", "authz_authorize_with_deadline",
    "authz_approve", "authz_require", "authz_require_bit", "AUTHZ_RESOURCE_ANY",
    "authz_cap_perm", "authz_cap_audit_seq", "authz_cap_tenant"
]
```

**`std/kms/caiman.toml` (`layer = 4`, KEK/DEK envelope encryption & crypto-shredding):**
```toml
package = "kms"
layer = 4
depends = ["std", "crypto", "httpsclient"]
shared = ["std", "crypto"]
exposes = [
    "KmsError", "KmsBackend", "KmsConfig", "KmsClient", "Dek", "KmsSecret",
    "WrappedDek", "EncryptedPii", "PlaintextBytes", "KmsAlg",
    "kms_config_local_mock", "kms_config_vault", "kms_config_aws", "kms_config_with_cache",
    "kms_secret_from_bytes", "kms_client_open_mock", "kms_client_open_authed",
    "kms_generate_dek", "kms_unwrap_dek",
    "kms_seal_pii", "kms_open_pii_into", "kms_open_pii_bytes", "kms_open_pii_str",
    "kms_pt_len", "kms_pt_copy_into",
    "kms_shred_subject", "kms_evict_subject", "kms_envelope_key_id",
    "kms_aad_for", "kms_envelope_encode", "kms_envelope_decode"
]
opaque = ["KmsConfig", "WrappedDek", "EncryptedPii"]
[foreign.Kms]
link = "crypto"
header = "openssl/evp.h"
c_sources = ["cm_kms.c"]
```

**`std/kms_gcp/caiman.toml` (`layer = 5`, GCP Cloud KMS over `std/auth_client` M2M):**
```toml
package = "kms_gcp"
layer = 5
depends = ["std", "kms", "auth_client"]
shared = ["std", "kms", "auth_client"]
exposes = ["kms_gcp_client_open", "kms_gcp_wrap_dek", "kms_gcp_unwrap_dek"]
```

### 2.4 Reused Compiler Error Codes (`+0` New Codes)

Every security invariant in `std/auth`, `std/authz`, and `std/kms` maps directly onto existing codes in `docs/spec/ERROR_CODES.md`:

| Code | Rule | Security Property Enforced at Compile Time |
|---|---|---|
| **`E0706`** | `R-VIS-6` | Blocks forging struct literals, destructuring, `decode`, or reading/mutating fields on `opaque` types (`VerifyKey`, `VerifiedToken`, `AuthPrincipal`, `Capability`, `AuthProof`, `PolicyStore`, `SubjectRegistry`, `AuditSink`, `KmsConfig`, `WrappedDek`, `EncryptedPii`) outside their owning package (including default package `main`). |
| **`E1401`** | `R-TYP-1` / `R-SND-6` | Rejects missing or wrong-type capability witnesses (`borrow Capability`), `==`/ordering on `Classified[Str]` or any `opaque` struct containing `Classified[Str]` (`VerifiedToken`, `AuthPrincipal`, `AuthProof`, `Capability`), and unsupported `Classified[Bytes]` attempts (`prototype/src/types.rs:11680`). |
| **`E1403`** | `R-TYP-3` | Rejects calls that omit `cap: borrow Capability` or pass the wrong arity to gated repository/domain APIs. |
| **`E1407`** | `R-MAT-2` | Enforces exhaustive `match` on `VerifyAlg`, `AuthError`, `AuthzError`, `KmsError`, and `Permission`/`Role` traits so new algorithms or error causes cannot be silently ignored. |
| **`E0102`** | `R-OWN-2` | Rejects use-after-move duplication of linear `unique type` capability/key witnesses (`VerifyKey`, `AuthProof`, `Capability`). |
| **`E0107`** | `R-OWN-7` | Guarantees linear Stage-F2 handles (`PasetoLocalKey`, `ClientSecret`, `Dek`, `KmsClient`, `KmsSecret`, `PlaintextBytes`) and `resource type`s (`AuditSink`) are closed on every control-flow path (including `?` early return and `with` blocks), triggering `OPENSSL_cleanse` or graceful shutdown. |
| **`E0109`** | `R-OWN-10` | Forbids storing `Bytes` (`unique`) inside a counted `enum` variant payload (`VerifyAlg` stays a pure counted `enum`; `key_bytes: Bytes` sits inside `unique type VerifyKey`). |
| **`E0115`** | `R-MAT-3` | Forbids matching directly on `unique` or `borrow` values (explaining why `VerifyKey` splits `alg: VerifyAlg` from `key_bytes: Bytes`). |
| **`E0118`** | `R-VAR-4` | Prevents aliasing the same `Bytes` buffer as both `borrow` input and `var` output in cryptographic FFI calls. |
| **`E0119`** | `R-CAN-1` | Prevents holding an owned `Bytes`, `unique`, or `Dek` resource temporary across a `Suspend` point where cancel unwind could otherwise skip cleanup. |
| **`E0403`** | `R-SND-3` | Prevents non-`Send` Stage-F2 handles (`TlsSession`, `PasetoLocalKey`, `ClientSecret`, `Dek`, `KmsClient`, `KmsSecret`, `PlaintextBytes`) from crossing `spawn` or `Channel` boundaries (`JWKS` keeps `TlsSession` strictly inside its owner riverflow). |
| **`E0406`** | `R-SND-6` | Blocks `print`, `eprint`, `log`, `__unit`, and `__bench` on `Classified[Str]` AND on any wrapper struct holding `Classified[Str]` (`VerifiedToken`, `AuthPrincipal`, `AuthProof`, `Capability` via `holds_wrapper_in`, `prototype/src/types.rs:11701`). Note: because `print`/`eprint`/`disk_write` check `wrapper_sink` (`Classified`) while `log` checks `not_loggable` (`Bytes` + `Classified`), `opaque` structs without `Classified[Str]` (`KmsConfig`, `OAuthClientConfig`, `JwksCacheConfig`, `VerifyPolicy`, `PolicyStore`, `SubjectRegistry`) must never embed raw secret strings/keys. |
| **`E1002`** | `R-DER-2` | Blocks `disk_write` and non-derivable wire serialization on `Classified[Str]` / `AuthPrincipal` / `Capability` payloads. |
| **`E1501`** | `R-VIS-1` / `R-CTX-1` | Blocks external callers from calling private helpers or restricted `__cls_*` intrinsics (`prototype/src/pkg.rs:725`, confining `__cls_unwrap` and `__cls_audit_send` to `std/classified.cm`). |
| **`E1502`** | `R-VIS-3` / `R-CTX-2` | Rejects undeclared package dependencies, unauthorized `@foreign` declarations, or tampered/unlisted `vendor/` C files against `caiman.lock`. |
| **`E1504`** | `R-CTX-4` | Enforces the acyclic package layer DAG (`layer(dep) < layer(pkg)`). |
| **`E1505`** | `R-VIS-2` / `R-CTX-5` | Enforces anti-corruption boundaries (`shared` required for cross-package types in exposed signatures) and Stage-F1/F2 C ABI discipline (`==`, literals, struct/Vec fields, and calling `closes:` symbol directly are forbidden on F2 handles). |

---

## 3. Cryptographic FFI Primitives Extension (`std/crypto`)

### 3.1 Verified Audit of Existing Crypto & FFI Code

1. **`std/crypto/crypto.cm` & `std/crypto/cm_crypto.c`:** Currently exposes only `CryptoError { InvalidLength, Unavailable }`, `sha256`, `hmac_sha256`, `random_bytes`, `ct_equal` (`CRYPTO_memcmp`), `wipe` (`OPENSSL_cleanse` over `bytes_cap`), `secret_new`, and `secret_append`. No asymmetric signature verification, stream cipher, BLAKE2b, AEAD, or HKDF exists in `std/crypto`.
2. **`std/uds_tls/cm_uds_tls.c:911–998`:** Already demonstrates the proven Caiman FFI pattern for `EVP_aes_256_gcm()` (`cm_aes256_gcm_seal` and `cm_aes256_gcm_open` with 32-byte key, 12-byte IV, dummy non-NULL pointers for zero-length AAD/plaintext, `EVP_CIPHER_CTX_free`, `ERR_clear_error()`, and `OPENSSL_cleanse` on failure), though it sits privately inside `std/uds_tls`.
3. **`prototype/src/cgen.rs:5686–5693` & `:5880` (`ce3955500` / `B-2325`):** `gen_foreign_body` already emits non-NULL fallback pointers when `{p}.p` is NULL (`""` for `BorrowStr`, `(const uint8_t*)""` for `BorrowBytes`, and `&rt_foreign_empty_byte` for `VarBytes`). **However**, defensive C shims MUST still normalize empty slices (`if (len == 0 || !ptr) ptr = &none;`) and cleanse every output/scratch buffer with `OPENSSL_cleanse` on every `-1` / `-2` error path, because `cm_crypto.c` can also be invoked from standalone C harness drivers (`prototype/tests/crypto_ffi.rs`) and `runtime/rt_pool.h:102–120` does not zero freed `Bytes` blocks on release.

### 3.2 New Primitives Required & Shim ABI Contracts

All new functions in `std/crypto` follow the `docs/spec/STD_CRYPTO.md` / `docs/design/FFI_DESIGN.md` Stage-F1 rule: stable scalar/`borrow Bytes`/`var Bytes` parameters only, non-negative `int64_t` byte count or boolean (`0`/`1`) on success, `-1` for invalid argument/key/length, `-2` for library/verification failure, `ERR_clear_error()` on every exit, and `OPENSSL_cleanse` on any intermediate secret material or partial output on error.

| Primitive | Use Site | Caiman Wrapper (`std/crypto/crypto.cm`) | Underlying Implementation & Security Checks |
|---|---|---|---|
| **Ed25519 Verify** | `PASETO v4.public`, `JWT EdDSA` | `ed25519_verify(pk: borrow Bytes, msg: borrow Bytes, sig: borrow Bytes): Result[CryptoError, Bool] with Foreign[Crypto]` | Requires `bytes_len(pk) == 32` and `bytes_len(sig) == 64` (else `InvalidLength`). Calls `EVP_PKEY_new_raw_public_key(EVP_PKEY_ED25519, NULL, pk, 32)` + `EVP_DigestVerifyInit(mctx, NULL, NULL, NULL, pkey)` + `EVP_DigestVerify(mctx, sig, 64, msg, msgn)`. Returns `Ok(true)` iff return is `1`, `Ok(false)` on `0`, `Err(Unavailable)` on OpenSSL internal error. |
| **ES256 Verify** (`ECDSA P-256` SHA-256) | `JWT ES256` (OIDC) | `ecdsa_p256_verify(pk_uncompressed: borrow Bytes, msg: borrow Bytes, sig_raw64: borrow Bytes): Result[CryptoError, Bool] with Foreign[Crypto]` | Accepts 65-byte SEC1 uncompressed key (`0x04 \|\| X(32) \|\| Y(32)`) and 64-byte JWS raw `R(32) \|\| S(32)`. Rejects `0x04` prefix mismatch, all-zero `R`/`S`, and **non-canonical high-S (`S > n/2`)** signatures before DER-encoding `ECDSA_SIG` for `EVP_DigestVerify`. Validates curve point membership on `prime256v1` (`NID_X9_62_prime256v1`). |
| **RS256 Verify** (`RSASSA-PKCS1-v1_5` SHA-256) | `JWT RS256` (OIDC / JWKS) | `rs256_verify(n_be: borrow Bytes, e_be: borrow Bytes, msg: borrow Bytes, sig: borrow Bytes): Result[CryptoError, Bool] with Foreign[Crypto]` | Enforces **modulus bit-length `2048 <= bits(n) <= 8192`** and **`3 <= e <= 65537` odd** (rejecting `e=1`, `e=2`, oversized `e` exponentiation DoS, and `< 2048`-bit weak keys with `InvalidLength` before building RSA key). Requires `bytes_len(sig) == bytes_len(n)` (leading zeros stripped check on `n`). Uses `EVP_DigestVerifyInit(..., EVP_sha256(), ...)` with `RSA_PKCS1_PADDING`. |
| **Raw `XChaCha20` XOR** | `PASETO v4.local` | `xchacha20_xor(key: borrow Bytes, nonce24: borrow Bytes, msg: borrow Bytes): Result[CryptoError, Bytes] with Foreign[Crypto]` | Requires `key` = 32 B, `nonce24` = 24 B. Derives `subkey = HChaCha20(key, nonce24[0..16])`, constructs 16-byte OpenSSL IV `[0,0,0,0 (counter=0 LE)] \|\| [0,0,0,0] \|\| nonce24[16..24]`, runs `EVP_chacha20()`, and `OPENSSL_cleanse`s `subkey` before return. **(Not AEAD — used strictly with `BLAKE2b` MAC in `std/auth`.)** |
| **Keyed `BLAKE2b`** | `PASETO v4.local` (key split + MAC) & `std/kms` | `blake2b256_keyed(key: borrow Bytes, data: borrow Bytes)` / `blake2b_keyed(key: borrow Bytes, data: borrow Bytes, out_len: Int): Result[CryptoError, Bytes] with Foreign[Crypto]` | Supports `0 <= bytes_len(key) <= 64` and `1 <= out_len <= 64` (setting RFC 7693 §2.5 parameter block byte `0` `digest_length = out_len`: `32` for `Ak`/MAC, `56` for `v4.local` `Ek \|\| n2`, never truncated `BLAKE2b-512`). Verified against RFC 7693 & PASETO v4 test vectors. |
| **`HKDF-SHA256`** | `std/kms` per-record subkey derivation | `hkdf_sha256(ikm: borrow Bytes, salt: borrow Bytes, info: borrow Bytes, out_len: Int): Result[CryptoError, Bytes] with Foreign[Crypto]` | `1 <= out_len <= 8160` (`255 * 32`). Produces `out_len` derived bytes; `OPENSSL_cleanse`s `out` on any failure. |
| **`AES-256-GCM` Seal / Open** | `std/kms` envelope & PII AEAD | `aes256_gcm_seal(key: borrow Bytes, nonce12: borrow Bytes, aad: borrow Bytes, pt: borrow Bytes)` / `aes256_gcm_open(...)` | Reuses the exact `std/uds_tls/cm_uds_tls.c:911–998` contract (`key` 32 B, `nonce12` 12 B, 16-byte tag appended to ciphertext). Rejects invalid tags with `Unavailable` after cleansing `out`. |
| **`XChaCha20-Poly1305` Seal / Open** | `std/kms` large-scale log AEAD (`O3`) | `xchacha20_poly1305_seal(key: borrow Bytes, nonce24: borrow Bytes, aad: borrow Bytes, pt: borrow Bytes)` / `..._open(...)` | `HChaCha20(key, nonce24[0..16])` -> `subkey`, then `EVP_chacha20_poly1305()` with 12-byte nonce `0x00000000 \|\| nonce24[16..24]` and 16-byte Poly1305 tag. Cleanses `subkey` and `out` on any error. |

### 3.3 OpenSSL `1.1.1` vs `3.0+` ABI Floor & `caiman.lock` C Shims

`std/tls/cm_tls.c:19` and `std/uds_tls/cm_uds_tls.c:48` set their compile floor at OpenSSL `1.1.1` (`OPENSSL_VERSION_NUMBER >= 0x10101000L`), while the Tier-1 build host runs OpenSSL `3.6.5` (`docs/spec/STD_CRYPTO.md`). Two ABI facts govern the new primitives:

1. **OpenSSL `3.0+` Deprecations & New APIs (`0x30000000L`):**
   - `EVP_KDF_fetch(NULL, "HKDF", NULL)`, `EVP_MAC_fetch(NULL, "BLAKE2BMAC", NULL)`, and `EVP_PKEY_fromdata()` (`OSSL_PARAM_BLD`) exist only in OpenSSL `3.0+`.
   - Conversely, `EC_KEY_new_by_curve_name` / `RSA_new` / `RSA_set0_key` / `EVP_PKEY_HKDF` (`<openssl/kdf.h>`) trigger deprecation warnings on OpenSSL `3.0+` (which fail `main.rs:825` `-Werror` hardening probes if unguarded).
   - **Rule:** Every OpenSSL `3.0+`-specific call in `cm_crypto.c`, `cm_auth.c`, and `cm_kms.c` MUST either guard `#if OPENSSL_VERSION_NUMBER >= 0x30000000L` (with clean OpenSSL `1.1.1` fallbacks in `#else`) OR raise the package ABI floor to `0x30000000L` (`O2`).
2. **`HChaCha20` and Keyed `BLAKE2b` Gap in OpenSSL:**
   - OpenSSL `libcrypto` (`1.1.1` and `3.0+`) exports `EVP_chacha20()` and `EVP_chacha20_poly1305()`, **not** `HChaCha20`. OpenSSL `1.1.1` also lacks keyed variable-length `BLAKE2b` (`EVP_blake2b512` is unkeyed 512-bit only, and truncating 512-bit output violates RFC 7693 `outlen = 56` parameter-block binding).
   - Therefore, `std/crypto/vendor/hchacha20_blake2b.h` and `std/crypto/vendor/hchacha20_blake2b.c` provide a minimal, allocation-free, constant-time `cm_hchacha20` (20-round ChaCha core outputting words `[0..3, 12..15]`) and RFC 7693 `cm_blake2b_keyed` (supporting variable `1 <= outlen <= 64` including `32` and `56`) — roughly ~240 lines of self-contained C — **pinned by SHA-256 in `std/crypto/caiman.lock`** (`E1502` on any symlink or hash mismatch, `docs/spec/PACKAGES.md`), with `OPENSSL_cleanse` wiping all stack state before return.
   - Because `prototype/src/pkg.rs:562-607` (`foreign_libs` + `link_args`) and `prototype/src/main.rs:527` pass all active packages' `c_sources` together to a single `cc` invocation, `std/auth/cm_auth.c` and `std/kms/cm_kms.c` `#include "../crypto/vendor/hchacha20_blake2b.h"` and resolve `cm_hchacha20`/`cm_blake2b_keyed` directly from `std/crypto`'s compiled source without duplicating symbol definitions.

### 3.4 Mandatory `RT3-15` (`ce3955500`) C-Shim Invariants

Every C function in `std/crypto/cm_crypto.c`, `std/auth/cm_auth.c`, and `std/kms/cm_kms.c` MUST uphold four rules:
1. **Non-NULL empty-slice sentinels:** `uint8_t none = 0; if (len == 0 || !ptr) ptr = &none;` on every input buffer before passing to OpenSSL (matching `cm_crypto.c:19,31-32` and `cm_uds_tls.c:920-921`).
2. **Cleanse on every `-1` / `-2` error path:** Before returning an error status (`-1` or `-2`, or `NULL` for Stage-F2 handle constructors), `OPENSSL_cleanse` every caller-supplied output buffer (`if (out != NULL && outn > 0) OPENSSL_cleanse(out, outn);`) and every stack-local key/subkey/tag buffer (`tag`, `subkey`, `ek`, `ak`).
3. **Bounded `size_t`-to-`int` checks:** Reject any length `> INT_MAX` (or protocol cap such as `1048576` / `16384`) with `-1` before casting to OpenSSL `int` parameters.
4. **No secret bytes in `ERR` strings:** Call `ERR_clear_error()` on all error paths and return only fixed integer error codes mapped to closed Caiman error `enum` variants (no dynamic OpenSSL error strings containing token/key bytes).

---

## 4. `std/auth`: Hardened Token & Identity Verification

### 4.1 Structural Impossibility of `alg: none` & Key Confusion

In classic JWT libraries, the verifier parses an untrusted header `{"alg": ...}` and dispatches to a verification routine — which enables `alg: none` and `RS256`->`HS256` key-confusion attacks.

`std/auth` makes both classes **structurally impossible** using Caiman's type system:
1. `VerifyAlg` is a plain counted `enum` (supporting exhaustive `match` everywhere, core identity feature 1).
2. `VerifyKey` is an `opaque` `unique type` holding `alg: VerifyAlg` and `key_bytes: Bytes` (avoiding `E0109` / `E0115`, because counted `enum`s cannot carry `Bytes` payloads and `borrow` values cannot be matched directly). Outside `std/auth`, `E0706` forbids constructing `VerifyKey` directly or mutating its `alg`/`key_bytes`; callers construct keys exclusively via format-validating constructors (`verify_key_ed25519`, `verify_key_es256`, `verify_key_rs256_n_e`, `verify_key_paseto_v4_public`).
3. Symmetric `PASETO v4.local` keys NEVER share the `VerifyKey` type. They reside in a separate Stage-F2 handle `@foreign resource type PasetoLocalKey closes AuthError { }` (`E1505` forbids struct fields, literals, and `==`; `E0403` forbids `Send`; `E0107` forces close/unwind calling `OPENSSL_cleanse`). There is no `HS256` symmetric JWT variant in `VerifyAlg`.
4. Before checking any signature bytes, `jwt_verify_token` maps `VerifyKey.alg` (`verify_key_alg`) to the **single** expected `"alg"` header string (`"EdDSA"`, `"ES256"`, or `"RS256"`). Any mismatch (including `"none"` or `"HS256"`) fails immediately in constant time with `Err(AuthError::AlgMismatch)` without ever running a cryptographic primitive.

```caiman
enum VerifyAlg { Ed25519, Es256, Rs256, PasetoV4Public }

enum AuthError {
    BadKey,
    BadFormat,
    BadHeader,
    AlgMismatch,
    BadSignature,
    Expired,
    NotYetValid,
    BadIssuer,
    BadAudience,
    MissingSubject,
    ReplayDetected,
    SkewOutOfRange,
    LimitExceeded,
    CryptoFailed,
    NetworkFailed,
    TlsFailed,
    DecodeFailed
}
impl Error for AuthError { code: "auth", retryable: false, personal: false }

// opaque in std/auth/caiman.toml (E0706 outside std/auth).
// Splitting VerifyAlg out of VerifyKey avoids E0109 (enum with Bytes payload) and E0115.
unique type VerifyKey {
    alg: VerifyAlg,
    key_bytes: Bytes
}

// Symmetric key for PASETO v4.local ONLY: Stage-F2 handle (cannot be confused with VerifyKey;
// OPENSSL_cleanse + free on close(), `with` exit, `?`, or riverflow cancel unwind; !Send E0403).
@foreign(lib: Auth, reason: "frees symmetric PASETO v4.local key after OPENSSL_cleanse", closes: cm_auth_local_key_free)
resource type PasetoLocalKey closes AuthError { }

// M2M OAuth2 client secret handle: same Stage-F2 cleanse-on-unwind isolation.
@foreign(lib: Auth, reason: "frees OAuth2 client secret after OPENSSL_cleanse", closes: cm_auth_secret_free)
resource type ClientSecret closes AuthError { }
```

**Key Constructors & Secret Handle Constructors (`std/auth`):**
```caiman
pub fn verify_key_ed25519(pk: borrow Bytes): Result[AuthError, VerifyKey]
pub fn verify_key_paseto_v4_public(pk: borrow Bytes): Result[AuthError, VerifyKey]
pub fn verify_key_es256(pk_sec1_uncompressed: borrow Bytes): Result[AuthError, VerifyKey]
pub fn verify_key_rs256_n_e(n_be: borrow Bytes, e_be: borrow Bytes): Result[AuthError, VerifyKey]
pub fn verify_key_alg(k: borrow VerifyKey): VerifyAlg

@foreign(lib: Auth, reason: "copies 32-byte key into cleanse-on-close handle; wrapper calls wipe(raw_key)", symbol: "cm_auth_local_key_new")
fn _auth_local_key_raw(raw_key: borrow Bytes): Option[PasetoLocalKey] with Foreign[Auth];

@foreign(lib: Auth, reason: "copies client secret into cleanse-on-close handle; wrapper calls wipe(raw_secret)", symbol: "cm_auth_secret_new")
fn _auth_secret_raw(raw_secret: borrow Bytes): Option[ClientSecret] with Foreign[Auth];

// Consumes raw_key via `var Bytes` and unconditionally wipes it across both Ok and Err paths.
pub fn paseto_local_key_from_bytes(raw_key: var Bytes): Result[AuthError, PasetoLocalKey] with Foreign[Auth], Foreign[Crypto] {
    if bytes_len(raw_key) != 32 {
        wipe(raw_key);
        Err(AuthError::BadKey)
    } else {
        let res = _auth_local_key_raw(raw_key);
        wipe(raw_key);
        match res {
            Some(k) => Ok(k),
            None => Err(AuthError::CryptoFailed),
        }
    }
}

// Consumes raw_secret via `var Bytes` and unconditionally wipes it across both Ok and Err paths.
pub fn client_secret_from_bytes(raw_secret: var Bytes): Result[AuthError, ClientSecret] with Foreign[Auth], Foreign[Crypto] {
    let n = bytes_len(raw_secret);
    if n < 1 || n > 4096 {
        wipe(raw_secret);
        Err(AuthError::BadKey)
    } else {
        let res = _auth_secret_raw(raw_secret);
        wipe(raw_secret);
        match res {
            Some(s) => Ok(s),
            None => Err(AuthError::CryptoFailed),
        }
    }
}
```
*(In `verify_key_rs256_n_e`, `key_bytes` stores length-prefixed `u32 len(n) || n_be || e_be` after verifying `n` has no leading zero bytes, bit-length is in `[2048, 8192]`, and `e` is odd in `[3, 65537]` — rejecting oversized `e` modular-exponentiation CPU DoS vectors.)*

### 4.2 PASETO `v4.local` & `v4.public` Verification

Both PASETO v4 modes use **PAE (Pre-Authentication Encoding)** over length-prefixed pieces (`le64(count) || le64(len_0) || piece_0 || ...`) so header, nonce/ciphertext, footer, and caller-supplied `implicit_assertion` are unambiguously bound:

1. **`paseto_v4_public_verify(token: borrow Str, key: borrow VerifyKey, implicit_assertion: borrow Bytes, policy: borrow VerifyPolicy, replay: var ReplayRing): Result[AuthError, VerifiedToken] with Foreign[Crypto], Clock`**
   - Requires `verify_key_alg(key) == VerifyAlg::PasetoV4Public` (else `Err(AuthError::AlgMismatch)`).
   - Verifies exact prefix `"v4.public."`, splits optional `.footer` (at most 2 dots total), enforces total token size `<= 16384` bytes, decodes strict base64url (no `=`, no whitespace, canonical trailing bits zero).
   - Requires `bytes_len(body) >= 64`; splits `m = body[0 .. len-64]`, `sig = body[len-64 .. len]`.
   - Computes `pae(["v4.public.", m, footer, implicit_assertion])` and calls `ed25519_verify(key.key_bytes, pae, sig)` -> `Ok(true)` required (else `Err(AuthError::BadSignature)`).
   - Parses `m` as JSON claims under `VerifyPolicy` and checks `ReplayRing`.

2. **`paseto_v4_local_open(token: borrow Str, key: borrow PasetoLocalKey, implicit_assertion: borrow Bytes, policy: borrow VerifyPolicy, replay: var ReplayRing): Result[AuthError, VerifiedToken] with Foreign[Auth], Foreign[Crypto], Clock`**
   - Verifies exact prefix `"v4.local."`, optional `.footer`, and strict base64url body `>= 64` bytes (`n = body[0..32]` 32-byte nonce, `c = body[32 .. len-32]` ciphertext, `t = body[len-32 .. len]` 32-byte MAC tag).
   - Inside `cm_auth.c` (so derived symmetric subkeys `Ek` and `Ak` NEVER enter Caiman `Bytes` heap blocks):
     1. Derives 56-byte `tmp = cm_blake2b_keyed(key = k, msg = "paseto-encryption-key" || n, outlen = 56)` using RFC 7693 `digest_length = 56` (NOT truncated `BLAKE2b-512`!) -> `Ek = tmp[0..32]`, `n2 = tmp[32..56]`.
     2. Derives 32-byte `Ak = cm_blake2b_keyed(key = k, msg = "paseto-auth-key-for-aead" || n, outlen = 32)`.
     3. Computes `t2 = cm_blake2b_keyed(key = Ak, msg = PAE(["v4.local.", n, c, footer, implicit_assertion]), outlen = 32)`.
     4. Compares `CRYPTO_memcmp(t, t2, 32) == 0`; on mismatch, `OPENSSL_cleanse`s `tmp`, `Ak`, `t2`, and returns `-2` (`Err(AuthError::BadSignature)`).
     5. Decrypts `c` with `XChaCha20(Ek, n2)` into a caller `secret_new`-allocated `m_buf` and `OPENSSL_cleanse`s `tmp`, `Ak`, `t2`.
   - **No `?` before `wipe`:** Because `std/jsondecode.cm:751-785` (`jd_decode`, `o` at `:753`, `r` at `:765`) leaves `jsr` (`r`) and dynamic `slots` (`o`) unwiped in `rt_pool`, `paseto_v4_local_open` parses confidential `m_buf` via an internal zero-growth `secret_new` claims extractor (using fixed-capacity `slots` and `jsr` buffers) and calls `wipe` unconditionally on `m_buf` and all parser scratch buffers across **both `Ok` and `Err` paths** before returning. Note that the final `VerifiedToken.sub: Classified[Str]` (`rt_str`) prevents `print`/`eprint`/`log`/`disk_write`/`==` (`E0406`/`E1002`/`E1401`), while `rt_str` blocks themselves remain subject to Caiman's non-zeroing `Str` drop (`docs/spec/STD_CRYPTO.md` §5).

### 4.3 Hardened JWT / OIDC Verification (`EdDSA`, `ES256`, `RS256`)

```caiman
pub fn jwt_verify_token(
    token: borrow Str,
    key: borrow VerifyKey,
    policy: borrow VerifyPolicy,
    replay: var ReplayRing
): Result[AuthError, VerifiedToken] with Foreign[Crypto], Clock

pub fn jwt_verify_with_kid(
    token: borrow Str,
    expected_kid: borrow Str,
    key: borrow VerifyKey,
    policy: borrow VerifyPolicy,
    replay: var ReplayRing
): Result[AuthError, VerifiedToken] with Foreign[Crypto], Clock
```

Verification executes in strict fail-closed order:
1. **Bounded Token & 3-Segment Split:** Rejects `len(token) > 16384` (`LimitExceeded`), requires exact two `'.'` separators (`BadFormat`), and checks `header_b64` decoded length `<= 4096` (`LimitExceeded`).
2. **Strict Base64url No-Pad Decoder (Pure Caiman, Constant-Charset):** Accepts only `[A-Za-z0-9_-]`. Rejects `'='` padding, whitespace, invalid characters, `(len % 4) == 1`, and non-zero unused trailing bits in the final encoded quantum (`BadFormat`) so canonical encoding is enforced and signature-malleability via padding bits is blocked.
3. **Hardened Header Validation (`std/jsondecode.cm`):**
   - Decodes header JSON with a bounded 5-field schema (`alg` required `Str <= 16`, `typ` optional `Str <= 32`, `kid` optional `Str <= 128`, `crit` declared with `jd_add_strs` `flags = 1` so `"crit": null` / wrong type fails decode, `b64` optional):
   - **Algorithm Binding BEFORE Verify:** Checks `alg` matches `VerifyKey.alg` (`Ed25519` -> `"EdDSA"`, `Es256` -> `"ES256"`, `Rs256` -> `"RS256"`, and refuses `VerifyAlg::PasetoV4Public` with `AlgMismatch`). `"none"`, `"HS256"`, `"HS384"`, `"HS512"` never match any `VerifyKey.alg`.
   - **Reject `b64=false` & ANY `"crit"` Presence:** If `b64` is present and false -> `Err(AuthError::BadHeader)`. If `"crit"` is present at all — **including empty `"crit": []`**, `"crit": null`, or unrecognized extensions — reject unconditionally with `Err(AuthError::BadHeader)` (strict RFC 7515 §4.1.11 compliance).
   - **Check `expected_typ`:** When `policy.expected_typ` is non-empty (e.g., `"at+jwt"`), require header `"typ"` to be present and equal in `ct_equal` (`BadHeader` on absence or mismatch), blocking cross-token-type confusion (`id_token` accepted as `access_token`).
   - **Ignore `jku` / `x5u` / `jwk`:** Embedded or remote key pointers in untrusted headers are never fetched or trusted.
   - **Strict `kid` Validation:** In `jwt_verify_with_kid` and `jwks_verify_jwt`, `"kid"` **MUST be present and non-empty** (`1 <= len <= 128`, every byte in `[A-Za-z0-9._-]`; missing `"kid"` or invalid chars such as `/`, `..`, NUL, `%`, whitespace -> `Err(AuthError::BadHeader)`).
4. **Signature Verification:** Verifies `signing_input = token_bytes[0 .. second_dot]` against decoded `sig_bytes` using `ed25519_verify`, `ecdsa_p256_verify` (low-S enforced), or `rs256_verify` (`2048 <= bits(n) <= 8192`, `3 <= e <= 65537` odd).
5. **Claims Decode & Validation (§4.4).**

### 4.4 Bounded Zero-Alloc Claims Parser, `Classified[Str]` & `ReplayRing`

```caiman
import std.classified;

// opaque in std/auth/caiman.toml (E0706 outside std/auth)
struct VerifyPolicy {
    expected_iss: Str,
    expected_aud: Str,
    expected_typ: Str,            // "" disables typ check; e.g. "at+jwt" enforces exact header typ match
    expected_cert_sha256_hex: Str,// "" disables RFC 8705 cnf.x5t#S256 mTLS thumbprint binding
    require_nbf: Bool,
    require_jti: Bool,
    max_skew_sec: Int,            // clamped to [0, 300] by verify_policy_default
    default_jti_ttl_ms: Int       // clamped to [1000, 86400000]
}

// opaque in std/auth/caiman.toml (E0706 outside std/auth).
// unique type holding Classified[Str] (`sub`) + private 32B _sub_digest (`Bytes`),
// so `print`, `eprint`, `log`, `==`, `!=`, `<`, and `disk_write` fail at compile time
// (E0406 / E1401 / E1002 via types.rs:11701), and no unkeyed `sub` digest is exposed as Str!
unique type VerifiedToken {
    alg: VerifyAlg,
    iss: Str,
    aud: Str,
    sub: Classified[Str],
    _sub_digest: Bytes,
    jti: Str,
    tenant_id: Str,
    scopes_csv: Str,
    iat_ms: Int,
    nbf_ms: Int,
    exp_ms: Int
}

unique type AuthPrincipal {
    sub: Classified[Str],
    _sub_digest: Bytes,
    iss: Str,
    aud: Str,
    tenant_id: Str,
    scopes_csv: Str,
    expires_at_ms: Int,
    auth_method: VerifyAlg
}

pub fn verify_policy_default(expected_iss: Str, expected_aud: Str, max_skew_sec: Int): Result[AuthError, VerifyPolicy]
pub fn principal_from_token(tok: borrow VerifiedToken): AuthPrincipal
pub fn principal_sub(p: borrow AuthPrincipal): Classified[Str]
pub fn principal_sub_masked(p: borrow AuthPrincipal): Str
pub fn principal_sub_same(a: borrow AuthPrincipal, b: borrow AuthPrincipal): Bool with Foreign[Crypto]
pub fn principal_sub_reveal(p: borrow AuthPrincipal, audit: Channel[RevealEntry], actor_id: Int, object_id: Int, reason_code: Int): Result[AuditFail, Str] with Suspend
pub fn principal_sub_hmac(p: borrow AuthPrincipal, pepper: borrow PasetoLocalKey): Result[AuthError, Bytes] with Foreign[Auth], Foreign[Crypto]
pub fn principal_iss(p: borrow AuthPrincipal): Str
pub fn principal_aud(p: borrow AuthPrincipal): Str
pub fn principal_tenant(p: borrow AuthPrincipal): Str
pub fn principal_scopes(p: borrow AuthPrincipal): Str
pub fn principal_expires_ms(p: borrow AuthPrincipal): Int

pub fn replay_ring_new(cap: Int): Result[AuthError, ReplayRing]
pub fn replay_ring_check_and_insert(ring: var ReplayRing, iss: borrow Str, jti: borrow Str, ttl_ms: Int): Result[AuthError, Unit] with Foreign[Crypto], Clock
```

- **Bounded JSON Claims Decode (`std/jsondecode.cm`):** Pre-builds a reusable bounded `jd_schema` (`iss` `Str <= 256`, `aud` `Str <= 256`, `sub` `Str <= 256`, `jti` `Str <= 128`, `tenant_id` `Str <= 128`, `scope` `Str <= 1024`, `cnf_x5t` optional `Str <= 64`, `exp` `Int`, `nbf` `Int` optional, `iat` `Int` optional). `flags = 0` allows unrecognized custom claims to be skipped safely inside `std/jsondecode.cm`'s bounded 8-level nesting and `16 MiB` slots cap without allocating dynamic maps.
- **Time, Checked-Overflow & RFC 8705 Binding:**
  - `verify_policy_default(...)` clamps `max_skew_sec` to `[0, 300]` (`SkewOutOfRange` if caller passes negative or `> 300` to strict constructor).
  - **Overflow guard (`prototype/src/cgen.rs:1510`):** Because Caiman signed `*` / `+` / `-` terminate on `int64_t` overflow (`rt_fail_s("integer overflow")`), `exp`, `nbf`, and `iat` seconds MUST be bounds-checked to `[0, 4_102_444_800]` (year 2100; safely `< INT64_MAX / 1000 - 300`) **before** computing `exp_ms = exp * 1000`, `nbf_ms = nbf * 1000`, or `now_ms +/- skew_ms`. Out-of-range timestamps return `Err(AuthError::BadFormat)`.
  - Reads `now_ms = wall_clock_ms()` (`with Clock`, `R-CLK-1`).
  - `exp` is **mandatory**: fails `Err(AuthError::Expired)` if `now_ms - skew_ms >= exp_ms`.
  - If `nbf` is present (or `require_nbf == true`): fails `Err(AuthError::NotYetValid)` if `now_ms + skew_ms < nbf_ms`.
  - `iss == policy.expected_iss` (`BadIssuer`) and `aud == policy.expected_aud` (`BadAudience`); `len(sub) > 0` required (`MissingSubject`). If `policy.expected_cert_sha256_hex` is non-empty, `cnf.x5t#S256` MUST match the mTLS peer certificate digest via `ct_equal` (`BadSignature` / `AuthError::TlsFailed` on mismatch, supporting RFC 8705 sender-constrained M2M tokens).
  - **Keyed Subject Identity Protection:** Internally `VerifiedToken` and `AuthPrincipal` keep `sub: Classified[Str]` plus a private 32-byte `_sub_digest = sha256("caiman:sub:v1:" || iss || "\0" || sub)` (never exposed as an unkeyed `Str`, preventing offline rainbow-table reversal of low-entropy emails/SSNs!). `principal_sub_same(a, b)` compares `a._sub_digest` and `b._sub_digest` strictly via `ct_equal` (`with Foreign[Crypto]`, never variable-time `cls_same_str` `std/classified.cm:64`), while `principal_sub_hmac(p, pepper)` computes keyed `HMAC-SHA256(pepper, "caiman:sub:v1:" || iss || "\0" || sub)` inside `cm_auth.c` for `std/authz` `SubjectRegistry` lookups and SoD without touching restricted `__cls_unwrap` (`E1501`).
- **Bounded $O(1)$ `ReplayRing` (`opaque`, `monotonic_ms()` TTL & Cross-Pod Scope):**
  - `unique type ReplayRing { table: Bytes, order: Bytes, cap: Int, head: Int, count: Int }` backed by a power-of-two **$O(1)$ open-addressed hash table** keyed by the first 64 bits of `sha256(iss || "\0" || jti)` (`ct_equal` on bucket 32-byte digest match; avoiding $O(N)$ linear scans of 65,536 FFI `ct_equal` calls) paired with a FIFO expiration ring (`expires_monotonic_ms: Int`, using **`monotonic_ms()`** per `R-CLK-1`).
  - **TTL Floor:** Callers pass `ttl_ms = max(policy.default_jti_ttl_ms, (exp_ms - now_ms) + skew_ms)` (bounds-checked) so a valid `jti` is never evicted before the token's own `exp + skew` window expires. If the table is saturated with unexpired entries, fails closed (`Err(AuthError::LimitExceeded)`).
  - **One-Time Assertions vs Reusable Bearer Tokens & Multi-Pod Replay:** `require_jti = true` with `ReplayRing` enforces single-use `jti` protection for per-request user assertions / nonce-bound tokens (complemented by shared `std/postgres` `pg_fenced_tx`, `std/actor_mesh` 16B `idem_key`, or `broker/s1` sequence fencing across stateless L4 NLB pods). Reusable M2M bearer tokens set `require_jti = false` and rely on short TTLs + RFC 8705 `cnf.x5t#S256` mTLS certificate-thumbprint sender-constraining.

### 4.5 `JWKS` Non-Blocking Lookup Owner + Decoupled Fetcher (`std/auth_client`)

Because `TlsSession` (inside `std/httpsclient`) is a Stage-F2 handle, it is **not `Send` (`E0403`)** and **cannot be stored inside a `struct` (`E1505`)**. To eliminate head-of-line blocking when an upstream IdP is slow or tarpitted, `std/auth_client` splits key-ring ownership from HTTPS fetching across **two** riverflows:

- **Decoupled Two-Riverflow Architecture (Zero Head-of-Line Blocking):**
  1. **Lookup Owner Riverflow (Zero `Net`/`Tls` I/O):** Owns the bounded per-issuer key ring (`max_issuers <= 16`, `max_keys_per_issuer <= 16`), negative `(issuer, kid)` miss cache, and `last_refresh_monotonic_ms` / `refresh_in_flight` state. It serves `JwksCmd::Lookup` messages immediately from memory without ever blocking on `Net` or `Tls`.
  2. **Network Fetcher Riverflow (`Net`, `Tls`, `Dns`):** Owns `HttpsPool` / `TlsSession` inside `with` scopes. When `Lookup` misses and `monotonic_ms() - last_refresh_ms >= min_refresh_interval_ms` and `!refresh_in_flight`, the owner signals the fetcher via a **capacity-1 `DropNewest` trigger channel** and immediately answers `Err(AuthError::BadKey)` to the caller so cached `kid` lookups never stall behind a hung IdP.
- **Static Allowlist & SSRF / Redirect / Slowloris Defenses (`JwksCacheConfig`, `opaque`):**
  - Constructed via `jwks_cache_config_new(issuers_csv: Str, urls_csv: Str, min_refresh_interval_ms: Int, request_deadline_ms: Int, allow_private_ips: Bool)` (validating `https://` URLs, `min_refresh_interval_ms` in `[1_000, 300_000]`, default `10_000 ms`, `request_deadline_ms` in `[500, 10_000]`, `max_response_bytes = 262_144` (256 KiB cap), and `follow_redirects = false` so HTTP 3xx fails closed).
  - Unknown `issuer` strings not in the static allowlist fail immediately with `Err(AuthError::BadIssuer)` and zero network I/O. When `allow_private_ips == false` (default), DNS answers resolving to loopback/link-local/RFC1918 ranges (`127.0.0.0/8`, `169.254.0.0/16`, `10.0.0.0/8`, `::1`, `fe80::/10`) are refused (`AuthError::NetworkFailed`).
- **Strict JWK Validation Rules (Preventing Key-Type Confusion on Ingestion):**
  - Reject `"kty": "oct"` (symmetric JWKs refused).
  - If `"use"` is present, require `"use" == "sig"` (reject `"enc"`). If `"key_ops"` is present, allow only `["verify"]`.
  - Require exact `(kty, crv, alg)` tuple match: `("OKP", "Ed25519", "EdDSA")`, `("EC", "P-256", "ES256")`, or `("RSA", _, "RS256")` (with `2048 <= bits(n) <= 8192` and `3 <= e <= 65537` odd; rejecting `PS256`, `ES384`, `HS256`, etc.).
  - Reject duplicate `kid` entries within a single JWKS `"keys"` array; ignore `x5c`, `x5u`, and `jku`.
- **Rotation Slot Discipline (`current + previous`):** Each `(issuer, kid)` entry retains up to two key generations (`current` and `previous` overlapping during JWKS rotation). When a key is evicted by rotation or explicit purge, its `VerifyKey.key_bytes` buffer is overwritten via `wipe(old_bytes)` before dropping.
- **Channel Boundary (`G2`):** `JwksCmd.reply: Channel[Result[AuthError, VerifyKey]]` is allocated per request as `channel(1, Block)` (so a cancelled caller never blocks the lookup owner on `send(reply, ...)`). `TlsSession` never leaves the fetcher riverflow.

```caiman
// opaque in std/auth_client/caiman.toml (E0706 outside std/auth_client)
struct JwksCacheConfig {
    issuers_csv: Str,
    urls_csv: Str,
    min_refresh_interval_ms: Int,
    request_deadline_ms: Int,
    max_response_bytes: Int,
    follow_redirects: Bool,       // always false
    allow_private_ips: Bool
}

pub fn jwks_cache_config_new(issuers_csv: Str, urls_csv: Str, min_refresh_interval_ms: Int, request_deadline_ms: Int, allow_private_ips: Bool): Result[AuthError, JwksCacheConfig]
pub fn jwks_cache_start(cfg: borrow JwksCacheConfig): Result[AuthError, JwksClient] with Net, Clock, Suspend, Spawn, Foreign[Tls], Foreign[Crypto]
pub fn jwks_lookup_key(client: borrow JwksClient, issuer: borrow Str, kid: borrow Str): Result[AuthError, VerifyKey] with Suspend, Clock
pub fn jwks_verify_jwt(client: borrow JwksClient, token: borrow Str, policy: borrow VerifyPolicy, replay: var ReplayRing): Result[AuthError, VerifiedToken] with Foreign[Crypto], Clock, Suspend
pub fn jwks_cache_stop(client: JwksClient) with Suspend
```

### 4.6 OAuth2 M2M Client-Credentials Flow (`std/auth_client`)

```caiman
// opaque in std/auth_client/caiman.toml (E0706 outside std/auth_client)
struct OAuthClientConfig {
    token_url: Str,            // https://... validated scheme & host; follow_redirects = false
    client_id: Str,
    scope: Str,
    refresh_margin_sec: Int,   // clamped [10, 300]; early refresh before exp
    request_timeout_ms: Int    // clamped [500, 30000]
}

// opaque in std/auth_client/caiman.toml; holds non-secret token cache buffer (`secret_new`) + expiry
unique type OAuthTokenClient {
    cfg: OAuthClientConfig,
    cached_token: Bytes,       // secret_new-allocated buffer; wiped on refresh/close
    cached_exp_mono_ms: Int
}

pub fn oauth_client_config_new(token_url: Str, client_id: Str, scope: Str, refresh_margin_sec: Int, request_timeout_ms: Int): Result[AuthError, OAuthClientConfig]
pub fn oauth_client_new(cfg: borrow OAuthClientConfig): Result[AuthError, OAuthTokenClient] with Foreign[Crypto]

// Stage-F2 ClientSecret passed ONLY in a short-lived borrow scope (never stored inside a Caiman struct, E1505).
pub fn oauth_fetch_token_into(
    client: var OAuthTokenClient,
    secret: borrow ClientSecret,
    out_token: var Bytes
): Result[AuthError, Int] with Net, Clock, Suspend, Foreign[Tls], Foreign[Crypto], Foreign[Auth]
```

**Security & Effect Discipline:**
1. **Secret Custody (`E1505` / `E0107`):** `ClientSecret` is a Stage-F2 handle (`!Send`, cannot be embedded in `OAuthTokenClient` struct). The caller opens `ClientSecret` at the boundary or authenticates using an `Ed25519`/`ES256` private-key JWT assertion (`client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`), avoiding long-lived shared secrets on the wire.
2. **Form-Encoded Request & TLS:** Built strictly via URL-percent-encoded `application/x-www-form-urlencoded` body (preventing parameter injection in `client_id`/`scope`), sent over `std/httpsclient` (`B-2419`, `SSL_VERIFY_PEER` always active).
3. **Token Cache & Wipe:** Cached access tokens sit in a `secret_new`-backed `Bytes` buffer (never growing past capacity) and are refreshed when `monotonic_ms() + refresh_margin_sec * 1000 >= cached_exp_mono_ms`, calling `wipe` on the previous token buffer before overwriting.
4. **Honest Effects (`G3`):** Public entry points explicitly declare `with Net, Clock, Suspend, Foreign[Tls], Foreign[Crypto]` (plus `Foreign[Auth]` when accessing `ClientSecret`). Target steady-state latency budget for a cached token check is `< 5 microseconds` `(unverified)` and `< 15 ms` `(unverified)` for a TLS-resumed M2M token refresh over local loopback/VPC.

---

## 5. `std/authz`: Compile-Time Least-Privilege and Capability-Driven Authorization

`std/acl.cm` (`docs/spec/STD_ACL.md`) established Caiman's first unforgeable opaque witnesses (`Principal`, `Granted`, `SubjectTab`) using `opaque = [...]` (`E0706`). However, `std/acl.cm` carries four documented production limits: (1) digests are unkeyed 32-bit `crc32c` placeholders rather than SHA-256 or HMAC-SHA-256; (2) policy and role-hierarchy buffers are plain caller-mutable `Bytes`; (3) there is no ABAC, tenant-isolation, or mTLS/SPIFFE workload predicate; and (4) `acl_authorize` does not enforce fail-closed write-ahead audit logging (`std/audit.cm`).

`std/authz` builds on `std/acl`, `std/classified`, `std/audit`, `std/crypto`, and `std/auth` to turn authorization from an optional runtime check into a **compile-time structural requirement**: sensitive domain, repository, and broker functions accept `cap: borrow Capability`, and omitting authorization, passing an unverified identity, forging a capability, or leaking the caller's subject identifier fails compilation with existing checker errors (`E1403`, `E1401`, `E0706`, `E0406`, `E1002`).

### 5.1 Package Boundary and Layering (`E1504`, `E1505`)

`std/authz` is pure Caiman layered on `std`, `std/crypto`, and `std/auth` (`layer = 4` per §2.3, or `layer = 5` if `O4` unifies `std/auth` at `layer = 4`). It declares **no `[foreign.*]` section**, requires no C shim, and adds zero `caiman.lock` entries.

**Why `shared = ["std", "auth"]` is mandatory (`E1505`):** Under `docs/spec/PACKAGES.md` (`R-CTX-5`), `E1505` rejects any exposed function signature that names a type from another package unless that package appears in `shared`. Because `std/authz` exposes signatures naming `std` types (`Bytes`, `Classified[Str]`, `Permission`, `Role`) and `auth` types (`AuthPrincipal`), `shared` explicitly lists `["std", "auth"]` (matching the pattern in `std/uds_tls/caiman.toml`).

### 5.2 `opaque` Type Architecture (`E0706`) and Closing the `PACKAGES.md:32` Print/Eq Gap

#### Why `opaque` Alone Is Necessary but Not Sufficient

Listing `["Capability", "AuthProof", "PolicyStore", "SubjectRegistry", "AuditSink"]` in `opaque` activates `E0706` (`R-VIS-6`, `prototype/src/pkg.rs:236-252`, `docs/spec/PACKAGES.md:32`) for every package outside `std/authz`, **including the default package `main`**:

- **Blocked with `E0706` outside `std/authz`:**
  - Struct/unique literals (`Capability { ... }`, `PolicyStore { ... }`)
  - Arena literals (`Capability.new_in(...)`)
  - `decode[Capability]` or `decode` of any type holding an opaque type by value
  - Field reads and writes (`cap.perm_bit`, `cap.tenant_id = ...`, `policy.epoch = 99`)
  - Pattern destructuring (`let Capability { sub, .. } = cap;`)
- **Still allowed by `opaque` alone (`docs/spec/PACKAGES.md:32`):**
  - Passing by `borrow` or move (`cap: borrow Capability`)
  - Holding inside caller structs/enums
  - Calling `print(x)`, `log(x)`, and `x == y`

That last allowance (`docs/spec/PACKAGES.md:32`) is a real security gap if an opaque type holds sensitive identity fields (`sub`, `tenant_id`, workload URI) as plain `Str`: a caller who cannot read `cap.sub` (`E0706`) could still pass `cap` to `log(cap)` or `print(cap)` and leak PII/claims into application logs, or compare two tokens with `==` (a variable-time equality oracle).

#### How `std/authz` Closes the Gap (`Classified[Str]` + `unique type`)

Every sensitive identifier inside `AuthProof` and `Capability` is typed as `Classified[Str]` (`std/classified.cm`), while cryptographic digests and seals use 32-byte `Bytes` fields, forcing both types to be declared `unique type`:

```caiman
import std.data;
import std.acl;
import std.audit;
import std.classified;
import std.sync;
import std.time;
import std.crypto.crypto;
import std.auth;

enum AuthzError {
    Unauthenticated,
    PolicyDenied,
    TenantMismatch,
    WorkloadMismatch,
    EnvMismatch,
    ClearanceTooLow,
    SameDuty,
    PolicyStale,
    SubjectStale,
    Expired,
    BadPolicy,
    InvalidBundleMac,
    AuditUnavailable,
    CryptoFailed,
}
impl Error for AuthzError { code: "E_AUTHZ", retryable: false, personal: false }

enum EnvStage { Prod, Staging, Dev, Test }

struct AuthzRequest {
    target_tenant: Str,
    target_resource_id: Int,
    env: EnvStage,
    required_clearance: Int,
    expected_spiffe_uri: Str,
    ticket_id: Int,
}

struct AbacRule {
    perm_bit: Int,
    require_same_tenant: Bool,
    allow_cross_tenant: Bool,
    min_clearance: Int,
    prod_only: Bool,
    require_spiffe_match: Bool,
    expected_spiffe_uri: Str, // Hashed via sha256 into PolicyStore.abac_rules on authz_policy_set_rule
    require_sod_approval: Bool,
    ttl_ms: Int,
}

// Opaque identity witness bound to a SubjectRegistry epoch.
// Sensitive `sub` and `workload_uri` stay wrapped in Classified[Str] (`E0406`/`E1002`/`E1401` across print/eprint/log/disk_write/==),
// while `sub_digest` is keyed HMAC-SHA256 from std/auth's principal_sub_hmac(p, sub_pepper) (never unkeyed SHA-256!).
unique type AuthProof {
    sub: Classified[Str],    // Passed through from principal_sub(p) without unwrapping
    sub_masked: Str,         // Masked display tag ("****" + last 4 via principal_sub_masked) for safe non-PII diagnostics
    tenant_id: Str,          // Pseudonymous non-PII tenant routing ID (consistent with AuthPrincipal.tenant_id)
    workload_uri: Classified[Str],
    sub_digest: Bytes,       // 32B keyed HMAC-SHA256(sub_pepper, "caiman:sub:v1:" || iss || "\0" || sub)
    tenant_digest: Bytes,    // 32B sha256("caiman:tenant:v1:" || tenant_id)
    workload_digest: Bytes,  // 32B sha256("caiman:spiffe:v1:" || workload_uri)
    roles_mask: Int,
    clearance: Int,
    registry_id: Int,
    subject_epoch: Int,
    token_exp_wall_ms: Int,
    token_exp_mono_ms: Int,  // monotonic_ms() + max(0, token_exp_wall_ms - wall_clock_ms()); blocks NTP rollback!
    auth_mono_ms: Int,
    magic: Int,
}

// Opaque, least-privilege capability witness minted ONLY after RBAC+ABAC+Tenant checks pass AND AuditSink commits.
unique type Capability {
    sub: Classified[Str],    // Preserves E0406 / E1002 / E1401 barrier on Capability
    sub_masked: Str,
    tenant_id: Str,
    sub_digest: Bytes,       // 32B constant-time keyed subject digest
    tenant_digest: Bytes,    // 32B constant-time caller tenant digest
    target_digest: Bytes,    // 32B constant-time target tenant digest (equals tenant_digest unless cross-tenant)
    policy_digest: Bytes,    // 32B SHA-256 digest of PolicyStore at mint time
    perm_bit: Int,
    target_resource_id: Int, // Resource ID bound at mint time (or AUTHZ_RESOURCE_ANY = -1 when rule permits wildcard)
    env: EnvStage,
    policy_id: Int,
    policy_epoch: Int,
    registry_id: Int,
    subject_epoch: Int,
    expires_wall_ms: Int,    // min(proof.token_exp_wall_ms, now_wall_ms + rule.ttl_ms)
    expires_mono_ms: Int,    // min(proof.token_exp_mono_ms, now_mono_ms + rule.ttl_ms)
    audit_seq: Int,
    cross_tenant_approved: Bool,
    sod_verified: Bool,
    magic: Int,
}
```

This combination enforces **five** independent compiler guarantees at `+0` language changes:

1. **No Forging or Field Mutation (`E0706`):** Outside `std/authz`, `Capability { ... }`, `AuthProof { ... }`, `cap.perm_bit`, and `let Capability { .. } = cap` are all `E0706`.
2. **No Log, Print, or Disk Leak (`E0406`, `E1002`):** Because `holds_wrapper_in` (`prototype/src/types.rs:11701-11718`) traverses `Ty::Unique` and struct fields recursively, `print(cap)`, `eprint(cap)`, `log(cap)`, `__unit(cap)`, `__bench(cap)` fail with `E0406`, and `disk_write(..., cap)` fails with `E1002`.
3. **No Implicit Equality Oracle (`E1401`):** `cap1 == cap2`, `cap1 != cap2`, `proof1 == proof2`, and ordering comparisons fail with `E1401` because both types hold `Classified[Str]`.
4. **Linear Anti-Aliasing (`E0102`, `E0109`):** `unique type` allows `Capability` and `AuthProof` to carry 32-byte `Bytes` digests (`struct` would be `E0109`), prevents accidental duplication (`let c2 = cap;` moves `cap`, leaving subsequent uses `E0102`), while allowing multiple sequential domain calls to borrow `cap: borrow Capability` cleanly.
5. **Audited Human Reveal and Zero-Unwrap Boundary:** Because `__cls_unwrap` is `E1501` outside `std/classified.cm`, `std/authz` never unwraps `Classified[Str]`. Instead, `authz_proof_bind(reg: borrow SubjectRegistry, p: borrow AuthPrincipal, workload_uri: Str, sub_pepper: borrow PasetoLocalKey, sink: borrow AuditSink): Result[AuthzError, AuthProof] with Clock, Suspend, Foreign[Auth], Foreign[Crypto]` binds `principal_sub(p)` directly into `AuthProof.sub`, reads `principal_tenant(p)` (pseudonymous routing ID), computes `workload_digest` before wrapping `workload_uri` in `classify(...)`, computes `token_exp_mono_ms = monotonic_ms() + max(0, principal_expires_ms(p) - wall_clock_ms())`, and derives `sub_digest` via `principal_sub_hmac(p, sub_pepper)` (32-byte keyed `HMAC-SHA256`, preventing offline dictionary reversal!). `std/authz` exposes three `borrow` readers (`authz_cap_perm`, `authz_cap_audit_seq`, `authz_cap_tenant`).

#### `PolicyStore` and `SubjectRegistry`: Carrying Forward `B-2293` (`RT3-01`) and `B-2316` (`RT3-03`)

In `std/acl.cm`, `B-2293` (`RT3-01`) moved `SubjectTab` into `opaque` so callers could not forge subject snapshots, and `B-2316` (`RT3-03`) bound `Principal` and `Granted` to `tab_id` + monotonic `subject_epoch` + `policy_epoch` so revoking and re-granting identical permissions invalidated prior witnesses. However, `std/acl.cm` left policy/hierarchy buffers as plain `Bytes` and used unkeyed 32-bit `crc32c`.

`std/authz` closes both remaining holes:

```caiman
unique type PolicyStore {
    rbac_matrix: Bytes,      // 4,096B flattened RBAC matrix (same layout as std/acl.cm)
    hier_buf: Bytes,         // 64B role hierarchy (max depth ACL_HIER_DEPTH = 8)
    abac_rules: Bytes,       // 64 * 64B fixed-slot ABAC rule records + 64 * 32B expected SPIFFE SHA-256 digests.
                             // Fail-closed zero-byte layout: 0 = require_same_tenant ON, 0 = prod_only ON,
                             // 0 = rule_configured (unconfigured permissions deny until authz_policy_set_rule sets flags),
                             // explicit byte = 1 disables same-tenant / enables cross-tenant or non-prod.
    digest: Bytes,           // 32B SHA-256 over (policy_id || policy_epoch || rbac_matrix || abac_rules)
    policy_id: Int,
    epoch: Int,              // Monotonic >= 1; incremented on every policy/rule mutation
    magic: Int,
}

unique type SubjectRegistry {
    records: Bytes,          // Packed records: [sub_digest(32B) | tenant_digest(32B) | spiffe_digest(32B) | roles(8B) | clearance(8B)]
    digest: Bytes,           // 32B SHA-256 over (registry_id || epoch || records)
    registry_id: Int,
    epoch: Int,              // Monotonic >= 1; incremented on every role/tenant/clearance update
    count: Int,              // Bounded <= 4,096 subjects
    magic: Int,
}
```

- **No Raw Policy/Table Bytes at Check Time (`B-2293`):** Neither `authz_authorize`, `authz_approve`, nor `authz_require` accepts raw `Bytes` for a policy or subject table; passing raw `Bytes` is `E1401`.
- **Signed Bundle Ingestion (`hmac_sha256` + `ct_equal`):** Control-plane updates load serialized policy/registry bundles via `authz_policy_load_signed(bundle: borrow Bytes, bundle_mac: borrow Bytes, signing_key: borrow Bytes, policy_id: Int, min_epoch: Int)` and `authz_registry_load_signed(...)`. Both verify the 32-byte `hmac_sha256(signing_key, "caiman:policy:v1:" || bundle)` tag using constant-time `ct_equal` (refusing invalid tags with `Err(AuthzError::InvalidBundleMac)` and refusing epoch regressions `< min_epoch` with `Err(AuthzError::PolicyStale)`), flatten any role hierarchy via `acl_policy_flatten`, recompute the internal 32-byte `sha256` digest, and seal the monotonic `epoch`. Callers wipe `signing_key` immediately via `wipe(signing_key)`.
- **Dual-Epoch Binding (`B-2316`):** Every `Capability` captures **both** `(policy_id, policy_epoch, policy_digest)` and `(registry_id, subject_epoch)`. Rotating either a policy rule or a subject's roles/clearance/tenant invalidates all earlier `Capability` and `AuthProof` witnesses, even if the identical permission bit is re-granted at a later epoch.

### 5.3 Policy Engine: RBAC + ABAC + Tenant-Isolation Predicates

#### Clean Interoperation with `std/acl.cm`

`std/authz` reuses `std.acl.Permission` and `std.acl.Role` traits directly (`fn bit(self): Int` over exhaustive `match` — `E1407` catches any unmapped permission or role variant at compile time). Existing `std/acl.cm` functions and tests remain untouched and backward-compatible. Internally, `PolicyStore.rbac_matrix` uses the exact 4,096-byte `64 roles x 64 permissions` layout and `acl_policy_flatten` (`ACL_HIER_DEPTH = 8`) from `std/acl.cm`.

#### Evaluation Order & ABAC Predicates

`authz_authorize` evaluates rules in deterministic fail-closed order before emitting an audit record or minting `Capability`:

1. **Structural & Epoch Integrity:** Verify `policy.magic`, `reg.magic`, `proof.magic`, `proof.registry_id == reg.registry_id`, and `proof.subject_epoch == reg.epoch` (else `Err(AuthzError::SubjectStale)`). Lookup live `(roles_mask, clearance, tenant_digest, workload_digest)` for `proof.sub_digest` inside `reg.records`; any divergence from `proof` fails closed (`Err(AuthzError::SubjectStale)`).
2. **Token & Proof Freshness (Dual-Clock):** Verify **both** `wall_clock_ms() <= proof.token_exp_wall_ms` AND `monotonic_ms() <= proof.token_exp_mono_ms` (else `Err(AuthzError::Expired)`), ensuring NTP backward steps cannot resurrect expired JWTs into fresh `Capability` tokens.
3. **RBAC Check:** Validate `0 <= perm.bit() <= 63` (`Err(AuthzError::BadPolicy)` otherwise) and check `(roles_mask, perm_bit)` against `policy.rbac_matrix` (`Err(AuthzError::PolicyDenied)` if no held role grants the bit).
4. **ABAC Rule Evaluation (`AbacRule` for `perm_bit`):**
   - **Configured-Rule Check:** Unconfigured `abac_rules` slots fail closed (`Err(AuthzError::PolicyDenied)`); zero-initialized bytes default `require_same_tenant = true` and `prod_only = true`.
   - **Environment / Stage Predicate:** If `rule.prod_only` is true and `req.env` is not `EnvStage::Prod`, fail with `Err(AuthzError::EnvMismatch)` (prevents staging/dev/test tokens or routes from triggering production mutations).
   - **Clearance Predicate:** Require `live_clearance >= rule.min_clearance && live_clearance >= req.required_clearance`, else `Err(AuthzError::ClearanceTooLow)`.
   - **SPIFFE / mTLS Workload URI Predicate (`std/uds_tls` / `std/tls`):** When `rule.require_spiffe_match` is true, compute `req_spiffe_digest = sha256("caiman:spiffe:v1:" || bytes_from_str(req.expected_spiffe_uri))` and check both `ct_equal(proof.workload_digest, req_spiffe_digest)` and the policy's pinned non-zero workload digest in `policy.abac_rules`, else `Err(AuthzError::WorkloadMismatch)`.
   - **Tenant-Isolation Predicate (Default Mandatory):** Compute `target_digest = sha256("caiman:tenant:v1:" || bytes_from_str(req.target_tenant))`. If `rule.require_same_tenant` is true, verify `ct_equal(proof.tenant_digest, target_digest)` in constant time (`CRYPTO_memcmp` via `ct_equal`). Any mismatch fails with `Err(AuthzError::TenantMismatch)`.
   - **SoD Precondition:** If `rule.require_sod_approval` is true, direct `authz_authorize` refuses (`Err(AuthzError::SameDuty)`); the caller must mint through `authz_approve` with two distinct `AuthProof` witnesses.
   - **TTL Clamping:** Minted `Capability` bounds `expires_wall_ms = min(proof.token_exp_wall_ms, now_wall_ms + rule.ttl_ms)` and `expires_mono_ms = min(proof.token_exp_mono_ms, now_mono_ms + rule.ttl_ms)` (never extending authority past the underlying token).

#### Constant-Time Separation of Duties (`author_sub != approver_sub`)

Notice a critical constraint in `std/classified.cm:64`: `cls_same_str(a, b)` unwraps two `Classified[Str]` values and executes plain `==`, which `std/classified.cm` explicitly states **is not constant time** (it leaks length and first differing byte). Moreover, `__cls_unwrap` is `E1501` outside `std/classified.cm`.

`std/authz` avoids `cls_same_str` on all security boundaries by storing domain-separated 32-byte SHA-256 digests (`sub_digest`, `tenant_digest`, `workload_digest`) inside `AuthProof` and `Capability` when created from `AuthPrincipal`, and comparing them exclusively with `ct_equal` (`std/crypto/crypto.cm`):

```caiman
pub fn authz_approve[P: Permission](
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
    author: borrow AuthProof,
    approver: borrow AuthProof,
    sink: borrow AuditSink,
    perm: P,
    req: borrow AuthzRequest,
): Result[AuthzError, Capability] with Clock, Suspend, Foreign[Crypto] {
    // 1. Verify both author and approver proofs against live SubjectRegistry (epoch + freshness + tenant)
    // 2. Verify approver holds perm under policy + ABAC (same tenant, env, clearance, SPIFFE)
    // 3. Constant-time SoD check (32B fixed-width CRYPTO_memcmp; NEVER variable-time cls_same_str):
    if ct_equal(author.sub_digest, approver.sub_digest) {
        discard _authz_audit_emit(sink, AuAction::Deny, approver, req.target_resource_id, perm.bit(), 1, req.ticket_id, "sod_same_duty");
        return Err(AuthzError::SameDuty);
    }
    // 4. Synchronously commit AuAction::Approve to CAIMAUD1 (with file_sync) before returning
    //    Ok(Capability { ..., sod_verified: true, target_resource_id: req.target_resource_id, env: req.env, ... })
    ...
}
```

#### Explicit Audited Cross-Tenant Admin Override Path

`authz_authorize` **never** grants cross-tenant access (`TenantMismatch` fails closed). Cross-tenant operations require calling `authz_authorize_cross_tenant[A: Permission, P: Permission](policy, reg, proof, sink, admin_perm: A, target_perm: P, req)`, which verifies **both** that the caller holds `admin_perm` (`CrossTenantAdmin`) and that `target_perm` (`ViewCustomer`, etc.) has a `PolicyStore` rule explicitly setting `allow_cross_tenant = true` alongside a non-zero incident/approval ticket (`req.ticket_id > 0`). Before minting `Capability` (with `perm_bit = target_perm.bit()`, `cross_tenant_approved = true`, `target_resource_id = req.target_resource_id`, and `target_digest` pinned to the single target tenant rather than a wildcard), `AuditSink` synchronously writes and `file_sync`s an `AuAction::Approve` (`link = 0`, `reason = req.ticket_id`, `object = target_tenant_64bit_tag`, `label = "xtenant_override"`).

### 5.4 Fail-Closed `std/audit` (`CAIMAUD1`) Coupling Without `__cls_audit_send`

#### Why `__cls_audit_send` and Raw Caller Channels Cannot Be Used

1. **`__cls_audit_send` is `E1501` outside `std/classified.cm`:** In `prototype/src/pkg.rs:725-731`, `RESTRICTED_INTRINSICS` (`["__cls_unwrap", "__cls_audit_send"]`) is permitted only when `is_classified_cm` holds (`f.pkg == "std"` and filename `classified.cm`). Any reference to `__cls_audit_send` in `std/authz` is a compile-time `E1501`.
2. **Plain `send()` on caller-supplied channels is unsafe:** As documented in `docs/design/AUDIT_LOG_DESIGN.md` §5 and `docs/spec/STD_CLASSIFIED.md` §2.3 & §2.8, plain `send()` on a `DropNewest` or `DropOldest` channel silently discards entries while returning `Ok({})`. Worse, even on a `Block` channel, `send()` returning `Ok({})` proves only that the message entered an in-memory queue — not that the single audit writer hashed it into the `CAIMAUD1` SHA-256 chain and called `file_sync` before the capability left!

#### `opaque resource type AuditSink` and Atomic Single-Channel `AuditCmd` Handshake

To avoid both `mx_lock` mutex leaks on riverflow cancellation (`std/sync.cm:129-139` has no `on_unwind` unlock) and `reg`/`req` split-channel desynchronization, `std/authz` packages each request and its per-call `reply: Channel[Int]` inside a single `AuditCmd` message sent atomically over one `Channel[AuditCmd]` (`prototype/src/types.rs:11783` supports `Channel[unique T]`):

```caiman
unique type AuditCmd {
    draft: Bytes,                   // Encoded AuEntry with label clamped <= AU_MAX_LABEL (64 B)
    reply: Channel[Int],            // Per-call capacity-1 Block channel; writer never blocks on reply
}

// opaque resource type (E0706 + E0107): deadline-bounded on_unwind (E0805, types.rs:1431-1438 / GRAMMAR.ebnf:93)
// runs on cancellation/failure unwind; normal `with` exit / `.close()` calls authz_audit_close(sink) for graceful drain (cgen.rs:9026-9057).
resource type AuditSink closes AuthzError {
    cmd: Channel[AuditCmd],         // capacity >= 16, Block policy (created inside std/authz)
    done: Channel[Int],
    algo: Int,                      // Must be AU_ALGO_SHA256 (2); placeholder algo 1 is refused
    magic: Int,

    on_unwind(self) deadline 1000 {
        discard _authz_audit_shutdown(self);
    }
}
```

Because `AuditSink` is `opaque` (`E0706`) and a linear `resource type` (`E0107`), external callers cannot supply `DropNewest`/`DropOldest` channels, forge `AuditSink { ... }`, leak the spawned writer riverflow, or desynchronize `reply` from `draft`. Per `prototype/src/cgen.rs:9026-9057`, `on_unwind` triggers on cancellation/failure unwind while normal scope exit invokes `authz_audit_close(sink)` for graceful drain. The sink is created only by `authz_audit_spawn(dir: Str, roll_bytes: Int, ...)`, which allocates `channel(16, Block)` internally, spawns the dedicated `std/authz` `CAIMAUD1` SHA-256 (`AU_ALGO_SHA256`) single-writer task, and pairs with `authz_audit_close(sink)`. No constructor accepts caller-owned `Channel` parameters.

#### Mapping `std/authz` Events onto the 9 Existing `AuAction` Variants (`std/audit.cm:18`) Without `AU_MAX_OPEN` Exhaustion

`std/authz` adds zero variants to `enum AuAction` (`Login=1, Read=2, Write=3, Approve=4, Deny=5, RuleChange=6, Call=7, Intent=8, Outcome=9`). Importantly, `std/audit.cm:69, 441-445` bounds open unpaired `AuAction::Intent` records to `AU_MAX_OPEN = 1024` (returning `AU_E_LIMIT` `in_doubt_table_full` on the 1,025th unpaired `Intent`). Therefore, `std/authz`'s dedicated `CAIMAUD1` writer task `file_sync`s **all** security records (`Login`, `Approve`, `Deny`, `RuleChange`) directly before answering `seq >= 1` on `cmd.reply` (with `link = 0` per `std/audit.cm:22`) — never leaving unpaired `Intent` records open!

| `std/authz` Event | `AuAction` Written (`CAIMAUD1`) | `link` Field | `object` / `reason` / `label` (`<= 64 B`) | `file_sync` Before ACK? |
|---|---|---|---|---|
| `authz_proof_bind` | `Login` (1) | `0` | `registry_id` / `subject_epoch` / `"auth_bind"` | **Yes** |
| `authz_authorize` / `authz_approve` grant | `Approve` (4) | `0` | `target_resource_id` / `ticket_id` / `"cap_grant"` or `"sod_approve"` | **Yes** |
| Cross-tenant admin override grant | `Approve` (4) | `0` | `target_tenant_tag` / `ticket_id` / `"xtenant_override"` | **Yes** |
| Policy / ABAC / Tenant / SoD denial | `Deny` (5) | `0` | `target_resource_id` / `err_code` / `"authz_deny"` | **Yes** |
| `PolicyStore` / `SubjectRegistry` rotation | `RuleChange` (6) | `0` | `policy_id` or `registry_id` / `prev_epoch` / `"policy_epoch"` | **Yes** |

#### Atomic Request + ACK Protocol and Cancel-Safe Deadline Handling

```caiman
fn _authz_clamp_label(s: Str): Bytes {
    let raw = bytes_from_str(s);
    if bytes_len(raw) <= AU_MAX_LABEL { raw } else { slice(raw, 0, AU_MAX_LABEL) } // <= 64 B; prevents audit_segment exit(2)
}

fn _authz_audit_emit(
    sink: borrow AuditSink,
    act: AuAction,
    proof: borrow AuthProof,
    object_id: Int,
    perm_bit: Int,
    outcome_code: Int,
    reason_code: Int,
    label_txt: Str,
): Result[AuthzError, Int] with Clock, Suspend {
    if sink.magic != _AUTHZ_SINK_MAGIC || sink.algo != AU_ALGO_SHA256 {
        return Err(AuthzError::AuditUnavailable);
    }
    let rep: Channel[Int] = channel(1, Block);
    let p_tag = bytes_get_be(proof.sub_digest, 0, 8);
    let t_sec = wall_clock_ms() / 1000;
    let draft = au_encode(
        AuEntry {
            seq: 0,
            time_utc: t_sec,
            principal: p_tag,
            action: act,
            object: object_id,
            link: 0,
            outcome: outcome_code,
            reason: reason_code,
            input_digest: perm_bit,
        },
        _authz_clamp_label(label_txt),
        0,
    );
    // Atomic single-channel send (no mutex held across Suspend; no split reg/req desync)
    if send(sink.cmd, AuditCmd { draft: draft, reply: rep.clone() }) is Err(_) {
        return Err(AuthzError::AuditUnavailable);
    }
    let seq = recv(rep);
    if seq < 1 {
        return Err(AuthzError::AuditUnavailable);
    }
    Ok(seq)
}
```

- **Fail-Closed Minting:** `authz_authorize` calls `_authz_audit_emit` with `AuAction::Approve` **only after** all RBAC + ABAC + tenant checks pass, and returns `Ok(Capability { ..., audit_seq: seq, ... })` **only** if `seq >= 1` returns from `recv(rep)` (meaning `CAIMAUD1` appended, SHA-256 chained, and `file_sync`ed the record). If the audit writer task crashed, returned `seq <= 0`, or closed `sink.cmd`, `authz_authorize` returns `Err(AuthzError::AuditUnavailable)` and **no `Capability` is constructed**.
- **Cancel-Safe Bounded Timeout Variant (`authz_authorize_with_deadline`):** Never places `send(sink.cmd, ...)` or any `mx_lock` inside a cancellable `race`. Admission uses a bounded `Fail`-policy capacity gate / `sem_acquire` (`prototype/src/types.rs:12701`, returning `Err(AuthzError::AuditUnavailable)` immediately under saturation), and `race` wraps **only** `recv(rep)` against the deadline timer. Because `rep` is `channel(1, Block)` per call, a timed-out caller leaves zero mutexes locked and never blocks the audit writer when it finishes `send(cmd.reply, seq)`.

### 5.5 Compile-Time Least-Privilege Enforcement (`cap: borrow Capability`)

#### End-to-End Protected Boundary Examples

Domain repositories, ledger mutations, and PII-publishing broker handlers (written in application/domain packages at `layer >= 5` or default package `main`, composing independent `std/authz` and `std/kms`) declare `cap: borrow Capability` directly in their signatures alongside `Classified[T]` or `EncryptedPii` parameters:

```caiman
import std.data;
import std.acl;
import std.classified;
import std.authz;
import std.kms; // Section 6: EncryptedPii envelope

enum BankPerm { ViewCustomer, TransferFunds, PublishPii, CrossTenantAdmin }

impl Permission for BankPerm {
    fn bit(self): Int {
        match self {
            BankPerm::ViewCustomer => 0,
            BankPerm::TransferFunds => 1,
            BankPerm::PublishPii => 2,
            BankPerm::CrossTenantAdmin => 3,
        }
    }
}

struct CustomerRow {
    customer_id: Int,
    tenant_id: Str,
    full_name: Classified[Str],
    tax_id: Classified[Str],
}

// 1. Repository read: requires cap: borrow Capability and returns Classified[Str] PII fields.
pub fn repo_read_customer(
    cap: borrow Capability,
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
    tenant_id: Str,
    customer_id: Int,
): Result[AuthzError, CustomerRow] with Clock, Foreign[Crypto] {
    authz_require(cap, BankPerm::ViewCustomer, tenant_id, customer_id, EnvStage::Prod, policy, reg)?;
    // Authorized DB/store lookup omitted; PII stays wrapped in Classified[Str]
    Ok(CustomerRow {
        customer_id: customer_id,
        tenant_id: tenant_id,
        full_name: classify("Ada Lovelace"),
        tax_id: classify("999-00-1234"),
    })
}

// 2. Payment ledger transfer: requires cap: borrow Capability + explicit client-supplied idem_key.
// NEVER use pod-local authz_cap_audit_seq(cap) as a distributed idempotency key!
pub fn db_transfer_funds(
    cap: borrow Capability,
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
    tenant_id: Str,
    ledger_id: Int,
    idem_key: borrow Bytes,
    from_acct: Classified[Str],
    to_acct: Classified[Str],
    amount_cents: Int,
): Result[AuthzError, Int] with Clock, Foreign[Crypto] {
    authz_require(cap, BankPerm::TransferFunds, tenant_id, ledger_id, EnvStage::Prod, policy, reg)?;
    if amount_cents <= 0 || bytes_len(idem_key) != 16 {
        return Err(AuthzError::PolicyDenied);
    }
    // Execute fenced ledger mutation (e.g., pg_fenced_tx) keyed by client `idem_key`;
    // authz_cap_audit_seq(cap) is strictly a local CAIMAUD1 trace ID.
    Ok(authz_cap_audit_seq(cap))
}

// 3. Broker PII publish: requires cap: borrow Capability AND EncryptedPii (never raw plaintext PII).
pub fn broker_publish_pii(
    cap: borrow Capability,
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
    tenant_id: Str,
    topic_id: Int,
    envelope: borrow EncryptedPii,
): Result[AuthzError, Int] with Clock, Foreign[Crypto] {
    authz_require(cap, BankPerm::PublishPii, tenant_id, topic_id, EnvStage::Prod, policy, reg)?;
    // Produce EncryptedPii bytes to broker/s1 WAL topic; Kafka offsets & CRC32C cover encrypted envelope
    let raw = kms_envelope_encode(envelope);
    Ok(bytes_len(raw))
}
```

#### Defense-in-Depth Runtime Boundary Helper (`authz_require`)

Even though `Capability` cannot be forged (`E0706`), a capability minted at `t = 0` could later become stale if an administrator rotates `PolicyStore` (`policy_epoch`), revokes a user's roles in `SubjectRegistry` (`subject_epoch`, preserving `B-2316`/`acl_check_tab`), if a token expires, or if a caller routes a valid tenant-A/resource-1 `Capability` into tenant-B or resource-2 (confused-deputy / IDOR). Every sensitive boundary function therefore starts with `authz_require`:

```caiman
static AUTHZ_RESOURCE_ANY: Int = -1;

pub fn authz_require_bit(
    cap: borrow Capability,
    perm_bit: Int,
    target_tenant: Str,
    target_resource_id: Int,
    expected_env: EnvStage,
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
): Result[AuthzError, Unit] with Clock, Foreign[Crypto] {
    if cap.magic != _AUTHZ_CAP_MAGIC || policy.magic != _AUTHZ_POLICY_MAGIC || reg.magic != _AUTHZ_REG_MAGIC {
        return Err(AuthzError::BadPolicy);
    }
    if cap.policy_id != policy.policy_id || cap.policy_epoch != policy.epoch || !ct_equal(cap.policy_digest, policy.digest) {
        return Err(AuthzError::PolicyStale);
    }
    // Live SubjectRegistry re-check (B-2316): role revocation immediately invalidates prior Capabilities!
    if cap.registry_id != reg.registry_id || cap.subject_epoch != reg.epoch {
        return Err(AuthzError::SubjectStale);
    }
    if cap.perm_bit != perm_bit || perm_bit < 0 || perm_bit > 63 {
        return Err(AuthzError::PolicyDenied);
    }
    if cap.env != expected_env {
        return Err(AuthzError::EnvMismatch);
    }
    // Resource-ID IDOR guard (unless rule permits AUTHZ_RESOURCE_ANY)
    if cap.target_resource_id != AUTHZ_RESOURCE_ANY && cap.target_resource_id != target_resource_id {
        return Err(AuthzError::PolicyDenied);
    }
    // Check BOTH wall_clock_ms() and monotonic_ms() so NTP rollback cannot extend a Capability TTL
    if wall_clock_ms() > cap.expires_wall_ms || monotonic_ms() > cap.expires_mono_ms {
        return Err(AuthzError::Expired);
    }
    if cap.audit_seq < 1 {
        return Err(AuthzError::AuditUnavailable);
    }
    // Also verify SoD witness if policy.abac_rules[perm_bit] has require_sod_approval = true
    if _abac_requires_sod(policy, perm_bit) && !cap.sod_verified {
        return Err(AuthzError::SameDuty);
    }
    let target_dig = match sha256(bytes_from_str("caiman:tenant:v1:" + target_tenant)) {
        Ok(d) => d,
        Err(_) => return Err(AuthzError::CryptoFailed),
    };
    if !ct_equal(cap.target_digest, target_dig) {
        return Err(AuthzError::TenantMismatch);
    }
    Ok({})
}

pub fn authz_require[P: Permission](
    cap: borrow Capability,
    perm: P,
    target_tenant: Str,
    target_resource_id: Int,
    expected_env: EnvStage,
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
): Result[AuthzError, Unit] with Clock, Foreign[Crypto] {
    authz_require_bit(cap, perm.bit(), target_tenant, target_resource_id, expected_env, policy, reg)
}
```

#### Compile-Time Failure Matrix (Zero-Bypass Evidence)

| Developer Mistake / Bypass Attempt | Offending Code Outside `std/authz` | Compiler Error Code | Rule & Reason |
|---|---|---|---|
| **Forgot authorization argument** | `repo_read_customer(policy, reg, "t1", 42)` | **`E1403`** | Wrong argument count (`R-TYP-3`); missing required `cap: borrow Capability` parameter |
| **Passed raw `AuthProof`, `Int`, or `Str` instead of `Capability`** | `db_transfer_funds(proof, policy, reg, "t1", 1, idem, a, b, 100)` | **`E1401`** | Type mismatch (`R-TYP-1`): `AuthProof` (or `Int`/`Str`) cannot substitute for `borrow Capability` |
| **Forged `Capability` struct literal** | `let cap = Capability { perm_bit: 1, ... };` | **`E0706`** | `Capability` is `opaque` in `std/authz/caiman.toml` (`R-VIS-6`); literals forbidden outside `std/authz` |
| **Mutated `Capability` or `PolicyStore` field** | `cap.perm_bit = 1;` or `policy.epoch = 0;` | **`E0706`** | Field reads/writes on `opaque` types are forbidden outside `std/authz` (`R-VIS-6`) |
| **Destructured `Capability` to steal `sub`** | `let Capability { sub, .. } = cap;` | **`E0706`** | Pattern destructuring of `opaque` types is forbidden outside `std/authz` (`R-VIS-6`) |
| **Logged or printed `Capability` or `AuthProof`** | `print(cap);` or `eprint(cap);` or `log(proof);` | **`E0406`** | `Capability` and `AuthProof` hold `Classified[Str]` (`sub`, `workload_uri`), closing the `docs/spec/PACKAGES.md:32` gap (`R-SND-6`) |
| **Compared two `Capability` values (`==`)** | `if cap_a == cap_b { ... }` | **`E1401`** | Equality/ordering on types holding `Classified[Str]` is forbidden (`R-SND-6` / `R-TYP-1`) |
| **Wrote `Capability` or `CustomerRow` raw to disk** | `disk_write(f, cap)` | **`E1002`** | `disk_write` on a value holding `Classified[Str]` is rejected (`wrapper_sink`, `docs/spec/STD_CLASSIFIED.md` §1) |
| **Added new `BankPerm` variant without mapping** | `enum BankPerm { ..., WireExport }` missing in `match` | **`E1407`** | Non-exhaustive `match` in `impl Permission for BankPerm` (`R-MAT-2`) |
| **Attempted to call `__cls_audit_send` or `__cls_unwrap`** | `discard __cls_audit_send(ch, entry);` | **`E1501`** | Restricted intrinsics are hardcoded to `std/classified.cm` (`prototype/src/pkg.rs:725-731`) |
| **Duplicated linear `Capability` across two moves** | `send(ch1, cap); send(ch2, cap);` | **`E0102`** | `Capability` is `unique type`; use-after-move is rejected (`R-OWN-2`) |

---

## 6. `std/kms`: Two-Tier Envelope Encryption & GDPR Art. 17 Crypto-Shredding

`std/kms` provides authenticated envelope encryption and cryptographic erasure (GDPR Art. 17 "right to be forgotten") for Caiman applications, immutable `broker/s1` logs, and `CMSNAP01` snapshots at `+0` keywords, `+0` contextual words, `+0` error codes, and `+0` weakening of `G1`–`G8`.

### 6.1 Package Boundary, Type Rules & `EncryptedPii`

Under `docs/spec/PACKAGES.md`, any library linking C or adding foreign handles is a nested package (`layer >= 2`). Because `std/httpsclient` (`B-2419`) sits at `layer = 3` (depending on `std` at `1`, `tls` at `2`, and `dns` at `2`), `std/kms` sits at `layer = 4` (`depends = ["std", "crypto", "httpsclient"]`, `shared = ["std", "crypto"]`), while `std/kms_gcp` sits at `layer = 5` (`depends = ["std", "kms", "auth_client"]`).

Key manifest invariants (`prototype/src/pkg.rs`, `docs/spec/PACKAGES.md`):

- `KmsClient`, `Dek`, `KmsSecret`, and `PlaintextBytes` are Stage-F2 `@foreign` resource handles (`docs/design/FFI_DESIGN.md` §18 D1–D2). Even without listing them in `opaque`, the type checker enforces `E1505` on literals, destructuring, `==`, struct/enum/Vec fields, `E0403` on `Send`, and `E0107` on unclosed exit paths. Note why `PlaintextBytes` is a Stage-F2 `@foreign` handle rather than a pure-Caiman `resource type`: per `prototype/src/cgen.rs:9026-9057`, a pure-Caiman `resource type`'s `close()` does not run `on_unwind` on normal/`?` exit (and `wipe(self.buf)` would trigger `E0113`/`E0110`), whereas a Stage-F2 handle invokes `cm_kms_pt_free` (`OPENSSL_cleanse` + `free`) on `close()`, `with` exit, `?` early return, AND riverflow cancellation unwind!
- `KmsConfig`, `WrappedDek`, and `EncryptedPii` hold `Bytes`, so they are declared as `unique type` (`E0109` forbids `Bytes` inside a plain `struct`) and listed in `opaque` (`E0706` outside `std/kms`), preventing callers from forging `WrappedDek` fields or mutating `EncryptedPii` envelope headers in place. Because `print`/`eprint`/`disk_write` only check `wrapper_sink` (`Classified`), `KmsConfig` holds **zero secret tokens or AWS secret keys** (all backend credentials are passed via `std/kms`'s own Stage-F2 `KmsSecret` handle to `kms_client_open_authed`, avoiding `Option[borrow T]` `E0105` and cross-package handle leakage `E1502`/`E1505`).
- `EncryptedPii` is intentionally concrete (non-generic) in v1—matching `std/streamstore.cm`'s concrete frame structs—with typed entry points `kms_seal_pii` (`Bytes`), `kms_open_pii_into` (caller-managed `secret_new` buffer), `kms_open_pii_bytes` (`PlaintextBytes` Stage-F2 auto-cleansed handle + `kms_pt_len` / `kms_pt_copy_into`), and `kms_open_pii_str` (`Classified[Str]`).
- `shared = ["std", "crypto"]` authorizes `Bytes`, `Result`, `Option`, `Classified[Str]`, and `CryptoError` in exposed signatures (`E1505`).

### 6.2 Two-Tier KEK/DEK Architecture & Testing Seams

`std/kms` separates long-lived root wrapping keys from per-subject data keys:

1. **Tier 1 — KEK (Key Encryption Key):**
   - Lives exclusively inside the configured KMS backend; raw KEK material never enters Caiman memory or disk.
   - **Validated `KmsConfig` constructors (`opaque`, zero secrets stored in `KmsConfig`) & Stage-F2 `KmsSecret`:**
     ```caiman
     enum KmsBackend { LocalHsmMock, VaultTransit, AwsKms, GcpKms }
     enum KmsAlg { Aes256GcmHkdf, XChaCha20Poly1305 }

     pub fn kms_config_local_mock(kek_id: Str, alg: KmsAlg): Result[KmsError, KmsConfig]
     pub fn kms_config_vault(endpoint_https: Str, transit_kek_name: Str, alg: KmsAlg): Result[KmsError, KmsConfig]
     pub fn kms_config_aws(region: Str, kms_key_arn: Str, access_key_id: Str, alg: KmsAlg): Result[KmsError, KmsConfig]
     pub fn kms_config_with_cache(cfg: KmsConfig, cache_ttl_ms: Int, max_entries: Int): Result[KmsError, KmsConfig]
     pub fn kms_secret_from_bytes(raw: var Bytes): Result[KmsError, KmsSecret] with Foreign[Kms], Foreign[Crypto]
     pub fn kms_client_open_mock(cfg: borrow KmsConfig): Result[KmsError, KmsClient] with Foreign[Kms], Foreign[Crypto]
     pub fn kms_client_open_authed(cfg: borrow KmsConfig, auth_secret: borrow KmsSecret): Result[KmsError, KmsClient] with Foreign[Kms], Foreign[Crypto]
     ```
     (`kms_config_vault` and `kms_config_aws` validate `https://` endpoints and non-empty KEK IDs; `kms_secret_from_bytes` wipes `raw` unconditionally across both `Ok` and `Err` paths via `wipe(raw)`; Vault tokens and AWS secret access keys pass exclusively via Stage-F2 `KmsSecret` into `kms_client_open_authed` and are `OPENSSL_cleanse`d on `KmsClient.close()` / unwind.)
   - **Production backends** (`Net`, `Clock`, `Suspend`, `Foreign[Tls]`, `Foreign[Kms]`):
     - **HashiCorp Vault Transit**: HTTPS `POST /v1/transit/encrypt/:kek` and `/decrypt/:kek` over `std/httpsclient` (`B-2419`) with mTLS (`B-2410`) or token header held inside `KmsClient` (never logged).
     - **AWS KMS**: HTTPS `POST` (`TrentService.GenerateDataKey`, `Encrypt`, `Decrypt`) over `std/httpsclient` signed with AWS Signature Version 4 (`HMAC-SHA256` + `SHA-256` via `cm_kms.c` / `std/crypto`, with credentials held inside `KmsClient` and cleansed on close).
     - **GCP Cloud KMS (`std/kms_gcp`, `layer = 5`)**: HTTPS `POST` (`encrypt`, `decrypt`) over `std/httpsclient` authenticated with an OAuth2 bearer token supplied by `std/auth_client` (wrapping `std/kms` + `std/auth_client` at `layer = 5` so `std/kms` stays at `layer = 4` without an `E1504` cycle or same-layer violation).
   - **Key-wrapping operations**: `kms_generate_dek` creates a fresh 256-bit `DEK` (`RAND_bytes` via `cm_kms.c`, or KMS `GenerateDataKey`) and returns `(WrappedDek, subject_key_id)` or opens a short-lived `Dek`; `kms_unwrap_dek(client, wrapped, expected_subject_key_id, now_mono_ms)` verifies `wrapped.subject_key_id == expected_subject_key_id` (constant-time `ct_equal`), sends `WrappedDek` (plus AAD context binding `subject_key_id`) to the KEK backend (or `O6` LRU cache), and returns a `Dek` handle.
2. **Tier 2 — DEK (Data Encryption Key)**:
   - One 256-bit `DEK` per data subject or tenant, keyed by a pseudonymous `subject_key_id` (16-byte CSPRNG UUIDv4 or 32-byte `HMAC-SHA256(pseudonym_key, tenant_id || subject_ref)`).
   - **Zero PII in identifiers**: `subject_key_id` MUST NOT contain email addresses, national IDs, account numbers, or raw usernames. Because `subject_key_id` remains readable in `EncryptedPii` headers and `broker/s1` logs after erasure, any PII embedded in the key ID would violate Art. 17 even after DEK destruction.
3. **Two-Layer Testing Seam (`LocalHsmMock` vs `TestEnvelopeStore`)**:
   - Under Stage-F2 (`docs/design/FFI_DESIGN.md` §18 D1, D6), the interpreter has no representation for `@foreign` handles (`KmsClient`, `Dek`), so any unit reaching them runs `c-only` (`caiman-proto test --engine c`).
   - **`LocalHsmMock` (`c-only`, inside `cm_kms.c`)**: Deterministic in-process KEK table and `WrappedDek` store executed under `--run-c` and `caiman-proto test --engine c` (plain, ASan, UBSan, and LeakSanitizer). Exercises real OpenSSL `EVP_aes_256_gcm` / `HKDF-SHA256` / `XChaCha20-Poly1305` and `OPENSSL_cleanse` paths without external network services. Supports deterministic `kms_shred_subject` (deletes and cleanses the subject's `KEK` slot / `DEK` wrap key so subsequent unwraps return `Err(KmsError::KeyShredded)`).
   - **`TestEnvelopeStore` (pure Caiman, both engines)**: A non-cryptographic state-machine stand-in using pure Caiman `Bytes` framing (tagged explicitly as a test-only stand-in in `std/kms`, making zero cryptographic security claims, matching the `std/audit.cm` SHA-256 model pattern in `docs/design/AUDIT_LOG_DESIGN.md` §4). Allows `broker/s1/sim.cm` and `--seed` interpreter fault-injection suites to test Art. 17 tombstone propagation, `snap.<event>` compaction, and `CMSNAP01` recovery on both engines.

### 6.3 In-Memory DEK Protection (`Classified[Bytes]` `E1401` vs Stage-F2 `Dek`)

#### Why `Classified[Bytes]` Cannot Be Used Today

In `prototype/src/types.rs:11680-11695` (`classified_payload`, invoked at `types.rs:2928-2936`), `Classified[T]` strictly permits **only `Int` and `Str`**:

```rust
// prototype/src/types.rs:11682-11695
let ok = match self.resolve(payload) {
    Ty::Int | Ty::Str => true,
    Ty::Var(v) if self.int_vars.contains(&v) => { ... true }
    _ => false,
};
// Otherwise emits E1401: "`Classified[...]`: the payload of a Classified wrapper is `Int` or `Str` (R-SND-6)"
```

`Classified[T]` is an erased, copyable wrapper (`docs/spec/STD_CLASSIFIED.md` §1, §2.6), whereas `Bytes` is `unique`/linear. Writing `Classified[Bytes]` is rejected at compile time with **`E1401`** on current `main`. Furthermore, Caiman frees plain `Bytes` blocks without zeroing (`std/crypto/crypto.cm:66`; `runtime/rt_pool.h:102-120` only zeroes `b->size - n` past `n` when `zero=0`, leaving bytes `[0, n)` unwiped on pooled reuse in `rt_blk_get`, and `malloc` at line `120` is unzeroed). Any `?` early return or riverflow cancellation before manual `wipe(buf)` leaves plaintext bytes in `rt_pool` (`docs/spec/STD_CRYPTO.md` §5 case 3).

#### Stage-F2 `Dek` and `KmsClient` Handles (`+0` Compiler Changes)

`std/kms` eliminates raw `Bytes` key custody in Caiman code by holding the unwrapped 256-bit `DEK` solely inside a Stage-F2 foreign resource handle:

```caiman
enum KmsError {
    KeyShredded,
    IntegrityFailed,
    AuthFailed,
    BackendUnavailable,
    InvalidInput,
    RateLimited,
    InternalError
}
impl Error for KmsError { code: "E_KMS", retryable: false, personal: false }

@foreign(lib: Kms, reason: "wipes the 32-byte plaintext DEK with OPENSSL_cleanse and frees the handle state", closes: cm_kms_dek_free)
resource type Dek closes KmsError { }

@foreign(lib: Kms, reason: "wipes all cached DEK slots and credential buffers with OPENSSL_cleanse and frees client state", closes: cm_kms_client_free)
resource type KmsClient closes KmsError { }

@foreign(lib: Kms, reason: "wipes KMS backend credential buffer with OPENSSL_cleanse and frees handle state", closes: cm_kms_secret_free)
resource type KmsSecret closes KmsError { }

@foreign(lib: Kms, reason: "wipes decrypted plaintext buffer with OPENSSL_cleanse and frees handle state", closes: cm_kms_pt_free)
resource type PlaintextBytes closes KmsError { }
```

Compiler and runtime guarantees enforced automatically on `Dek`, `KmsClient`, `KmsSecret`, and `PlaintextBytes`:

1. **Deterministic erasure on every exit path (`E0107`, `docs/design/FFI_DESIGN.md` §18 D1):** The compiler synthesizes `on_unwind(self) { discard self.close(); }` for `@foreign ... resource type`. Calling `dek.close()`, exiting a `with dek = ...? { ... }` block normally, returning early via `?`, or cancelling the owning riverflow invokes `cm_kms_dek_free(void *p)` (and likewise `cm_kms_pt_free` / `cm_kms_secret_free`) **at most once** (guarded by the handle's `rt_serial` registration). Inside `cm_kms.c`, `cm_kms_dek_free` and `cm_kms_pt_free` execute `OPENSSL_cleanse` before `free(h)`. Leaving any handle unclosed on any path is a compile error (**`E0107`**).
2. **No suspension while holding a plaintext `Dek` (`E0119`):** Attempting to hold an owned `Dek` (or `Option[Dek]` / `Result[KmsError, Dek]`) across a `Suspend` point is rejected (`E0119`), bounding the in-memory plaintext lifetime to synchronous CPU execution inside the `with` block.
3. **Thread-local isolation (`E0403`):** Both `Dek` and `KmsClient` are non-`Send` (`types.rs` `not_send`). Attempting to `spawn` a task capturing `Dek` or send `Dek` / `Option[Dek]` over a `Channel` fails with **`E0403`**.
4. **No structural leakage or comparison (`E1505`):** Callers cannot construct literals (`Dek { ... }`), destructure fields, store `Dek` inside a `struct`, `unique type`, `resource type`, `enum`, or `Vec` (`E1505` / `E0111`), or compare two handles with `==` (`E1505`).
5. **Optional LRU DEK cache custody & multi-handle coherence (`O6`):** Because `E1505` and `E0111` forbid storing `Dek` inside Caiman structs or `Vec`s and `E0403` forbids channels (`!Send`), per-worker `KmsClient` handles cannot be shared across `spawn` boundaries. Any optional short-TTL bounded LRU cache (`O6`) **lives inside `cm_kms.c` as a mutex-protected process-wide table keyed by `(backend_endpoint_hash, kek_id_hash, subject_key_id)`** (or is accessed through a single-owner KMS actor returning `Send` `EncryptedPii` / `Classified[Str]`). Caiman wrappers explicitly pass `now_mono_ms: Int = monotonic_ms()` into `cm_kms.c` LRU lookup/insert calls (preserving `--test-clock` and `--seed` determinism per `RT2-14` rather than calling `CLOCK_MONOTONIC` directly inside C!), and `kms_evict_subject` / `kms_shred_subject` immediately cleanses every cached copy across the entire pod via `OPENSSL_cleanse` (alongside TTL expiry, `KmsClient.close()`, and `term_signal()` shutdown drain).
6. **Shim memory-safety rules (`prototype/src/cgen.rs:5664, 5691-5693`, `B-2325`):** In `prototype/src/cgen.rs:5691-5693`, `gen_foreign_body` lowers empty `BorrowBytes` to `(const uint8_t*)""` and `VarBytes` to `&rt_foreign_empty_byte` (`cgen.rs:5880`). Following `std/crypto/cm_crypto.c:18-48` and `std/uds_tls/cm_uds_tls.c:911-998`, every `cm_kms.c` entry point MUST additionally guard `n == 0 || !ptr` with a local `uint8_t dummy = 0` sentinel, reject lengths above `INT_MAX` or `CM_KMS_MAX_PT` (`1_048_576` = `1 MiB`, matching `secret_new`), clear OpenSSL error queues (`ERR_clear_error()`), and call `OPENSSL_cleanse` on all stack key/tag buffers and output buffers on every `-1` / `-2` error path.

#### Canonical `with` Scope Discipline & Honest Plaintext Buffer Semantics

```caiman
// Application / domain boundary (layer >= 5 or default package `main`):
// composes `std/authz` (`cap: borrow Capability`, `authz_require`) with `std/kms` (`KmsClient`, `EncryptedPii`).
pub fn read_customer_email(
    client: borrow KmsClient,
    wrapped: borrow WrappedDek,
    env: borrow EncryptedPii,
    cap: borrow Capability,
    policy: borrow PolicyStore,
    reg: borrow SubjectRegistry,
    target_tenant: Str,
    customer_id: Int,
): Result[KmsError, Classified[Str]] with Foreign[Kms], Foreign[Crypto], Net, Clock, Suspend {
    // 1. Defense-in-depth capability, subject-epoch, resource-ID, and tenant-isolation check (`std/authz`)
    //    before touching KMS (and omitting `cap` at call sites fails with E1403/E1401).
    match authz_require(cap, BankPerm::ViewCustomer, target_tenant, customer_id, EnvStage::Prod, policy, reg) {
        Ok(_) => {},
        Err(_) => return Err(KmsError::AuthFailed),
    }
    let context_aad = bytes_from_str("customers\0email\0" + int_str(customer_id));
    let aad = kms_aad_for(env, context_aad);
    let subj_id = kms_envelope_key_id(env);
    with dek = kms_unwrap_dek(client, wrapped, subj_id, monotonic_ms())? {
        // 2. Decrypts into a fixed-capacity secret_new buffer; on any `?` or
        //    riverflow cancel inside this block, cm_kms_dek_free cleanses `dek`.
        kms_open_pii_str(dek, env, aad)
    }
}
```

**Post-decrypt plaintext buffer rules (`runtime/rt_pool.h:102-120`, `runtime/rt_hdr.h:56-105`):**
1. **`kms_open_pii_into(dek, env, aad, out: var Bytes)` and Stage-F2 `PlaintextBytes` (`kms_open_pii_bytes`):** For high-assurance binary or string PII where zero `rt_pool` residue is required, callers either decrypt into a caller-managed `secret_new` buffer via `kms_open_pii_into` (followed by `wipe(out)`) or receive a Stage-F2 `@foreign` handle `PlaintextBytes` via `kms_open_pii_bytes`, reading its length/bytes with `kms_pt_len(pt)` and `kms_pt_copy_into(pt, out)`. Because `PlaintextBytes` is a Stage-F2 handle, `cm_kms_pt_free` runs `OPENSSL_cleanse` on `close()`, `with` exit, `?` early return, AND riverflow cancellation unwind (avoiding pure-Caiman `resource type` `close()`/`E0113`/`E0110` limits per `prototype/src/cgen.rs:9026-9057`). Note: `ct_len == 0` (empty plaintext) skips `secret_new(0)` (which would return `InvalidLength`) and handles zero-length envelopes cleanly without allocating.
2. **Single-frame plaintext cap (`CM_KMS_MAX_PT = 1_048_576`):** Single `EncryptedPii` records cap plaintext at `1 MiB` (`1_048_576` bytes), matching `std/crypto`'s `secret_new` capacity limit (larger payloads chunk into sequential `EncryptedPii` frames).
3. **Honest `kms_open_pii_str` `rt_str` boundary:** `kms_open_pii_str` allocates `secret_new(ct_len)` (when `ct_len > 0`), validates UTF-8, wraps the result via `classify(...)` (`Classified[Str]`), and calls `wipe(pt_buf)` on both `Ok` and `Err` paths. Calling `wipe(pt_buf)` clears the `Bytes` decryption buffer, **but** `str_from_bytes` copies the bytes into a runtime `rt_str` (`runtime/rt_hdr.h:56-105`), which `rt_str_release` returns unwiped to `rt_pool` (and `rt_str_pin` marks `RT_F_IMMORTAL` when stored in structs). Thus `Classified[Str]` enforces compile-time `print`/`eprint`/`log`/`disk_write`/`==` containment (`E0406`/`E1002`/`E1401`), not `rt_pool` erasure of `Str` copies (`docs/spec/STD_CRYPTO.md` §5 case 4); callers requiring zero heap residue on `Str` drops keep PII inside `PlaintextBytes` / `kms_open_pii_into` + `wipe` until `O1(B)` lands.

### 6.4 AEAD Nonce-Reuse & Key-Commitment Analysis

Long-lived event logs (`broker/s1`) and compacted snapshots (`CMSNAP01`) can accumulate millions or billions of records under a single tenant or subject `DEK` over multi-year retention windows. Choosing an AEAD construction requires bounding both **nonce-collision probability** and **key-commitment failures**.

#### Quantitative Nonce-Reuse Birthday Bounds

For a `b`-bit random nonce space of size $N = 2^b$ and $q$ encryptions under a single key, the birthday collision probability is bounded by:

$$P_{\text{coll}}(q, b) \le \frac{q(q - 1)}{2 \cdot 2^b} \approx \frac{q^2}{2^{b+1}}$$

| Construction | Nonce / Salt Size | Subkey Derivation | Collision Bound ($P_{\text{coll}} \le 2^{-32}$) | Failure Mode on Collision |
|---|---|---|---|---|
| **Raw `AES-256-GCM` (random 96-bit IV)** | $b = 96$ bits | None (`DEK` used directly) | **$q \approx 2^{32.5}$** ($\approx 6 \times 10^9$ msgs; NIST SP 800-38D caps random 96-bit IVs at $2^{32}$) | **Catastrophic**: XOR of plaintexts leaked AND GHASH authentication key $H = E_K(0^{128})$ recovered, allowing arbitrary ciphertext forgery across the entire log. |
| **`AES-256-GCM` + per-record 256-bit salt (`HKDF-SHA256`)** (Option A) | $b = 256$-bit random salt + fixed 96-bit `nonce = 0` | `subkey = HKDF-SHA256(ikm=DEK, salt=record_salt, info=aad_ctx, len=32)` | **$q \approx 2^{112.5}$** (at $q = 2^{64}$ msgs, $P_{\text{coll}} \le 2^{-129}$) | Each derived `subkey` encrypts **exactly one** message with `nonce = 0`; GHASH key $H_i = E_{\text{subkey}_i}(0^{128})$ is independent per record. |
| **`XChaCha20-Poly1305`** (Option B) | $b = 192$ bits (`nonce[0..16]` to `HChaCha20`, `nonce[16..24]` to ChaCha20) | `subkey = HChaCha20(DEK, nonce[0..16])` | **$q \approx 2^{80.5}$** (at $q = 2^{64}$ msgs, $P_{\text{coll}} \le 2^{-65}$) | Standard 192-bit extended-nonce stream cipher; no hardware AES-NI/ARMv8-CE dependency; Poly1305 one-time key per `HChaCha20` subkey. |

**Recommendation (`O3`):** Use **`AES-256-GCM` with per-record 256-bit random salt and `HKDF-SHA256` subkey derivation (`nonce = 0`)** as the default (`alg_id = 1`), and support **`XChaCha20-Poly1305`** (`alg_id = 2`) where `HChaCha20` is enabled (`O2`). Both eliminate the $2^{32}$ random-IV GCM cliff completely while `alg_id = 1` reuses OpenSSL `EVP_aes_256_gcm()` already proven in `std/uds_tls/cm_uds_tls.c:911-998`.

#### Key-Commitment, Key Separation & Caller Context Binding

Standard `AES-GCM` and `ChaCha20-Poly1305` are **not key-committing** (an adversary who chooses or swaps keys, or a caller bug passing the wrong `DEK` for a given `subject_key_id`, can cause silent multi-key collisions or misattributed decryption), and binding only the envelope's own header permits cross-column or cross-record ciphertext transplantation within the same subject. `std/kms` enforces three complementary defenses:

1. **Context-Bound Associated Data (`AAD` via `kms_aad_for(env, context_aad)`):** Every `kms_seal_pii` and `kms_open_pii_*` call binds the envelope prefix, the **full** `salt_or_nonce` (24 B or 32 B), and caller-supplied record/column context (`context_aad`, e.g., `table || "\0" || column || "\0" || record_id`):
   $$\text{AAD} = \texttt{"CMKMS1"} \parallel \text{version}_{1\text{B}} \parallel \text{alg\_id}_{1\text{B}} \parallel \text{subject\_key\_id}_{32\text{B}} \parallel \text{kek\_id\_hash}_{32\text{B}} \parallel \text{salt\_or\_nonce} \parallel \text{context\_aad}$$
   Tampering with `subject_key_id`, `kek_id_hash`, `salt_or_nonce`, or moving an `EncryptedPii` blob from `home_address` to `billing_name` or record `A` to record `B` fails tag verification (`KmsError::IntegrityFailed`).
2. **Independent Encryption & Commitment Keys (`alg_id = 1` and `alg_id = 2`):**
   - For **`alg_id = 1`** (`HKDF-SHA256` + `AES-256-GCM`), `HKDF-SHA256(ikm = DEK, salt = salt32, info = "CAIMAN-KMS-V1" || AAD, len = 64)` produces `enc_key = okm[0..32]` and an independent `commit_key = okm[32..64]`, setting `commit_tag = hmac_sha256(commit_key, AAD)`.
   - For **`alg_id = 2`** (`XChaCha20-Poly1305`), `enc_key = HChaCha20(DEK, nonce24[0..16])` (used exclusively for `ChaCha20-Poly1305`), while `commit_tag = cm_blake2b_keyed(key = DEK, msg = "CAIMAN-KMS-COMMIT-V1" || AAD, outlen = 32)` (deriving commitment via collision-resistant keyed BLAKE2b over the full 24-byte nonce and `context_aad`, completely separated from `enc_key`).
3. **Branchless Constant-Time Verification in `cm_kms.c`:** Decryption ALWAYS computes `commit_diff = CRYPTO_memcmp(commit_tag, expected_commit, 32)` **and** runs the full AEAD decryption + tag verification (`aead_ok = (EVP_DecryptFinal_ex(...) == 1)`), combining them without early-return short-circuiting (`ok = (commit_diff == 0) & (aead_ok == 1)`), calling `OPENSSL_cleanse(out, outn)` on failure, and returning `Err(KmsError::IntegrityFailed)` so neither timing nor error codes leak which check failed.

### 6.5 Binary Wire Layout of `EncryptedPii`

All multi-byte integers are big-endian (matching `std/audit.cm` and `std/streamstore.cm`). Total overhead per record is **156 bytes** (`alg_id = 1`: `72 + 32 + 32 + 4 + 16`) or **148 bytes** (`alg_id = 2`: `72 + 24 + 32 + 4 + 16`).

| Offset | Size (B) | Field | Notes |
|---|---|---|---|
| `0` | `6` | `magic` | ASCII `"CMKMS1"` (`0x434d4b4d5331`) |
| `6` | `1` | `version` | `1` |
| `7` | `1` | `alg_id` | `1` = `HKDF-SHA256 + AES-256-GCM (nonce=0)`; `2` = `XChaCha20-Poly1305` |
| `8` | `32` | `subject_key_id` | Pseudonymous 32-byte subject/tenant key identifier (zero PII) |
| `40` | `32` | `kek_id_hash` | `SHA-256` of backend KEK ARN/resource path + key version |
| `72` | `32` (or `24`) | `salt_or_nonce` | 32-byte CSPRNG salt (`alg_id=1`) or 24-byte CSPRNG nonce (`alg_id=2`) |
| `104` (or `96`) | `32` | `commit_tag` | 32-byte key-commitment tag (derived independently of `enc_key`, binding `AAD` + `salt_or_nonce` + `context_aad`) |
| `136` (or `128`) | `4` | `ct_len` | `u32` big-endian ciphertext byte length (`0 <= ct_len <= 1,048,576`, matching `secret_new` cap) |
| `140` (or `132`) | `ct_len` | `ciphertext` | AEAD ciphertext |
| `140+ct_len` (or `132+ct_len`) | `16` | `aead_tag` | 16-byte GCM / Poly1305 authentication tag |

`AAD` covers serialized envelope header bytes `[0 .. 104)` (`alg_id=1`) or `[0 .. 96)` (`alg_id=2`) — including `salt_or_nonce` — concatenated with caller-supplied `context_aad`.

### 6.6 Mathematical & Structural GDPR Art. 17 Proof over `broker/s1` & `CMSNAP01`

This section proves that destroying a subject's `DEK` (`kms_shred_subject(subject_key_id)`) achieves GDPR Art. 17 erasure across both `broker/s1` immutable logs and `std/streamstore.cm` `CMSNAP01` snapshots **without modifying existing WAL segments or breaking replication invariants**.

#### Part A — Invariance of `broker/s1` WAL, Kafka v2 CRC, Sparse Index, and 2-of-3 Quorum

From `docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §1 B4, §3.1, §5.2, and §7.3:

1. **WAL record structure:** Each record in `wal-<first_group_seq, 20 digits>.log` is framed as:
   $$\text{WalRec} = \text{length}_{4\text{B}} \parallel \text{crc32c}(\text{rest})_{4\text{B}} \parallel \text{partition\_id}_{4\text{B}} \parallel \text{leader\_epoch}_{4\text{B}} \parallel \text{group\_seq}_{8\text{B}} \parallel \text{base\_offset}_{8\text{B}} \parallel \text{KafkaV2Batch}$$
   Inside `KafkaV2Batch`, the batch CRC-32C covers `attributes (p+21) .. end`, while `baseOffset (p+0)` and `partitionLeaderEpoch (p+12)` are stamped by the leader without recomputing the batch CRC (`broker/broker_std.cm:139-166`).
2. **Opaque payload & pseudonymous key placement:** Producers serialize PII strictly as `EncryptedPii` bytes inside Kafka record values **before** producing to `broker/s1`. Non-PII structural fields (`partition_id`, `group_seq`, `base_offset`, `producerId`, `producerEpoch`, `baseSequence`) stay outside `EncryptedPii`, and Kafka record **`key`s in `snap.<event>` and other compacted topics MUST also be pseudonymous** (UUID/HMAC token matching `subject_key_id`, never raw email/SSN/user IDs).
3. **Theorem (Zero-Mutation WAL & Consensus Invariance):** Let $W_t$ be the byte sequence of all closed and open WAL segments across the 3-broker StatefulSet at time $t$, and let `HW` be the quorum high watermark (`group_seq` durable via `fdatasync` on $\ge 2$ of $3$ replicas). Executing `kms_shred_subject(subject_key_id)` mutates **only** the `std/kms` key store (destroying `DEK` and all `WrappedDek` / KEK-level wrap state for `subject_key_id`, plus appending a pseudonymous `AuAction` audit entry). Because `broker/s1` does not read `std/kms` to verify frames or replicate logs:
   - Every byte of $W_t$ is untouched: WAL `crc32c`, Kafka v2 `crc32c`, sparse index entries `(base_offset, wal_segment, wal_pos)` (`docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §3.1), `(leader_epoch, start_offset)` caches, and 2-of-3 `HW` remain **100% invariant**.
   - Follower `REPL Append` / `Truncate` (`§5.2`–`§5.3`) and windowed 2 MiB crash recovery (`§3.2`) require zero `std/kms` lookups and cannot stall if a subject key is shredded.
4. **Theorem (Compaction Non-Resurrection in `snap.<event>`):** Under `docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §7.3, `snap.<event>` compaction tracks the latest WAL offset per pseudonymous actor key in a SwissTable and performs **log-structured copy-forward cleaning** by re-appending the raw `CMSNAP01` value bytes to the WAL tail before deleting old segments. Because compaction copies the opaque `EncryptedPii` bytes verbatim without decrypting or re-serializing plaintext PII, compaction **never resurrects erased plaintext** and preserves the encrypted tombstones cleanly until segment retention expires.

#### Part B — Computational Unrecoverability Reduction (IND-CPA -> `Err(KmsError::KeyShredded)`)

Let $\mathcal{A}$ be any probabilistic polynomial-time (PPT) adversary given:
- the complete historical WAL $W_t$ and compacted `snap.<event>` records containing `EncryptedPii` envelopes $E_1, \dots, E_m$ for `subject_key_id`,
- access to `std/kms` **after** `kms_shred_subject(subject_key_id)` has completed (and evicted any `O6` cache slot via `kms_evict_subject`).

Assuming:
1. All copies of `DEK` for `subject_key_id` (in `KmsClient` LRU, `Dek` handles, and external KMS/backing store) have been zeroized/deleted, and
2. `HKDF-SHA256` is a secure PRF and `AES-256-GCM` (or `XChaCha20-Poly1305`) is IND-CPA / AEAD-secure,

then each per-record subkey $\text{subkey}_i = \text{HKDF-SHA256}(\text{DEK}, \text{salt}_i, \text{AAD}_i)$ is computationally indistinguishable from an independent uniform 256-bit key (with salt collision probability $\le q^2 / 2^{257}$ for `alg_id=1`, or 192-bit nonce collision probability $\le q^2 / 2^{193}$ for `alg_id=2`). Therefore, $\mathcal{A}$'s advantage in distinguishing any encrypted PII field in $W_t$ from uniform random bytes of the same length is negligible in the security parameter ($\lambda = 256$). On the application path, `kms_unwrap_dek` deterministically returns **`Err(KmsError::KeyShredded)`**, which replay consumers interpret as a **tombstone** (omitting or redacting the erased subject without failing stream recovery).

#### Part C — Proof over `CMSNAP01` (`std/streamstore.cm:166-226`) & Ping-Pong Slot Invariant

In `std/streamstore.cm:166-226`, `ss_snap_encode` writes:

$$\text{Frame} = \text{size}_{4\text{B}} \parallel \text{crc32c}_{4\text{B}} \parallel \underbrace{\text{magic}(\texttt{CMSNAP01}) \parallel \text{format}(1) \parallel \text{gen} \parallel \text{partition} \parallel \text{resume} \parallel \text{input\_chk} \parallel \text{cfg\_digest} \parallel \text{rule\_digest} \parallel \text{nrec} \parallel \text{state\_len}}_{10 \times 8\text{B} = 80\text{B header (SS\_HDR)}} \parallel \text{state\_bytes}$$

1. **Snapshot framing invariance:** When `state_bytes` stores PII strictly inside serialized `EncryptedPii` envelopes (alongside non-PII counters/bitboards), `ss_snap_encode` computes `crc32c` over the 80-byte header and the ciphertext bytes, and `ss_snap_decode` (`std/streamstore.cm:191-226`) validates `size`, `crc32c`, `magic`, `format`, `cfg_digest`, and `state_len` without touching `std/kms`. Shredding `subject_key_id` leaves `state_len`, `cfg_digest`, `rule_digest`, `nrec`, and the frame `crc32c` unchanged; `ss_pick` and `ss_snap_decode` succeed normally. *(Note: `ss_recover` in `std/streamstore.cm:760` validates `std/stream.cm`'s 256-byte `SeState` layout via `se_state_check`, so generic `EncryptedPii` snapshots use `ss_pick` + `ss_snap_decode` directly.)*
2. **Ping-pong `snapshot.0` / `snapshot.1` slot invariant (`std/streamstore.cm:155-160`):** `std/streamstore.cm` alternates snapshot writes between `snapshot.0` (even `gen`) and `snapshot.1` (odd `gen`) via `ss_slot(g) = g % 2` (`docs/spec/STD_STREAMSTORE.md` §2).
   - **Invariant:** If every snapshot from `gen = 1` writes PII solely as `EncryptedPii`, neither `snapshot.0` nor `snapshot.1` ever holds plaintext PII, so shredding `DEK` covers both slots immediately.
   - **Crash-safe migration requirement:** If an existing store upgrades from unencrypted `state_bytes` to `EncryptedPii`, the migration procedure **MUST write and `file_replace` + `dir_sync` two consecutive encrypted generations (`gen` and `gen + 1`), unlink any `.tmp` residue, AND verify both `snapshot.0` and `snapshot.1` decode with encrypted format version via `ss_snap_decode`** before declaring erasure compliance. Writing only one encrypted generation (or crashing mid-migration) leaves the prior unencrypted state intact in the opposite ping-pong slot (`snapshot.((gen + 1) % 2)`).

#### Part D — Honest Statement of Residual Operational Limits

Crypto-shredding is only as complete as the boundaries around the destroyed `DEK`:

1. **Backup & replica DEK retention:** If `WrappedDek` records or the underlying KMS `KEK` itself is retained in offline database backups, KMS soft-delete grace windows (e.g., AWS KMS 7–30 day pending deletion), or HSM snapshots, erasure is delayed until those key backups expire or are purged. (Shredding the **per-subject `DEK`** inside a mutable KMS secret/table immediately rather than waiting on a shared `KEK` avoids multi-tenant blast radius, provided the `DEK` itself is not backed up indefinitely.)
2. **Cached `DEK` TTL window (`O6`):** If the optional in-shim LRU cache (`O6`) is enabled, pods that have not yet processed `kms_evict_subject` (or whose cache TTL has not expired) retain the unwrapped `DEK` in `cm_kms.c` memory until eviction/expiry. Applications requiring sub-second Art. 17 cutover must either disable caching (`ttl_ms = 0`) or broadcast `kms_evict_subject` over `std/actor_mesh` / control plane.
3. **Length & metadata side channels:** `EncryptedPii` hides plaintext content, not message count, timestamps, `ct_len` (ciphertext length), or pseudonymous `subject_key_id` linkage across events. Fixed-padding plaintext before `kms_seal_pii` is the caller's choice if PII field length itself is sensitive (e.g., distinguishing short vs long names).
4. **Non-`std/kms` copies:** Plaintext PII already materialized in `Classified[Str]` values, `rt_pool` buffers not allocated via `secret_new`+`wipe`, OS swap, or core dumps outside `cm_kms.c` is outside `std/kms` custody (`docs/spec/STD_CRYPTO.md` §5 cases 3–5).

---

## 7. Open Owner Decisions (`O1..O7`)

Each item below is for the owner to decide and record in `DECISIONS.md` (`AGENTS.md` "Decisions"). Plain-English summaries are provided alongside the engineering trade-offs.

| Id | Question | Options | Recommendation and why | Reversal trigger |
|---|---|---|---|---|
| **O1** | **How should Caiman protect decrypted encryption keys (`DEK`) in memory?** *(Glossary: a "Stage-F2 handle" is an opaque C-backed object whose cleanup function runs automatically when a scope exits, errors, or cancels; `Classified[Bytes]` would mean extending the compiler's PII wrapper to support raw byte buffers.)* | **(A)** Use a Stage-F2 foreign handle (`Dek`) backed by `cm_kms.c` (`OPENSSL_cleanse` on close/unwind) with `+0` compiler changes; **(B)** Extend the compiler's `Classified[T]` in `prototype/src/types.rs` and `runtime/` to support `Classified[Bytes]` with automatic zero-on-free. | **A** for v1. It compiles today with zero compiler changes (`+0` surface, `+0` runtime risk), prevents `Dek` from being stored in structs (`E1505`), sent across threads (`E0403`), or leaked (`E0107`), and guarantees `OPENSSL_cleanse` on `?` and cancellation unwind. | If application authors routinely need to store `DEK` handles inside long-lived structs or pass them across channels, reopen `(B)` as a dedicated compiler lane. |
| **O2** | **What OpenSSL version floor and C shim strategy should `std/auth` and `std/kms` use for PASETO v4 (`HChaCha20` + keyed `BLAKE2b-256`) and `HKDF-SHA256`?** *(Glossary: PASETO v4 needs two algorithms—XChaCha20 and BLAKE2b—that OpenSSL 1.1.1 lacks in its simple APIs, whereas OpenSSL 3.0+ provides HKDF/BLAKE2b directly.)* | **(A)** Require OpenSSL `3.0+` (`0x30000000L`) for `std/auth`/`std/kms` (`EVP_KDF` HKDF, `BLAKE2b-256`) plus a small self-contained `HChaCha20` C shim pinned by `caiman.lock`; **(B)** Support OpenSSL `1.1.1` (`0x10101000L`, matching `std/tls`/`std/uds_tls`) with `#if` fallback wrappers + `caiman.lock`-pinned `HChaCha20`/`BLAKE2b-256` C shim; **(C)** Vendor `libsodium` or `Monocypher` under `vendor/` + `caiman.lock`. | **B** (`1.1.1` compatibility macro + `3.0+` fast path, with `HChaCha20`/`BLAKE2b-256` minimal C shim pinned by `caiman.lock`). Every Tier-1 Linux/macOS host we build on already runs OpenSSL `1.1.1+` (`3.6.5` on the dev Mac), and `(B)` avoids breaking older Tier-1 CI images while avoiding a whole third-party library like `libsodium` until needed. | If OpenSSL `1.1.1` is formally retired across all Tier-1 runners (setting `3.0+` globally), remove the `1.1.1` `#if` branches; if post-quantum or richer NaCl primitives are needed, evaluate `(C)`. |
| **O3** | **Which authenticated encryption mode should `std/kms` use as default for `EncryptedPii` in long-lived logs?** *(Glossary: "nonce reuse" happens if two messages ever pick the same random number under one key, which breaks encryption; "birthday bound" is how many messages you can send before a random collision becomes likely.)* | **(A)** `AES-256-GCM` with a per-record 256-bit random salt and `HKDF-SHA256` subkey (`nonce = 0`), plus `XChaCha20-Poly1305` as `alg_id = 2`; **(B)** `XChaCha20-Poly1305` (192-bit random nonce) as the sole default; **(C)** Plain `AES-256-GCM` with 96-bit random nonces. | **A**. Never choose `(C)`: 96-bit random GCM hits its safety limit at ~4 billion ($2^{32}$) records under one key and fails catastrophically on collision. `(A)` derives a fresh one-time key per record from a 256-bit salt (safe past $2^{112}$ records), uses hardware AES already proven in `std/uds_tls`, and keeps `XChaCha20-Poly1305` available as `alg_id = 2`. | If deployment targets CPUs without hardware AES acceleration where `XChaCha20-Poly1305` is simpler and faster in software, flip the default `alg_id` to `2`. |
| **O4** | **Should `std/auth` be split into an offline package and an HTTP client package, or shipped as one layer-4 package?** *(Glossary: Caiman's package "layer" rule says a package can only import packages with a strictly lower layer number, preventing circular dependencies.)* | **(A)** Split into `std/auth` (`layer = 3`, offline PASETO/JWT/claims verification, zero HTTP dependency) and `std/auth_client` (`layer = 4`, JWKS fetcher + OAuth2 M2M over `std/httpsclient` at `layer = 3`); **(B)** Single `std/auth` package at `layer = 4` depending on `std/httpsclient`. | **A**. Splitting keeps `std/auth` usable immediately without waiting on `B-2419` (`std/httpsclient`), lets pure/offline services and `broker/s1` avoid linking TLS/DNS/HTTP, and keeps `std/authz` cleanly layered above `std/auth` at `layer = 4`. | If the split creates ergonomic friction for web-gateway authors (`two imports instead of one`) once `B-2419` ships, re-export convenience facades in `std/auth_client`. |
| **O5** | **When `std/authz` grants a `Capability`, must it always wait for the audit log disk sync (`fsync`) before returning?** *(Glossary: synchronous ACK waits for the log writer to flush to disk before allowing the action; async/sampled would return immediately.)* | **(A)** Always synchronous `AuditSink` ACK (`recv(rep)` after `file_sync`) for every `authz_authorize` call; **(B)** Configurable per-policy: synchronous `AuditSink` ACK mandatory on `authz_authorize` (all privileged/write/admin mutations and `kms_shred_subject`), with an explicit opt-in `authz_authorize_sampled` / local-ring mode for high-rate read checks. | **B**, keeping `authz_authorize` synchronous by default and requiring explicit policy opt-in for sampled read checks. On high-throughput gateways, forcing an `fsync` per read authorization bottlenecks every request to disk IOPS (`docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §6 notes `fdatasync` takes ~0.05–2 ms `(unverified)`), whereas mutations and PII reveals must never proceed without a durable audit record. | If compliance requires an `fsync`ed audit record for every read as well as every write, make synchronous ACK mandatory across all `std/authz` calls (with group commit in `std/audit`). |
| **O6** | **Should `KmsClient` cache unwrapped `DEK`s briefly in memory, or call the remote KMS on every single decrypt?** *(Glossary: "LRU cache" keeps the N most recently used keys for a short time in C memory so you don't pay a network round-trip per log message.)* | **(A)** Zero-cache unwrap per `with dek = ...` scope; **(B)** Optional bounded LRU cache **inside `cm_kms.c` as a synchronized process-wide table keyed by `(endpoint_hash, kek_id_hash, subject_key_id)`** (disabled by default via `cache_ttl_ms = 0`, using Caiman-passed `now_mono_ms`, `OPENSSL_cleanse` on TTL expiry, `kms_evict_subject`, `kms_shred_subject`, `close()`, and `term_signal()`). | **B** (`cache_ttl_ms = 0` safe default, opt-in bounded LRU inside `cm_kms.c`). Calling Vault/AWS KMS over HTTPS for every individual Kafka event in a batch is unviable at scale, while storing `Dek` handles in Caiman collections is forbidden (`E1505`/`E0111`/`E0403`). A synchronized process-wide cache in `cm_kms.c` ensures `kms_shred_subject` invalidates every riverflow's handle on the pod simultaneously while honoring `--test-clock` via `now_mono_ms`. | If an audit finds cached DEKs linger past Art. 17 SLA windows across pods without eviction broadcast, enforce `cache_ttl_ms = 0` or mandate mesh eviction broadcast (`B-2420`). |
| **O7** | **In what order should the KMS backends ship in v1?** | **(A)** `LocalHsmMock` + `TestEnvelopeStore` + `Vault Transit` + `AWS KMS` (SigV4) in Wave 1, `GCP Cloud KMS` (`std/kms_gcp`) in Wave 2; **(B)** All four backends in one lane. | **A**. Keeping each lane `S`/`M`-sized avoids oversized multi-provider PRs while delivering full local testing (`LocalHsmMock` + `TestEnvelopeStore`) and the two primary target backends (`Vault` + `AWS KMS`) first. | If the first production deployment targets GCP Cloud KMS before AWS/Vault, swap `GCP Cloud KMS` into Wave 1 and defer `AWS KMS` to Wave 2. |

---

## 8. Proposed Volley Relay Backlog Breakdown (`B-2462+`)

All items are sized **`S`** or **`M`** with `<= 5` testable **`Acceptance-blocking`** criteria each. Existing `BACKLOG.md` and sibling branches claim IDs through `B-2461`, so new items in this spec start at **`B-2462`**.

### Dependency Overview

- **Existing prerequisites:** `B-2325` (`cm_crypto.c` empty-slice/cleanse discipline), `B-2401` (`broker/s1` WAL), `B-2410` (`std/tls` mTLS), `B-2415` (`broker/s1` `CMSNAP01` compaction), `B-2419` (`std/httpsclient`), `B-2420` (`std/actor_mesh` mTLS transport).
- **New stream (`B-2462`..`B-2472`):**

| Id | Title (short) | Size | Depends |
|---|---|---|---|
| **B-2462** | `std/crypto` asymmetric & AEAD/KDF primitives (`Ed25519`, `ES256`, `RS256`, `HKDF-SHA256`, `XChaCha20` + keyed `BLAKE2b`) | M | B-2325 |
| **B-2463** | `std/auth` core: `VerifyAlg`, `opaque VerifyKey`, `PasetoLocalKey`/`ClientSecret` (F2), PASETO `v4.local`/`v4.public`, hardened JWT verify | M | B-2462 |
| **B-2464** | `std/auth` claims & replay guard: bounded `std/jsondecode` claims parser, `Classified[Str]` `sub`, skew bounds, `jti` ring | S | B-2463 |
| **B-2465** | `std/auth_client`: decoupled JWKS key-ring/fetcher (`current + previous`, `kid`-miss cooldown, `wipe`) & OAuth2 M2M | M | B-2464, B-2419, B-2410 |
| **B-2466** | `std/authz` core: `opaque Capability`/`AuthProof`/`PolicyStore`/`SubjectRegistry`, RBAC + ABAC + tenant isolation, `cap: borrow Capability` pattern | M | B-2464 |
| **B-2467** | `std/authz` fail-closed `AuditSink`: atomic `Channel[AuditCmd]` `std/audit` (`CAIMAUD1`) ACK wrapper | S | B-2466 |
| **B-2468** | `std/kms` core & F2 memory protection: `Dek` / `KmsClient` / `KmsSecret` / `PlaintextBytes` handles, `HKDF+AES-256-GCM` & `XChaCha20-Poly1305` + `commit_tag`, `LocalHsmMock` & `TestEnvelopeStore` | M | B-2462 |
| **B-2469** | `std/kms` `cm_kms.c` bounded LRU DEK cache (`O6`), `kms_evict_subject`, and `term_signal()` drain wipe | S | B-2468 |
| **B-2470** | `std/kms` remote backends: HashiCorp Vault Transit & AWS KMS (SigV4) over `std/httpsclient` | M | B-2468, B-2419, B-2410 |
| **B-2471** | `std/kms_gcp` (`layer = 5`) GCP Cloud KMS backend over `std/httpsclient` + `std/auth_client` M2M | S | B-2470, B-2465 |
| **B-2472** | `broker/s1` + `CMSNAP01` GDPR Art. 17 crypto-shredding end-to-end verification (WAL invariance, `snap.<event>` compaction, `snapshot.0`/`1` migration) | M | B-2468, B-2401, B-2415 |

### Per-Item Specifications & `Acceptance-blocking` Criteria (`<= 5` each)

#### `B-2462` — `std/crypto` asymmetric, KDF & PASETO v4 primitives (`M`, depends on `B-2325`)
- **Acceptance-blocking[1]**: Published RFC/NIST test vectors pass under `caiman-proto test --engine c` (plain, ASan, UBSan, LSan) for `Ed25519` (RFC 8032), `ES256` (RFC 7515 / FIPS 186-4, rejecting high-S malleability), `RS256` (RFC 8017, rejecting modulus < 2048 bits and `e > 65537`), `HKDF-SHA256` (RFC 5869), and `XChaCha20` + keyed `BLAKE2b` (`out_len = 32` and `56`, RFC 7693 / PASETO v4).
- **Acceptance-blocking[2]**: Every new `cm_*.c` entry point passes empty-slice `(NULL, 0)` defensive sentinel tests and `OPENSSL_cleanse` on both `-1` and `-2` error paths (verifying `B-2325` invariants under ASan/UBSan).
- **Acceptance-blocking[3]**: `std/crypto/vendor/hchacha20_blake2b.h` and `.c` (`O2`) pass `caiman-proto --lock-check std/crypto` with deterministic `caiman.lock` and clean cross-package linking from `cm_auth.c` / `cm_kms.c`.
- **Acceptance-blocking[4]**: Negative compile-fail tests verify `E1505` when passing `Bytes` by value or `var Str` across the new `@foreign` declarations and `E0118` on aliased `borrow`/`var` buffers.

#### `B-2463` — `std/auth` core token verification (`M`, depends on `B-2462`)
- **Acceptance-blocking[1]**: PASETO `v4.local` (using RFC 7693 `outlen = 56` key derivation and zero-growth `wipe`-on-all-paths claims extraction) and `v4.public` test vectors pass in `caiman-proto test --engine c` under ASan/UBSan/LSan.
- **Acceptance-blocking[2]**: Hardened JWT parser rejects `alg: none`, `alg`/`VerifyKey.alg` mismatches (`HS256` against `Ed25519`/`Es256`/`Rs256`), **any** `"crit"` header (including `"crit": []`), `b64: false`, missing/invalid `kid` in `jwt_verify_with_kid`, `typ` mismatch against `VerifyPolicy.expected_typ`, and oversized headers (`> 4 KiB`) or tokens (`> 16 KiB`), while ignoring `jku`/`x5u`.
- **Acceptance-blocking[3]**: `paseto_local_key_from_bytes` and `client_secret_from_bytes` consume `var Bytes` and `wipe` unconditionally; negative compile-fail tests pin `E0706` (`VerifyKey` outside `std/auth`), `E1505` (`==`/fields on F2 handles), `E0403` (`!Send`), and `E0107` (unclosed F2 handles).
- **Acceptance-blocking[4]**: Sanitized `--engine c` LSan/ASan test confirms `PasetoLocalKey` and `ClientSecret` invoke `OPENSSL_cleanse` on normal exit, `?` early return, and riverflow cancellation unwind.

#### `B-2464` — `std/auth` bounded claims parser, `Classified[Str]` `sub`, & `jti` replay guard (`S`, depends on `B-2463`)
- **Acceptance-blocking[1]**: Bounded zero-alloc claims parser (`std/jsondecode`) validates `iss`, `aud`, `exp`, `nbf`, `sub`, and optional RFC 8705 `cnf.x5t#S256` in both interpreter and C engines, clamping `max_skew_sec` to `[0, 300]` and rejecting out-of-range timestamps (`> 4_102_444_800` or `< 0`) before `* 1000` (`AuthError::BadFormat`, zero `int64_t` overflow crash).
- **Acceptance-blocking[2]**: $O(1)$ open-addressed `ReplayRing` enforces TTL `>= max(default_jti_ttl_ms, (exp_ms - now_ms) + skew_ms)` via `monotonic_ms()`, rejects duplicate `(iss, jti)`, and keeps `peak_live_bytes` flat across 100,000 checks.
- **Acceptance-blocking[3]**: Keyed `principal_sub_hmac` and `ct_equal`-based `principal_sub_same(..., with Foreign[Crypto])` pass without exposing an unkeyed `sub` digest; negative compile-fail tests pin `E0706`, `E0406` (`print`/`eprint`/`log`), `E1002` (`disk_write`), and `E1401` (`==` / `Classified[Bytes]`).

#### `B-2465` — `std/auth_client` JWKS key-ring riverflow & OAuth2 M2M (`M`, depends on `B-2464`, `B-2419`, `B-2410`)
- **Acceptance-blocking[1]**: Decoupled lookup owner (zero `Net`/`Tls` I/O) and fetcher riverflow maintain `current + previous` verified keys per `(issuer, kid)` (capped at 16 keys/issuer), enforce JWK `(kty, crv, alg)` + `use == "sig"` + no-`oct` + no-duplicate-`kid` rules, and keep cached `kid` lookups unblocked even when the upstream IdP tarpits/times out.
- **Acceptance-blocking[2]**: `JwksCacheConfig` (`opaque`) enforces static `(issuer, jwks_https_url)` allowlist, `follow_redirects = false`, `256 KiB` body cap, private-IP blocking, and `min_refresh_interval_ms` cooldown under a simulated `kid`-miss storm (`wipe` on evicted keys).
- **Acceptance-blocking[3]**: `OAuthClientConfig` (`opaque`) + `OAuthTokenClient` (`opaque`) M2M flow over `std/httpsclient` reads `ClientSecret` inside a scoped `borrow` (or private-key JWT assertion), refreshes before `exp - margin`, and runs clean under ASan/UBSan/LSan (`--engine c`).
- **Acceptance-blocking[4]**: Negative test confirms TLS certificate mismatch, HTTP 3xx redirect, or `SSL_VERIFY_NONE` attempt fails closed (`TlsError::Verify` / `NetworkFailed`) with no key ring update.

#### `B-2466` — `std/authz` capability witnesses & policy engine (`M`, depends on `B-2464`)
- **Acceptance-blocking[1]**: `PolicyStore` and `SubjectRegistry` integrity-check loaded RBAC + ABAC (fail-closed zero-byte tenant-isolation default) + tenant-isolation rules (`HMAC-SHA256`), bind `(policy_epoch, subject_epoch)`, check both `wall_clock_ms` and `token_exp_mono_ms` on `AuthProof`, and enforce keyed constant-time SoD (`principal_sub_hmac` + `ct_equal`) in `authz_authorize`, `authz_authorize_cross_tenant`, and `authz_approve`.
- **Acceptance-blocking[2]**: `authz_require` / `authz_require_bit` rejects stale `policy_epoch`, stale `subject_epoch` (role revocation), expired `Capability` (`min(token_exp, now + rule.ttl_ms)`), wrong `target_resource_id`, wrong `EnvStage`, missing `sod_verified`, or mismatched `target_tenant`.
- **Acceptance-blocking[3]**: Negative compile-fail tests pin `E0706` when forging/mutating `Capability`, `AuthProof`, `PolicyStore`, or `SubjectRegistry` outside `std/authz`, `E1403` when omitting `cap: borrow Capability`, `E1401` on wrong type or `==`, and `E0406`/`E1002` on `print`/`eprint`/`log`/`disk_write` of `Capability`.
- **Acceptance-blocking[4]**: Pure policy evaluation suite passes identically on interpreter (`--seed`) and `--engine c`.

#### `B-2467` — `std/authz` fail-closed `AuditSink` (`S`, depends on `B-2466`)
- **Acceptance-blocking[1]**: `AuditSink` (`opaque resource type AuditSink closes AuthzError`, constructed only by `authz_audit_spawn`) uses a single atomic `Channel[AuditCmd]` (`draft`, `reply: channel(1, Block)`), clamps labels `<= 64` bytes, and emits `file_sync`-backed `AuAction::Approve`/`Deny`/`Login`/`RuleChange` (`AU_MAX_OPEN` never exhausted past 1,024+ grants).
- **Acceptance-blocking[2]**: Fault-injection and deadline-cancellation tests (`authz_authorize_with_deadline`) verify zero mutex leaks, zero `reply` channel desynchronization, and fail-closed `Err(AuthzError::AuditUnavailable)` without minting `Capability`.
- **Acceptance-blocking[3]**: Negative compile-fail tests pin `E0706` on forging `AuditSink`, `E0107` on unclosed `AuditSink`, and `E1501` if `__cls_audit_send` is referenced outside `std/classified.cm`.
- **Acceptance-blocking[4]**: Concurrent multi-caller test (4 callers, >2,000 grants, `--engine c` + ASan/LSan) verifies `in_doubt = 0` and clean `CAIMAUD1` offline verification (`au_feed_w`).

#### `B-2468` — `std/kms` core, Stage-F2 `Dek`, AEAD + key-commitment, & test seams (`M`, depends on `B-2462`)
- **Acceptance-blocking[1]**: `HKDF-SHA256 + AES-256-GCM` (`alg_id = 1`, `156 B` overhead) and `XChaCha20-Poly1305` (`alg_id = 2`, `148 B` overhead) enforce independent `enc_key`/`commit_key`, `context_aad` + `salt_or_nonce` binding, `WrappedDek.subject_key_id == env.subject_key_id`, and branchless constant-time tag+commit verify (`Err(KmsError::IntegrityFailed)`) under `--engine c` (ASan, UBSan, LSan).
- **Acceptance-blocking[2]**: `LocalHsmMock` (`--engine c`, `kms_client_open_mock`) and pure-Caiman `TestEnvelopeStore` (`--seed` interpreter + C) both pass `kms_shred_subject` -> `Err(KmsError::KeyShredded)` lifecycle tests (including `ct_len == 0` and `ct_len == 1_048_576`).
- **Acceptance-blocking[3]**: Sanitized `--engine c` memory-wipe tests verify Stage-F2 `cm_kms_dek_free`, `cm_kms_pt_free` (`PlaintextBytes`), and `cm_kms_secret_free` (`KmsSecret`) execute `OPENSSL_cleanse` on normal `with` exit, `?` early return, `.close()`, and riverflow cancel unwind, and `kms_open_pii_into` wipes caller buffers on all paths.
- **Acceptance-blocking[4]**: Negative compile-fail tests pin `E0107` (unclosed `Dek`/`PlaintextBytes`/`KmsSecret`), `E0119` (`Dek` held across `Suspend`), `E0403` (`Dek`/`KmsClient`/`KmsSecret`/`PlaintextBytes` sent across channel/`spawn`), `E1505` (F2 handles in struct/Vec/`==`/literal), and `E0706` (`KmsConfig`/`WrappedDek`/`EncryptedPii` outside `std/kms`).

#### `B-2469` — `std/kms` bounded C-shim LRU DEK cache (`O6`) (`S`, depends on `B-2468`)
- **Acceptance-blocking[1]**: `cache_ttl_ms = 0` disables caching completely; `cache_ttl_ms > 0` uses a synchronized process-wide `cm_kms.c` table bounded by `max_entries` driven by Caiman-supplied `now_mono_ms: Int = monotonic_ms()` (`--test-clock` deterministic).
- **Acceptance-blocking[2]**: `kms_evict_subject`, `kms_shred_subject` (across any handle on the pod), LRU eviction, `KmsClient.close()`, and `term_signal()` drain each cleanse 32-byte DEK slots with `OPENSSL_cleanse` (`--engine c` ASan/UBSan/LSan clean).
- **Acceptance-blocking[3]**: Negative test confirms an expired cache entry (`now_mono_ms >= expires_at`) never serves cached DEK bytes and triggers a fresh backend unwrap (or `KeyShredded` if shredded).

#### `B-2470` — `std/kms` Vault Transit & AWS KMS (SigV4) backends (`M`, depends on `B-2468`, `B-2419`, `B-2410`)
- **Acceptance-blocking[1]**: AWS SigV4 canonical request, string-to-sign, and signing key derivation pass published AWS test vectors under `--engine c` (with `OPENSSL_cleanse` of intermediate signing keys).
- **Acceptance-blocking[2]**: Vault Transit (`/v1/transit/encrypt`, `/decrypt`) and AWS KMS (`GenerateDataKey`, `Encrypt`, `Decrypt`) pass end-to-end envelope wrap/unwrap and key-shredding tests against local mock HTTPS/mTLS test servers over `std/httpsclient` (with credentials passed solely via `kms_secret_from_bytes` -> `KmsSecret` into `kms_client_open_authed`, never `KmsConfig`).
- **Acceptance-blocking[3]**: Backend 429/5xx/TLS-verify errors map cleanly to `KmsError::RateLimited` / `BackendUnavailable` / `AuthFailed` with `OPENSSL_cleanse` on partial buffers and zero secret leakage into error values (`LSan` clean).

#### `B-2471` — `std/kms_gcp` (`layer = 5`) GCP Cloud KMS backend (`S`, depends on `B-2470`, `B-2465`)
- **Acceptance-blocking[1]**: `std/kms_gcp` (`layer = 5`, `depends = ["std", "kms", "auth_client"]`) passes `E1504` layer checks while driving GCP Cloud KMS `encrypt`/`decrypt` requests over `std/httpsclient` + `std/auth_client` OAuth2 M2M against a local mock HTTPS server under `--engine c` (ASan/UBSan/LSan).
- **Acceptance-blocking[2]**: AAD (`additionalAuthenticatedData`) mismatch or deleted key version response maps deterministically to `KmsError::IntegrityFailed` / `KeyShredded`.

#### `B-2472` — `broker/s1` + `CMSNAP01` GDPR Art. 17 crypto-shredding verification (`M`, depends on `B-2468`, `B-2401`, `B-2415`)
- **Acceptance-blocking[1]**: Byte-for-byte invariance test proves `kms_shred_subject` over a populated `broker/s1` 3-broker cluster leaves closed/open WAL segment bytes, WAL `crc32c`, Kafka v2 `crc32c`, sparse index offsets, and 2-of-3 `HW` 100% unchanged while reads return `Err(KmsError::KeyShredded)` tombstones.
- **Acceptance-blocking[2]**: `snap.<event>` log-structured copy-forward compaction (`docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §7.3) with pseudonymous Kafka record keys preserves `EncryptedPii` payloads verbatim across segment deletion without decrypting or resurrecting shredded subject data.
- **Acceptance-blocking[3]**: `CMSNAP01` (`std/streamstore.cm`) integration test proves `ss_pick` + `ss_snap_decode` succeed after `kms_shred_subject`, and verifies the two-generation ping-pong migration (`snapshot.0` + `snapshot.1` both decoding as encrypted, with `.tmp` unlinked).
- **Acceptance-blocking[4]**: Deterministic `--seed` simulation (`broker/s1/sim.cm` using `TestEnvelopeStore`) and `--engine c` (`LocalHsmMock` under ASan/LSan) both pass 100% of crash-restart + shred + compaction invariants.
