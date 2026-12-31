"""Response corpus for lane 345 (imported by oracle.py).

LANE ENCODER section: response builders (client.py only parses responses), written from the layouts in
docs/spec/STD_KAFKA.md. REFERENCE PARSER section: a second, independent implementation of the parse rules of D3 and
D4, used only to write the expected lines; every malformed case also carries the code (and, where the mutation fixes it, the
offset) the case was MADE to give, and the generator asserts that the reference parser agrees with it.
"""
import os
import struct
import sys

LIMIT = 1000


class ParseErr(Exception):
    def __init__(self, code, ofs):
        self.code, self.ofs = code, ofs


# ---------------------------------------------------------------- LANE ENCODER (responses)
class W:
    def __init__(self):
        self.b = bytearray()
        self.m = {}

    def mark(self, name):
        self.m.setdefault(name, len(self.b))
        return self

    def raw(self, x):
        self.b += x
        return self

    def i8(self, v):
        self.b += struct.pack(">b", v)
        return self

    def i16(self, v):
        self.b += struct.pack(">h", v)
        return self

    def i32(self, v):
        self.b += struct.pack(">i", v)
        return self

    def i64(self, v):
        self.b += struct.pack(">q", v)
        return self

    def s(self, text, mark=None):
        if mark:
            self.mark(mark)
        if text is None:
            return self.i16(-1)
        t = text.encode() if isinstance(text, str) else text
        return self.i16(len(t)).raw(t)


def rec(i, key, value, tsd, headers=()):
    """One record; value None is a null value (length -1)."""
    body = bytearray(b"\x00")
    body += zz(tsd) + zz(i)
    body += zz(-1) if key is None else zz(len(key)) + key
    body += zz(-1) if value is None else zz(len(value)) + value
    body += zz(len(headers))
    for hk, hv in headers:
        body += zz(len(hk)) + hk + (zz(-1) if hv is None else zz(len(hv)) + hv)
    return zz(len(body)) + bytes(body)


def zz(n):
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


def batch(recs, base=0, ts=1700000000000, attrs=0, magic=2, last_delta=None, count=None, crc_ok=True, blen_delta=0,
          tail=b""):
    """recs: list of already-encoded records. The fields can be forced wrong to make malformed batches."""
    n = len(recs)
    span = bytearray()
    span += struct.pack(">h", attrs)
    span += struct.pack(">i", n - 1 if last_delta is None else last_delta)
    span += struct.pack(">q", ts) + struct.pack(">q", ts + 5)
    span += struct.pack(">q", -1) + struct.pack(">h", -1) + struct.pack(">i", -1)
    span += struct.pack(">i", n if count is None else count)
    for r in recs:
        span += r
    span += tail
    crc = crc32c(bytes(span))
    if not crc_ok:
        crc ^= 0x00010000
    after = struct.pack(">i", -1) + struct.pack(">b", magic) + struct.pack(">I", crc)
    return struct.pack(">q", base) + struct.pack(">i", len(after) + len(span) + blen_delta) + after + bytes(span)


_T = []
for _i in range(256):
    _c = _i
    for _ in range(8):
        _c = (0x82F63B78 ^ (_c >> 1)) if (_c & 1) else (_c >> 1)
    _T.append(_c)


def crc32c(data):
    c = 0xFFFFFFFF
    for b in data:
        c = _T[(c ^ b) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF


def vals(n, seed, ln=6):
    return [bytes(((seed * 17 + r * 5 + k) & 255) for k in range(ln)) for r in range(n)]


def simple_batch(n, seed, base=0, keyed=False, ts=1700000000000):
    recs = []
    for r, v in enumerate(vals(n, seed)):
        k = bytes([65 + (r % 26), seed & 255]) if keyed and r % 2 == 0 else None
        recs.append(rec(r, k, v, r * 2))
    return batch(recs, base, ts)


def resp_av(corr, err, apis, marks=False):
    w = W().i32(corr).i16(err).mark("count").i32(len(apis))
    for k, lo, hi in apis:
        w.i16(k).i16(lo).i16(hi)
    return w


BROKER_APIS = [(0, 3, 3), (1, 4, 4), (3, 1, 1), (18, 0, 0)]


def resp_md(corr, brokers, controller, topics):
    """brokers: [(node, host, port, rack)]; topics: [(err, name, internal, [(perr, idx, leader, reps, isr)])]."""
    w = W().i32(corr).mark("brokers").i32(len(brokers))
    for node, host, port, rack in brokers:
        w.i32(node).s(host, "host").i32(port).s(rack)
    w.i32(controller).mark("topics").i32(len(topics))
    for err, name, internal, parts in topics:
        w.i16(err).s(name, "tname").mark("internal").i8(internal).mark("parts").i32(len(parts))
        for perr, idx, leader, reps, isr in parts:
            w.i16(perr).i32(idx).i32(leader).mark("reps").i32(len(reps))
            for x in reps:
                w.i32(x)
            w.mark("isr").i32(len(isr))
            for x in isr:
                w.i32(x)
    return w


def resp_pr(corr, topics, throttle):
    """topics: [(name, [(idx, err, base)])]."""
    w = W().i32(corr).mark("topics").i32(len(topics))
    for name, parts in topics:
        w.s(name, "tname").mark("parts").i32(len(parts))
        for idx, err, base in parts:
            w.i32(idx).i16(err).i64(base).i64(-1)
    w.mark("throttle").i32(throttle)
    return w


def resp_ft(corr, throttle, topics):
    """topics: [(name, [(idx, err, hw, lso, aborted or None, recs or None)])]."""
    w = W().i32(corr).i32(throttle).mark("topics").i32(len(topics))
    for name, parts in topics:
        w.s(name, "tname").mark("parts").i32(len(parts))
        for idx, err, hw, lso, aborted, recs in parts:
            w.i32(idx).i16(err).i64(hw).i64(lso).mark("aborted")
            if aborted is None:
                w.i32(-1)
            else:
                w.i32(len(aborted))
                for pid, first in aborted:
                    w.i64(pid).i64(first)
            w.mark("recs_len")
            if recs is None:
                w.i32(-1)
            else:
                w.i32(len(recs)).mark("recs").raw(recs)
    return w


# ---------------------------------------------------------------- REFERENCE PARSER (spec of D3)
class R:
    def __init__(self, b, off, n):
        self.b, self.p, self.end, self.off = b, off, off + n, off

    def need(self, w):
        if w > self.end - self.p:
            raise ParseErr(1, self.p)

    def i(self, w):
        self.need(w)
        v = int.from_bytes(self.b[self.p:self.p + w], "big", signed=True)
        self.p += w
        return v

    def count(self):
        at = self.p
        n = self.i(4)
        if n < 0:
            raise ParseErr(3, at)
        if n > LIMIT:
            raise ParseErr(4, at)
        return n

    def string(self, nullable=False):
        at = self.p
        n = self.i(2)
        if n == -1:
            if nullable:
                return self.p, -1
            raise ParseErr(5, at)
        if n < 0 or n > self.end - self.p:
            raise ParseErr(2, at)
        pos = self.p
        self.p += n
        return pos, n

    def skip_i32s(self):
        n = self.count()
        if n * 4 > self.end - self.p:
            raise ParseErr(1, self.end)
        self.p += n * 4


def parse(kind, b, off, n):
    """Returns ('ok', fields dict) or ('err', code, ofs). Mirrors D3."""
    if off < 0 or n < 0 or off + n > len(b):
        return ("err", 2, max(off, 0))
    r = R(b, off, n)
    f = {}
    try:
        f["corr"] = r.i(4)
        if kind == "A":
            f["err"] = r.i(2)
            cnt = r.count()
            f["count"] = cnt
            ents = {}
            for _ in range(cnt):
                k, lo, hi = r.i(2), r.i(2), r.i(2)
                ents.setdefault(k, (lo, hi))
            f["ents"] = ents
        elif kind == "M":
            f.update(brokers=0, controller=-1, topics=0, terr=-1, nparts=0, p0err=-1, leader=-1, hostat=-1, hostlen=-1,
                     port=-1)
            nb = r.count()
            f["brokers"] = nb
            for k in range(nb):
                r.i(4)
                at, ln = r.string()
                port = r.i(4)
                r.string(True)
                if k == 0:
                    f["hostat"], f["hostlen"], f["port"] = at, ln, port
            f["controller"] = r.i(4)
            nt = r.count()
            f["topics"] = nt
            for t in range(nt):
                err = r.i(2)
                r.string()
                at = r.p
                internal = r.i(1)
                if internal not in (0, 1):
                    raise ParseErr(5, at)
                np_ = r.count()
                if t == 0:
                    f["terr"], f["nparts"] = err, np_
                for q in range(np_):
                    perr, _idx, leader = r.i(2), r.i(4), r.i(4)
                    r.skip_i32s()
                    r.skip_i32s()
                    if t == 0 and q == 0:
                        f["p0err"], f["leader"] = perr, leader
        elif kind == "P":
            f.update(topics=0, err=-1, base=-1, throttle=0)
            nt = r.count()
            f["topics"] = nt
            for t in range(nt):
                r.string()
                np_ = r.count()
                for q in range(np_):
                    _idx, err, base = r.i(4), r.i(2), r.i(8)
                    r.i(8)
                    if t == 0 and q == 0:
                        f["err"], f["base"] = err, base
            f["throttle"] = r.i(4)
        else:
            f.update(topics=0, err=-1, hw=-1, lso=-1, at=0, len=0)
            f["throttle"] = r.i(4)
            nt = r.count()
            f["topics"] = nt
            for t in range(nt):
                r.string()
                np_ = r.count()
                for q in range(np_):
                    _idx, err, hw, lso = r.i(4), r.i(2), r.i(8), r.i(8)
                    at = r.p
                    na = r.i(4)
                    if na < -1:
                        raise ParseErr(3, at)
                    if na > LIMIT:
                        raise ParseErr(4, at)
                    for _ in range(max(na, 0)):
                        r.i(8)
                        r.i(8)
                    at = r.p
                    sz = r.i(4)
                    if sz < -1 or sz > r.end - r.p:
                        raise ParseErr(2, at)
                    dat, dl = r.p, max(sz, 0)
                    r.p += dl
                    if t == 0 and q == 0:
                        f["err"], f["hw"], f["lso"], f["at"], f["len"] = err, hw, lso, dat, dl
    except ParseErr as e:
        return ("err", e.code, e.ofs)
    return ("ok", f)


def line_for(kind, cid, b, off, n):
    res = parse(kind, b, off, n)
    if res[0] == "err":
        return "%s %d -1 %d %d" % (kind, cid, res[1], res[2])
    f = res[1]
    if kind == "A":
        e = f["ents"]
        mx = lambda k: e[k][1] if k in e else -1
        return "A %d 0 %d %d %d %d %d %d %d" % (cid, f["corr"], f["err"], f["count"], mx(0), mx(1), mx(3), mx(18))
    if kind == "M":
        return "M %d 0 %d %d %d %d %d %d %d %d %d %d %d" % (
            cid, f["corr"], f["brokers"], f["controller"], f["topics"], f["terr"], f["nparts"], f["p0err"], f["leader"],
            f["hostat"], f["hostlen"], f["port"])
    if kind == "P":
        return "P %d 0 %d %d %d %d %d" % (cid, f["corr"], f["topics"], f["err"], f["base"], f["throttle"])
    return "F %d 0 %d %d %d %d %d %d %d %d" % (cid, f["corr"], f["topics"], f["err"], f["hw"], f["lso"], f["at"], f["len"], f["throttle"])


# ---------------------------------------------------------------- REFERENCE WALKER (spec of D4)
def varint(d, p, end):
    """Zigzag varint within [p, end): (value, length) or None when truncated, longer than 9 bytes or too big."""
    u = 0
    for k in range(9):
        if p + k >= end:
            return None
        c = d[p + k]
        u |= (c & 127) << (7 * k)
        if c < 128:
            return ((u >> 1) ^ -(u & 1), k + 1)
    return None


def walk(d, verify):
    """Returns (records, partial, err) with err = None or (code, offset). Record: (offset, ts, key|None, value|None)."""
    out = []
    pos = 0
    while True:
        if pos >= len(d):
            return out, False, None
        if len(d) - pos < 12:
            return out, True, None
        base = struct.unpack(">q", d[pos:pos + 8])[0]
        blen = struct.unpack(">i", d[pos + 8:pos + 12])[0]
        if blen < 49:
            return out, False, (4, pos)
        if 12 + blen > len(d) - pos:
            return out, True, None
        end = pos + 12 + blen
        if d[pos + 16] != 2:
            return out, False, (1, pos)
        if verify and crc32c(d[pos + 21:end]) != struct.unpack(">I", d[pos + 17:pos + 21])[0]:
            return out, False, (2, pos)
        if struct.unpack(">h", d[pos + 21:pos + 23])[0] & 7:
            return out, False, (3, pos)
        last = struct.unpack(">i", d[pos + 23:pos + 27])[0]
        ts0 = struct.unpack(">q", d[pos + 27:pos + 35])[0]
        cnt = struct.unpack(">i", d[pos + 57:pos + 61])[0]
        ts0chk = struct.unpack('>q', d[pos + 27:pos + 35])[0]
        if cnt < 0 or last + 1 != cnt or cnt * 7 > blen - 49 or base < 0 or base > 2 ** 62 or abs(ts0chk) > 2 ** 61:
            return out, False, (4, pos)
        rp = pos + 61
        for _ in range(cnt):
            v = varint(d, rp, end)
            if v is None or v[0] < 0:
                return out, False, (4, rp)
            ln, vl = v
            if rp + vl + ln > end:
                return out, False, (5, rp)
            rend, p = rp + vl + ln, rp + vl
            if p >= rend:
                return out, False, (4, rp)
            p += 1  # attributes
            fields = []
            for _k in range(2):
                x = varint(d, p, rend)
                if x is None:
                    return out, False, (4, rp)
                fields.append(x[0])
                p += x[1]
            tsd, od = fields
            if abs(tsd) > 2 ** 61 or od < 0 or od > 2147483647:
                return out, False, (4, rp)
            kv = []
            for _k in range(2):
                x = varint(d, p, rend)
                if x is None or x[0] < -1:
                    return out, False, (4, rp)
                p += x[1]
                if x[0] >= 0:
                    if x[0] > rend - p:
                        return out, False, (4, rp)
                    kv.append(d[p:p + x[0]])
                    p += x[0]
                else:
                    kv.append(None)
            x = varint(d, p, rend)
            if x is None or x[0] < 0:
                return out, False, (4, rp)
            p += x[1]
            if x[0] * 2 > rend - p:
                return out, False, (4, rp)
            for _h in range(x[0]):
                hk = varint(d, p, rend)
                if hk is None or hk[0] < 0 or hk[0] > rend - p - hk[1]:
                    return out, False, (4, rp)
                p += hk[1] + hk[0]
                hv = varint(d, p, rend)
                if hv is None or hv[0] < -1:
                    return out, False, (4, rp)
                p += hv[1]
                if hv[0] > 0:
                    if hv[0] > rend - p:
                        return out, False, (4, rp)
                    p += hv[0]
            if p != rend:
                return out, False, (4, rp)
            out.append((base + od, ts0 + tsd, kv[0], kv[1]))
            rp = rend
        if rp != end:
            return out, False, (4, pos)
        pos = end


def walk_lines(cid, d, verify):
    recs, partial, err = walk(d, verify)
    lines = []
    for i, (o, ts, k, v) in enumerate(recs):
        lines.append("r %d %d %d %d %s %s" % (cid, i, o, ts, "-" if k is None else "x" + k.hex(),
                                              "-" if v is None else "x" + v.hex()))
    lines.append("W %d %d %d %d %d" % (cid, len(recs), 1 if partial else 0, err[0] if err else 0, err[1] if err else 0))
    return lines


# ---------------------------------------------------------------- the corpora
def ft_one(corr, recs, err=0, hw=None, aborted=None, throttle=0, name="events"):
    hw = len(recs or b"") if hw is None else hw
    return resp_ft(corr, throttle, [(name, [(0, err, hw, hw, aborted, recs)])])


def valid_cases():
    c = []  # (kind, W)
    c.append(("A", resp_av(1, 0, BROKER_APIS)))
    c.append(("A", resp_av(2, 35, [])))
    c.append(("A", resp_av(2147483647, 0, [(k, 0, k + 2) for k in range(0, 40)])))
    brokers = [(0, "127.0.0.1", 9092, None)]
    part = (0, 0, 0, [0], [0])
    c.append(("M", resp_md(3, brokers, 0, [(0, "events", 0, [part])])))
    c.append(("M", resp_md(4, brokers, 0, [(3, "nope", 0, [])])))
    c.append(("M", resp_md(5, [(0, "127.0.0.1", 9092, "r1"), (1, "10.0.0.2", 65535, None)], 1,
                           [(0, "events", 0, [(0, 0, 1, [0, 1, 2], [0, 1])]), (0, "other", 1, [part, (5, 1, -1, [], [])])])))
    c.append(("M", resp_md(6, [], -1, [])))
    c.append(("M", resp_md(7, brokers, 0, [(0, "", 0, [part])])))
    c.append(("P", resp_pr(8, [("events", [(0, 0, 0)])], 0)))
    c.append(("P", resp_pr(9, [("events", [(0, 3, -1)])], 0)))
    c.append(("P", resp_pr(10, [("events", [(0, 0, 4294967296)])], 1500)))
    c.append(("P", resp_pr(11, [("events", [(0, 0, 100), (1, 0, 7)]), ("x", [(0, 87, -1)])], 0)))
    c.append(("P", resp_pr(12, [], 0)))
    b1 = simple_batch(1, 1)
    b3k = simple_batch(3, 2, keyed=True)
    c.append(("F", ft_one(13, b"")))
    c.append(("F", ft_one(14, b1)))
    c.append(("F", ft_one(15, b3k)))
    c.append(("F", ft_one(16, simple_batch(100, 3), hw=100)))
    c.append(("F", ft_one(17, simple_batch(2, 4, 0) + simple_batch(2, 5, 2) + simple_batch(1, 6, 4), hw=5)))
    c.append(("F", ft_one(18, None, err=1, hw=10)))
    c.append(("F", ft_one(19, b1, aborted=[(7, 3), (8, 4)])))
    c.append(("F", ft_one(20, simple_batch(2, 7) + simple_batch(2, 8, 2)[:40], hw=4)))  # ends inside a batch
    c.append(("F", ft_one(21, batch([rec(0, b"k", b"v", 0)], attrs=1), hw=1)))  # compressed: walk error 3
    c.append(("F", ft_one(22, batch([rec(0, b"k", None, 1, [(b"h1", b"v1"), (b"h2", None)]),
                                     rec(1, None, b"", 2)], base=40), hw=42)))  # headers, null value
    c.append(("F", ft_one(23, batch([], base=9), hw=9)))  # an empty batch
    c.append(("F", resp_ft(24, 0, [("events", [(0, 0, 3, 3, None, simple_batch(3, 9)), (1, 0, 0, 0, None, b"")])])))
    c.append(("F", resp_ft(25, 20, [("a", [(0, 0, 1, 1, None, b1)]), ("b", [(0, 3, -1, -1, None, None)])])))
    c.append(("F", ft_one(26, simple_batch(1, 10)[:11], hw=1)))  # a record set shorter than a batch prefix
    c.append(("F", ft_one(27, simple_batch(4, 11, 7, keyed=True), hw=11)))
    c.append(("F", ft_one(28, simple_batch(1, 12, ts=0), hw=1, throttle=7)))
    c.append(("F", ft_one(29, simple_batch(2, 13, 2 ** 40), hw=2 ** 40 + 2)))
    c.append(("F", ft_one(30, simple_batch(3, 14, 5) + b"\x00\x00\x00", hw=8)))  # three stray bytes after a batch
    # the array limit of 1,000 entries is accepted exactly (the 1,001 rows are in malformed_cases): aborted transactions of a Fetch
    # (producer id, first offset), and the entries of an ApiVersions answer
    c.append(("F", ft_one(31, simple_batch(1, 15), aborted=[(7000 + i, 2 * i) for i in range(LIMIT)])))
    c.append(("A", resp_av(32, 0, [(i, 0, i % 7) for i in range(LIMIT)])))
    return c


def malformed_cases():
    """(name, kind, body, code, ofs or None). The body is changed from a valid one at a known place."""
    m = []

    def put(w, at, fmt, v):
        b = bytearray(w.b)
        struct.pack_into(fmt, b, at, v)
        return bytes(b)

    av = resp_av(1, 0, BROKER_APIS)
    md = resp_md(3, [(0, "127.0.0.1", 9092, None)], 0, [(0, "events", 0, [(0, 0, 0, [0], [0])])])
    pr = resp_pr(8, [("events", [(0, 0, 0)])], 0)
    ft = ft_one(14, simple_batch(1, 1))
    for nm, k, w in (("av", "A", av), ("md", "M", md), ("pr", "P", pr), ("ft", "F", ft)):
        m.append(("short corr " + nm, k, bytes(w.b[:2]), 1, 0))
        m.append(("empty " + nm, k, b"", 1, 0))
    m.append(("av cut in count", "A", bytes(av.b[:8]), 1, 6))
    m.append(("md cut in port", "M", bytes(md.b[:md.m["host"] + 2 + 9 + 2]), 1, md.m["host"] + 11))
    m.append(("pr cut before throttle", "P", bytes(pr.b[:-4]), 1, len(pr.b) - 4))
    m.append(("ft cut in hw", "F", bytes(ft.b[:ft.m["parts"] + 4 + 4 + 2 + 3]), 1, ft.m["parts"] + 4 + 4 + 2))
    m.append(("md cut in reps", "M", bytes(md.b[:md.m["reps"] + 4 + 2]), 1, md.m["reps"] + 4 + 2))
    m.append(("md topic name -2", "M", put(md, md.m["tname"], ">h", -2), 2, md.m["tname"]))
    m.append(("pr topic name past window", "P", put(pr, pr.m["tname"], ">h", 0x7FFF), 2, pr.m["tname"]))
    m.append(("ft records size -2", "F", put(ft, ft.m["recs_len"], ">i", -2), 2, ft.m["recs_len"]))
    m.append(("ft records size past window", "F", put(ft, ft.m["recs_len"], ">i", 100000), 2, ft.m["recs_len"]))
    m.append(("av count -1", "A", put(av, av.m["count"], ">i", -1), 3, av.m["count"]))
    m.append(("md brokers -1", "M", put(md, md.m["brokers"], ">i", -1), 3, md.m["brokers"]))
    m.append(("md topics -5", "M", put(md, md.m["topics"], ">i", -5), 3, md.m["topics"]))
    m.append(("pr topics -1", "P", put(pr, pr.m["topics"], ">i", -1), 3, pr.m["topics"]))
    m.append(("pr partitions -3", "P", put(pr, pr.m["parts"], ">i", -3), 3, pr.m["parts"]))
    m.append(("ft partitions -1", "F", put(ft, ft.m["parts"], ">i", -1), 3, ft.m["parts"]))
    m.append(("ft aborted -2", "F", put(ft, ft.m["aborted"], ">i", -2), 3, ft.m["aborted"]))
    m.append(("av count 1001", "A", put(av, av.m["count"], ">i", 1001), 4, av.m["count"]))
    m.append(("md topics 2^31-1", "M", put(md, md.m["topics"], ">i", 2147483647), 4, md.m["topics"]))
    m.append(("pr partitions 5000", "P", put(pr, pr.m["parts"], ">i", 5000), 4, pr.m["parts"]))
    m.append(("ft topics 1001", "F", put(ft, ft.m["topics"], ">i", 1001), 4, ft.m["topics"]))
    # the limit of the aborted-transactions array is exact: 1,000 entries are accepted (valid_cases), 1,001 real entries are refused at the count
    ft1001 = ft_one(41, simple_batch(1, 15), aborted=[(7000 + i, 2 * i) for i in range(LIMIT + 1)])
    m.append(("ft aborted 1001 entries", "F", bytes(ft1001.b), 4, ft1001.m["aborted"]))
    av1001 = resp_av(42, 0, [(i, 0, i % 7) for i in range(LIMIT + 1)])
    m.append(("av 1001 entries", "A", bytes(av1001.b), 4, av1001.m["count"]))
    m.append(("md topic name null", "M", put(md, md.m["tname"], ">h", -1), 5, md.m["tname"]))
    m.append(("md host null", "M", put(md, md.m["host"], ">h", -1), 5, md.m["host"]))
    m.append(("md internal 2", "M", bytes(md.b[:md.m["internal"]]) + b"\x02" + bytes(md.b[md.m["internal"] + 1:]), 5, md.m["internal"]))
    m.append(("pr topic name null", "P", put(pr, pr.m["tname"], ">h", -1), 5, pr.m["tname"]))
    m.append(("ft topic name null", "F", put(ft, ft.m["tname"], ">h", -1), 5, ft.m["tname"]))
    return m


def walk_cases():
    """Fetch responses that parse but whose records fail: (name, record-set bytes, verify, intended (code, offset-in-set))."""
    w = []
    a, b, c = simple_batch(2, 1, 0), simple_batch(2, 2, 2), simple_batch(2, 3, 4)
    la, lb = len(a), len(b)

    def flip(x, at):
        y = bytearray(x)
        y[at] ^= 0x40
        return bytes(y)

    w.append(("crc first batch", flip(a, 70) + b + c, True, (2, 0)))
    w.append(("crc middle batch", a + flip(b, 70) + c, True, (2, la)))
    w.append(("crc last batch", a + b + flip(c, 70), True, (2, la + lb)))
    w.append(("crc flipped, verify off", flip(a, 70) + b, False, None))
    w.append(("bad magic 0", a + batch([rec(0, None, b"v", 0)], magic=0), True, (1, la)))
    w.append(("bad magic 3", batch([rec(0, None, b"v", 0)], magic=3) + b, True, (1, 0)))
    w.append(("compressed gzip", a + batch([rec(0, None, b"v", 0)], attrs=1), True, (3, la)))
    w.append(("compressed lz4 bits", batch([rec(0, None, b"v", 0)], attrs=4), True, (3, 0)))
    w.append(("blen 10", a + struct.pack(">qi", 0, 10) + b"\x00" * 10, True, (4, la)))
    w.append(("blen negative", struct.pack(">qi", 0, -7) + b"\x00" * 30, True, (4, 0)))
    w.append(("last delta mismatch", batch([rec(0, None, b"v", 0)], last_delta=5), True, (4, 0)))
    w.append(("count negative", batch([rec(0, None, b"v", 0)], count=-1, last_delta=-2), True, (4, 0)))
    w.append(("count above records", batch([rec(0, None, b"v", 0)], count=3, last_delta=2), True, (4, 0)))
    w.append(("trailing bytes in batch", batch([rec(0, None, b"v", 0)], tail=b"\x01\x02"), True, (4, 0)))
    w.append(("record varint truncated", batch([b"\xff" * 9], count=1), True, (4, 61)))
    w.append(("key length beyond record", batch([zz(8) + bytes([0, 0, 0]) + zz(40) + b"\x00" * 4]), True, (4, 61)))
    w.append(("record longer than batch", batch([zz(900) + b"\x00" * 6]), True, (5, 61)))
    w.append(("second record longer than batch", batch([rec(0, None, b"v", 0), zz(400) + b"\x00" * 6], count=2, last_delta=1), True, (5, 61 + len(rec(0, None, b"v", 0)))))
    w.append(("truncated last batch", a + b[:30], True, None))
    w.append(("11 stray bytes", a + b"\x00" * 11, True, None))
    w.append(("only a prefix of 12", struct.pack(">qi", 0, 61)[:12], True, None))
    return w


def cut_bases():
    """Valid bodies cut at every byte position."""
    return [("A", resp_av(1, 0, BROKER_APIS)),
            ("M", resp_md(5, [(0, "127.0.0.1", 9092, "r1")], 0, [(0, "events", 0, [(0, 0, 1, [0, 1], [0])])])),
            ("P", resp_pr(11, [("events", [(0, 0, 100)])], 0)),
            ("F", ft_one(14, simple_batch(2, 1), aborted=[(7, 3)])),
            ("F", ft_one(15, simple_batch(3, 2, keyed=True) + simple_batch(1, 3, 3)))]


def cross_check_with_client(client, cases):
    """For every valid Fetch response whose record set client.py's parse_batches accepts, the walker gives the same
    (offset, value) pairs. Returns how many were compared."""
    n = 0
    for kind, w in cases:
        if kind != "F":
            continue
        body = bytes(w.b)
        res = parse("F", body, 0, len(body))
        if res[0] != "ok" or res[1]["len"] == 0:
            continue
        data = body[res[1]["at"]:res[1]["at"] + res[1]["len"]]
        try:
            theirs = client.parse_batches(data)
        except (ValueError, IndexError):
            continue
        recs, partial, err = walk(data, True)
        if err is not None or partial:
            assert err is None or err[0] == 3  # the one set client.py reads that the walker refuses is the compressed one
            continue
        assert [(o, v) for o, _t, _k, v in recs] == [(o, v) for o, v in theirs], "walker differs from client.parse_batches"
        n += 1
    return n


def selfcheck():
    """The generator's own check that the reference parser gives what each malformed case was made to give."""
    for name, kind, body, code, ofs in malformed_cases():
        r = parse(kind, body, 0, len(body))
        assert r[0] == "err" and r[1] == code and (ofs is None or r[2] == ofs), (name, r, code, ofs)
    for name, d, verify, want in walk_cases():
        recs, partial, err = walk(d, verify)
        assert err == want, (name, err, want)
    # the valid keyless walks agree with client.py's parse_batches
    return True


# ---------------------------------------------------------------- recorded answers (C2: real broker answers)
def load_recorded(d):
    """The answers `oracle.py record` wrote into d (recorded_<label>.rec, one per broker): a list of
    (label, name, kind, corr, err, aux, body), sorted by label then file order."""
    out = []
    for fn in sorted(os.listdir(d)):
        if not (fn.startswith("recorded_") and fn.endswith(".rec")):
            continue
        label = fn[len("recorded_"):-len(".rec")]
        with open(os.path.join(d, fn)) as f:
            for line in f:
                if line.strip():
                    name, kind, corr, err, aux, hexs = line.split()
                    out.append((label, name, kind, int(corr), int(err), int(aux), bytes.fromhex(hexs)))
    return out


def whole_batches(data):
    """The prefix of a record set that holds whole batches (a Fetch may end inside a batch; client.py's parser raises on that)."""
    q = whole = 0
    while len(data) - q >= 12:
        bl = struct.unpack(">i", data[q + 8:q + 12])[0]
        if len(data) - q < 12 + bl:
            break
        q += 12 + bl
        whole = q
    return data[:whole]


def check_recorded(client, recorded):
    """Each recorded answer, read by this module's reference parser, shows the correlation id, the error and the base offset or high
    watermark that client.py's own reader saw when it made the call; the records of a Fetch equal what client.py's parse_batches reads.
    Returns the number of Fetch answers whose records were compared."""
    compared = 0
    for label, name, kind, corr, err, aux, body in recorded:
        res = parse(kind, body, 0, len(body))
        assert res[0] == "ok", (label, name, res)
        f = res[1]
        assert f["corr"] == corr, (label, name, f["corr"], corr)
        if kind == "A":
            assert f["err"] == err, (label, name)
        elif kind == "M":
            assert f["terr"] == err, (label, name)
        elif kind == "P":
            assert f["err"] == err and f["base"] == aux, (label, name, f["err"], f["base"], err, aux)
        else:
            assert f["err"] == err and f["hw"] == aux, (label, name, f["err"], f["hw"], err, aux)
            if f["len"] > 0 and client is not None:
                data = body[f["at"]:f["at"] + f["len"]]
                recs, partial, werr = walk(data, True)
                assert werr is None, (label, name, werr)
                theirs = client.parse_batches(whole_batches(data))
                assert [(o, v) for o, _t, _k, v in recs] == [(o, v) for o, v in theirs], (label, name)
                compared += 1
    return compared


# ---------------------------------------------------------------- Caiman drivers
PRELUDE = '''// Generated by prototype/tests/kafka_345/oracle.py (lane 345): the response corpus of C2 as hex literals.
import std.data;
import std.io;
import std.kafka;

fn hx(s: Str): Bytes {
    tx_hex_decode(bytes_from_str(s))
}

fn hexs(b: borrow Bytes, w: var Bytes) {
    tx_hex_put(w, b, 0, bytes_len(b));
}

// One parse of the window [off, off + n) of b; prints the summary line the oracle's reference parser gives.
fn run(kind: Int, id: Int, b: borrow Bytes, off: Int, n: Int): Int {
    var r = kf_res_new();
    var rc = 0;
    if kind == 0 {
        rc = kf_api_versions_parse(r, b, off, n);
    } else if kind == 1 {
        rc = kf_metadata_parse(r, b, off, n);
    } else if kind == 2 {
        rc = kf_produce_parse(r, b, off, n);
    } else {
        rc = kf_fetch_parse(r, b, off, n);
    }
    if rc != 0 || kf_err(r) != 0 {
        print(kind_name(kind), id, rc, kf_err(r), kf_err_offset(r));
        return -1;
    }
    if kind == 0 {
        print("A", id, rc, kf_corr(r), kf_av_error(r), kf_av_count(r), kf_api_max(r, b, 0), kf_api_max(r, b, 1), kf_api_max(r, b, 3), kf_api_max(r, b, 18));
    } else if kind == 1 {
        print("M", id, rc, kf_corr(r), kf_md_brokers(r), kf_md_controller(r), kf_md_topics(r), kf_md_topic_error(r), kf_md_partitions(r), kf_md_p0_error(r), kf_md_leader(r), kf_md_host_at(r), kf_md_host_len(r), kf_md_port(r));
    } else if kind == 2 {
        print("P", id, rc, kf_corr(r), kf_pr_topics(r), kf_pr_error(r), kf_pr_base(r), kf_pr_throttle(r));
    } else {
        print("F", id, rc, kf_corr(r), kf_ft_topics(r), kf_ft_error(r), kf_ft_hw(r), kf_ft_lso(r), kf_ft_data_at(r), kf_ft_data_len(r), kf_ft_throttle(r));
        walk(id, b, kf_ft_data_at(r), kf_ft_data_len(r), true);
    }
    0
}

fn kind_name(kind: Int): Str {
    if kind == 0 {
        "A"
    } else if kind == 1 {
        "M"
    } else if kind == 2 {
        "P"
    } else {
        "F"
    }
}

fn opt_hex(has: Bool, b: borrow Bytes): Str {
    if !has {
        return "-";
    }
    var w = io_w_new(16);
    io_w_text(w, "x");
    hexs(b, w);
    match str_from_bytes(w) {
        Ok(s) => s,
        Err(_) => "bad",
    }
}

// Walks the records of b[off, off + n): one r line per record, then the W line.
fn walk(id: Int, b: borrow Bytes, off: Int, n: Int, verify: Bool) {
    if n == 0 {
        print("W", id, 0, 0, 0, 0);
    } else {
        walk_some(id, b, off, n, verify);
    }
}

fn walk_some(id: Int, b: borrow Bytes, off: Int, n: Int, verify: Bool) {
    var s = kf_rec_new(b, off, n, verify);
    var got = 0;
    var key = bytes_with_cap(16);
    var val = bytes_with_cap(16);
    while kf_rec_next(s) == 1 {
        discard kf_rec_key_into(s, key);
        discard kf_rec_value_into(s, val);
        print("r", id, got, kf_rec_offset(s), kf_rec_timestamp(s), opt_hex(kf_rec_has_key(s), key), opt_hex(kf_rec_has_value(s), val));
        got = got + 1;
    }
    var p = 0;
    if kf_rec_partial(s) {
        p = 1;
    }
    print("W", id, got, p, kf_rec_err(s), kf_rec_err_offset(s));
}

// Every cut of b at every byte position, as one parse each.
fn cuts(kind: Int, id: Int, b: borrow Bytes) {
    var l = 0;
    var mix = 0;
    while l <= bytes_len(b) {
        var r = kf_res_new();
        var rc = 0;
        if kind == 0 {
            rc = kf_api_versions_parse(r, b, 0, l);
        } else if kind == 1 {
            rc = kf_metadata_parse(r, b, 0, l);
        } else if kind == 2 {
            rc = kf_produce_parse(r, b, 0, l);
        } else {
            rc = kf_fetch_parse(r, b, 0, l);
        }
        print("X", id, l, rc, kf_err(r), kf_err_offset(r));
        l = l + 1;
    }
}

pub fn main() {
'''

KIND_NUM = {"A": 0, "M": 1, "P": 2, "F": 3}


def gen_corpus(d, client=None):
    selfcheck()
    compared = cross_check_with_client(client, valid_cases()) if client else 0
    print("corpus: %d valid fetch record sets also read by client.py parse_batches, equal" % compared)
    recorded = load_recorded(d)
    rec_compared = check_recorded(client, recorded)
    print("corpus: %d recorded answers (%d Fetch record sets compared with client.py parse_batches, equal)" % (len(recorded), rec_compared))
    os.makedirs(d, exist_ok=True)
    calls, exp = [], []
    cid = 0
    n_valid = n_mal = n_walk = n_cut = 0
    counts = {}

    def bump(key, by=1):
        counts[key] = counts.get(key, 0) + by

    def emit_valid(kind, body):
        """One valid response: the parse line, and for a Fetch the record-walk lines."""
        nonlocal cid
        calls.append('    discard run(%d, %d, hx("%s"), 0, %d);' % (KIND_NUM[kind], cid, body.hex(), len(body)))
        exp.append(line_for(kind, cid, body, 0, len(body)))
        if kind == "F":
            res = parse("F", body, 0, len(body))
            if res[0] == "ok":
                f = res[1]
                if f["len"] > 0:
                    exp.extend(walk_lines(cid, body[f["at"]:f["at"] + f["len"]], True))
                else:
                    exp.append("W %d 0 0 0 0" % cid)
        cid += 1

    for kind, w in valid_cases():
        emit_valid(kind, bytes(w.b))
        n_valid += 1
        bump("valid_built")
        bump("valid_built_" + kind)
    for label, name, kind, corr, err, aux, body in recorded:
        emit_valid(kind, body)
        n_valid += 1
        bump("recorded_" + label)
        bump("recorded_%s_%s" % (label, kind))
        if kind == "F" and parse("F", body, 0, len(body))[1]["len"] > 0:
            bump("recorded_%s_F_with_records" % label)
    bump("valid_total", n_valid)
    for name, kind, body, code, ofs in malformed_cases():
        calls.append('    discard run(%d, %d, hx("%s"), 0, %d);' % (KIND_NUM[kind], cid, body.hex(), len(body)))
        exp.append(line_for(kind, cid, body, 0, len(body)))
        cid += 1
        n_mal += 1
    # a window outside the buffer (error 2 at the offset) and a window with an offset and a length in the middle
    body = bytes(valid_cases()[0][1].b)
    calls.append('    discard run(0, %d, hx("%s"), 0, %d);' % (cid, body.hex(), len(body) + 1))
    exp.append(line_for("A", cid, body, 0, len(body) + 1))
    cid += 1
    pad = b"\xaa\xbb\xcc"
    calls.append('    discard run(0, %d, hx("%s"), 3, %d);' % (cid, (pad + body + pad).hex(), len(body)))
    exp.append(line_for("A", cid, pad + body + pad, 3, len(body)))
    cid += 1
    n_mal += 2
    for name, rs, verify, want in walk_cases():
        resp = bytes(ft_one(40, rs, hw=9).b)
        calls.append('    discard run(3, %d, hx("%s"), 0, %d);' % (cid, resp.hex(), len(resp)))
        exp.append(line_for("F", cid, resp, 0, len(resp)))
        if verify:
            exp.extend(walk_lines(cid, rs, True))
        else:
            # same set walked with the CRC check off, through the driver's walk(verify = false)
            calls[-1] = '    walk(%d, hx("%s"), 0, %d, false);' % (cid, rs.hex(), len(rs))
            exp.pop()
            exp.extend(walk_lines(cid, rs, False))
        cid += 1
        n_walk += 1
    for kind, w in cut_bases():
        body = bytes(w.b)
        calls.append('    cuts(%d, %d, hx("%s"));' % (KIND_NUM[kind], cid, body.hex()))
        for l in range(len(body) + 1):
            res = parse(kind, body[:l], 0, l)
            if res[0] == "err":
                exp.append("X %d %d -1 %d %d" % (cid, l, res[1], res[2]))
            else:
                exp.append("X %d %d 0 0 0" % (cid, l))
        cid += 1
        n_cut += len(body) + 1
        bump("cuts_built", len(body) + 1)
    for label, name, kind, corr, err, aux, body in recorded:
        calls.append('    cuts(%d, %d, hx("%s"));' % (KIND_NUM[kind], cid, body.hex()))
        for l in range(len(body) + 1):
            res = parse(kind, body[:l], 0, l)
            if res[0] == "err":
                exp.append("X %d %d -1 %d %d" % (cid, l, res[1], res[2]))
            else:
                exp.append("X %d %d 0 0 0" % (cid, l))
        cid += 1
        n_cut += len(body) + 1
        bump("cuts_recorded", len(body) + 1)
    bump("cuts_total", n_cut)
    bump("malformed", n_mal)
    bump("walk_sets", n_walk)
    for key in ("recorded_caiman", "recorded_reference", "cuts_recorded"):
        counts.setdefault(key, 0)
    with open(os.path.join(d, "corpus.counts"), "w") as f:
        f.write("".join("%s %d\n" % (k, counts[k]) for k in sorted(counts)))
    with open(os.path.join(d, "corpus.cm"), "w") as f:
        f.write(PRELUDE + "\n".join(calls) + "\n}\n")
    with open(os.path.join(d, "corpus.expected"), "w") as f:
        f.write("\n".join(exp) + "\n")
    return n_valid, n_mal, n_walk, n_cut, counts




def main(cmd, out, base):
    if cmd == "fuzzcm":
        gen_fuzz_cm(out)
        print("fuzz driver written to " + out)
    elif cmd == "corpus":
        a, b, c, d, counts = gen_corpus(out, base.cl)
        print("corpus: %d valid (%d hand-built, %d recorded from the Caiman broker, %d from the reference broker), %d malformed responses, %d malformed record sets, %d cuts (%d of them of recorded answers)" % (
            a, counts["valid_built"], counts["recorded_caiman"], counts["recorded_reference"], b, c, d, counts["cuts_recorded"]))
    else:
        raise SystemExit("unknown command " + cmd)


# ---------------------------------------------------------------- the mutation fuzz driver
FUZZ_BASE_INDEXES = [0, 1, 2, 3, 4, 5, 8, 9, 10, 11, 13, 14, 15, 16, 17, 19, 20, 21, 22, 24]  # 20 of the valid responses

FUZZ_PRELUDE = '''// Seeded mutation fuzz of the std/kafka.cm parsers and the record iterator (lane 345, C2). NOT coverage-guided.
// Generated by prototype/tests/kafka_345/oracle.py (fuzzcm): the 20 base responses are the hex literals of base().
// Usage: kafka_345_fuzz [mutants [seed]]. With no argument it does a small workload of 50 mutants (the repository runs every .cm file
// on every engine); the test passes the real counts. It prints one line: the digest of every outcome and the count of violations.
// A violation is an inconsistency between the parser's answer and its own accessors (a negative length, a window outside the buffer,
// an error that is not repeated after it); a stop of the program is a failure of its own and shows as a crash.
import std.data;
import std.kafka;

fn hx(s: Str): Bytes {
    tx_hex_decode(bytes_from_str(s))
}

fn base(i: Int): Bytes {
'''

FUZZ_BODY = '''}

fn kind_of(i: Int): Int {
    if i < 3 {
        0
    } else if i < 6 {
        1
    } else if i < 10 {
        2
    } else {
        3
    }
}

fn next(st: var Bytes): Int {
    let x = (bytes_get_be(st, 0, 8) * 1103515245 + 12345) % 2147483648;
    bytes_put_be(st, 0, 8, x);
    x / 65536
}

fn extreme(k: Int): Int {
    if k == 0 {
        2147483647
    } else if k == 1 {
        4294967295
    } else if k == 2 {
        2147483648
    } else if k == 3 {
        1001
    } else {
        4294967294
    }
}

// One to four changes: flip a bit, set a byte, set a byte to an edge value, overwrite 4 bytes with an extreme, cut the tail, delete a
// byte, insert a byte.
fn mutate(src: borrow Bytes, st: var Bytes): Bytes {
    var b = bytes_new(bytes_len(src));
    bytes_copy(b, 0, src, 0, bytes_len(src));
    let changes = next(st) % 4 + 1;
    var c = 0;
    while c < changes && bytes_len(b) > 0 {
        let n = bytes_len(b);
        let op = next(st) % 7;
        let at = next(st) % n;
        if op == 0 {
            let old = widen(bytes_get(b, at));
            bytes_put_be(b, at, 1, old ^ (1 << (next(st) % 8)));
        } else if op == 1 {
            bytes_put_be(b, at, 1, next(st));
        } else if op == 2 {
            let k = next(st) % 4;
            bytes_put_be(b, at, 1, if k == 0 { 0 } else if k == 1 { 255 } else if k == 2 { 127 } else { 128 });
        } else if op == 3 && n >= 4 {
            bytes_put_be(b, at % (n - 3), 4, extreme(next(st) % 5));
        } else if op == 4 {
            var t = bytes_new(at);
            bytes_copy(t, 0, b, 0, at);
            b = t;
        } else if op == 5 {
            var t = bytes_new(n - 1);
            bytes_copy(t, 0, b, 0, at);
            bytes_copy(t, at, b, at + 1, n - at - 1);
            b = t;
        } else if op == 6 {
            var t = bytes_new(n + 1);
            bytes_copy(t, 0, b, 0, at);
            bytes_put_be(t, at, 1, next(st));
            bytes_copy(t, at + 1, b, at, n - at);
            b = t;
        }
        c = c + 1;
    }
    b
}

fn fold(acc: var Bytes, v: Int) {
    let h = (bytes_get_be(acc, 0, 8) * 31 + v % 1000000007 + 1000000014) % 1000000007;
    bytes_put_be(acc, 0, 8, h);
}

fn bump(acc: var Bytes, slot: Int) {
    bytes_put_be(acc, slot * 8, 8, bytes_get_be(acc, slot * 8, 8) + 1);
}

// Walks the record bytes; folds every outcome into the digest and counts violations. acc slots: 0 digest, 1 mutants, 2 violations,
// 3 responses parsed, 4 responses refused, 5 records read, 6 record errors, 7 partial ends.
fn walk(acc: var Bytes, b: borrow Bytes, at: Int, len: Int, verify: Bool) {
    var s = kf_rec_new(b, at, len, verify);
    var key = bytes_with_cap(16);
    var val = bytes_with_cap(16);
    var guard = 0;
    while kf_rec_next(s) == 1 && guard < 100000 {
        bump(acc, 5);
        let kl = kf_rec_key_into(s, key);
        let vl = kf_rec_value_into(s, val);
        fold(acc, kf_rec_offset(s));
        fold(acc, kf_rec_timestamp(s));
        fold(acc, kl);
        fold(acc, vl);
        if kl < -1 || vl < -1 || kl > len || vl > len || kf_rec_offset(s) < 0 || kf_rec_header_count(s) < 0 {
            bump(acc, 2);
        }
        guard = guard + 1;
    }
    fold(acc, kf_rec_err(s));
    fold(acc, kf_rec_err_offset(s));
    if kf_rec_partial(s) {
        bump(acc, 7);
        fold(acc, 1);
    }
    if kf_rec_err(s) != 0 {
        bump(acc, 6);
        if kf_rec_next(s) != -1 || kf_rec_err_offset(s) < 0 || kf_rec_err_offset(s) > len {
            bump(acc, 2);
        }
    }
}

fn one(acc: var Bytes, kind: Int, b: borrow Bytes, off: Int, n: Int, verify: Bool) {
    var r = kf_res_new();
    var rc = 0;
    if kind == 0 {
        rc = kf_api_versions_parse(r, b, off, n);
    } else if kind == 1 {
        rc = kf_metadata_parse(r, b, off, n);
    } else if kind == 2 {
        rc = kf_produce_parse(r, b, off, n);
    } else {
        rc = kf_fetch_parse(r, b, off, n);
    }
    fold(acc, rc);
    fold(acc, kf_err(r));
    fold(acc, kf_err_offset(r));
    if (rc == 0) != (kf_err(r) == 0) {
        bump(acc, 2);
    }
    if rc != 0 {
        bump(acc, 4);
        if kf_err(r) < 1 || kf_err(r) > 5 || kf_err_offset(r) < off || kf_err_offset(r) > off + n {
            bump(acc, 2);
        }
    } else {
        parsed(acc, kind, b, off, n, verify, r);
    }
}

// The accessors of a response that parsed: folded into the digest and range-checked.
fn parsed(acc: var Bytes, kind: Int, b: borrow Bytes, off: Int, n: Int, verify: Bool, r: borrow Bytes) {
    bump(acc, 3);
    fold(acc, kf_corr(r));
    if kind == 3 {
        fold(acc, kf_ft_hw(r));
        fold(acc, kf_ft_data_len(r));
        let at = kf_ft_data_at(r);
        let len = kf_ft_data_len(r);
        if len < 0 || (len > 0 && (at < off || at + len > off + n)) {
            bump(acc, 2);
        } else if len > 0 {
            walk(acc, b, at, len, verify);
        }
    } else if kind == 0 {
        fold(acc, kf_av_count(r));
        fold(acc, kf_api_max(r, b, 0));
        fold(acc, kf_api_max(r, b, 1));
    } else if kind == 1 {
        fold(acc, kf_md_partitions(r));
        fold(acc, kf_md_host_len(r));
        if kf_md_host_len(r) > n {
            bump(acc, 2);
        }
    } else {
        fold(acc, kf_pr_base(r));
    }
}

pub fn main() {
    var mutants = 50;
    var seed = 345;
    match parse_int(arg(0)) {
        Ok(m) => { mutants = m; },
        Err(_) => { mutants = 50; },
    }
    match parse_int(arg(1)) {
        Ok(v) => { seed = v; },
        Err(_) => { seed = 345; },
    }
    var st = bytes_new(8);
    bytes_put_be(st, 0, 8, seed);
    var acc = bytes_new(64);
    var i = 0;
    while i < mutants {
        let which = next(st) % 20;
        let src = base(which);
        let m = mutate(src, st);
        let verify = next(st) % 2 == 0;
        one(acc, kind_of(which), m, 0, bytes_len(m), verify);
        i = i + 1;
    }
    print("seed", seed, "mutants", mutants, "digest", bytes_get_be(acc, 0, 8), "violations", bytes_get_be(acc, 16, 8), "parsed", bytes_get_be(acc, 24, 8), "refused", bytes_get_be(acc, 32, 8), "records", bytes_get_be(acc, 40, 8), "record errors", bytes_get_be(acc, 48, 8), "partial", bytes_get_be(acc, 56, 8));
}
'''


def gen_fuzz_cm(path):
    cases = valid_cases()
    out = [FUZZ_PRELUDE]
    for n, idx in enumerate(FUZZ_BASE_INDEXES):
        kind, w = cases[idx]
        out.append('    %sif i == %d {\n        hx("%s")\n    }' % ("" if n == 0 else "else ", n, bytes(w.b).hex()))
    out.append(" else {\n        bytes_new(0)\n    }\n")
    out.append(FUZZ_BODY)
    # base kinds for kind_of: 3 av, 3 md, 4 pr, 10 ft in FUZZ_BASE_INDEXES order
    kinds = [cases[i][0] for i in FUZZ_BASE_INDEXES]
    assert kinds == ["A"] * 3 + ["M"] * 3 + ["P"] * 4 + ["F"] * 10, kinds
    with open(path, "w") as f:
        f.write("".join(out))
