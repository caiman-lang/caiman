# std/httpsclient: Pooled Keep-Alive HTTPS/1.1 & HTTP/2 Client

Status: current
Area: std
Covers: std/httpsclient/caiman.toml, std/httpsclient/hc_types.cm, std/httpsclient/h1.cm, std/httpsclient/h2_wire.cm, std/httpsclient/pool.cm, std/httpsclient/client.cm

`std/httpsclient` sends verified HTTPS/1.1 and HTTP/2 requests over reusable keep-alive connections with separate timeouts for DNS, TCP connect, TLS handshake, and response reading.

`std/httpsclient/` is a layer-3 package (`package = "httpsclient"`, `depends = ["std", "dns", "tls", "h2"]`, `shared = ["std", "dns", "tls", "h2"]`, `opaque = ["HttpsClient"]`) built on `std/dns`, `std/tls`, `std/http`, and `std/h2` (`B-2419`).

## 1. Mandatory Certificate Verification & Safe Defaults

- Every client context is created through `tls_ctx_client(cfg.ca_path)` (for `Http11`) or `tls_ctx_client_opts(cfg.ca_path, TlsProfile::HighThroughput)` + `tls_ctx_set_alpn_h2(ctx, true)` (for `H2`, verifying ALPN `"h2"` after handshake), which enforces X.509 chain verification and SNI/hostname verification on every connection. There is no option anywhere in `std/httpsclient/` to turn certificate or hostname verification off.
- `https_config_default(ca_path)` sets `max_per_host = 8`, `idle_ttl_ms = 60000` (60 s), `max_body_bytes = 4194304` (4 MiB), `follow_redirects = false`, and `proto = HttpsProto::Http11`.
- Redirects (`301`, `302`, `303`, `307`, `308`) are never chased automatically: with `follow_redirects == false` (default) the client returns `Ok(HttpsResponse { status: 3xx, ... })`; with `follow_redirects == true` a redirect status returns `Err(HttpsError::RedirectDisabled)`.

## 2. Error Enum & Split Deadlines (`hc_types.cm`, `--engine both`)

```caiman
enum HttpsError {
    InvalidUrl,
    DnsTimeout,
    DnsFailed,
    ConnectTimeout,
    ConnectFailed,
    HandshakeTimeout,
    VerifyFailed,
    HandshakeFailed,
    ResponseTimeout,
    ProtocolError,
    TooManyBytes,
    RedirectDisabled,
    Closed,
}
impl Error for HttpsError { code: "https", retryable: false, personal: false }
```

| Phase | Budget Field | Timeout Error | Other Phase Errors |
|---|---|---|---|
| URL parse | — | — | `InvalidUrl` |
| DNS lookup (`std/dns`) | `dns_ms` | `DnsTimeout` | `DnsFailed` |
| TCP connect | `connect_ms` | `ConnectTimeout` | `ConnectFailed` |
| TLS handshake + H2 preface | `handshake_ms` | `HandshakeTimeout` | `VerifyFailed`, `HandshakeFailed` |
| Request write & response read | `response_ms` | `ResponseTimeout` | `ProtocolError`, `TooManyBytes`, `Closed` |

`https_split_deadline(deadline_ms)` allocates `15%` DNS, `20%` connect, `25%` handshake, and `40%` response under `total_ms`. Callers may pass custom `HttpsDeadlines` to `https_send` / `https_send_at`.

## 3. Per-Connection Riverflow Keep-Alive Pool (`pool.cm`, `client.cm`)

Because `TlsSession` is an F2 handle that cannot live in a `struct` (`E1505`) or `var` (`R-VAR-1`) and is not `Send`, each pooled connection is owned by its own spawned riverflow holding `conn: Conn` and `tls: TlsSession` as plain parameters and serving commands from a `Channel[_HcWorkerCmd]`:

- `HttpsClient` is `opaque` (`E0706` on external construction or field access).
- Pool coordinator (`hc_pool_loop`) enforces `<= max_per_host` idle verified connections per `(host, port, proto)` key, reusing connections while `keep_alive == true` and `(now_ms - last_used_ms) < idle_ttl_ms` (`resp.reused == true`).
- Idle connections aged `>= idle_ttl_ms` (default `60,000 ms`) or exceeding `max_per_host` are evicted and closed cleanly (`tls_shutdown_send`, `tls.close()`, `conn.close()`).
- `https_client_close(cl)` synchronously drains all idle workers so `tls_sessions_live() == 0`.

## 4. Wire Protocols (`h1.cm`, `h2_wire.cm`)

- **`HttpsProto::Http11`**: sends HTTP/1.1 keep-alive requests and decodes responses via `std/http.cm`, supporting both `Content-Length` and `Transfer-Encoding: chunked` framing, interim `1xx` skipping, and `max_body_bytes` bounds (`TooManyBytes`).
- **`HttpsProto::H2`**: sends the 24-byte HTTP/2 client preface and `SETTINGS`, encodes HPACK `HEADERS` (`hc_h2_encode_req_headers` / `hc_h2_build_req` dynamically sizes `vb_` request header slabs from `extra_headers`, bounded at `64 KiB` and fail-closed on `vb_push`) and flow-controlled `DATA` frames on odd monotonic streams (`1, 3, 5, ...`), decodes response headers and trailers (`hc_h2_decode_resp_headers` / `hc_h2_recv_loop`) using `vb_` buffers sized from the HPACK table's `max_list_bytes` limit, and handles peer `SETTINGS`/`PING` ACKs, `WINDOW_UPDATE` replenishment, and `GOAWAY` over `std/tls` memory BIOs.

## 5. Public API & Worked Example

- `https_client_new(cfg)`, `https_client_idle_count(cl)`, `https_client_sweep_at(cl, now_ms)`, `https_client_close(cl)`
- `https_req_new(method, url)`, `https_req_with_body(method, url, headers, body)`, `https_resp_header(resp, name)`
- `https_send(cl, req, dl)`, `https_send_at(cl, req, dl, now_ms)`, `https_get(cl, url, deadline_ms)`, `https_post(cl, url, body, deadline_ms)`

```caiman
import std.httpsclient.hc_types;
import std.httpsclient.client;

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let cfg = https_config_default("ca.pem");
    match https_client_new(cfg) {
        Ok(cl) => {
            match https_get(cl, "https://localhost:8443/ok", 5000) {
                Ok(resp) => { print(resp.status, resp.reused); },
                Err(_) => { print("request failed"); },
            }
            https_client_close(cl);
        },
        Err(_) => { print("client init failed"); },
    }
}
```
