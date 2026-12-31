# std/kafka and std/kafkanet: a broker client in Caiman, the wire codecs and a loopback transport

Status: current
Area: std
Covers: std/kafka.cm, std/kafkanet.cm, prototype/tests/kafka_345.rs, prototype/tests/kafka_345/oracle.py, prototype/tests/kafka_345/oracle_corpus.py, prototype/tests/testing/std/kafka_345_requests_t.cm, prototype/tests/testing/std/kafka_345_batch_t.cm, prototype/tests/testing/std/kafka_345_parse_t.cm, prototype/tests/testing/std/kafka_345_records_t.cm, prototype/tests/host/kafka_345_fuzz.cm, prototype/tests/host/kafka_345_broker.cm, prototype/tests/host/kafka_345_mock.cm, prototype/tests/host/kafka_345_cycles.cm, examples/kafka_codec.cm

`std/kafka.cm` (lane 345, B-989, DECISIONS 117.345) is the client side of the wire that `broker/broker.cm` serves: request framing with header v1 and four request bodies, a record-batch builder, response parsers behind one bounds-checked reader, and a pull iterator over the records of a fetched byte range. It is pure and runs on both engines. `std/kafkanet.cm` is the transport over `tcp_connect_to`, `tcp_read`, `tcp_write` and `net_deadline`; it is C backend only (the interpreter has no sockets: `kn_connect` answers `Err(IoError)` there). Neither adds a builtin, keyword, effect or error code, and neither edits another file of `std/` or `broker/`. Every integer on the wire is big-endian. The independent oracle is `kafka-subset/tests/client.py`; no performance claim is made.

## 1. Layouts, versions and limits

The versions are fixed: ApiVersions 0, Metadata 1, Produce 3, Fetch 4. A request is a 4-byte size (the bytes after it), then header v1, then the body. A response is a 4-byte size, then header v0 (the correlation id), then the body; the parsers take the window that starts at the correlation id.

| Part | Layout (field: bytes) |
|---|---|
| Request header v1 | api key: 2, version: 2, correlation id: 4, client id: string (length 2, bytes; length -1 is null; an empty client is written as null) |
| ApiVersions v0 request | no body |
| ApiVersions v0 response | correlation id: 4, error: 2, count: 4, then count of (api key: 2, min version: 2, max version: 2) |
| Metadata v1 request | topic count: 4 (always 1), topic: string |
| Metadata v1 response | correlation id, brokers (count: 4, each node: 4, host: string, port: 4, rack: nullable string), controller: 4, topics (count: 4, each error: 2, name: string, internal: 1 (0 or 1), partitions (count: 4, each error: 2, index: 4, leader: 4, replicas (count: 4, then 4 each), in-sync replicas (same))) |
| Produce v3 request | transactional id: null string (-1), acks: 2, timeout ms: 4, topic count: 4 (1), topic: string, partition count: 4 (1), partition: 4, record set size: 4, record set |
| Produce v3 response | correlation id, topics (count: 4, each name: string, partitions (count: 4, each index: 4, error: 2, base offset: 8, log append time: 8)), throttle ms: 4 |
| Fetch v4 request | replica id: 4 (-1), max wait ms: 4, min bytes: 4 (1), max bytes: 4, isolation level: 1 (0), topic count: 4 (1), topic: string, partition count: 4 (1), partition: 4, fetch offset: 8, partition max bytes: 4 (the same as max bytes) |
| Fetch v4 response | correlation id, throttle ms: 4, topics (count: 4, each name: string, partitions (count: 4, each index: 4, error: 2, high watermark: 8, last stable offset: 8, aborted transactions (count: 4, -1 is null; each producer id: 8, first offset: 8), record set size: 4 (-1 is empty), record set)) |
| Record batch (magic 2) | base offset: 8, length: 4 (the bytes after it), partition leader epoch: 4 (-1), magic: 1 (2), CRC-32C: 4, attributes: 2, last offset delta: 4, base timestamp: 8, max timestamp: 8, producer id: 8 (-1), producer epoch: 2 (-1), base sequence: 4 (-1), record count: 4, records. The CRC covers the bytes from attributes to the end. |
| Record | length (zigzag varint), attributes: 1, timestamp delta (varint), offset delta (varint), key length (varint, -1 is null) and key, value length (varint, -1 is null) and value, header count (varint) and each header (key length, key, value length or -1, value) |

The builder writes batches with attributes 0, no compression, no record headers; the iterator reads record headers and skips them, refuses a batch whose attributes carry a compression codec, and reads the offsets as `base offset + offset delta`.

| Limit | Value | What happens past it |
|---|---|---|
| topic name | 249 bytes | the request builder answers -1 and appends nothing |
| client id | 32,767 bytes | the same |
| correlation id, partition, max bytes, max wait, timeout | 0 to 2^31-1 (max bytes 1 to 2^31-1); acks within the int16 range; fetch offset 0 or more | the same (a value wider than its wire field is refused, not truncated) |
| record set of a Produce request | 2^30 bytes, inside the batch buffer | the same |
| records in a batch | 65,535 | `kf_batch_add` answers false and changes nothing |
| bytes of a batch | 4,194,304 | the same |
| timestamp delta and base timestamp | delta below 2^61 in size, base at most 2^61 in size | the same |
| entries in one array of a response | 1,000 | parse error 4 |
| a varint | 9 bytes | read as cut off (record error 4) |
| response size (transport) | `max_resp` of the call; `kn_produce` 1 MiB; `kn_fetch` max bytes plus 1 MiB, at most 2^30 | `kn_call` answers -3 before the body is read |

## 2. Error tables

Parse errors (`kf_err` and `kf_err_offset` of a result made by `kf_res_new`; the offset is absolute in the buffer that was parsed). Once set, a result keeps its code and offset, every later parse on it answers -1, and its field accessors (`kf_corr`, `kf_av_*`, `kf_api_max`, `kf_api_min`, `kf_md_*`, `kf_pr_*`, `kf_ft_*`) answer -1 rather than showing partial values. A `Bytes` not made by `kf_res_new` answers -1 in all parse functions and accessors.

| Code | Meaning | Offset |
|---|---|---|
| 1 | the window ends inside a fixed-size field (or inside the elements of a replica array) | the start of the field (the end of the window for an array) |
| 2 | a string or record-set length is negative (other than the null value the field allows) or runs past the window; or the window is not inside the buffer | the start of the length field (the window offset, or 0, for a bad window) |
| 3 | an array count is negative (the aborted-transactions count may be -1) | the start of the count |
| 4 | an array count is above 1,000 | the start of the count |
| 5 | a field has a value its version does not define: a null topic name or host, an internal flag other than 0 and 1 | the start of the field |

Record iteration errors (`kf_rec_err` and `kf_rec_err_offset`; the offset is relative to the start of the data given to `kf_rec_new`, and names the batch, or the record for codes 4 and 5 inside a batch).

| Code | Meaning |
|---|---|
| 1 | the magic byte is not 2 |
| 2 | the CRC-32C does not match (only when `verify_crc` is true) |
| 3 | the compression, control-batch or reserved bits of the attributes are set (unsupported; LogAppendTime bit 3 and transactional-data bit 4 are allowed); a CRC or magic problem is reported first |
| 4 | a length or count is inconsistent: a batch length below 49 or above 4,194,292, a record count that is negative, differs from the last offset delta plus 1 or cannot fit in the batch, a base offset or timestamp out of range, a record whose fields do not fill it exactly, a cut-off varint, bytes left in a batch after its records; also a window outside the data given to `kf_rec_new` |
| 5 | a record is longer than its batch |

The end is not an error: `kf_rec_next` answers 0 when the data is used up, or when the rest is a cut batch (a batch whose declared length is at most 4,194,292 and runs past the data, or fewer than 12 bytes), and `kf_rec_partial` is then true in the second case. A declared batch length above 4,194,292 is error 4 instead of a cut batch. A Fetch response may end inside a batch; fetch again from the offset after the last record.

Transport codes (`kn_call`, and the `kn_produce` and `kn_fetch` results):

| Result | Meaning |
|---|---|
| 0 or more | `kn_call`: the body length; `kn_produce`: the base offset (0 when acks is 0); `kn_fetch`: the record bytes left in `out` |
| -1 | transport error (a failed or zero-length socket call) |
| -2 | the deadline of the call passed |
| -3 | the size field is below 4 or above `max_resp`; refused before the body is read |
| -4 | the correlation id of the response is not the request's |
| -5 | the peer closed before a full frame |
| -6 | the argument was refused by the request builder, the state was not made by `kn_state_new`, or `req` is not a request frame |
| -7 | the connection state was marked closed after `-3` (no socket I/O is performed) |
| -1000 minus a broker error | the broker's partition error (-999 for broker error -1; 3: unknown topic or partition; 1: offset out of range) |
| -2000 minus a parse code | the response did not parse (-2006: it had no partition) |

## 3. The calls

`std/kafka.cm`: `kf_req_api_versions`, `kf_req_metadata`, `kf_req_produce`, `kf_req_fetch` append one frame to `out: var Bytes` and answer its start, or -1. `kf_batch_new`, `kf_batch_add`, `kf_batch_finish` build a batch (the finish writes the length, the last offset delta, the CRC and answers the record count). When no record is accepted (for example every `kf_batch_add` was refused because the base timestamp is outside `±2^61`), the batch stays 61 bytes with record count 0 and last offset delta -1; `kf_batch_finish` returns 0 there so a caller can test for an empty batch before calling `kn_produce` (which would send it). On such a 61-byte empty batch whose base timestamp is outside `±2^61`, `kf_rec_next` answers error 4 (an empty batch whose base timestamp is in range yields 0 records). `kf_res_new` makes a result; `kf_api_versions_parse`, `kf_metadata_parse`, `kf_produce_parse`, `kf_fetch_parse` fill it and answer 0 or -1; the accessors are `kf_av_*`, `kf_api_max`, `kf_api_min`, `kf_md_*`, `kf_pr_*`, `kf_ft_*` and `kf_corr` (the first partition of the first topic is reported; the other entries are walked and checked; a response without one reads -1, counts 0; on a failed parse all field accessors read -1). `kf_rec_new` copies the record bytes into a scan; `kf_rec_next` answers 1, 0 or -1; the accessors are `kf_rec_offset`, `kf_rec_timestamp`, `kf_rec_has_key`, `kf_rec_has_value`, `kf_rec_key_into`, `kf_rec_value_into`, `kf_rec_header_count`, `kf_rec_partial`, `kf_rec_err`, `kf_rec_err_offset`. No call stops the program on a bad argument, bad bytes, or caller misuse: a `Bytes` not made by `kf_batch_new`, `kf_res_new`, `kf_rec_new` or `kn_state_new`, or a buffer shorter than the one parsed given to `kf_api_max` / `kf_api_min`, answers -1 (or `false` for `kf_batch_add` / boolean accessors, `-6` for `kn_produce` / `kn_fetch`); the arithmetic on lengths read from the wire is checked against the window before it is done (an integer overflow stops a program in this language, so the parsers never add an unchecked wire value).

`std/kafkanet.cm`: `kn_connect(host, port)` is `tcp_connect_to`; `kn_state_new` makes the connection state (the next correlation id, the last high watermark, the last broker error); `kn_call(c, req, resp, max_resp, ms)` is one request and one response; `kn_produce(c, st, topic, partition, batch, acks, ms)` and `kn_fetch(c, st, topic, partition, offset, max_bytes, ms, out)` build the request, make the call, parse the answer and return the codes above; `kn_last_hw` and `kn_last_error` read the state. The signatures carry the state argument `st` and `kn_produce` takes a topic and a partition (the goal text gave them without; DECISIONS 117.345).

The example `examples/kafka_codec.cm` builds a Produce request and a Fetch request, builds a Fetch response the way the broker lays it out, parses it and prints the records (the same text on both engines).

## 4. The transport and its deadlines

A deadline is `net_deadline(ms)` set just before a socket call and `net_deadline(0)` just after it, on every path: a deadline set before a call that does not wait stays armed for the next wait (the header comment of `runtime/rt_net.h`, DECISIONS 114.135). `kn_connect` arms a 30,000 ms deadline around `tcp_connect_to` and clears it with `net_deadline(0)` on every path. The total time of a call is bounded with `monotonic_ms()`: each socket call is armed with what is left of `ms`, and `ms` of 0 or less means no deadline. `kn_call` pre-allocates `size` bytes (up to the caller's `max_resp`, which can be up to `2^63 - 1` for a direct caller) as soon as the peer's 4-byte size field passes the `4..max_resp` check, before any body bytes arrive, whereas `kn_produce` caps `max_resp` at 1 MiB and `kn_fetch` caps it at `max_bytes + 1 MiB` (max 1 GiB). After a `-3` the unread body stays on the socket, so `kn_produce` and `kn_fetch` mark the connection state closed and refuse further calls with `-7` (direct callers of `kn_call` must close the connection). A broker error code of `-1` reads as `-999` (`-1000 - (-1)`) and records `-1` in `kn_last_error`, while a response with no partition reads as `-2006`. A failed socket call is reported as -2 when the total time is up (within 1 ms) and as -1 otherwise. The connection is plain TCP to a dotted-quad IPv4 address (`tcp_connect_to`: no name lookup); the tests use the loopback address only. One call is in flight at a time on a connection; the correlation ids come from the state.

## 5. What the broker does not do

The Caiman broker (`broker/broker.cm`, `broker/NOT_IMPLEMENTED.md`) serves one topic, `events`, and one partition, 0: any other topic or partition gets error 3. `max_wait` of a Fetch is ignored (there is no long poll: a Fetch at the high watermark answers at once with no records). It returns whole batches, so a `max_bytes` below one batch still returns that batch. There is no idempotent producer and no transactions (B-526 to B-528 are parked). The Rust reference broker (`kafka-subset`) gave the same results in the tests, including the same error codes for a topic, a partition and an offset past the end.

## 6. What is not built

TLS and SASL (B-529); consumer groups and offset commits; compression (a compressed batch is refused with record error 3); transactions; record headers on write; routing across partitions or topics; a long-poll fetch; a bench row for the codecs (reason code `not-hot` until a loop measures it); the engine wiring (BANKING_FRAMEWORK row SC3).
