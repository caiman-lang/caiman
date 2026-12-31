# std/auth and std/auth_client: PASETO v4, hardened JWT/OIDC verification, Classified[Str] principals, ReplayRing, JWKS key ring, and OAuth2 M2M

Status: current
Area: spec
Covers: std/crypto/caiman.toml, std/crypto/caiman.lock, std/crypto/cm_crypto_ext.c, std/crypto/paseto_kdf.cm, std/crypto/vendor/hchacha20_blake2b.h, std/crypto/vendor/hchacha20_blake2b.c, std/auth/caiman.toml, std/auth/cm_auth.c, std/auth/b64url.cm, std/auth/claims_scan.cm, std/auth/replay_ops.cm, std/auth/auth.cm, std/auth_client/caiman.toml, std/auth_client/https_wire.cm, std/auth_client/jwks_parse.cm, std/auth_client/auth_client.cm, prototype/tests/crypto_paseto_kdf.rs, prototype/tests/auth_pkg.rs, prototype/tests/auth_client_pkg.rs

`std/auth/` (`layer = 3`, `B-2463`, `B-2464`) and `std/auth_client/` (`layer = 4`, `B-2465`), layered over the extended cryptographic primitives of `std/crypto/` (`layer = 2`, `B-2462`), provide offline PASETO `v4.local` / `v4.public` and hardened JWT/OIDC verification, a bounded zero-allocation claims parser, `Classified[Str]` subject protection, an $O(1)$ open-addressed `ReplayRing`, a decoupled two-riverflow JWKS key ring, and an OAuth2 machine-to-machine client-credentials client at `+0` language keywords, `+0` contextual words, and `+0` error codes.

Design and threat model: `docs/design/ENTERPRISE_AUTH_KMS_AND_CAPABILITY_AUTHZ_SPEC.md` sections 3–4 and `docs/reviews/AUTH_KMS_THREAT_MODEL_AND_ADVERSARIAL_REVIEW.md`.

## 1. Package layers and cryptographic extensions (`B-2462`)

- **`std/crypto/` (`layer = 2`):** Keeps `std/crypto/crypto.cm` and `std/crypto/cm_crypto.c` unchanged (`Foreign[Crypto]`) while adding `std/crypto/paseto_kdf.cm`, `std/crypto/cm_crypto_ext.c` (`Foreign[CryptoExt]`), and `std/crypto/vendor/hchacha20_blake2b.{h,c}` pinned by `std/crypto/caiman.lock` (`caiman-proto --lock-check std/crypto`).
  - Asymmetric signature verification: `ed25519_verify` (RFC 8032), `ecdsa_p256_verify` (SEC1 65-byte uncompressed key on `prime256v1`, 64-byte raw `R || S`, rejecting high-S `S > n/2` malleability), and `rs256_verify` (PKCS#1 v1.5 SHA-256 enforcing `2048 <= bits(n) <= 8192` and odd `3 <= e <= 65537`).
  - Stream, MAC, KDF, and AEAD primitives: `xchacha20_xor`, `blake2b_keyed` / `blake2b256_keyed` (RFC 7693 variable `out_len` in `1..=64`, including `32` and `56`), `hkdf_sha256` (RFC 5869), `aes256_gcm_seal` / `aes256_gcm_open`, and `xchacha20_poly1305_seal` / `xchacha20_poly1305_open`.
  - Every `cm_crypto_ext.c` entry point enforces non-NULL empty-slice sentinels, `INT_MAX` size guards, `ERR_clear_error()`, and `OPENSSL_cleanse` on stack key state and caller output buffers across both `-1` and `-2` error paths (`B-2325` / `RT3-15`).
- **`std/auth/` (`layer = 3`, `depends = ["std", "crypto"]`, `shared = ["std"]`):** Offline verification and Stage-F2 secret handles (`Foreign[Auth]`), with zero HTTP, TLS, or network dependencies.
- **`std/auth_client/` (`layer = 4`, `depends = ["std", "crypto", "tls", "auth"]`, `shared = ["std", "auth"]`):** Decoupled JWKS key-ring riverflows and OAuth2 M2M client-credentials flow over `std/http` and `std/tls` (`SSL_VERIFY_PEER` always active).

## 2. Structural prevention of `alg: none` and key confusion (`B-2463`)

1. **`VerifyAlg` and `opaque VerifyKey` (`E0706`):** `enum VerifyAlg { Ed25519, Es256, Rs256, PasetoV4Public }` has no `None` or `HS256` variant. `VerifyKey` is an `opaque` `unique type` (`E0706` outside `std/auth`), constructible only through `verify_key_ed25519`, `verify_key_es256`, `verify_key_rs256_n_e`, and `verify_key_paseto_v4_public`.
2. **Stage-F2 secret isolation (`E1505`, `E0403`, `E0107`):** Symmetric PASETO `v4.local` keys and OAuth2 client secrets live exclusively in Stage-F2 handles `PasetoLocalKey` and `ClientSecret` (`closes: cm_auth_local_key_free` and `cm_auth_secret_free`, calling `OPENSSL_cleanse` on `.close()`, `with` exit, `?` early return, and riverflow cancellation unwind). `paseto_local_key_from_bytes` and `client_secret_from_bytes` consume `var Bytes` and unconditionally `wipe` the caller's buffer on both `Ok` and `Err` paths.
3. **PASETO `v4.public` and `v4.local`:**
   - `paseto_v4_public_verify` binds `PAE(["v4.public.", m, footer, implicit_assertion])` under `Ed25519` (`VerifyAlg::PasetoV4Public` required).
   - `paseto_v4_local_open` derives `Ek || n2` via RFC 7693 keyed `BLAKE2b(outlen = 56)` and `Ak` via `BLAKE2b(outlen = 32)` inside `cm_auth.c`, verifies `CRYPTO_memcmp(t, t2, 32) == 0` before `XChaCha20` decryption, extracts claims from a fixed-capacity `secret_new` buffer without dynamic growth, and `wipe`s plaintext scratch buffers across both `Ok` and `Err` paths.
4. **Hardened JWT verification (`jwt_verify_token`, `jwt_verify_with_kid`):**
   - Caps total token length at `<= 16,384` bytes and decoded header length at `<= 4,096` bytes (`LimitExceeded`).
   - Enforces canonical unpadded base64url (`[A-Za-z0-9_-]`, zero unused trailing bits).
   - Maps `VerifyKey.alg` to the single expected JOSE `"alg"` string before running any signature check (`AlgMismatch`), rejects any `"crit"` header presence (including `"crit": []` and `"crit": null`), rejects `"b64": false`, enforces `VerifyPolicy.expected_typ` via `ct_equal` when non-empty, requires non-empty `[A-Za-z0-9._-]` `"kid"` (`<= 128` bytes) in `jwt_verify_with_kid`, and ignores `jku`, `x5u`, and embedded `jwk` headers.

## 3. Claims validation, `Classified[Str]` subject containment, and `ReplayRing` (`B-2464`)

- **Bounded zero-allocation claims decode:** Validates `iss`, `aud`, `sub` (non-empty), `exp` (mandatory), optional `nbf` / `iat` / `jti` / `tenant_id` / `scope`, and optional RFC 8705 `cnf.x5t#S256` mTLS certificate thumbprint binding via `std/jsondecode.cm` (matching on both interpreter and C engines for pure claims validation).
- **Overflow-safe clock arithmetic:** `max_skew_sec` is bounded to `[0, 300]`, and `exp`, `nbf`, and `iat` seconds are bounds-checked to `[0, 4,102,444,800]` before `* 1000` so untrusted timestamps never trigger a signed `int64_t` overflow abort.
- **Subject privacy barriers (`E0406`, `E1002`, `E1401`):** `VerifiedToken` and `AuthPrincipal` (`opaque` `unique type`s) store `sub: Classified[Str]` alongside a private 32-byte digest. Passing either type to `print`, `eprint`, or `log` fails with `E0406`; `disk_write` fails with `E1002`; `==` and ordering fail with `E1401`. No unkeyed `sub` digest is exposed: `principal_sub_same` uses constant-time `ct_equal`, `principal_sub_hmac(p, pepper)` derives keyed `HMAC-SHA256` inside `cm_auth.c` for `std/authz`, and `principal_sub_reveal` delegates to audited `cls_reveal_str`.
- **$O(1)$ `ReplayRing`:** Open-addressed power-of-two hash table paired with a `monotonic_ms()` FIFO expiration ring, enforcing `ttl_ms >= max(default_jti_ttl_ms, (exp_ms - now_ms) + skew_ms)`, rejecting duplicate `(iss, jti)` (`ReplayDetected`), and keeping `peak_live_bytes` flat across 100,000 checks.

## 4. Decoupled JWKS key ring and OAuth2 M2M (`std/auth_client`, `B-2465`)

- **Two-riverflow JWKS cache (`JwksCacheConfig`, `JwksClient`, `opaque`):**
  - The **lookup owner riverflow** holds zero `Net`/`Tls` effects and serves cached `(issuer, kid)` keys (`current` + `previous` rotation slots, capped at 16 keys per issuer and 16 issuers) immediately from memory.
  - On a `kid` miss outside the `min_refresh_interval_ms` cooldown (`[1,000, 300,000]` ms), the owner triggers the **fetcher riverflow** over a capacity-1 `DropNewest` channel and returns `Err(AuthError::BadKey)` without head-of-line blocking cached lookups behind slow or hung upstream IdPs.
  - Enforces static `(issuer, https://...)` allowlists (`BadIssuer` on unknown issuer), `follow_redirects = false` (HTTP 3xx fails closed), `256 KiB` body cap, private-IP blocking (`127.0.0.0/8`, `10.0.0.0/8`, `169.254.0.0/16`, `::1`, `fe80::/10`) when `allow_private_ips == false`, strict JWK `(kty, crv, alg)` + `use == "sig"` + no-`"oct"` + no-duplicate-`kid` validation, and `wipe` on evicted key bytes.
- **OAuth2 M2M client (`OAuthClientConfig`, `OAuthTokenClient`, `opaque`):**
  - Reads `ClientSecret` strictly in a scoped `borrow` during `oauth_fetch_token_into`, URL-percent-encodes `application/x-www-form-urlencoded` fields, caches access tokens in a fixed-capacity `secret_new` buffer, refreshes before `exp - refresh_margin_sec`, and `wipe`s old cached tokens on refresh or shutdown.

## 5. Known operational boundaries

- `ReplayRing` deduplicates `(iss, jti)` per pod; stateless multi-pod mutations must pair capability authorization with explicit idempotency keys (`pg_fenced_tx`, `std/actor_mesh`, or `broker/s1` sequence fencing), and reusable M2M tokens rely on short TTLs plus RFC 8705 `cnf.x5t#S256` mTLS binding.
- `Classified[Str]` prevents compile-time sink leakage (`E0406`/`E1002`/`E1401`); underlying `rt_str` allocations follow Caiman's non-zeroing `Str` release rules (`docs/spec/STD_CRYPTO.md` section 5).
