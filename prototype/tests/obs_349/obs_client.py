#!/usr/bin/env python3
"""Lane 349 (B-972, DECISIONS 117.349), check C4: the client of the metrics endpoint (tests/host/obs_349_server.cm).
Usage: obs_client.py PORT. Every assertion failure exits 1 with a message; the report goes to stdout. The last request is POST /stop."""
import http.client
import os
import socket
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from obs_oracle import as_map, parse_exposition  # noqa: E402

PORT = int(sys.argv[1])
MARK = "MARKER-349-SECRET-4111111111111111"
CT_METRICS = "text/plain; version=0.0.4; charset=utf-8"
seen = []  # every response (head and body) received, to prove the marker is never echoed


def fail(msg):
    print("FAIL:", msg)
    sys.exit(1)


def req(method, path, headers=None, body=None, conn=None):
    c = conn or http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    data = r.read()
    seen.append(str(r.getheaders()).encode() + data)
    if conn is None:
        c.close()
    return r, data


def metrics(headers=None):
    r, data = req("GET", "/metrics", headers)
    if r.status != 200:
        fail("GET /metrics: status %d" % r.status)
    if r.getheader("Content-Type") != CT_METRICS:
        fail("GET /metrics: Content-Type %r" % r.getheader("Content-Type"))
    try:
        return as_map(parse_exposition(data.decode())), data
    except ValueError as ex:
        fail("GET /metrics: the strict parser refused the body: %s\n%s" % (ex, data.decode()))


# 1. health, HEAD, 405, 404 (before the first metrics read, so the counters below are known)
r, d = req("GET", "/health", {"X-Marker": MARK})
if r.status != 200 or d != b'{"status":"ok"}' or r.getheader("Content-Type") != "application/json":
    fail("GET /health: %r %r %r" % (r.status, d, r.getheader("Content-Type")))
print("GET /health -> 200", d.decode(), r.getheader("Content-Type"))

r, d = req("HEAD", "/metrics")
if r.status != 200 or d != b"" or r.getheader("Content-Type") != CT_METRICS or int(r.getheader("Content-Length")) < 100:
    fail("HEAD /metrics: %r body %r headers %r" % (r.status, d, r.getheaders()))
print("HEAD /metrics -> 200, no body, Content-Length", r.getheader("Content-Length"))

r, d = req("POST", "/metrics", {"X-Marker": MARK}, MARK.encode())
if r.status != 405 or r.getheader("Allow") != "GET, HEAD":
    fail("POST /metrics: %r Allow %r" % (r.status, r.getheader("Allow")))
print("POST /metrics -> 405 Allow:", r.getheader("Allow"))
r, d = req("DELETE", "/health")
if r.status != 405 or r.getheader("Allow") != "GET, HEAD":
    fail("DELETE /health: %r" % r.status)
r, d = req("GET", "/nope", {"X-Marker": MARK})
if r.status != 404:
    fail("GET /nope: %r" % r.status)
print("GET /nope -> 404")

# 2. a request line over the HTTP limit of lane 333 (8,192 bytes; it holds a space, so 414 and not 400)
s = socket.create_connection(("127.0.0.1", PORT), timeout=30)
s.sendall(b"GET /" + b"a" * 9000 + b" HTTP/1.1\r\nHost: x\r\n\r\n")
buf = b""
while True:
    chunk = s.recv(4096)
    if not chunk:
        break
    buf += chunk
s.close()
if not buf.startswith(b"HTTP/1.1 414"):
    fail("request line of 9005 bytes: %r" % buf[:60])
print("request line of 9005 bytes ->", buf.split(b"\r\n")[0].decode(), "(connection closed by the server)")

# 3. the counters: A, then 24 health requests, then B; the request counter and the latency count both read 25 more
a, _ = metrics({"X-Marker": MARK})
c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30)
for i in range(24):
    r, d = req("GET", "/health", {"X-Marker": MARK}, conn=c)
    if r.status != 200:
        fail("health %d: %d" % (i, r.status))
c.close()
b, text = metrics()
da = b["app_requests_total"]["value"] - a["app_requests_total"]["value"]
dh = b["app_request_ms"]["count"] - a["app_request_ms"]["count"]
print("after A, 24 health requests and B: app_requests_total %d -> %d (+%d), app_request_ms count %d -> %d (+%d)"
      % (a["app_requests_total"]["value"], b["app_requests_total"]["value"], da, a["app_request_ms"]["count"], b["app_request_ms"]["count"], dh))
if da != 25 or dh != 25:
    fail("the counters moved by %d and %d, want 25 and 25" % (da, dh))
if b["app_not_found_total"]["value"] != 1 or b["app_not_allowed_total"]["value"] != 2 or b["app_up"]["value"] != 1:
    fail("404/405/up counters: %r" % {k: v.get("value") for k, v in b.items()})
for need in ("caiman_obs_bad_updates_total", "caiman_obs_log_truncated_total", "caiman_obs_lost_updates_total"):
    if b[need]["value"] != 0:
        fail("%s is %r" % (need, b[need]["value"]))
print("404 counter 1, 405 counter 2, up 1, self-metrics 0; the text has %d bytes and %d metrics" % (len(text), len(b)))

# 4. nothing the client sent comes back: not in /metrics, not in any other answer
for blob in seen:
    if MARK.encode() in blob or b"4111111111111111" in blob:
        fail("the marker string came back in a response")
print("the marker sent in a header and in a body (%d responses read) is in no response" % len(seen))

# 5. stop: the server drains
r, d = req("POST", "/stop")
if r.status != 200 or d != b"bye":
    fail("POST /stop: %r %r" % (r.status, d))
print("POST /stop -> 200 bye")
