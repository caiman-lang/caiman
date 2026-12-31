# std/uds_tls: Zero-port AF_UNIX (0600 + PEERCRED) and pipe transport with mandatory mTLS 1.3 + ALPN h2 and AES-256-GCM

Status: current
Area: stdlib
Covers: std/uds_tls/caiman.toml, std/uds_tls/cm_uds_tls.c, std/uds_tls/uds_tls.cm, prototype/tests/uds_tls_ffi.rs, prototype/tests/uds_tls_fastpath.rs

One-line child sentence: `std/uds_tls` moves local IPC bytes over `0600` Unix sockets and pipes protected by mutual TLS 1.3 (`ALPN "h2"`), OS peer UID checks, and `AES-256-GCM` without opening any network port.

`std/uds_tls/` is a layer-2 nested package (`import std.uds_tls.uds_tls;`) providing zero-port local IPC over `AF_UNIX` stream sockets (`0600` socket inside a `0700` directory with `LOCAL_PEERCRED` on macOS and `SO_PEERCRED` on Linux) and `socketpair` / inherited pipe descriptors, protected by mandatory mutual TLS 1.3 (`TLS1_3_VERSION`), peer certificate verification (`SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT`), strict ALPN `"h2"` negotiation, and `EVP_aes_256_gcm` authenticated frame encryption (`aes256_gcm_seal` / `aes256_gcm_open`). Programs that do not import `std.uds_tls` link neither `libssl` nor `libcrypto`.

## 1. Public API

`UdsTlsError` is `enum UdsTlsError { Io, Timeout, Perms, PeerCred, Verify, Alpn, Protocol, Crypto, Closed, Truncated }` with `impl Error for UdsTlsError { code: "uds_tls", retryable: false, personal: false }`.

| Name | Signature / Kind | Purpose |
|---|---|---|
| `UdsListener` | `resource type UdsListener closes UdsTlsError` | Stage-F2 handle owning the `AF_UNIX` listener fd and socket path; closed once by `cm_uds_listener_close` (`E0107` if unclosed). |
| `UdsTlsConn` | `resource type UdsTlsConn closes UdsTlsError` | Stage-F2 handle owning the `SSL` session and underlying fds; closed once by `cm_uds_conn_close` (`E0107` if unclosed). |
| `uds_tls_ctx_server` | `(cert_path, key_path, client_ca_path) -> Result[UdsTlsError, Int]` | Creates a TLS 1.3 server context requiring client certs signed by `client_ca_path` and ALPN `"h2"`. |
| `uds_tls_ctx_client` | `(ca_path, cert_path, key_path) -> Result[UdsTlsError, Int]` | Creates a TLS 1.3 client context verifying the server against `ca_path`, presenting client `cert_path`/`key_path`, and offering ALPN `"h2"`. |
| `uds_listen_0600` | `(sock_path, backlog) -> Result[UdsTlsError, UdsListener]` | Verifies parent dir (`!S_ISLNK`, `S_ISDIR`, owner euid, mode `<= 0700`), binds `AF_UNIX` socket, sets `0600`, and listens. |
| `uds_accept_mtls_h2` | `(ctx, listener, expected_uid, deadline_ms) -> Result[UdsTlsError, UdsTlsConn]` | Non-blocking accept loop with `lstat` re-check, `PEERCRED` UID verification (`-1` = `geteuid()`), and TLS 1.3 mTLS + ALPN `"h2"` handshake. |
| `uds_connect_mtls_h2` | `(ctx, sock_path, host, expected_uid, deadline_ms) -> Result[UdsTlsError, UdsTlsConn]` | Verifies `0700` dir and `0600` socket (no symlinks), connects `AF_UNIX`, checks `PEERCRED` UID, and completes TLS 1.3 mTLS + ALPN `"h2"` handshake. |
| `uds_socketpair_fds` | `(out: var Bytes) -> Result[UdsTlsError, Int]` | Creates a non-blocking `AF_UNIX` `socketpair` and writes two 64-bit fds into `out` (`len >= 16`). |
| `uds_pipe_fds` | `(out: var Bytes) -> Result[UdsTlsError, Int]` | Creates two non-blocking pipe pairs `[srv_r, srv_w, cli_r, cli_w]` into `out` (`len >= 32`). |
| `uds_fd_at` | `(fds: borrow Bytes, idx: Int) -> Int` | Extracts the 64-bit fd at index `idx` from `fds`. |
| `uds_fd_close` | `(fd: Int) -> Int` | Closes a raw file descriptor. |
| `uds_pipe_mtls_h2` | `(ctx, rfd, wfd, host, expected_uid, deadline_ms) -> Result[UdsTlsError, UdsTlsConn]` | Wraps `socketpair` or pipe fds (`host == ""` server accept, non-empty `host` client connect), verifies `PEERCRED`/`fstat` UID, and completes mTLS 1.3 + ALPN `"h2"`. |
| `uds_tls_send` | `(conn, data, off, n, deadline_ms) -> Result[UdsTlsError, Int]` | Encrypts and sends up to 16,384 bytes from `data[off..off+n]`. |
| `uds_tls_send_all` | `(conn, data, off, n, deadline_ms) -> Result[UdsTlsError, Int]` | Encrypts and sends all `n` bytes from `data[off..off+n]` across one or more `<= 16,384`-byte TLS 1.3 records with zero heap allocations. |
| `uds_tls_recv` | `(conn, out, deadline_ms) -> Result[UdsTlsError, Int]` | Decrypts up to 16,384 bytes into `out`; `Err(Closed)` on `close_notify`, `Err(Truncated)` on unexpected EOF. |
| `uds_tls_recv_into` | `(conn, out: var Bytes, off, max_n, deadline_ms) -> Result[UdsTlsError, Int]` | Decrypts up to `min(max_n, 16384)` bytes directly into caller slab `out[off..off+max_n]` with zero heap allocations; `Err(Closed)` on `close_notify`, `Err(Truncated)` on unexpected EOF. |
| `uds_tls_shutdown` | `(conn, deadline_ms) -> Result[UdsTlsError, Int]` | Sends TLS `close_notify` within `deadline_ms`. |
| `uds_tls_version` | `(conn) -> Int` | Returns negotiated TLS version (`772` for TLS 1.3; `0` before handshake). |
| `uds_tls_verify_code` | `(conn) -> Int` | Returns OpenSSL `X509_get_verify_result` (`0` = `X509_V_OK`). |
| `uds_tls_peer_uid` | `(conn) -> Int` | Returns the verified peer UID (`>= 0`). |
| `uds_tls_alpn` | `(conn, out: var Bytes) -> Int` | Writes the negotiated ALPN protocol (`"h2"`) into `out` and returns its byte length. |
| `uds_tls_live` | `() -> Int` | Returns the active count of `UdsListener` + `UdsTlsConn` handles (must reach `0` at exit). |
| `uds_current_uid` | `() -> Int` | Returns `geteuid()`. |
| `aes256_gcm_seal` | `(key, nonce, aad, plaintext) -> Result[UdsTlsError, Bytes]` | Encrypts `plaintext` with `EVP_aes_256_gcm` (32-byte key, 12-byte nonce, AAD) and appends the 16-byte authentication tag. |
| `aes256_gcm_open` | `(key, nonce, aad, sealed) -> Result[UdsTlsError, Bytes]` | Verifies the 16-byte GCM tag and decrypts `sealed`; cleanses output and returns `Err(Crypto)` on any mismatch. |

## 2. Sub-Millisecond Readiness & Zero-Allocation Fast Path

1. **Bounded event-driven readiness wakeup**: Every non-blocking `WOULD_BLOCK` (`-10`) transition records the required OpenSSL I/O direction (`want_dir`: `POLLIN` on `rfd` for `SSL_ERROR_WANT_READ` or `POLLOUT` on `wfd` for `connecting` / `SSL_ERROR_WANT_WRITE`). Callers first execute 8 zero-syscall `yield()` spins for fast cooperative handoff across in-process `spawn` riverflows; if still waiting, `cm_uds_poll_conn` / `cm_uds_poll_listener` immediately short-circuits without a syscall when `SSL_pending(ssl) > 0`, otherwise waits for OS descriptor readiness in bounded microsecond slices (`50 us` for spins `8..15`, `200 us` thereafter, clamped to remaining deadline, via `ppoll` on Linux and `poll` on macOS/POSIX) followed by `yield()`. Cross-process `AF_UNIX` / pipe writes wake immediately upon kernel readiness instead of stalling on 1 ms `nanosleep` timer slack, while in-process multi-riverflow programs never starve.
2. **Zero-allocation slab I/O**: `uds_tls_send_all` streams arbitrary slice ranges `data[off..off+n]` across `16,384`-byte TLS 1.3 records in C without intermediate buffers, and `uds_tls_recv_into` decrypts directly into caller-owned reusable `Bytes` slabs at `out[off..off+max_n]` with `0` steady-state heap allocations and `alloc_grow=0`.

## 3. Security Guarantees & Verification

1. **Zero network ports**: `cm_uds_tls.c` never creates IPv4 or IPv6 sockets (`AF_UNIX` and POSIX pipes only).
2. **Strict path & permission checks**: `lstat` rejects symlinks in either the parent directory or socket file, requires `st_uid == geteuid()`, requires parent directory mode `(mode & 0077) == 0` (`<= 0700`), and requires socket file mode `(mode & 0077) == 0` (`0600`).
3. **OS peer credential verification**: `LOCAL_PEERCRED` (`SOL_LOCAL` on macOS) and `SO_PEERCRED` (`SOL_SOCKET` on Linux) enforce `peer_uid == expected_uid` (default `geteuid()`) on both `accept`, `connect`, and `socketpair`; `fstat` enforces UID ownership on pipe FDs.
4. **Mandatory TLS 1.3 + mTLS + ALPN `h2`**: Both min and max protocol versions are pinned to `TLS1_3_VERSION`; server contexts enforce `SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT`; client contexts require CA, client cert, client key, and SAN hostname match; both endpoints strictly verify post-handshake `SSL_get0_alpn_selected == "h2"`.
5. **Authenticated encryption**: `aes256_gcm_seal` / `aes256_gcm_open` validate 32-byte keys, 12-byte nonces, and 16-byte GCM tags, cleansing plaintext buffers via `OPENSSL_cleanse` on tag failure.
6. **Handle safety**: `UdsListener` and `UdsTlsConn` are non-`Send` Stage-F2 handles checked statically by `E0107` and tracked dynamically by `uds_tls_live() == 0` with zero ASan/UBSan/LSan findings.

## 4. Running Tests

```sh
cd prototype && cargo test --test uds_tls_ffi --test uds_tls_fastpath
prototype/target/debug/caiman-proto test --engine c --sanitize std/uds_tls/uds_tls.cm
```
