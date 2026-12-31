#!/usr/bin/env python3
"""Test client for kafka-subset (stdlib only).

Written from the Kafka protocol layouts (request header v1, response header v0,
ApiVersions v0, Metadata v1, Produce v3, Fetch v4) and the record batch format
(magic 2, CRC-32C over attributes onward). It does not import or read the broker code.

Modes:
  K      produce 10,000 records (100 batches of 100), fetch all, SIGTERM, restart,
         fetch identical, produce more, check offsets continue; then a torn-tail check.
  D      randomized crash trials with policy fsync (SIGKILL at a random point).
  N      same as D with policy none (count only, informational).
"""
import argparse
import os
import random
import shutil
import signal
import socket
import struct
import subprocess
import sys
import threading
import time

# ---------------- CRC-32C (own implementation, table-driven) ----------------

def _crc_table():
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (0x82F63B78 ^ (c >> 1)) if (c & 1) else (c >> 1)
        t.append(c)
    return t

_CRC_T = _crc_table()

def crc32c(data):
    c = 0xFFFFFFFF
    for b in data:
        c = _CRC_T[(c ^ b) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF

assert crc32c(b"123456789") == 0xE3069283, "CRC-32C self-test failed"

# ---------------- primitive encoding ----------------

def i16(v): return struct.pack(">h", v)
def i32(v): return struct.pack(">i", v)
def i64(v): return struct.pack(">q", v)
def nstr(s):
    if s is None:
        return i16(-1)
    b = s.encode()
    return i16(len(b)) + b
def nbytes(b):
    return i32(-1) if b is None else i32(len(b)) + b

def zz(n):  # zigzag then unsigned varint (64-bit)
    u = ((n << 1) ^ (n >> 63)) & ((1 << 64) - 1)
    out = bytearray()
    while True:
        byte = u & 0x7F
        u >>= 7
        if u:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)

class Rd:
    def __init__(self, b):
        self.b = b
        self.p = 0
    def take(self, n):
        if self.p + n > len(self.b):
            raise ValueError("short response")
        s = self.b[self.p:self.p + n]
        self.p += n
        return s
    def i8(self): return struct.unpack(">b", self.take(1))[0]
    def i16(self): return struct.unpack(">h", self.take(2))[0]
    def i32(self): return struct.unpack(">i", self.take(4))[0]
    def i64(self): return struct.unpack(">q", self.take(8))[0]
    def nstr(self):
        n = self.i16()
        return None if n < 0 else self.take(n).decode()
    def nbytes(self):
        n = self.i32()
        return None if n < 0 else self.take(n)

# ---------------- record batch (magic 2) ----------------

def make_batch(values, base_offset=0, ts=1_700_000_000_000):
    """Builds one uncompressed magic-2 batch with null keys and the given values."""
    recs = bytearray()
    for i, v in enumerate(values):
        body = bytearray()
        body += struct.pack(">b", 0)          # attributes
        body += zz(0)                         # timestampDelta
        body += zz(i)                         # offsetDelta
        body += zz(-1)                        # keyLength = -1 (null)
        body += zz(len(v)) + v                # valueLength + value
        body += zz(0)                         # headers count
        recs += zz(len(body)) + body          # record length + record
    n = len(values)
    # The CRC covers attributes onward (partitionLeaderEpoch and magic are outside it).
    crc_span = bytearray()
    crc_span += struct.pack(">h", 0)          # attributes
    crc_span += struct.pack(">i", n - 1)      # lastOffsetDelta
    crc_span += struct.pack(">q", ts)         # baseTimestamp
    crc_span += struct.pack(">q", ts)         # maxTimestamp
    crc_span += struct.pack(">q", -1)         # producerId
    crc_span += struct.pack(">h", -1)         # producerEpoch
    crc_span += struct.pack(">i", -1)         # baseSequence
    crc_span += struct.pack(">i", n)          # records count
    crc_span += recs
    crc = crc32c(bytes(crc_span))
    header_after_len = bytearray()
    header_after_len += struct.pack(">i", -1) # partitionLeaderEpoch
    header_after_len += struct.pack(">b", 2)  # magic
    header_after_len += struct.pack(">I", crc)
    batch_length = len(header_after_len) + len(crc_span)
    return struct.pack(">q", base_offset) + struct.pack(">i", batch_length) + bytes(header_after_len) + bytes(crc_span)

def parse_batches(buf):
    """Yields (base_offset, offset_delta_list_as_absolute_offsets, values) per batch; checks CRC and magic."""
    p = 0
    out = []
    while p < len(buf):
        if len(buf) - p < 12:
            raise ValueError("partial batch prefix in fetch result")
        base, blen = struct.unpack(">qi", buf[p:p + 12])
        total = 12 + blen
        if p + total > len(buf):
            raise ValueError("truncated batch in fetch result")
        b = buf[p:p + total]
        magic = b[16]
        if magic != 2:
            raise ValueError("magic %d" % magic)
        crc = struct.unpack(">I", b[17:21])[0]
        if crc32c(b[21:]) != crc:
            raise ValueError("CRC mismatch at batch base %d" % base)
        last_delta, = struct.unpack(">i", b[23:27])
        count, = struct.unpack(">i", b[57:61])
        r = Rd(b[61:])
        offs_vals = []
        for _ in range(count):
            rlen = _read_varint(r)
            start = r.p
            r.i8()                                  # attributes
            _read_varint(r)                         # timestampDelta
            od = _read_varint(r)                    # offsetDelta
            klen = _read_varint(r)
            if klen >= 0:
                r.take(klen)
            vlen = _read_varint(r)
            val = r.take(vlen) if vlen >= 0 else None
            hc = _read_varint(r)
            for _ in range(hc):
                raise ValueError("headers not expected in test data")
            if r.p - start != rlen:
                raise ValueError("record length mismatch")
            offs_vals.append((base + od, val))
        if len(offs_vals) != last_delta + 1:
            raise ValueError("lastOffsetDelta does not match record count")
        out.extend(offs_vals)
        p += total
    return out

def _read_varint(r):
    shift = 0
    u = 0
    while True:
        byte = r.take(1)[0]
        u |= (byte & 0x7F) << shift
        if not byte & 0x80:
            break
        shift += 7
    return (u >> 1) ^ -(u & 1)

# ---------------- protocol calls ----------------

class Conn:
    def __init__(self, port):
        self.s = socket.create_connection(("127.0.0.1", port), timeout=20)
        self.corr = 0
    def close(self):
        self.s.close()
    def _recvn(self, n):
        out = bytearray()
        while len(out) < n:
            chunk = self.s.recv(n - len(out))
            if not chunk:
                raise ConnectionError("connection closed by broker")
            out += chunk
        return bytes(out)
    def call(self, api, ver, body):
        self.corr += 1
        header = i16(api) + i16(ver) + i32(self.corr) + nstr("kafka-subset-test")  # request header v1
        msg = header + body
        self.s.sendall(i32(len(msg)) + msg)
        size, = struct.unpack(">i", self._recvn(4))
        resp = self._recvn(size)
        corr, = struct.unpack(">i", resp[:4])            # response header v0
        if corr != self.corr:
            raise ValueError("correlation id mismatch")
        return resp[4:]

    def api_versions(self):
        r = Rd(self.call(18, 0, b""))
        err = r.i16()
        n = r.i32()
        keys = {}
        for _ in range(n):
            key = r.i16()
            lo = r.i16()
            hi = r.i16()
            keys[key] = (lo, hi)
        return err, keys

    def metadata(self, topic):
        body = i32(1) + nstr(topic)
        r = Rd(self.call(3, 1, body))
        brokers = []
        for _ in range(r.i32()):
            node = r.i32(); host = r.nstr(); port = r.i32(); r.nstr()
            brokers.append((node, host, port))
        controller = r.i32()
        topics = []
        for _ in range(r.i32()):
            err = r.i16(); name = r.nstr(); r.i8()
            parts = []
            for _ in range(r.i32()):
                perr = r.i16(); idx = r.i32(); leader = r.i32()
                reps = [r.i32() for _ in range(r.i32())]
                isr = [r.i32() for _ in range(r.i32())]
                parts.append((perr, idx, leader, reps, isr))
            topics.append((err, name, parts))
        return brokers, controller, topics

    def produce(self, batch_bytes, acks=-1, topic="events", part=0):
        body = nstr(None) + i16(acks) + i32(5000)
        body += i32(1) + nstr(topic) + i32(1) + i32(part) + nbytes(batch_bytes)
        r = Rd(self.call(0, 3, body))
        res = None
        for _ in range(r.i32()):
            name = r.nstr()
            for _ in range(r.i32()):
                idx = r.i32(); err = r.i16(); base = r.i64(); r.i64()
                res = (err, base)
        r.i32()  # throttle
        return res

    def fetch(self, offset, max_bytes=1 << 20, topic="events", part=0):
        body = i32(-1) + i32(0) + i32(1) + i32(max_bytes) + struct.pack(">b", 0)
        body += i32(1) + nstr(topic) + i32(1) + i32(part) + i64(offset) + i32(max_bytes)
        r = Rd(self.call(1, 4, body))
        r.i32()  # throttle
        res = None
        for _ in range(r.i32()):
            name = r.nstr()
            for _ in range(r.i32()):
                idx = r.i32(); err = r.i16(); hw = r.i64(); r.i64()
                n_ab = r.i32()
                for _ in range(max(n_ab, 0)):
                    r.i64(); r.i64()
                recs = r.nbytes()
                res = (err, hw, recs or b"")
        return res

def fetch_all(conn, start=0, limit_offset=None):
    """Fetches from `start` until the high watermark; returns [(offset, value)] and final hw."""
    out = []
    off = start
    hw = None
    while True:
        err, hw, data = conn.fetch(off)
        if err != 0:
            raise ValueError("fetch error %d at offset %d" % (err, off))
        if not data:
            break
        batch_items = parse_batches(data)
        if not batch_items:
            break
        out.extend(batch_items)
        off = batch_items[-1][0] + 1
        if off >= hw:
            break
    return out, hw

# ---------------- broker process management ----------------

def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p

def start_broker(binary, data_dir, port, policy, log_path, window_ms=5):
    os.makedirs(data_dir, exist_ok=True)
    errf = open(log_path, "a")
    proc = subprocess.Popen(
        [binary, "--data-dir", data_dir, "--port", str(port), "--policy", policy,
         "--window-ms", str(window_ms)],
        stdout=subprocess.PIPE, stderr=errf)
    line = proc.stdout.readline().decode().strip()   # blocking read of the READY line
    if not line.startswith("READY"):
        proc.kill()
        proc.wait()
        raise RuntimeError("broker did not become ready: %r" % line)
    return proc, line, errf

def stop_term(proc, errf):
    proc.send_signal(signal.SIGTERM)
    rc = proc.wait(timeout=30)
    errf.close()
    return rc

def kill_hard(proc, errf):
    proc.kill()
    proc.wait()
    errf.close()

# ---------------- value helpers ----------------

def value_for(seq, rng):
    return struct.pack(">q", seq) + bytes(rng.getrandbits(8) for _ in range(rng.randint(0, 48)))

def seq_of(v):
    return struct.unpack(">q", v[:8])[0]

# ---------------- K test ----------------

def check(cond, msg, failures):
    if not cond:
        failures.append(msg)
    return cond

def run_K(binary, root):
    rng = random.Random(1)
    d = os.path.join(root, "K")
    shutil.rmtree(d, ignore_errors=True)
    port = free_port()
    log = os.path.join(root, "K.broker.log")
    failures = []
    expected = []  # list of values in order
    proc, ready, errf = start_broker(binary, d, port, "fsync", log)
    print("K: broker started:", ready)
    c = Conn(port)
    err, keys = c.api_versions()
    want = {0: (3, 3), 1: (4, 4), 3: (1, 1), 18: (0, 0)}
    check(err == 0 and keys == want, "ApiVersions advertises %r, want %r" % (keys, want), failures)
    brokers, ctl, topics = c.metadata("events")
    check(topics and topics[0][0] == 0 and topics[0][1] == "events" and topics[0][2][0][0] == 0,
          "Metadata does not return events partition 0 without error", failures)

    # produce 10,000 records in 100 batches of 100
    total = 10000
    seq = 0
    for b in range(100):
        vals = []
        for _ in range(100):
            vals.append(value_for(seq, rng))
            seq += 1
        res = c.produce(make_batch(vals, 0))
        check(res == (0, b * 100), "produce batch %d returned %r, want (0, %d)" % (b, res, b * 100), failures)
        expected.extend(vals)
    items, hw = fetch_all(c)
    check(hw == total, "hw %s after produce, want %d" % (hw, total), failures)
    check(len(items) == total, "fetched %d records, want %d" % (len(items), total), failures)
    check([o for o, _ in items] == list(range(total)), "offsets not 0..9999 in order", failures)
    check([v for _, v in items] == expected, "fetched values differ from produced values", failures)
    first_fetch = items
    print("K: produced and fetched %d records" % len(items))
    c.close()

    rc = stop_term(proc, errf)
    check(rc == 0, "SIGTERM exit code %r, want 0" % rc, failures)
    proc, ready, errf = start_broker(binary, d, port, "fsync", log)
    check(ready.endswith("next_offset=10000"), "restart: %s, want next_offset=10000" % ready, failures)
    c = Conn(port)
    items2, hw2 = fetch_all(c)
    check(items2 == first_fetch, "fetch after restart differs from fetch before stop", failures)
    print("K: after SIGTERM and restart: %d records, identical=%s" % (len(items2), items2 == first_fetch))

    # produce more after restart; offsets must continue at 10000
    more = []
    for b in range(10):
        vals = [value_for(seq, rng) for _ in range(100)]
        seq += 100
        res = c.produce(make_batch(vals, 0))
        check(res == (0, 10000 + b * 100), "post-restart produce %d returned %r" % (b, res), failures)
        more.extend(vals)
    items3, hw3 = fetch_all(c)
    check(hw3 == 11000 and len(items3) == 11000, "after more produce: hw %s, n %d" % (hw3, len(items3)), failures)
    check([o for o, _ in items3] == list(range(11000)), "offsets after restart not contiguous", failures)
    check([v for _, v in items3] == expected + more, "values after restart differ", failures)
    c.close()
    rc = stop_term(proc, errf)
    check(rc == 0, "second SIGTERM exit code %r" % rc, failures)

    # torn tail: append the first half of a valid batch to the segment, restart, expect truncation
    seg = os.path.join(d, "00000000000000000000.log")
    size_before = os.path.getsize(seg)
    torn = make_batch([value_for(999999, rng) for _ in range(50)], 0)
    with open(seg, "ab") as f:
        f.write(torn[: len(torn) // 2])
    proc, ready, errf = start_broker(binary, d, port, "fsync", log)
    check(ready.endswith("next_offset=11000"), "torn-tail restart: %s, want next_offset=11000" % ready, failures)
    check(os.path.getsize(seg) == size_before, "torn tail was not truncated back to %d bytes" % size_before, failures)
    c = Conn(port)
    items4, hw4 = fetch_all(c)
    check(items4 == items3, "fetch after torn-tail recovery differs", failures)
    res = c.produce(make_batch([value_for(1000000, rng)], 0))
    check(res == (0, 11000), "produce after torn-tail recovery returned %r, want (0, 11000)" % (res,), failures)
    c.close()
    stop_term(proc, errf)

    ok = not failures
    for f_ in failures:
        print("FAIL K: " + f_)
    print(("PASS" if ok else "FAIL") + " K: produce 10000, fetch all, SIGTERM+restart identical, "
          "offsets continue, torn tail truncated")
    return ok

# ---------------- D test ----------------

def run_D(binary, root, policy, trials, seed0):
    passed = 0
    fails = []
    base_dir = os.path.join(root, "D-" + policy)
    shutil.rmtree(base_dir, ignore_errors=True)
    for t in range(trials):
        rng = random.Random(seed0 + t)
        d = os.path.join(base_dir, "t%03d" % t)
        port = free_port()
        log = os.path.join(base_dir, "t%03d.broker.log" % t)
        proc, ready, errf = start_broker(binary, d, port, policy, log)
        c = Conn(port)
        acked = []
        sent = 0
        mode = rng.choice(["between", "during"])
        if mode == "between":
            n = rng.randint(0, 60)
            for _ in range(n):
                v = value_for(sent, rng)
                sent += 1
                try:
                    res = c.produce(make_batch([v], 0))
                except (OSError, ConnectionError):
                    break
                if res and res[0] == 0:
                    acked.append(sent - 1)
            kill_hard(proc, errf)
        else:
            n = rng.randint(20, 200)
            delay = rng.uniform(0.0, 0.05)
            timer = threading.Timer(delay, proc.kill)
            timer.start()
            for _ in range(n):
                v = value_for(sent, rng)
                sent += 1
                try:
                    res = c.produce(make_batch([v], 0))
                except (OSError, ConnectionError):
                    break
                if res and res[0] == 0:
                    acked.append(sent - 1)
            timer.cancel()
            kill_hard(proc, errf)
        c.close()
        # restart and verify
        try:
            proc, ready, errf = start_broker(binary, d, port, policy, log)
        except Exception as e:
            fails.append("trial %d: restart failed: %s" % (t, e))
            continue
        c = Conn(port)
        try:
            items, hw = fetch_all(c)
            seqs = [seq_of(v) for _, v in items]
            offs = [o for o, _ in items]
            ok = True
            why = ""
            if offs != list(range(len(offs))):
                ok, why = False, "offsets not contiguous"
            elif any(seqs[i] >= seqs[i + 1] for i in range(len(seqs) - 1)):
                ok, why = False, "reordered or duplicated records"
            elif any(s < 0 or s >= sent for s in seqs):
                ok, why = False, "record never sent (corruption)"
            else:
                present = set(seqs)
                missing = [s for s in acked if s not in present]
                if missing:
                    ok, why = False, "acknowledged records missing: %r" % missing[:5]
        except Exception as e:
            ok, why = False, "fetch/parse error: %s" % e
        c.close()
        stop_term(proc, errf)
        if ok:
            passed += 1
        else:
            fails.append("trial %d (%s, sent %d, acked %d): %s" % (t, mode, sent, len(acked), why))
        shutil.rmtree(d, ignore_errors=True)
    shutil.rmtree(base_dir, ignore_errors=True)
    for f_ in fails:
        print("FAIL D[%s]: %s" % (policy, f_))
    return passed, trials

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--root", required=True, help="scratch directory for data dirs (git-ignored)")
    ap.add_argument("--mode", required=True, choices=["K", "D", "N"])
    ap.add_argument("--trials", type=int, default=100)
    ap.add_argument("--seed", type=int, default=1000)
    a = ap.parse_args()
    os.makedirs(a.root, exist_ok=True)
    if a.mode == "K":
        ok = run_K(a.bin, a.root)
        sys.exit(0 if ok else 1)
    if a.mode == "D":
        passed, total = run_D(a.bin, a.root, "fsync", a.trials, a.seed)
        print("%s D[fsync]: %d/%d trials passed" % ("PASS" if passed == total else "FAIL", passed, total))
        sys.exit(0 if passed == total else 1)
    passed, total = run_D(a.bin, a.root, "none", a.trials, a.seed)
    print("INFO N[none]: %d/%d trials passed (informational; not a durability claim)" % (passed, total))

if __name__ == "__main__":
    main()
