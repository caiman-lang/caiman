#!/usr/bin/env python3
"""Independent model of docs/design/STREAM_CORE_DESIGN.md sections 3 to 7 (lane 346).

Written from the note, not from std/stream.cm. It keeps a dict of keys with the full bucket history of each key and
answers what the engine must answer. Run as a program on an event file it prints the lines the example application
prints, except the `state crc32c` line (the byte layout is not modelled):

    alert key=K ts=T score=S
    counters read=.. applied=.. late=.. future=.. bad=.. refused=.. evicted=.. sweeps=.. alerts=.. saturated=..
    resume N
    keys N

Decisions beyond the note (recorded in DECISIONS 117.346): a key above 2^62 is BAD; the periodic sweep runs at the
start of an event, uses the watermark before that event, and counts every event (any class) in `since_sweep`; the full
table sweep uses the same watermark; lines are `key,ts,amount` of 1 to 18 decimal digits each, one trailing CR
allowed, at most 256 bytes before the LF.
"""
import re
import sys

LIM = 1 << 62
BIG = 1 << 60
APPLIED, LATE, FUTURE, BAD, REFUSED = 1, 2, 3, 4, 5

DEFAULT_CFG = dict(window_ms=60000, bucket_ms=10000, lateness_ms=60000, idle_ms=600000, max_ahead_ms=3600000,
                   max_keys=4096, sweep_every=4096, vel_n=5, out_min_events=5, out_min_amount=20000, out_factor=5,
                   cooldown_ms=60000)

LINE_RE = re.compile(rb"^([0-9]{1,18}),([0-9]{1,18}),([0-9]{1,18})$")


def parse_line(line):
    """line: bytes before the LF. Returns (key, ts, amount) or None."""
    if len(line) > 256:
        return None
    if line.endswith(b"\r"):
        line = line[:-1]
    m = LINE_RE.match(line)
    if not m:
        return None
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


class Engine:
    def __init__(self, **kw):
        self.cfg = dict(DEFAULT_CFG)
        self.cfg.update(kw)
        c = self.cfg
        self.wb = c["window_ms"] // c["bucket_ms"]
        self.keys = {}
        self.max_ts = -1
        self.resume = 0
        self.since_sweep = 0
        self.n = dict(read=0, applied=0, late=0, future=0, bad=0, refused=0, evicted=0, sweeps=0, alerts_a=0,
                      alerts_s=0, saturated=0)

    # saturating helpers: every clamp counts one
    def sadd(self, a, b):
        if a > LIM - b:
            self.n["saturated"] += 1
            return LIM
        return a + b

    def smul(self, a, b):
        if a != 0 and b > LIM // a:
            self.n["saturated"] += 1
            return LIM
        return a * b

    def watermark(self):
        return None if self.max_ts < 0 else self.max_ts - self.cfg["lateness_ms"]

    def sweep(self):
        self.n["sweeps"] += 1
        self.since_sweep = 0
        w = self.watermark()
        if w is None:
            return 0
        dead = [k for k, r in self.keys.items() if r["last_ts"] + self.cfg["idle_ms"] < w]
        for k in dead:
            del self.keys[k]
        self.n["evicted"] += len(dead)
        return len(dead)

    def _begin(self, resume):
        if self.since_sweep >= self.cfg["sweep_every"]:
            self.sweep()
        self.n["read"] += 1
        self.since_sweep += 1
        self.resume = resume

    def note_bad(self, resume):
        self._begin(resume)
        self.n["bad"] += 1

    def apply(self, key, ts, amount, resume):
        """Returns (class, features dict or None, behind_ms)."""
        c = self.cfg
        self._begin(resume)
        if key < 0 or key > LIM or ts < 0 or ts >= (1 << 42) or amount < 0 or amount > (1 << 40):
            self.n["bad"] += 1
            return BAD, None, 0
        if self.max_ts >= 0 and ts > self.max_ts + c["max_ahead_ms"]:
            self.n["future"] += 1
            return FUTURE, None, 0
        w = self.watermark()
        if w is not None and ts < w:
            self.n["late"] += 1
            if key in self.keys:
                self.keys[key]["late"] += 1
            return LATE, None, w - ts
        if key not in self.keys:
            if len(self.keys) >= c["max_keys"]:
                self.sweep()
            if len(self.keys) >= c["max_keys"]:
                self.n["refused"] += 1
                return REFUSED, None, 0
            self.keys[key] = dict(last_ts=ts, alert_a=-1, alert_s=-1, pcount=0, psum=0, late=0, buckets={})
        r = self.keys[key]
        b = ts // c["bucket_ms"]
        cnt, sm = r["buckets"].get(b, (0, 0))
        r["buckets"][b] = (cnt + 1, self.sadd(sm, amount))
        wcount = 0
        wsum = 0
        for j in range(b - self.wb + 1, b + 1):
            if j in r["buckets"]:
                wcount += r["buckets"][j][0]
                wsum = self.sadd(wsum, r["buckets"][j][1])
        feat = dict(amount=amount, wcount=wcount, wsum=wsum, pcount=r["pcount"], psum=r["psum"],
                    since_a=BIG if r["alert_a"] < 0 else ts - r["alert_a"],
                    since_s=BIG if r["alert_s"] < 0 else ts - r["alert_s"])
        # the two products of rule v1 are computed for every applied event, so a clamp counts once per event
        self.smul(amount, r["pcount"])
        self.smul(c["out_factor"], r["psum"])
        r["pcount"] += 1
        r["psum"] = self.sadd(r["psum"], amount)
        r["last_ts"] = max(r["last_ts"], ts)
        self.max_ts = max(self.max_ts, ts)
        self.n["applied"] += 1
        return APPLIED, feat, 0

    def decide_v1(self, f):
        c = self.cfg
        score = 0
        if f["wcount"] >= c["vel_n"]:
            score += 60
        if (f["pcount"] >= c["out_min_events"] and f["amount"] >= c["out_min_amount"]
                and min(f["amount"] * f["pcount"], LIM) > min(c["out_factor"] * f["psum"], LIM)):
            score += 50
        return score

    def alert_ok_v1(self, f, score):
        return score >= 50 and f["since_a"] >= self.cfg["cooldown_ms"]

    def mark_alert(self, key, which, ts):
        if key in self.keys:
            self.keys[key]["alert_a" if which == 0 else "alert_s"] = ts
        self.n["alerts_a" if which == 0 else "alerts_s"] += 1


def run_bytes(data, **kw):
    """Feeds the complete lines of data; returns (engine, output lines)."""
    e = Engine(**kw)
    out = []
    pos = 0
    while True:
        i = data.find(b"\n", pos)
        if i < 0:
            break
        line = data[pos:i]
        nxt = i + 1
        pos = nxt
        p = parse_line(line)
        if p is None:
            e.note_bad(nxt)
            continue
        cls, f, _ = e.apply(p[0], p[1], p[2], nxt)
        if cls == APPLIED:
            s = e.decide_v1(f)
            if e.alert_ok_v1(f, s):
                e.mark_alert(p[0], 0, p[1])
                out.append("alert key=%d ts=%d score=%d" % (p[0], p[1], s))
    n = e.n
    out.append("counters read=%d applied=%d late=%d future=%d bad=%d refused=%d evicted=%d sweeps=%d alerts=%d saturated=%d"
               % (n["read"], n["applied"], n["late"], n["future"], n["bad"], n["refused"], n["evicted"], n["sweeps"],
                  n["alerts_a"], n["saturated"]))
    out.append("resume %d" % e.resume)
    out.append("keys %d" % len(e.keys))
    return e, out


if __name__ == "__main__":
    args = sys.argv[1:]
    kw = {}
    while args and "=" in args[0]:
        k, v = args.pop(0).split("=")
        kw[k] = int(v)
    with open(args[0], "rb") as f:
        _, lines = run_bytes(f.read(), **kw)
    print("\n".join(lines))
