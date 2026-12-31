# std/dns: Pure-Caiman RFC 1035 Codec, Bounded Cache & Stage-F3 Blocking-Pool Resolver

Status: current
Area: std
Covers: std/dns/caiman.toml, std/dns/dns_types.cm, std/dns/msg.cm, std/dns/cache.cm, std/dns/resolve.cm, std/dns/cm_dns.c

`std/dns` turns hostnames into internet addresses without blocking other riverflows, caches recent answers safely, and falls back from UDP to TCP when replies are cut short.

`std/dns/` is a layer-2 package (`package = "dns"`, `depends = ["std"]`, `shared = ["std"]`, `opaque = ["DnsCache"]`) implementing a dual-engine RFC 1035 wire codec and RFC 5952 IPv6 formatter (`msg.cm`), a bounded opaque 1,024-entry cache (`cache.cm`), and a POSIX Stage-F3 blocking-pool resolver (`resolve.cm` + `cm_dns.c`) with Linux and macOS parity (`B-2409`, `B-2444` `AUD-G06, AUD-G10`).

## 1. Error Enum & Data Types (`dns_types.cm`)

```caiman
enum DnsError {
    Malformed,
    LabelTooLong,
    NameTooLong,
    CompressionLoop,
    Truncated,
    NxDomain,
    ServFail,
    Refused,
    Timeout,
    NoNameserver,
    Io,
}
impl Error for DnsError { code: "dns", retryable: false, personal: false }
```

| Type / Function | Purpose |
|---|---|
| `SrvRecord { priority, weight, port, target }` | Decoded RFC 2782 SRV record |
| `DnsAnswer { rtype, ttl_s, value, priority, weight, port }` | Decoded answer view returned by `dns_decoded_answer` |
| `DnsDecoded` | Decoded RFC 1035 response (`id`, `flags`, `tc`, `rcode`, answer vectors) |
| `DnsSrvList` | Owned list of SRV records (`dns_srv_list_new`, `dns_srv_list_push`, `dns_srv_list_len`, `dns_srv_list_get`) |
| `DnsResolvCfg` | Parsed `/etc/resolv.conf` (`servers`, `search`, `ndots`) |
| `dns_check_rcode(rcode)` | Maps RFC 1035 RCODE `0`, `3`, `2`, `5`, other to `Ok({})` / `NxDomain` / `ServFail` / `Refused` / `Malformed` |
| `dns_norm_name(name)` | Lowercases ASCII domain name and strips a single trailing dot |

## 2. Pure-Caiman Wire Codec & Helpers (`msg.cm`, `--engine both`)

- `dns_encode_query(id, name, qtype)`: encodes a single-question RFC 1035 query (`RD=1`, `QCLASS=IN`). Enforces label `<= 63` bytes (`LabelTooLong`), total wire name `<= 255` bytes (`NameTooLong`), non-empty labels, no NUL bytes, and `id`/`qtype` range bounds (`Malformed`).
- `dns_decode_message(pkt)`: decodes header, questions, and `A` (`1`), `AAAA` (`28`, canonical RFC 5952 lowercase IPv6 via `dns_format_ipv6`), `CNAME` (`5`), and `SRV` (`33`) answers. Rejects compression pointer loops or chains `> 128` jumps (`CompressionLoop`), labels `> 63` (`LabelTooLong`), decoded names `> 255` (`NameTooLong`), out-of-bounds reads (`Truncated`), and mismatched `RDLENGTH` (`Malformed`). Preserves `tc` and `rcode`.
- `dns_parse_resolv_conf(text)`: parses `nameserver`, `search`, `domain`, and `options ndots:N` (default `1`, clamped `0..15`), ignoring `#`/`;` comments.
- `dns_happy_eyeballs(decoded)` / `dns_happy_eyeballs_lists(v6, v4)`: interleaves IPv6 (`AAAA`) and IPv4 (`A`) addresses per RFC 8305 (`v6[0], v4[0], ...`).
- `dns_extract_srv(decoded)` & `dns_sort_srv(records)`: deterministic ordering by `priority ASC`, `weight DESC`, `target ASC`, `port ASC`.

## 3. Bounded Opaque Cache (`cache.cm`, `--engine both`)

`DnsCache` is `opaque` (`E0706` on external construction or field access):

- Capacity bounded at `1,024` entries (`DNS_CACHE_MAX_ENTRIES`).
- Positive TTL clamped to `1..300 s` (`1,000..300,000 ms`).
- Negative results (`NxDomain` or empty answers) cached for `5,000 ms` (`5 s`).
- Deterministic eviction when full: reuses oldest expired entry first, otherwise evicts the oldest-inserted entry (minimum monotonic sequence number).
- Injectable `now_ms` functions: `dns_cache_get_at`, `dns_cache_put_at`, `dns_cache_put_neg_at`, `dns_cache_put_srv_at`, `dns_cache_decode_srv`, `dns_cache_len`, `dns_cache_live_at`, `dns_cache_clear`.

## 4. Stage-F3 Blocking-Pool Resolver (`resolve.cm` + `cm_dns.c`, `--engine c`)

All blocking OS resolution runs on Caiman's Stage-F3 worker pool (`blocking: true` with tiered deadlines `150 / 500 / 1500 / 5500 / 30000 ms`) using a single `unique Bytes` buffer and `unique type DnsRawOut { status: Int32, buf: Bytes }` so the riverflow scheduler never stalls:

- `dns_resolve_host(host, port, deadline_ms)` / `dns_resolve_host_v4(...)`: invokes POSIX `getaddrinfo` on the Stage-F3 pool (Linux & macOS native parity) and returns RFC 8305 interleaved IPv6+IPv4 strings.
- `dns_wire_query(name, qtype, deadline_ms)`: reads nameservers from `CAIMAN_DNS_SERVERS` (for hermetic loopback tests), else `CAIMAN_DNS_RESOLV_CONF` or `/etc/resolv.conf` (plus `/var/run/resolv.conf` and `/etc/resolver/*` on macOS). Returns `Err(DnsError::NoNameserver)` when zero nameservers exist (`AUD-G10`, no hardcoded fallback). Sends over an ephemeral UDP port (`bind` port `0`), verifies peer address and 16-bit TXID (`2 attempts x 500 ms` default), and automatically retries over TCP with 2-byte big-endian RFC 1035 framing when `TC == 1`.
- High-level helpers: `dns_lookup_a`, `dns_lookup_aaaa`, `dns_lookup_srv`, and cached counterparts `dns_lookup_a_cached`, `dns_lookup_aaaa_cached`, `dns_lookup_srv_cached`.

## 5. Worked Example

```caiman
import std.dns.dns_types;
import std.dns.cache;
import std.dns.resolve;

pub fn main() with Suspend, Foreign[Dns], Clock {
    var cache = dns_cache_new();
    match dns_lookup_a_cached(cache, "a.test", 1500) {
        Ok(ips) => { print(vec_len(ips)); },
        Err(DnsError::NoNameserver) => { print("no nameserver"); },
        Err(_) => { print("lookup failed"); },
    }
}
```
