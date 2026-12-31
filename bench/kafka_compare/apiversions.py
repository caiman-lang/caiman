#!/usr/bin/env python3
"""ApiVersions v0 against a broker: prints the (min, max) version of Produce (0), Fetch (1) and Metadata (3) and
whether the versions loadgen2 uses (Produce v3, Fetch v4, Metadata v1, ApiVersions v0) are inside them.
Usage: apiversions.py HOST PORT   (standard library only; run it where the broker is reachable)."""
import socket
import struct
import sys

NEEDED = {0: ("Produce", 3), 1: ("Fetch", 4), 3: ("Metadata", 1), 18: ("ApiVersions", 0)}


def main():
    host, port = sys.argv[1], int(sys.argv[2])
    cid = b"lane014"
    body = struct.pack(">hhi", 18, 0, 1) + struct.pack(">h", len(cid)) + cid
    with socket.create_connection((host, port), timeout=15) as s:
        s.sendall(struct.pack(">i", len(body)) + body)
        n = struct.unpack(">i", s.recv(4, socket.MSG_WAITALL))[0]
        buf = s.recv(n, socket.MSG_WAITALL)
    corr, err, cnt = struct.unpack(">ihi", buf[:10])
    ranges = {}
    for i in range(cnt):
        key, lo, hi = struct.unpack(">hhh", buf[10 + 6 * i:16 + 6 * i])
        ranges[key] = (lo, hi)
    print("ApiVersions v0 response: error_code=%d, %d APIs" % (err, cnt))
    ok = err == 0
    for key, (name, v) in NEEDED.items():
        lo, hi = ranges.get(key, (None, None))
        inside = lo is not None and lo <= v <= hi
        ok = ok and inside
        print("  %-11s key %2d supported %s..%s, loadgen2 uses v%d: %s" % (name, key, lo, hi, v, "yes" if inside else "NO"))
    print("RESULT:", "all versions used by loadgen2 are supported" if ok else "NOT SUPPORTED")
    sys.exit(0 if ok else 1)


main()
