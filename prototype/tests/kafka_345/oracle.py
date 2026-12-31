#!/usr/bin/env python3
"""Oracle for lane 345 (std/kafka.cm, std/kafkanet.cm).

It loads kafka-subset/tests/client.py BY PATH (the independent reference client: it does not import or read the
broker code) and uses its functions (`i16`, `i32`, `i64`, `nstr`, `nbytes`, `zz`, `crc32c`, `make_batch`,
`parse_batches`, `Rd`) to build the bytes a correct client sends and to read the bytes a broker answers.

Two things are WRITTEN FOR THIS LANE, not taken from client.py, and are marked LANE ENCODER below: the batch encoder
for records with keys and timestamp deltas (client.py's `make_batch` writes only null keys and delta 0), and the
response builders (client.py only parses responses).

Commands (each writes into the directory given as the last argument):
  frames DIR     writes DIR/frames.cm (a Caiman driver with the argument sets as literals) and DIR/frames.expected
  corpus DIR     writes DIR/corpus.cm and DIR/corpus.expected (valid and malformed responses, cuts, record walks)
  fuzzbase DIR   writes DIR/fuzzbase.hex (the 20 base responses of the mutation fuzz, one hex line each)
  fuzzcm DIR     writes DIR/fuzz.cm (the mutation fuzz driver with the base responses inlined)
  record LABEL PORT DIR
                 asks the running broker on 127.0.0.1:PORT (client.py's Conn) for ApiVersions, Metadata, Produce and Fetch answers and
                 writes the raw answers to DIR/recorded_LABEL.rec; `corpus` reads every recorded_*.rec file in its DIR as real answers

The driver programs print one line per case: `<id> <result>`; the expected file has the same lines.
"""
import importlib.util
import os
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CLIENT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "kafka-subset", "tests", "client.py"))
_spec = importlib.util.spec_from_file_location("kafka_subset_client", CLIENT)
cl = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(cl)

CLIENT_IDS = [None, "kafka-subset-test", "w7"]  # kind 0 is a null client id (the Caiman side passes an empty Bytes)


# ---------------------------------------------------------------- LANE ENCODER (not client.py)
def lane_batch(records, base_ts):
    """records: list of (key or None, value, ts_delta). One magic-2 batch, base offset 0, attributes 0, no headers."""
    recs = bytearray()
    max_ts = base_ts
    for i, (key, value, tsd) in enumerate(records):
        body = bytearray()
        body += struct.pack(">b", 0)
        body += cl.zz(tsd)
        body += cl.zz(i)
        if key is None:
            body += cl.zz(-1)
        else:
            body += cl.zz(len(key)) + key
        body += cl.zz(len(value)) + value
        body += cl.zz(0)
        recs += cl.zz(len(body)) + body
        max_ts = max(max_ts, base_ts + tsd) if i else base_ts + tsd
    n = len(records)
    span = bytearray()
    span += struct.pack(">h", 0)
    span += struct.pack(">i", n - 1)
    span += struct.pack(">q", base_ts)
    span += struct.pack(">q", max_ts)
    span += struct.pack(">q", -1)
    span += struct.pack(">h", -1)
    span += struct.pack(">i", -1)
    span += struct.pack(">i", n)
    span += recs
    crc = cl.crc32c(bytes(span))
    after = struct.pack(">i", -1) + struct.pack(">b", 2) + struct.pack(">I", crc)
    return struct.pack(">q", 0) + struct.pack(">i", len(after) + len(span)) + after + bytes(span)


# ---------------------------------------------------------------- shared deterministic generators
# The Caiman drivers use the same formulas (fn val, fn key in the generated programs).
def val(seed, r, ln):
    return bytes(((seed * 31 + r * 7 + k * 3) & 255) for k in range(ln))


def has_key(r):
    return r % 3 != 1


def key(seed, r):
    return bytes(((seed + r + j * 5) & 255) for j in range((r % 5) + 1))


def topic(ln, salt):
    return bytes((97 + ((j + salt) % 26)) for j in range(ln)).decode()


def records(nrec, keyed, vlen, seed):
    out = []
    for r in range(nrec):
        k = key(seed, r) if (keyed and has_key(r)) else None
        out.append((k, val(seed, r, vlen), (r * 3) if keyed else 0))
    return out


def batch_for(nrec, keyed, vlen, seed, ts):
    recs = records(nrec, keyed, vlen, seed)
    if not keyed:
        return cl.make_batch([v for _, v, _ in recs], 0, ts)  # client.py, null keys, delta 0
    return lane_batch(recs, ts)


def frame(api, ver, corr, client, body):
    header = cl.i16(api) + cl.i16(ver) + cl.i32(corr) + cl.nstr(client)
    msg = header + body
    return cl.i32(len(msg)) + msg


def f_api_versions(corr, client):
    return frame(18, 0, corr, client, b"")


def f_metadata(corr, client, tp):
    return frame(3, 1, corr, client, cl.i32(1) + cl.nstr(tp))


def f_produce(corr, client, acks, timeout, tp, part, batch):
    body = cl.nstr(None) + cl.i16(acks) + cl.i32(timeout)
    body += cl.i32(1) + cl.nstr(tp) + cl.i32(1) + cl.i32(part) + cl.nbytes(batch)
    return frame(0, 3, corr, client, body)


def f_fetch(corr, client, tp, part, offset, max_bytes, max_wait):
    body = cl.i32(-1) + cl.i32(max_wait) + cl.i32(1) + cl.i32(max_bytes) + struct.pack(">b", 0)
    body += cl.i32(1) + cl.nstr(tp) + cl.i32(1) + cl.i32(part) + cl.i64(offset) + cl.i32(max_bytes)
    return frame(1, 4, corr, client, body)


# ---------------------------------------------------------------- C1 argument sets
def frame_cases():
    cases = []
    # ApiVersions v0: 3 sets
    for i, (corr, kind) in enumerate([(1, 1), (7, 2), (2147483647, 0)]):
        cases.append(("av", dict(id=len(cases), corr=corr, kind=kind)))
    # Metadata v1: topics of 0, 1, 6 and 249 bytes
    for i, tl in enumerate([0, 1, 6, 249]):
        cases.append(("md", dict(id=len(cases), corr=10 + i, kind=i % 3, tl=tl, salt=i)))
    # Produce v3: acks -1, 0, 1 x batches of 1, 2, 100 records, keyed and not, empty and 1000-byte values
    n = 0
    for acks in (-1, 0, 1):
        for nrec in (1, 2, 100):
            for keyed in (0, 1):
                vlen = 0 if (n % 2 == 0) else 1000
                tl = (0, 1, 6, 249)[n % 4]
                pad = 3 if n % 5 == 0 else 0  # a batch that starts 3 bytes into a larger buffer
                cases.append(("pr", dict(id=len(cases), corr=100 + n, kind=(n % 3), acks=acks, timeout=5000 + n,
                                         tl=tl, salt=n, part=0 if n % 6 else 3, nrec=nrec, keyed=keyed, vlen=vlen,
                                         seed=n, ts=1700000000000 + n, pad=pad)))
                n += 1
    # Fetch v4: offsets 0, 1, 2^31, 2^40 x max_bytes 1 and 1048576, topics of 0, 1, 6, 249 bytes, max_wait 0 or 500
    n = 0
    for off in (0, 1, 2 ** 31, 2 ** 40):
        for mb in (1, 1048576):
            for tl in (6, (0, 1, 249)[n % 3]):
                cases.append(("ft", dict(id=len(cases), corr=1000 + n, kind=n % 3, tl=tl, salt=n, part=0,
                                         off=off, mb=mb, mw=0 if n % 2 == 0 else 500)))
                n += 1
    return cases


def expected_frame(kind, c):
    client = CLIENT_IDS[c["kind"]]
    if kind == "av":
        return f_api_versions(c["corr"], client)
    if kind == "md":
        return f_metadata(c["corr"], client, topic(c["tl"], c["salt"]))
    if kind == "pr":
        batch = batch_for(c["nrec"], c["keyed"], c["vlen"], c["seed"], c["ts"])
        return f_produce(c["corr"], client, c["acks"], c["timeout"], topic(c["tl"], c["salt"]), c["part"], batch)
    return f_fetch(c["corr"], client, topic(c["tl"], c["salt"]), c["part"], c["off"], c["mb"], c["mw"])


FRAMES_PRELUDE = '''// Generated by prototype/tests/kafka_345/oracle.py (lane 345): the argument sets of C1 as literals.
import std.data;
import std.io;
import std.kafka;

fn val(seed: Int, r: Int, ln: Int): Bytes {
    var b = bytes_new(ln);
    var k = 0;
    while k < ln {
        bytes_put_be(b, k, 1, seed * 31 + r * 7 + k * 3);
        k = k + 1;
    }
    b
}

fn key(seed: Int, r: Int): Bytes {
    let n = r % 5 + 1;
    var b = bytes_new(n);
    var j = 0;
    while j < n {
        bytes_put_be(b, j, 1, seed + r + j * 5);
        j = j + 1;
    }
    b
}

fn topic(ln: Int, salt: Int): Bytes {
    var b = bytes_new(ln);
    var j = 0;
    while j < ln {
        bytes_put_be(b, j, 1, 97 + (j + salt) % 26);
        j = j + 1;
    }
    b
}

fn client(kind: Int): Bytes {
    if kind == 1 {
        bytes_from_str("kafka-subset-test")
    } else if kind == 2 {
        bytes_from_str("w7")
    } else {
        bytes_new(0)
    }
}

fn mkb(nrec: Int, keyed: Int, vlen: Int, seed: Int, ts: Int): Bytes {
    var b = kf_batch_new(ts);
    var r = 0;
    while r < nrec {
        let v = val(seed, r, vlen);
        if keyed == 1 && r % 3 != 1 {
            discard kf_batch_add(b, key(seed, r), true, v, r * 3);
        } else if keyed == 1 {
            discard kf_batch_add(b, bytes_new(0), false, v, r * 3);
        } else {
            discard kf_batch_add(b, bytes_new(0), false, v, 0);
        }
        r = r + 1;
    }
    discard kf_batch_finish(b);
    b
}

fn show(id: Int, o: borrow Bytes) {
    var w = io_w_new(64);
    tx_hex_put(w, o, 0, bytes_len(o));
    match str_from_bytes(w) {
        Ok(s) => print(id, s),
        Err(_) => print(id, "bad text"),
    }
}

fn c_av(id: Int, corr: Int, kind: Int) {
    var o = bytes_with_cap(64);
    discard kf_req_api_versions(o, corr, client(kind));
    show(id, o);
}

fn c_md(id: Int, corr: Int, kind: Int, tl: Int, salt: Int) {
    var o = bytes_with_cap(64);
    discard kf_req_metadata(o, corr, client(kind), topic(tl, salt));
    show(id, o);
}

fn c_pr(id: Int, corr: Int, kind: Int, acks: Int, timeout: Int, tl: Int, salt: Int, part: Int, nrec: Int, keyed: Int, vlen: Int, seed: Int, ts: Int, pad: Int) {
    var o = bytes_with_cap(64);
    let b = mkb(nrec, keyed, vlen, seed, ts);
    var padded = bytes_new(pad + bytes_len(b));
    bytes_copy(padded, pad, b, 0, bytes_len(b));
    discard kf_req_produce(o, corr, client(kind), acks, timeout, topic(tl, salt), part, padded, pad, bytes_len(b));
    show(id, o);
}

fn c_ft(id: Int, corr: Int, kind: Int, tl: Int, salt: Int, part: Int, off: Int, mb: Int, mw: Int) {
    var o = bytes_with_cap(64);
    discard kf_req_fetch(o, corr, client(kind), topic(tl, salt), part, off, mb, mw);
    show(id, o);
}

// The bad arguments of D1: -1 and nothing appended. Prints id, the return value and the length of o.
fn c_bad(id: Int, which: Int) {
    var o = bytes_with_cap(64);
    bytes_push_be(o, 1, 9);
    let b = mkb(2, 0, 3, 1, 5);
    var r = 0;
    if which == 0 {
        r = kf_req_metadata(o, 1, client(1), topic(250, 0));
    } else if which == 1 {
        r = kf_req_produce(o, 1, client(1), -1, 5000, topic(250, 0), 0, b, 0, bytes_len(b));
    } else if which == 2 {
        r = kf_req_fetch(o, 1, client(1), topic(250, 0), 0, 0, 100, 0);
    } else if which == 3 {
        r = kf_req_fetch(o, 1, client(1), topic(6, 0), 0, -1, 100, 0);
    } else if which == 4 {
        r = kf_req_fetch(o, 1, client(1), topic(6, 0), 0, 0, 0, 0);
    } else {
        r = kf_req_produce(o, 1, client(1), -1, 5000, topic(6, 0), 0, b, 0, bytes_len(b) + 1);
    }
    print(id, "bad", r, bytes_len(o));
}

// The limits of kf_batch_add: the record past 65,535 and the byte past 4,194,304 are refused without changing the batch.
fn c_limits(id: Int) {
    var a = kf_batch_new(0);
    var i = 0;
    var ok = 0;
    while i < 65535 {
        if kf_batch_add(a, bytes_new(0), false, bytes_new(0), 0) {
            ok = ok + 1;
        }
        i = i + 1;
    }
    let len_before = bytes_len(a);
    let over = kf_batch_add(a, bytes_new(0), false, bytes_new(0), 0);
    print(id, "records", ok, "refused", !over, "same length", bytes_len(a) == len_before, "finish", kf_batch_finish(a));
    var c = kf_batch_new(0);
    var added = 0;
    var j = 0;
    while j < 6 {
        if kf_batch_add(c, bytes_new(0), false, bytes_new(1000000), 0) {
            added = added + 1;
        }
        j = j + 1;
    }
    print(id + 1, "big records added", added, "length", bytes_len(c), "finish", kf_batch_finish(c));
}

pub fn main() {
'''


def py_lit(v):
    return str(v)


def gen_frames(d):
    os.makedirs(d, exist_ok=True)
    cases = frame_cases()
    lines = []
    exp = []
    for kind, c in cases:
        fr = expected_frame(kind, c)
        exp.append("%d %s" % (c["id"], fr.hex()))
        if kind == "av":
            lines.append("    c_av(%d, %d, %d);" % (c["id"], c["corr"], c["kind"]))
        elif kind == "md":
            lines.append("    c_md(%d, %d, %d, %d, %d);" % (c["id"], c["corr"], c["kind"], c["tl"], c["salt"]))
        elif kind == "pr":
            lines.append("    c_pr(%d, %d, %d, %d, %d, %d, %d, %d, %d, %d, %d, %d, %d, %d);" % (
                c["id"], c["corr"], c["kind"], c["acks"], c["timeout"], c["tl"], c["salt"], c["part"], c["nrec"],
                c["keyed"], c["vlen"], c["seed"], c["ts"], c["pad"]))
        else:
            lines.append("    c_ft(%d, %d, %d, %d, %d, %d, %d, %d, %d);" % (
                c["id"], c["corr"], c["kind"], c["tl"], c["salt"], c["part"], c["off"], c["mb"], c["mw"]))
    base = len(cases)
    for k in range(6):
        lines.append("    c_bad(%d, %d);" % (base + k, k))
        exp.append("%d bad -1 1" % (base + k))
    lines.append("    c_limits(%d);" % (base + 6))
    n_zero = len(records(65535, 0, 0, 0))
    full = lane_batch([(None, b"", 0)] * 65535, 0)
    exp.append("%d records 65535 refused true same length true finish 65535" % (base + 6))
    # 4 records of 1,000,000 bytes fit under 4,194,304; the next two are refused
    big = lane_batch([(None, b"\0" * 1000000, 0)] * 4, 0)
    assert len(big) < 4194304 and len(big) + 1000009 > 4194304 and n_zero == 65535 and len(full) < 4194304
    exp.append("%d big records added 4 length %d finish 4" % (base + 7, len(big)))
    with open(os.path.join(d, "frames.cm"), "w") as f:
        f.write(FRAMES_PRELUDE + "\n".join(lines) + "\n}\n")
    with open(os.path.join(d, "frames.expected"), "w") as f:
        f.write("\n".join(exp) + "\n")
    return len(cases), len(lines)


def probe(port):
    """Asks a running broker, with client.py's Conn, for the errors the Caiman client must see (the expected codes of C3)."""
    c = cl.Conn(port)
    past = c.fetch(20000)[0]
    other = c.fetch(0, topic="nope")[0]
    part = c.fetch(0, part=7)[0]
    c.close()
    print("probe past %d other %d partition %d" % (past, other, part))


def record(label, port, out_dir):
    """Records REAL answers of the broker on 127.0.0.1:port (C2: "the 30 valid responses made by the oracle from real broker answers
    recorded by the test"). The requests are client.py's; the answers are kept as the raw bytes of the response body (the 4-byte size
    field is dropped, the correlation id is the first field). Each line of DIR/recorded_LABEL.rec is
    `name kind corr err aux hex`: kind A, M, P or F; err is what client.py's own reader sees for the first partition (the topic error
    for Metadata); aux is the base offset of a Produce, the high watermark of a Fetch, and 0 otherwise."""
    class Rec(cl.Conn):
        last = b""

        def call(self, api, ver, body):
            self.corr += 1
            header = cl.i16(api) + cl.i16(ver) + cl.i32(self.corr) + cl.nstr("kafka-subset-test")
            msg = header + body
            self.s.sendall(cl.i32(len(msg)) + msg)
            size, = struct.unpack(">i", self._recvn(4))
            self.last = self._recvn(size)
            corr, = struct.unpack(">i", self.last[:4])
            if corr != self.corr:
                raise ValueError("correlation id mismatch")
            return self.last[4:]

    c = Rec(port)
    out = []

    def keep(name, kind, err, aux=0):
        out.append((name, kind, struct.unpack(">i", c.last[:4])[0], err, aux, c.last))

    try:
        err, _ = c.api_versions()
        keep("av", "A", err)
        _, _, topics = c.metadata("events")
        keep("md_events", "M", topics[0][0])
        _, _, topics = c.metadata("nope")
        keep("md_nope", "M", topics[0][0])
        err, hw, _ = c.fetch(0)
        keep("ft_empty", "F", err, hw)
        # Produce 5 keyless records, 12 keyed records with timestamp deltas (the lane encoder), 60 keyless records
        n_total = 0
        for name, batch, n in (
            ("pr_5", cl.make_batch([b"v5-%d" % i * (1 + i % 3) for i in range(5)]), 5),
            ("pr_12_keyed", lane_batch([(b"key%d" % i if i % 3 != 1 else None, b"keyed-%d" % i * (1 + i % 4), i * 7) for i in range(12)], 1700000000000), 12),
            ("pr_60", cl.make_batch([b"v60-%d" % i * (1 + i % 5) for i in range(60)]), 60),
        ):
            err, base = c.produce(batch)
            assert err == 0 and base == n_total, (name, err, base, n_total)
            keep(name, "P", err, base)
            n_total += n
        err, base = c.produce(cl.make_batch([b"x"]), topic="nope")
        keep("pr_nope", "P", err, base)
        err, base = c.produce(cl.make_batch([b"x"]), part=7)
        keep("pr_part7", "P", err, base)
        for name, off, kw in (("ft_all", 0, {}), ("ft_from5", 5, {}), ("ft_from17", 17, {}), ("ft_max100", 0, {"max_bytes": 100}),
                              ("ft_max1", 0, {"max_bytes": 1}), ("ft_max600", 5, {"max_bytes": 600}), ("ft_at_hw", n_total, {}),
                              ("ft_past", n_total + 5000, {}), ("ft_nope", 0, {"topic": "nope"}), ("ft_part7", 0, {"part": 7})):
            err, hw, _ = c.fetch(off, **kw)
            keep(name, "F", err, hw)
    finally:
        c.close()
    path = os.path.join(out_dir, "recorded_%s.rec" % label)
    with open(path, "w") as f:
        for name, kind, corr, err, aux, body in out:
            f.write("%s %s %d %d %d %s\n" % (name, kind, corr, err, aux, body.hex()))
    print("record %s: %d answers, %d bytes" % (label, len(out), sum(len(x[5]) for x in out)))


if __name__ == "__main__":
    cmd = sys.argv[1]
    out = sys.argv[-1]
    if cmd == "record":
        record(sys.argv[2], int(sys.argv[3]), out)
    elif cmd == "probe":
        probe(int(out))
    elif cmd == "frames":
        n, m = gen_frames(out)
        print("frames: %d argument sets, %d driver calls" % (n, m))
    else:
        import oracle_corpus  # written in the next commit
        oracle_corpus.main(cmd, out, sys.modules[__name__])
