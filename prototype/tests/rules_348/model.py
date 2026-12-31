#!/usr/bin/env python3
"""Independent reference for lane 348 (std/rules.cm): written from docs/design/STREAM_CORE_DESIGN.md sections 10 and 11
and the decisions of lanes/queue/348-rules-as-data.md, not from the Caiman code.

It holds: the text parser with its error table, the canonical table and the CRC-32C digest, the evaluator (with the
saturation rule), the lifecycle log model (records, framing, scan, state, replay, checker, projection onto std/acl's
40-byte records), the shadow diff line, and the seeded event generator used by the stream checks. The decisions that
the note leaves open are recorded in DECISIONS 117.348 and in docs/spec/STD_RULES.md.
"""
import os
import re
import sys

LIM = 1 << 62
MAGIC = 0x524C5301
HDR = 64
RULE = 272
FEATURES = ["amount", "wcount", "wsum", "pcount", "psum", "since"]
OPS = {"<": 1, "<=": 2, ">": 3, ">=": 4, "==": 5, "!=": 6}

# error codes of rl_parse
E_FEATURE, E_OPERATOR, E_NUMBER, E_CONDS, E_RULES, E_WEIGHT, E_NAME, E_DUP, E_HEADER, E_END, E_AFTER, E_LONG, \
    E_ARG, E_SYNTAX = range(1, 15)
ERR_NAMES = {1: "unknown feature", 2: "bad operator", 3: "bad number", 4: "too many conditions", 5: "too many rules",
             6: "bad weight", 7: "bad name", 8: "duplicate name", 9: "bad header field", 10: "missing end",
             11: "text after end", 12: "text too long", 13: "bad argument", 14: "syntax error"}

# ---------------------------------------------------------------- CRC-32C


def _make_table():
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
        t.append(c)
    return t


_T = _make_table()


def crc32c(data):
    c = 0xFFFFFFFF
    for b in data:
        c = _T[(c ^ b) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF


assert crc32c(b"123456789") == 0xE3069283

# ---------------------------------------------------------------- the parser

_TOK = re.compile(rb"[<>=!]+|\*|[^ \t\r<>=!*]+")
_NAME = re.compile(rb"^[a-z0-9_]{1,24}$")
_NUM = re.compile(rb"^[0-9]{1,18}$")


class Err(Exception):
    def __init__(self, code, line):
        self.code = code
        self.line = line


def _lines(text):
    parts = text.split(b"\n")
    if parts and parts[-1] == b"":
        parts.pop()
    return parts


def _is_word(tok):
    return tok[0:1] not in (b"<", b">", b"=", b"!", b"*")


def _factor(toks, i, ln):
    """Returns (kind, value, next index); kind 'int' or 'feat'."""
    if i >= len(toks) or not _is_word(toks[i]):
        raise Err(E_SYNTAX, ln)
    t = toks[i]
    if t[0:1].isdigit() or t[0:1] == b"-":
        if not _NUM.match(t):
            raise Err(E_NUMBER, ln)
        return "int", int(t), i + 1
    name = t.decode("latin-1")
    if name not in FEATURES:
        raise Err(E_FEATURE, ln)
    return "feat", FEATURES.index(name), i + 1


def _term(toks, i, ln):
    k1, v1, i = _factor(toks, i, ln)
    if i < len(toks) and toks[i] == b"*":
        k2, v2, i = _factor(toks, i + 1, ln)
        if k1 == "feat" and k2 == "feat":
            return (2, v1, v2), i
        if k1 == "int" and k2 == "feat":
            return (3, v1, v2), i
        raise Err(E_SYNTAX, ln)
    return ((0, v1, 0) if k1 == "int" else (1, v1, 0)), i


def _cond(toks, i, ln):
    t1, i = _term(toks, i, ln)
    if i >= len(toks) or toks[i].decode("latin-1") not in OPS:
        raise Err(E_OPERATOR, ln)
    op = OPS[toks[i].decode("latin-1")]
    t2, i = _term(toks, i + 1, ln)
    return (op, t1, t2), i


def _header(toks, ln):
    f = {}
    i = 1
    while i < len(toks):
        key = toks[i].lower().decode("latin-1")
        if i + 2 >= len(toks):
            raise Err(E_HEADER, ln)
        if toks[i + 1] != b"=" or key not in ("version", "name", "threshold", "cooldown_ms") or key in f:
            raise Err(E_HEADER, ln)
        val = toks[i + 2]
        if key == "name":
            if not _NAME.match(val):
                raise Err(E_NAME, ln)
            f[key] = val
        else:
            if not _NUM.match(val):
                raise Err(E_HEADER, ln)
            f[key] = int(val)
        i += 3
    if len(f) != 4:
        raise Err(E_HEADER, ln)
    if not (1 <= f["version"] <= (1 << 31) - 1 and 1 <= f["threshold"] <= 32000 and 0 <= f["cooldown_ms"] <= 86400000):
        raise Err(E_HEADER, ln)
    return f


def _rule(toks, ln, names, nrules):
    if nrules >= 32:
        raise Err(E_RULES, ln)
    if len(toks) < 2 or not _NAME.match(toks[1]):
        raise Err(E_NAME, ln)
    name = toks[1]
    if name in names:
        raise Err(E_DUP, ln)
    if len(toks) < 5 or toks[2].lower() != b"weight" or toks[3] != b"=" or not _NUM.match(toks[4]) \
            or not 1 <= int(toks[4]) <= 1000:
        raise Err(E_WEIGHT, ln)
    weight = int(toks[4])
    if len(toks) < 6 or toks[5].lower() != b"when":
        raise Err(E_SYNTAX, ln)
    conds = []
    i = 6
    while True:
        c, i = _cond(toks, i, ln)
        conds.append(c)
        if i >= len(toks):
            break
        if toks[i].lower() != b"and":
            raise Err(E_SYNTAX, ln)
        if len(conds) == 4:
            raise Err(E_CONDS, ln)
        i += 1
    return name, weight, conds


def parse(text):
    """Returns the canonical table, or raises Err(code, line)."""
    if len(text) > 16384:
        raise Err(E_LONG, 1)
    lines = _lines(text)
    header = None
    rules = []
    names = set()
    ended = False
    for ln, raw in enumerate(lines, 1):
        toks = _TOK.findall(raw.split(b"#")[0])
        if not toks:
            continue
        if ended:
            raise Err(E_AFTER, ln)
        kw = toks[0].lower()
        if kw == b"ruleset":
            if header is not None:
                raise Err(E_SYNTAX, ln)
            header = _header(toks, ln)
        elif header is None:
            raise Err(E_SYNTAX, ln)
        elif kw == b"rule":
            name, weight, conds = _rule(toks, ln, names, len(rules))
            names.add(name)
            rules.append((name, weight, conds))
        elif kw == b"end":
            if len(toks) > 1:
                raise Err(E_SYNTAX, ln)
            ended = True
        else:
            raise Err(E_SYNTAX, ln)
    if header is None:
        raise Err(E_SYNTAX, len(lines) + 1)
    if not ended:
        raise Err(E_END, len(lines) + 1)
    return table(header["version"], header["threshold"], header["cooldown_ms"], rules)


def be(v, w=8):
    return v.to_bytes(w, "big")


def table(version, threshold, cooldown, rules):
    out = bytearray()
    for v in (MAGIC, version, threshold, cooldown, len(rules), 0, 0, 0):
        out += be(v)
    for name, weight, conds in rules:
        out += be(weight) + be(len(conds)) + be(len(name))
        for k in range(4):
            if k < len(conds):
                op, t1, t2 = conds[k]
                out += be(op)
                for t in (t1, t2):
                    for x in t:
                        out += be(x)
            else:
                out += bytes(56)
        out += name + bytes(24 - len(name))
    return bytes(out)


def digest(t):
    return crc32c(t)


def rd(t, off):
    return int.from_bytes(t[off:off + 8], "big")


def version(t):
    return rd(t, 8)


def to_text(t, name=b"set"):
    n = rd(t, 32)
    out = [b"ruleset version=%d name=%s threshold=%d cooldown_ms=%d" % (rd(t, 8), name, rd(t, 16), rd(t, 24))]

    def term(x):
        k, a, b = x
        if k == 0:
            return str(a)
        if k == 1:
            return FEATURES[a]
        if k == 2:
            return "%s * %s" % (FEATURES[a], FEATURES[b])
        return "%d * %s" % (a, FEATURES[b])

    inv = {v: k for k, v in OPS.items()}
    for i in range(n):
        o = HDR + i * RULE
        w, nc, nl = rd(t, o), rd(t, o + 8), rd(t, o + 16)
        conds = []
        for k in range(nc):
            c = o + 24 + k * 56
            op = rd(t, c)
            t1 = tuple(rd(t, c + 8 + 8 * j) for j in range(3))
            t2 = tuple(rd(t, c + 32 + 8 * j) for j in range(3))
            conds.append("%s %s %s" % (term(t1), inv[op], term(t2)))
        nm = t[o + 248:o + 248 + nl]
        out.append(b"rule %s weight=%d when %s" % (nm, w, " and ".join(conds).encode()))
    out.append(b"end")
    return b"\n".join(out) + b"\n"


# ---------------------------------------------------------------- evaluation


def _clamp(x):
    return max(-LIM, min(LIM, x))


def _mul(x, y):
    p = _clamp(x) * _clamp(y)
    return None if abs(p) > LIM else p


def _cmp(op, a, b):
    return [a < b, a <= b, a > b, a >= b, a == b, a != b][op - 1]


def evaluate(t, feat, slot_since):
    """feat is (amount, wcount, wsum, pcount, psum). Returns (score, mask, alert, ovf)."""
    fv = list(feat) + [slot_since]

    def val(x):
        k, a, b = x
        if k == 0:
            return a
        if k == 1:
            return fv[a]
        if k == 2:
            return _mul(fv[a], fv[b])
        return _mul(a, fv[b])

    score = mask = ovf = 0
    for i in range(rd(t, 32)):
        o = HDR + i * RULE
        ok = True
        for k in range(rd(t, o + 8)):
            c = o + 24 + k * 56
            op = rd(t, c)
            l = val(tuple(rd(t, c + 8 + 8 * j) for j in range(3)))
            r = val(tuple(rd(t, c + 32 + 8 * j) for j in range(3)))
            if l is None or r is None:
                ovf += 1
                ok = False
            elif not _cmp(op, l, r):
                ok = False
        if ok:
            score += rd(t, o)
            mask |= 1 << i
    alert = score >= rd(t, 16) and slot_since >= rd(t, 24)
    return score, mask, alert, ovf


# ---------------------------------------------------------------- the lifecycle log
# A record is 9 slots in a frc_ frame (u32 size, u32 CRC-32C, body): seq, kind, principal, digest, version, offset,
# events, diffs, previous. Kinds: 1 PROPOSE, 2 SHADOW_START, 3 SHADOW_STOP, 4 APPROVE, 5 ACTIVATE, 6 ROLLBACK.

PROPOSE, SHADOW_START, SHADOW_STOP, APPROVE, ACTIVATE, ROLLBACK = range(1, 7)
REC = 8 + 72


def frame(body):
    return be(len(body), 4) + be(crc32c(body), 4) + body


def record(seq, kind, who, dig, ver, off, events, diffs, prev):
    return frame(b"".join(be(x) for x in (seq, kind, who, dig, ver, off, events, diffs, prev)))


def scan(log):
    """Returns (status, valid_len, count): 0 clean, 1 torn tail, 2 corruption."""
    pos = 0
    n = 0
    while pos < len(log):
        if pos + 8 > len(log):
            return 1, pos, n
        size = int.from_bytes(log[pos:pos + 4], "big")
        if pos + 8 + size > len(log):
            return 1, pos, n
        body = log[pos + 8:pos + 8 + size]
        if crc32c(body) != int.from_bytes(log[pos + 4:pos + 8], "big") or size != 72:
            return 2, pos, n
        pos += 8 + size
        n += 1
    return 0, pos, n


def records(log):
    status, valid, n = scan(log)
    out = []
    for i in range(n):
        b = log[i * REC + 8:(i + 1) * REC]
        out.append([int.from_bytes(b[j * 8:j * 8 + 8], "big", signed=True) for j in range(9)])
    return out


def state(log):
    s = dict(active=0, shadow=0, previous=0, active_off=0, shadow_off=0)
    for r in records(log):
        seq, kind, who, dig, ver, off, ev, df, prev = r
        if kind == SHADOW_START:
            s["shadow"], s["shadow_off"] = dig, off
        elif kind == SHADOW_STOP:
            s["shadow"] = 0
        elif kind in (ACTIVATE, ROLLBACK):
            s["previous"], s["active"], s["active_off"] = s["active"], dig, off
    return s


def active_at(log, offset):
    a = 0
    for r in records(log):
        if r[1] in (ACTIVATE, ROLLBACK) and r[5] <= offset:
            a = r[3]
    return a


def check(log, min_events):
    """The 1-based position of the first violating record (its seq in a log whose seq runs 1, 2, 3, ...), -1 when none,
    -2 for damage."""
    status, valid, n = scan(log)
    if status == 2:
        return -2
    min_events = max(0, min_events)
    recs = records(log)
    shadow = active = previous = 0
    last_off = 0
    for i, r in enumerate(recs):
        seq, kind, who, dig, ver, off, ev, df, prev = r
        before = recs[:i]
        bad = seq != i + 1 or kind not in range(1, 7) or off < last_off
        if not bad:
            if kind == SHADOW_START:
                bad = not any(x[1] == PROPOSE and x[3] == dig for x in before) or shadow != 0
            elif kind == SHADOW_STOP:
                bad = shadow == 0 or shadow != dig or df > ev
            elif kind == APPROVE:
                bad = (not any(x[1] == PROPOSE and x[3] == dig and x[2] != who for x in before)
                       or not any(x[1] == SHADOW_STOP and x[3] == dig and x[6] >= min_events for x in before))
            elif kind == ACTIVATE:
                bad = not any(x[1] == APPROVE and x[3] == dig for x in before) or dig == active
            elif kind == ROLLBACK:
                bad = previous == 0 or dig != previous
        if bad:
            return i + 1
        last_off = off
        if kind == SHADOW_START:
            shadow = dig
        elif kind == SHADOW_STOP:
            shadow = 0
        elif kind in (ACTIVATE, ROLLBACK):
            previous, active = active, dig
    return -1


def to_acl(log):
    out = b""
    for r in records(log):
        seq, kind, who, dig = r[0], r[1], r[2], r[3]
        k = {PROPOSE: 1, APPROVE: 2, ACTIVATE: 3, ROLLBACK: 3}.get(kind)
        if k:
            out += b"".join(be(x) for x in (seq, k, who, dig, 0))
    return out


def sod_check(acl):
    """The model of acl_sod_check (docs/spec/STD_ACL.md section 2)."""
    n = len(acl) // 40
    rec = [[int.from_bytes(acl[i * 40 + j * 8:i * 40 + j * 8 + 8], "big") for j in range(5)] for i in range(n)]
    for i, (seq, kind, who, subj, _) in enumerate(rec):
        if i > 0 and seq <= rec[i - 1][0]:
            return seq
        if kind == 2 and not any(x[1] == 1 and x[3] == subj and x[2] != who for x in rec[:i]):
            return seq
        if kind == 3 and not any(x[1] == 2 and x[3] == subj for x in rec[:i]):
            return seq
        if kind not in (1, 2, 3):
            return seq
    return -2 if len(acl) % 40 else -1


# ---------------------------------------------------------------- shadow diff


def diff_line(offset, key, a, s):
    """a and s are (score, mask, alert, ovf); None when the two decisions agree."""
    if a[2] == s[2]:
        return None
    return "diff offset=%d key=%d active=%d shadow=%d score_a=%d score_s=%d mask_a=%d mask_s=%d" % (
        offset, key, int(a[2]), int(s[2]), a[0], s[0], a[1], s[1])


# ---------------------------------------------------------------- generators (mirrored in the Caiman drivers)


def lcg(s):
    return (s * 1103515245 + 12345) % 2147483648


SPECIAL = [0, 1, 2, 3, 5, 100, 20000, 2 ** 31, 2 ** 61, 2 ** 62 - 1]


def vectors(seed, n=20):
    """n feature vectors (amount, wcount, wsum, pcount, psum) and a slot_since each; a mirror of the Caiman driver."""
    s = seed
    out = []
    for _ in range(n):
        vec = []
        for _ in range(6):
            s = lcg(s)
            r = s // 8
            s = lcg(s)
            q = s // 8
            vec.append(SPECIAL[r % 10] if r % 4 != 0 else q % 1000000)
        out.append((tuple(vec[:5]), vec[5]))
    return out, s


P_HASH = 1000000007


def fold(h, x):
    return (h * 131 + x % P_HASH) % P_HASH


def eval_hash(t, seed):
    """Folds score, mask, alert and ovf of the 20 vectors of `seed` into one number."""
    h = 7
    vecs, _ = vectors(seed)
    for feat, since in vecs:
        score, mask, alert, ovf = evaluate(t, feat, since)
        for x in (score, mask, 1 if alert else 0, ovf):
            h = fold(h, x)
    return h


def gen_events(seed, n):
    """The seeded stream of the stream checks: (key, ts, amount) tuples."""
    s = seed
    base = 1000000
    out = []
    for i in range(n):
        s = lcg(s)
        r1 = s // 8
        s = lcg(s)
        r2 = s // 8
        s = lcg(s)
        r3 = s // 8
        base += r1 % 3000
        key = 1 + r3 % 40
        ts = base - r1 % 50000 if r2 % 100 < 20 else base
        amt = 20000 + r3 % 70000 if r1 % 50 == 0 else 1000 + r3 % 9000
        out.append((key, ts, amt))
        if i % 61 == 60:
            for j in range(1, 6):
                out.append((key, ts + 500 * j, amt))
    return out


BASELINE = (b"ruleset version=1 name=baseline threshold=50 cooldown_ms=60000\n"
            b"rule velocity weight=60 when wcount >= 5\n"
            b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\n"
            b"end\n")
STRICTER = (b"ruleset version=2 name=stricter threshold=50 cooldown_ms=60000\n"
            b"rule velocity weight=60 when wcount >= 7\n"
            b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\n"
            b"end\n")
LOOSER = (b"ruleset version=3 name=looser threshold=50 cooldown_ms=30000\n"
          b"rule velocity weight=60 when wcount >= 4\n"
          b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 3 * psum\n"
          b"end\n")
SETS = {"baseline": BASELINE, "stricter": STRICTER, "looser": LOOSER}


_M346 = []


def _engine_model():
    """Lane 346's independent model of the engine (prototype/tests/stream_346/model.py), loaded under its own name."""
    if not _M346:
        import importlib.util
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "stream_346", "model.py")
        spec = importlib.util.spec_from_file_location("stream_model_346", path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        _M346.append(mod)
    return _M346[0]


def run_stream(seed, n, active_text, shadow_text=None):
    """Runs the stream engine model of lane 346 with the active table (and the shadow table when given). Returns the
    output lines: `alert key=K ts=T score=S`, `diff ...` lines, then the counter lines."""
    m346 = _engine_model()
    ta = parse(active_text)
    ts_ = parse(shadow_text) if shadow_text else None
    e = m346.Engine()
    out = []
    diffs = alerts_s = events = 0
    for idx, (key, ts, amt) in enumerate(gen_events(seed, n)):
        cls, f, _ = e.apply(key, ts, amt, idx + 1)
        if cls != m346.APPLIED:
            continue
        feat = (f["amount"], f["wcount"], f["wsum"], f["pcount"], f["psum"])
        a = evaluate(ta, feat, f["since_a"])
        if a[2]:
            e.mark_alert(key, 0, ts)
            out.append("alert key=%d ts=%d score=%d" % (key, ts, a[0]))
        if ts_ is not None:
            events += 1
            s = evaluate(ts_, feat, f["since_s"])
            if s[2]:
                e.mark_alert(key, 1, ts)
                alerts_s += 1
            line = diff_line(idx + 1, key, a, s)
            if line:
                diffs += 1
                out.append(line)
    out.append("counters applied=%d alerts_a=%d alerts_s=%d diffs=%d" % (e.n["applied"], e.n["alerts_a"], alerts_s,
                                                                         diffs))
    return out


def run_v1(seed, n):
    m346 = _engine_model()
    e = m346.Engine()
    out = []
    for idx, (key, ts, amt) in enumerate(gen_events(seed, n)):
        cls, f, _ = e.apply(key, ts, amt, idx + 1)
        if cls != m346.APPLIED:
            continue
        s = e.decide_v1(f)
        if e.alert_ok_v1(f, s):
            e.mark_alert(key, 0, ts)
            out.append("alert key=%d ts=%d score=%d" % (key, ts, s))
    out.append("counters applied=%d alerts_a=%d alerts_s=%d diffs=%d" % (e.n["applied"], e.n["alerts_a"], 0, 0))
    return out


if __name__ == "__main__":
    # usage: model.py stream SEED N ACTIVE [SHADOW] | v1 SEED N | evalhash TEXTFILE SEED
    a = sys.argv[1:]
    if a[0] == "stream":
        print("\n".join(run_stream(int(a[1]), int(a[2]), SETS[a[3]], SETS[a[4]] if len(a) > 4 else None)))
    elif a[0] == "v1":
        print("\n".join(run_v1(int(a[1]), int(a[2]))))


# ---------------------------------------------------------------- the lifecycle transitions (mirrors life_driver.cm)

PRINCIPALS = [(21, 1), (22, 2), (23, 4), (24, 8), (25, 3), (26, 15), (27, 0)]
PERM_OF = {"propose": 0, "approve": 1, "activate": 2, "rollback": 3}


def life_table(i):
    return parse(("ruleset version=%d name=t threshold=10 cooldown_ms=0\nrule r weight=%d when amount > 0\nend\n"
                  % (i + 1, 10 + i)).encode())


def transition(log, kind, who, dig, ver, off, events, diffs, min_events):
    """Applies one operation to the log bytes. kind 0 propose .. 5 rollback. Returns (code, new log bytes)."""
    pid, roles = who
    need = [0, 0, 0, 1, 2, 3][kind]  # shadow start and stop need the propose permission
    if roles == 0:
        return 2, log
    if not (roles >> need) & 1:
        return 1, log
    recs = records(log)
    if off < 0 or (recs and off < recs[-1][5]):
        return 8, log
    st = state(log)
    n = len(recs)

    def add(k, d, v, ev=0, df=0, prev=0):
        return log + record(n + 1, k, pid, d, v, off, ev, df, prev)

    proposed = [r for r in recs if r[1] == PROPOSE and r[3] == dig]
    if kind == 0:
        return 0, add(PROPOSE, dig, ver)
    version_of = proposed[0][4] if proposed else 0
    if kind == 1:
        if not proposed:
            return 10, log
        if st["shadow"] != 0:
            return 11, log
        return 0, add(SHADOW_START, dig, version_of)
    if kind == 2:
        if st["shadow"] == 0 or st["shadow"] != dig:
            return 12, log
        if events < 0 or diffs < 0 or diffs > events:
            return 9, log
        return 0, add(SHADOW_STOP, dig, version_of, events, diffs)
    if kind == 3:
        if not proposed:
            return 10, log
        others = [r for r in proposed if r[2] != pid]
        author = (others or proposed)[0][2]
        if author == pid:
            return 4, log
        stops = [r[6] for r in recs if r[1] == SHADOW_STOP and r[3] == dig]
        if not stops:
            return 12, log
        if max(stops) < min_events:
            return 13, log
        return 0, add(APPROVE, dig, version_of)
    if kind == 4:
        if not any(r[1] == APPROVE and r[3] == dig for r in recs):
            return 14, log
        if st["active"] == dig:
            return 16, log
        return 0, add(ACTIVATE, dig, version_of, 0, 0, st["active"])
    if st["previous"] == 0:
        return 15, log
    target = st["previous"]
    ver_t = next((r[4] for r in recs if r[1] == PROPOSE and r[3] == target), 0)
    return 0, add(ROLLBACK, target, ver_t, 0, 0, st["active"])


def life_run(seed, n):
    p = P_TABLES = [life_table(i) for i in range(4)]
    digs = [digest(t) for t in p]
    vers = [version(t) for t in p]
    s = seed
    cur = 0
    log = b""
    out = []
    for k in range(n):
        vals = []
        for _ in range(5):
            s = lcg(s)
            vals.append(s // 8)
        r1, r2, r3, r4, r5 = vals
        kind, pi, ti = r1 % 6, r2 % 7, r3 % 4
        off = cur + r4 % 4 - 1
        events = r5 % 300
        diffs = r5 % (events + 2)
        code, log = transition(log, kind, PRINCIPALS[pi], digs[ti], vers[ti], off, events, diffs, 100)
        if code == 0:
            cur = off
        out.append("op %d kind %d code %d" % (k, kind, code))
    st = state(log)
    status, valid, count = scan(log)
    out.append("state active %d shadow %d previous %d records %d scan %d" % (st["active"], st["shadow"], st["previous"],
                                                                            count, status))
    out.append("check %d" % check(log, 100))
    acl = to_acl(log)
    out.append("sod %d acl records %d" % (sod_check(acl), len(acl) // 40))
    out.append("log bytes %d crc %d" % (len(log), crc32c(log)))
    out.append("active at 0 %d at 50 %d at 100000 %d" % (active_at(log, 0), active_at(log, 50), active_at(log, 100000)))
    return out
