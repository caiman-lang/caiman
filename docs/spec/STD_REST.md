# STD_REST: the REST layer of std/rest.cm, a path matcher with typed captures, the 404 and 405 rule, JSON bodies through std/jsondecode.cm and the error mapping (lane 334)

Status: current
Area: std library
Covers: std/rest.cm, examples/rest_route.cm, prototype/tests/host/rest_334_users.cm, prototype/tests/rest_334.rs

Decision: DECISIONS 117.334 (lane 334; backlog B-966, router half; design note docs/design/HTTP_REST_DESIGN.md section 7). Built, not validated by its own lane: the validator result is in lanes/done/334-HANDOFF.md. Tests: `prototype/tests/testing/std/rest_334_match.cm` (the matcher, the captures, the method bits, the Allow text and the route tables), `rest_334_json.cm` (the content-type rule, the decode and the status mapping, the error body, the response writers, rows over HTTP) and `rest_334_missing_arm.cm` (the compile-fail row, E1407), all run by both engines; the pure example `examples/rest_route.cm` (raw request bytes in, response bytes out, both engines, equal to `examples/rest_route.expected`); `prototype/tests/rest_334.rs` (the users service over loopback sockets, C only, under ASan and UBSan).

One flat file of package `std`, pure, run by both engines: it opens no socket. There are no function values, so the library takes no handler and keeps no registry: the application writes its own sealed `enum Route`, one `route(method, path)` function built from the matcher, and one `match` on the enum. A route whose variant has no arm is `error[E1407]` at compile time (`rest_334_missing_arm.cm`; the exhaustiveness check is the compiler's, not the library's). The transport is std/httpnet.cm (`hn_read_request`, `hn_respond`); `prototype/tests/host/rest_334_users.cm` is the pattern.

## 1. The matcher

`rest_match(path, tmpl, caps): Bool`. A template is written after a leading `/`: literal segments and `:name` segments, for example `/users/:id/orders`. The path is the request target without its query (`rest_path_into(target, out)` appends the part before `?`).

| Rule | Behaviour |
|---|---|
| Split | The path is split on `/` BEFORE any percent decoding, so `%2F` stays inside one segment: `/a/b%2Fc` against `/a/:x` captures `b/c`, and against `/a/:x/c` does not match. |
| Literal | A literal segment must equal the raw path segment byte for byte. Nothing is decoded or normalised: `/us%65rs/7` does not match `/users/:id`. Case matters. |
| Capture | `:name` matches one non-empty segment and records its offset and length in `caps` (at most 8). `rest_cap_into(path, caps, i, out)` appends the percent-decoded capture (false for an index outside the captures, a bad escape or a decoded NUL); because the path is split on `/` before percent decoding, a decoded capture may contain `/` or start with `..` (for example `%2F..` decodes to `/..`), so a caller that uses a capture as a file path must validate it. `rest_cap_int(path, caps, i)` reads it as an `Option[Int]`: the decoded capture is 1 to 18 ASCII digits and nothing else, so `/users/007` gives 7 and `/users/+7`, `/users/-7`, `/users/7a`, `/users/1.5` and a 19 digit number give `None`; `rest_query_int(target, name)` does the same for a query parameter. `rest_cap_count(caps)` is the number of captures. |
| Segment counts | The path and the template must have the same number of segments. |
| Never a match | A path that does not start with `/`; a path over 2,048 bytes (2,048 matches, 2,049 does not; since `std/http.cm`'s default request-line limit is 8,192 bytes, a 2,049 to 8,192-byte target reaches `route` and returns 404, not 414); an empty segment (`//`); a trailing `/` that the template lacks (a template that ends in `/`, such as `/a/`, matches `/a/` and not `/a`); a `.` or `..` segment, also percent-encoded (`%2e`, `%2E`, `%2e%2e`, `.%2e`); a segment with a bad escape (`%zz`, `%4`, a lone `%`); a segment that decodes to NUL (`%00`, or a NUL byte); a template with more than 8 captures. `...`, `.a` and `a.` are ordinary names. |
| Captures table | `rest_caps()` makes the table (17 words of 8 bytes). `caps` holds the captures of the last call that answered true; after a false answer its count is 0. |

Every row above is run by `rest_334_match.cm` (at least 80 matcher rows, 30 Int rows, 20 query rows).

## 2. Statuses and the error body

The decode result `o` of `rest_decode(body, sc, flags)` (which is `jd_decode` of std/jsondecode.cm) maps to an HTTP status with `rest_status_of(o)`; the table is fixed here and every row is produced by a real body in `rest_334_json.cm`.

| Decode code (`jd_err`) | Name | Machine code (`rest_code_of`) | HTTP status | Field in the error body | Offset |
|---|---|---|---|---|---|
| 0 | ok | none | 0 (no error) | | |
| 1 | Syntax | `syntax` | 400 | empty (the schema's field name only when a lone surrogate is in a Str field) | the first byte that made the stream invalid; the length for an unexpected end |
| 2 | Type | `type` | 422 | the schema's name of the field, empty for the top level | where the value token starts |
| 3 | Missing | `missing` | 422 | the first missing field | the `}` that closed the object |
| 4 | Duplicate | `duplicate` | 422 | the field | where the second key starts |
| 5 | Range | `range` | 422 | the field | where the number starts |
| 6 | Unknown key | `unknown_key` | 422 | EMPTY: the key is input text and is never written | where the key starts |
| 7 | Limit | `limit` | 413 | the field, or empty | the string or element start; 1,048,576 for a body over the limit |
| 8 | bad argument (and anything that is not a slots buffer) | `bad_argument` | 500 | empty | 0 |

The error body is `{"error":{"status":N,"code":"..","field":"..","offset":K}}`, written with the `js_w_*` functions of std/json.cm (so a code or field with a quote or a control byte is escaped and the body stays valid JSON). `rest_error_json(w, status, code, o, sc)` writes it for a decode result; `rest_error_row_json(w, status, code, row, o, sc)` adds `"row":R` before the field for a rejected row (R counts from 0); `rest_error_plain(w, status, code)` writes the same four members for a failure that is not a decode, with field `""` and offset -1. `rest_code_of_status(status)` gives the machine code for those: 400 `bad_request`, 404 `not_found`, 405 `method_not_allowed`, 408 `request_timeout`, 413 `body_too_large`, 414 `uri_too_long`, 415 `unsupported_media_type`, 422 `unprocessable`, 431 `header_too_large`, 500 `internal`, 501 `not_implemented`, 505 `version_not_supported`. The body holds no value of the input, no input text, no key the input named and no stack text, so a classified or secret field cannot leak: a body whose rejected string field holds `secret-value-1234` yields an error body and a response head without that text (`rest_334_json.cm`, and over the wire in `rest_334.rs`). Every body of this library has the type `application/json`; `application/problem+json` (RFC 9457) is not used.

## 3. Methods, 404 and 405

A method bit is `rest_bit(m)` (1 shifted left by the `http_method` code: GET 1, HEAD 2, POST 3, PUT 4, DELETE 5, PATCH 6, OPTIONS 7; 0 for a code outside 0 to 7); a mask is the bitwise OR of bits (`|` or `rest_union(a, b)`, so overlapping templates that share a method do not carry into the next bit); `rest_has(mask, m)` tests one. The pattern, run by the example and by the route tables of `rest_334_match.cm`: `route(method, path)` calls `rest_match` for each template in the application's order; a template that matches combines its methods into a `known` mask with bitwise OR (`known = rest_union(known, ...)` or `known = known | ...`); the first template whose methods hold the request method answers its variant (HEAD is routed as GET with `rest_route_method`, and the body of a HEAD answer is dropped by `hn_respond`); at the end an empty `known` is `NotFound` (404), an OPTIONS request is answered with the allowed methods, and anything else is `NotAllowed(known)` (405 with an `Allow` header). A route listed first wins when templates overlap, and the scan goes on past a template that matched the path but not the method. The Route enum of the example:

```
enum Route { Health, UserGet(Int), UserCreate, UserDelete(Int), NotFound, NotAllowed(Int), Options(Int) }
```

`rest_allow_into(w, mask)` appends the `Allow` value in one fixed order, GET, HEAD, POST, PUT, DELETE, PATCH, OPTIONS, separated by `, ` (bit 0 and the bits above 7 name nothing; a negative mask writes nothing; all 128 masks of the seven methods are tested against an oracle). `rest_allow_full(known)` is the mask to answer with: GET brings HEAD and a known path always allows OPTIONS, so a path that only allows GET answers `GET, HEAD, OPTIONS` (the example's 405 for `DELETE /health`).

## 4. JSON bodies

`rest_body_status(st, body_present): Int` is the content-type rule: 0, 415, or 500 when `st` is not an `http_new` parser state (or is in error 15, bad argument). On a valid state with no body there is nothing to check (0). With a body the request needs a `Content-Type` whose media type is `application/json` (case-insensitive, white space around it allowed), every `charset` parameter must be `utf-8` (case-insensitive, quotes allowed; `latin1`, `utf-16` and an empty charset give 415), other parameters are ignored, and a missing type gives 415. Only the first `Content-Type` field is read. A `;` inside a quoted parameter value ends the parameter there (the safe side: such a header is refused if the text after the `;` names another charset). `rest_body_present(st)` is true for a `Content-Length` above 0 or a chunked body, and false for a non-state buffer without stopping. A JSON endpoint that requires a body calls `rest_body_status(st, true)`, so an empty body with a JSON type is a syntax error (400) and one with no type is 415.

`rest_decode(body, sc, flags)` is `jd_decode`: the slots, never a stop; flag 1 refuses an unknown key. The application builds its struct from the `jd_get_*` getters after `jd_ok(o)` (examples/rest_route.cm, `created_body`).

## 5. Response writers

`rest_open(w, status, date_ms)` writes the status line (HTTP/1.1) and, when `date_ms` is above 0, the `Date` header from that clock value (false, with nothing written, for a status outside 100 to 599); the caller adds headers with `http_w_header` (for example `Allow`); `rest_json_close(w, n)` writes `Content-Type: application/json`, `Content-Length: n` and the blank line. `rest_json_head(w, status, body_len, date_ms)` is both; `rest_json(w, status, body, date_ms)` writes head and body. The clock is a value the caller passes, so a program that passes a fixed value prints the same bytes every run. `rest_json_head` and `rest_json` are for statuses that carry a body: for a 204, a 304 or a 1xx use `rest_open`, the headers and `http_w_head_end` (the example does this), because those statuses must not carry `Content-Length`. For the server, `rest_json_headers(h)` appends the single line `Content-Type: application/json` for the `headers` argument of `hn_respond`, which writes `Date` and `Content-Length` itself and drops the body of an answer to HEAD, a 204 and a 304.

## 6. Rows over HTTP

`rest_rows_scan(body, sc, flags, o)` reads a body that is a JSON array of objects through the rows mode of std/jsondecode.cm without applying anything: it answers the number of rows when every row is accepted, else `-(n + 1)` after `n` accepted rows (minus the 1-based number of the first rejected row, or of the first array-level JSON syntax failure such as trailing bytes after `]` like `[{"name":"a"}]x` or an unterminated array like `[{"name":"a"}` or `[`; so `-1` when `n` is 0 and `-2` after 1 accepted row, with `o` holding the cause, read with `rest_status_of`, `jd_err_field` and `jd_err_offset`). The application then applies nothing and answers 422 (400 for bad JSON) with `rest_error_row_json`, or reads the rows again with `jd_rows_open` and `jd_rows_next` and applies them: collect, then apply. The users service does this for `POST /users/batch`: a batch of 100 objects with a bad row at index 57 answers 422 naming row 57, the field and the absolute offset, and no row is applied.

## 7. The wire service

`prototype/tests/host/rest_334_users.cm` is the pattern for a service: the application owns the accept loop (the permit is taken after `tcp_accept`, as in STD_HTTP section 6), one riverflow per connection (a loop of `hn_read_request`, the `match` on its own `Route`, `hn_respond`) and ONE store riverflow that owns the users and is reached through a `Channel[Req]`; a request carries its reply channel and the channel of the connection that holds its document, because a counted struct holds only counted fields. There is no `Cell` (not Send). `prototype/tests/rest_334.rs` drives it from raw `TcpStream`s on 127.0.0.1 under ASan and UBSan.

## 8. What is not built

A registry of handlers and a `serve(handler)` wrapper (they need function values, core identity feature 2, DECISIONS 103.26: the library takes no handler); `application/problem+json`; typed path parameters beyond Int; query-string schemas through the builders of std/jsondecode.cm; content negotiation beyond JSON; a derive that builds the schema from a struct; TLS, authentication, CORS, rate limiting, request ids and OpenAPI output; percent-encoded literals in a template (a literal matches raw bytes); a matcher bench row (reason `not-hot`). No performance claim is made.
