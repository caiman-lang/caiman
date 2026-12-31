#!/usr/bin/env python3
"""Lane 349 (B-972, DECISIONS 117.349): the oracles of tests/obs_349.rs, written from OBSERVABILITY_DESIGN and the goal file, not from std/obs.cm.

Subcommands (all exit 1 with a message on the first mismatch):
  gen-logger  PROG.cm EXPECT.json     write the 200-line logger corpus program and the expected lines (LCG seeded 349)
  check-logger EXPECT.json OUT...     every OUT is the stdout of one engine: lines equal the model, strict json.loads accepts them
  check-registry OUT...               stdout of tests/obs_349/registry_driver.cm: the replay of the same 10,000 updates in this model
  parse-exposition FILE               parse a metrics text strictly (used by the endpoint test); prints the metric names

The Prometheus text exposition parser (0.0.4) is verified against the official Prometheus 0.0.4 exposition format specification.
"""
import json
import re
import sys

LIM62 = 1 << 62
RESERVED = {"ts", "level", "msg", "rid", "truncated", "msg_truncated"}
KEY_RE = re.compile(r"[a-z][a-z0-9_]{0,31}\Z")
NAME_RE = re.compile(r"[a-zA-Z_:][a-zA-Z0-9_:]*\Z")


# ---------------------------------------------------------------------------------------------------------------------
# the LCG shared with the Caiman drivers
# ---------------------------------------------------------------------------------------------------------------------
class Lcg:
    def __init__(self, seed):
        self.x = seed

    def draw(self):
        self.x = (self.x * 1103515245 + 12345) % 2147483648
        return self.x // 65536  # 0 .. 32767


# ---------------------------------------------------------------------------------------------------------------------
# strict JSON
# ---------------------------------------------------------------------------------------------------------------------
def strict_loads(text):
    def no_dups(pairs):
        d = {}
        for k, v in pairs:
            if k in d:
                raise ValueError("duplicate key " + k)
            d[k] = v
        return d

    def bad_const(c):
        raise ValueError("constant " + c)

    return json.loads(text, object_pairs_hook=no_dups, parse_constant=bad_const, strict=True)


# ---------------------------------------------------------------------------------------------------------------------
# the logger model (OBSERVABILITY_DESIGN 3.1 and goal D1)
# ---------------------------------------------------------------------------------------------------------------------
LEVELS = [(10, "debug"), (20, "info"), (30, "warn")]


def level_name(n):
    for hi, name in LEVELS:
        if n <= hi:
            return name
    return "error"


def u8_len(b, i):
    """Length of the well-formed UTF-8 sequence (RFC 3629, Table 3-7) that starts at b[i] (a byte of 0x80 or more), 0 if none."""
    c = b[i]
    n = len(b)

    def cont(k, lo=0x80, hi=0xBF):
        return i + k < n and lo <= b[i + k] <= hi

    if 0xC2 <= c <= 0xDF:
        return 2 if cont(1) else 0
    if c == 0xE0:
        return 3 if cont(1, 0xA0, 0xBF) and cont(2) else 0
    if 0xE1 <= c <= 0xEC or c in (0xEE, 0xEF):
        return 3 if cont(1) and cont(2) else 0
    if c == 0xED:
        return 3 if cont(1, 0x80, 0x9F) and cont(2) else 0
    if c == 0xF0:
        return 4 if cont(1, 0x90, 0xBF) and cont(2) and cont(3) else 0
    if 0xF1 <= c <= 0xF3:
        return 4 if cont(1) and cont(2) and cont(3) else 0
    if c == 0xF4:
        return 4 if cont(1, 0x80, 0x8F) and cont(2) and cont(3) else 0
    return 0


def esc(b):
    """The JSON string of the bytes b: escapes as in the spec; each byte that is not part of a well-formed sequence becomes U+FFFD."""
    out = bytearray(b'"')
    i = 0
    while i < len(b):
        c = b[i]
        step = 1
        if c == 34:
            out += b'\\"'
        elif c == 92:
            out += b"\\\\"
        elif c == 10:
            out += b"\\n"
        elif c == 13:
            out += b"\\r"
        elif c == 9:
            out += b"\\t"
        elif c < 32:
            out += b"\\u%04x" % c
        elif c < 128:
            out.append(c)
        else:
            u = u8_len(b, i)
            if u:
                out += b[i:i + u]
                step = u
            else:
                out += b"\xef\xbf\xbd"
        i += step
    out += b'"'
    return bytes(out)


def msg_cut_len(mb):
    """Bytes of the message that are kept: at most 256, backing off at most 3 bytes over continuation bytes."""
    cut = len(mb)
    if cut > 256:
        cut = 256
        back = 0
        while cut > 0 and back < 3 and 0x80 <= mb[cut] < 0xC0:
            cut -= 1
            back += 1
    return cut


class Line:
    LINE_MAX = 4096
    MSG_MAX = 256
    RESERVE = 18  # ,"truncated":true}

    def __init__(self, level, ts, msg):
        self.b = bytearray(b'{"ts":%d,"level":"%s","msg":' % (ts, level_name(level).encode()))
        cut = msg_cut_len(msg)
        self.msg_cut = len(msg) > self.MSG_MAX
        self.b += esc(msg[:cut])
        if self.msg_cut:
            self.b += b',"msg_truncated":true'
        self.head_end = len(self.b)
        self.line_cut = False
        self.keys = set()

    def _add(self, frag):
        if self.line_cut:
            return False
        if len(self.b) + len(frag) + self.RESERVE > self.LINE_MAX:
            self.b += b',"truncated":true'
            self.line_cut = True
            return False
        self.b += frag
        return True

    @staticmethod
    def ok_key(k):
        return bool(KEY_RE.match(k)) and k not in RESERVED

    def rid(self, v):
        if len(self.b) != self.head_end:
            return False
        return self._add(b',"rid":"%016x"' % v)

    def f_int(self, k, v):
        if not self.ok_key(k) or k in self.keys:
            return False
        if self._add(b',"%s":%d' % (k.encode(), v)):
            self.keys.add(k)
            return True
        return False

    def f_bool(self, k, v):
        if not self.ok_key(k) or k in self.keys:
            return False
        if self._add(b',"%s":%s' % (k.encode(), b"true" if v else b"false")):
            self.keys.add(k)
            return True
        return False

    def f_str(self, k, v):
        if not self.ok_key(k) or k in self.keys:
            return False
        if self._add(b',"%s":%s' % (k.encode(), esc(v))):
            self.keys.add(k)
            return True
        return False

    def end(self):
        self.b += b"}"
        return not self.msg_cut and not self.line_cut


def cm_str(b):
    """A Caiman Str literal for valid UTF-8 bytes (escapes: \\xHH up to 0x7F and \\u{..})."""
    out = ['"']
    for ch in b.decode("utf-8"):
        o = ord(ch)
        if ch == '"':
            out.append('\\"')
        elif ch == "\\":
            out.append("\\\\")
        elif o < 0x20 or o == 0x7F:
            out.append("\\x%02x" % o)
        elif o < 0x80:
            out.append(ch)
        else:
            out.append("\\u{%x}" % o)
    out.append('"')
    return "".join(out)


ALPHA = "abcdefghijklmnopqrstuvwxyz"
KEYCH = ALPHA + "0123456789_"


def gen_key(r, bad):
    if bad:
        c = r.draw() % 8
        return ["", "Key", "1k", "k-k", "k k", "ts", "truncated", "x" * 33][c]
    n = 1 + r.draw() % 12
    return ALPHA[r.draw() % 26] + "".join(KEYCH[r.draw() % 37] for _ in range(n - 1))


MB = ["é", "日本", "\U0001f600", "€", "Ж"]


def gen_text(r, kind):
    if kind == 0:
        return ""
    if kind == 1:
        return "".join(chr(97 + r.draw() % 26) for _ in range(1 + r.draw() % 20))
    if kind == 2:
        return 'say "hi" \\ back\\slash "' + "".join(r.draw() % 2 and '"' or "\\" for _ in range(r.draw() % 6))
    if kind == 3:
        return "".join(chr(r.draw() % 32) for _ in range(1 + r.draw() % 10)) + "\x7f"
    if kind == 4:
        return "".join(MB[r.draw() % len(MB)] + chr(97 + r.draw() % 26) for _ in range(1 + r.draw() % 8))
    if kind == 5:
        return "".join(chr(97 + r.draw() % 26) for _ in range(300))
    if kind == 6:
        # multi-byte characters so that byte 256 falls inside a sequence for some seeds
        s = "a" * (r.draw() % 3)
        while len(s.encode()) < 300:
            s += MB[r.draw() % len(MB)]
        return s
    if kind == 7:
        return "".join(chr(97 + r.draw() % 26) for _ in range(500 + r.draw() % 2500))
    return "x"


def gen_corpus():
    r = Lcg(349)
    cases = []

    def add(level, ts, msg, steps):
        cases.append((level, ts, msg, steps))

    # 1. one string of every control byte, and the quote and backslash
    allc = "".join(chr(i) for i in range(32)) + '\x7f"\\'
    add(20, 1700000000000, allc, [("int", "n", 1)])
    # 2. message length edges, plain and multi-byte
    for n in (0, 1, 255, 256, 257, 300):
        add(30, n, "m" * n, [])
    for pad in (253, 254, 255, 256):
        add(20, pad, "m" * pad + "é日", [("rid", 5)])
    add(40, 5, "\U0001f600" * 70, [("bool", "ok", True)])
    # 3. the line limit: base line has 32 bytes for msg "m" and ts 1; a str field ,"k":"<s>" is 7 + s
    for extra in (-1, 0, 1):
        add(20, 1, "m", [("str", "k", "a" * (4096 - 18 - 32 - 7 + extra))])
    add(20, 1, "m", [("str", "a", "z" * 5000), ("int", "b", 1), ("bool", "c", True)])
    add(20, 1, "m", [("str", "a", "z" * 2000), ("str", "b", "z" * 2000), ("int", "c", 1)])
    # fields that each fit, until one does not
    add(20, 2, "many", [("str", "f%d" % i, "v" * 300) for i in range(20)])
    # 4. request id placement
    add(20, 3, "rid first", [("rid", 0), ("int", "a", 1)])
    add(20, 3, "rid max", [("rid", LIM62 - 1)])
    add(20, 3, "rid late", [("int", "a", 1), ("rid", 7)])
    add(20, 3, "rid twice", [("rid", 7), ("rid", 8)])
    # 5. ints at the edges
    add(20, -5, "edges", [("int", "lo", -(1 << 62)), ("int", "hi", (1 << 62) - 1), ("int", "i64", (1 << 63) - 1), ("int", "z", 0)])
    # 5b. duplicate keys: same type, cross-type, oversize duplicate (must not cut), escaped string with key-like text
    add(20, 6, "dups", [("rid", 11), ("int", "a", 1), ("int", "a", 2), ("str", "a", "x"), ("bool", "a", True), ("str", "a", "z" * 5000), ("int", "b", 2)])
    add(20, 7, "dups str", [("str", "s", 'x,"a":1,"b":"\\"a\\":2"'), ("int", "a", 1), ("int", "ab", 2), ("int", "a", 9), ("int", "ab", 9), ("str", "s", "dup")])
    # 6. random cases up to 200
    while len(cases) < 200:
        level = [10, 20, 30, 40, r.draw() % 60][r.draw() % 5]
        ts = r.draw() * 32768 * 1000 + r.draw() if r.draw() % 4 else -r.draw()
        msg = gen_text(r, r.draw() % 7)
        steps = []
        if r.draw() % 3 == 0:
            steps.append(("rid", (r.draw() << 30) | (r.draw() << 15) | r.draw()))
        used = set()
        for _ in range(r.draw() % 7):
            key = gen_key(r, r.draw() % 10 == 0)
            while Line.ok_key(key) and key in used:
                key = gen_key(r, False)
            used.add(key)
            t = r.draw() % 3
            if t == 0:
                steps.append(("int", key, (r.draw() - 16384) * (r.draw() + 1)))
            elif t == 1:
                steps.append(("str", key, gen_text(r, r.draw() % 5)))
            else:
                steps.append(("bool", key, r.draw() % 2 == 0))
        if r.draw() % 25 == 0:
            steps.append(("str", "big", gen_text(r, 7)))
            steps.append(("str", "big2", gen_text(r, 7)))
        add(level, ts, msg, steps)
    return cases


def build(case):
    level, ts, msg, steps = case
    ln = Line(level, ts, msg.encode())
    for st in steps:
        if st[0] == "rid":
            ln.rid(st[1])
        elif st[0] == "int":
            ln.f_int(st[1], st[2])
        elif st[0] == "bool":
            ln.f_bool(st[1], st[2])
        else:
            ln.f_str(st[1], st[2].encode())
    ok = ln.end()
    return bytes(ln.b), ok


def gen_logger(prog, expect):
    cases = gen_corpus()
    src = ["// generated by tests/obs_349/obs_oracle.py gen-logger (LCG seeded 349); do not edit", "import std.obs;", "import std.io;", ""]
    exp = []
    for i, c in enumerate(cases):
        level, ts, msg, steps = c
        src.append("fn c%d(): Bytes {" % i)
        src.append("    var w = io_w_new(64);")
        src.append("    obs_log_begin(w, %d, %d, %s);" % (level, ts, cm_str(msg.encode())))
        for st in steps:
            if st[0] == "rid":
                src.append("    discard obs_f_rid(w, %d);" % st[1])
            elif st[0] == "int":
                src.append("    discard obs_f_int(w, %s, %d);" % (cm_str(st[1].encode()), st[2]))
            elif st[0] == "bool":
                src.append("    discard obs_f_bool(w, %s, %s);" % (cm_str(st[1].encode()), "true" if st[2] else "false"))
            else:
                src.append("    discard obs_f_str(w, %s, %s);" % (cm_str(st[1].encode()), cm_str(st[2].encode())))
        src.append("    discard obs_log_end(w);")
        src.append("    w")
        src.append("}")
        src.append("")
        line, ok = build(c)
        exp.append({"line": line.decode("utf-8"), "complete": ok, "case": [level, ts, msg, steps]})
    src.append("pub fn main() {")
    for i in range(len(cases)):
        src.append("    raw_line(c%d());" % i)
    src.append("}")
    open(prog, "w").write("\n".join(src) + "\n")
    json.dump(exp, open(expect, "w"))
    print("wrote", len(cases), "cases")


def check_line(i, got, e):
    want = e["line"]
    if got != want:
        raise SystemExit("case %d: line differs\n  got:  %r\n  want: %r" % (i, got, want))
    if len(got.encode()) > 4096:
        raise SystemExit("case %d: line over 4096 bytes" % i)
    try:
        obj = strict_loads(got)
    except ValueError as ex:
        raise SystemExit("case %d: strict json.loads refused the line: %s\n  %r" % (i, ex, got))
    keys = list(obj.keys())
    level, ts, msg, steps = e["case"]
    if keys[:3] != ["ts", "level", "msg"]:
        raise SystemExit("case %d: key order %r" % (i, keys))
    if obj["ts"] != ts or obj["level"] != level_name(level):
        raise SystemExit("case %d: ts or level differ" % i)
    mb = msg.encode()
    cut = msg_cut_len(mb)
    if obj["msg"].encode() != mb[:cut]:
        raise SystemExit("case %d: msg differs" % i)
    rest = keys[3:]
    if len(mb) > 256:
        if rest[:1] != ["msg_truncated"] or obj["msg_truncated"] is not True:
            raise SystemExit("case %d: msg cut without msg_truncated" % i)
        rest = rest[1:]
    elif "msg_truncated" in keys:
        raise SystemExit("case %d: msg_truncated on an intact message" % i)
    if rest and rest[0] == "rid":
        if not re.fullmatch(r"[0-9a-f]{16}", obj["rid"]):
            raise SystemExit("case %d: rid form" % i)
        rest = rest[1:]
    if "rid" in rest:
        raise SystemExit("case %d: rid after a field" % i)
    if rest and rest[-1] == "truncated":
        if obj["truncated"] is not True or not got.endswith('"truncated":true}'):
            raise SystemExit("case %d: bad truncated marker" % i)
        rest = rest[:-1]
        if e["complete"]:
            raise SystemExit("case %d: marked truncated but model says complete" % i)
    elif not e["complete"] and len(mb) <= 256:
        raise SystemExit("case %d: model says cut but the line carries no marker" % i)
    # the remaining keys are accepted fields in call order with the input values (first occurrence of each key wins)
    seen_keys = set()
    want = []
    for st in steps:
        if st[0] != "rid" and Line.ok_key(st[1]) and st[1] not in seen_keys:
            seen_keys.add(st[1])
            want.append(st)
    if rest != [w[1] for w in want[: len(rest)]]:
        raise SystemExit("case %d: field keys %r, inputs %r" % (i, rest, [w[1] for w in want]))
    for k, w in zip(rest, want):
        v = obj[k]
        if w[0] == "str":
            same = isinstance(v, str) and v == w[2]
        elif w[0] == "bool":
            same = v is w[2]
        else:
            same = isinstance(v, int) and not isinstance(v, bool) and v == w[2]
        if not same:
            raise SystemExit("case %d: field %s value %r, input %r" % (i, k, v, w[2]))


def check_logger(expect, outs):
    exp = json.load(open(expect))
    texts = []
    for o in outs:
        raw = open(o, "rb").read()
        lines = raw.split(b"\n")
        if lines[-1] != b"":
            raise SystemExit("%s: last line has no newline" % o)
        lines = lines[:-1]
        if len(lines) != len(exp):
            raise SystemExit("%s: %d lines, want %d" % (o, len(lines), len(exp)))
        texts.append(raw)
        for i, (ln, e) in enumerate(zip(lines, exp)):
            check_line(i, ln.decode("utf-8"), e)
    if any(t != texts[0] for t in texts):
        raise SystemExit("the engines print different bytes")
    cut = sum(1 for e in exp if not e["complete"])
    bad = 0
    dup = 0
    for e in exp:
        seen = set()
        for st in e["case"][3]:
            if st[0] in ("int", "str", "bool"):
                if not Line.ok_key(st[1]):
                    bad += 1
                elif st[1] in seen:
                    dup += 1
                else:
                    seen.add(st[1])
    print("logger: %d lines ok on %d engine outputs; %d marked truncated; %d bad-key and %d duplicate-key fields skipped" % (len(exp), len(outs), cut, bad, dup))


INVALID = [
    (b"lone \x80 continuation", b"ok"),
    (b"truncated \xe2\x82", b"x"),
    (b"mid \xe2\x82 tail", b"\xf0\x9f\x98"),
    (b"\xff\xfe", b"\xc0\x80"),
    (b"sur \xed\xa0\x80 x", b"\xf4\x90\x80\x80"),
    (b"valid \xf0\x9f\x98\x80 then \xc3", b"a\xe2\x82\xacb\x80"),
    (b"A" * 255 + b"\xe2\x82\xac", b""),
    (b"B" * 250 + b"\x80" * 20, b"\x7f\x80"),
    (b"C" * 255 + b"\xf0\x9f\x98" + b"zz", b"quote\" back\\ \x01 \xe9"),
    (b"", b"\xbf"),
]


def gen_invalid(prog, args, expect):
    """A program that logs arg(2i) as the message and arg(2i+1) as a string field; the bytes go in as command-line arguments of a C binary."""
    src = ["// generated by tests/obs_349/obs_oracle.py gen-invalid; the arguments hold bytes that are not well-formed UTF-8 (C binary only)",
           "import std.obs;", "import std.io;", "", "fn case_at(i: Int): Bytes {", "    var w = io_w_new(64);",
           "    obs_log_begin(w, 20, i, arg(2 * i));", '    discard obs_f_str(w, "v", arg(2 * i + 1));', "    discard obs_log_end(w);", "    w", "}", "",
           "pub fn main() {", "    var i = 0;", "    while i < %d {" % len(INVALID), "        raw_line(case_at(i));", "        i = i + 1;", "    }", "}"]
    open(prog, "w").write("\n".join(src) + "\n")
    open(args, "w").write("".join(m.hex() + "\n" + v.hex() + "\n" for m, v in INVALID))
    exp = []
    for i, (m, v) in enumerate(INVALID):
        ln = Line(20, i, m)
        ln.f_str("v", v)
        ln.end()
        exp.append(bytes(ln.b).decode("utf-8"))
    json.dump(exp, open(expect, "w"))
    print("wrote", len(INVALID), "ill-formed cases")


def check_invalid(expect, out):
    exp = json.load(open(expect))
    lines = open(out, "rb").read().split(b"\n")[:-1]
    if len(lines) != len(exp):
        raise SystemExit("%d lines, want %d" % (len(lines), len(exp)))
    repl = 0
    for i, (ln, want) in enumerate(zip(lines, exp)):
        try:
            got = ln.decode("utf-8")
        except UnicodeDecodeError:
            raise SystemExit("case %d: the line is not valid UTF-8: %r" % (i, ln))
        if got != want:
            raise SystemExit("case %d: line differs\n  got:  %r\n  want: %r" % (i, got, want))
        try:
            obj = strict_loads(got)
        except ValueError as ex:
            raise SystemExit("case %d: strict json.loads refused the line: %s" % (i, ex))
        repl += got.count("\ufffd")
        if i == 0 and "\ufffd" not in obj["msg"]:
            raise SystemExit("case 0: no U+FFFD for the lone continuation byte")
    print("ill-formed UTF-8: %d lines equal the model and parse strictly; %d U+FFFD in all" % (len(lines), repl))


# ---------------------------------------------------------------------------------------------------------------------
# the exposition parser (strict)
# ---------------------------------------------------------------------------------------------------------------------
SAMPLE_RE = re.compile(r'([a-zA-Z_:][a-zA-Z0-9_:]*)(\{le="([^"]*)"\})? (-?[0-9]+)\Z')
TYPE_RE = re.compile(r"# TYPE ([a-zA-Z_:][a-zA-Z0-9_:]*) (counter|gauge|histogram)\Z")


def parse_exposition(text):
    """Returns an ordered list of dicts: name, type, value (counter, gauge) or buckets [(le, n)], sum, count (histogram)."""
    if "\r" in text:
        raise ValueError("carriage return is forbidden in Prometheus 0.0.4 text format")
    if not text.endswith("\n"):
        raise ValueError("the text does not end with a newline")
    lines = text[:-1].split("\n")
    out = []
    cur = None
    seen = set()
    used_series_names = set()
    for ln in lines:
        if ln == "":
            raise ValueError("empty line")
        m = TYPE_RE.match(ln)
        if m:
            fname = m.group(1)
            if fname in seen or fname in used_series_names:
                raise ValueError("TYPE twice or series collision for " + fname)
            seen.add(fname)
            cur = {"name": fname, "type": m.group(2)}
            if cur["type"] == "histogram":
                for suf in ("_bucket", "_sum", "_count"):
                    if fname + suf in seen or fname + suf in used_series_names:
                        raise ValueError("histogram family collides with " + fname + suf)
                cur.update(buckets=[], sum=None, count=None)
            else:
                cur["value"] = None
            out.append(cur)
            continue
        if ln.startswith("#"):
            raise ValueError("unexpected comment " + ln)
        m = SAMPLE_RE.match(ln)
        if not m:
            raise ValueError("bad sample line %r" % ln)
        name, le, v = m.group(1), m.group(3), int(m.group(4))
        if cur is None:
            raise ValueError("sample before any TYPE: " + ln)
        if cur["type"] != "histogram":
            if name != cur["name"] or m.group(2) or cur["value"] is not None:
                raise ValueError("sample %r does not belong to %s" % (ln, cur["name"]))
            if cur["type"] == "counter" and v < 0:
                raise ValueError("negative counter")
            used_series_names.add(name)
            cur["value"] = v
        else:
            if name == cur["name"] + "_bucket":
                if le is None or cur["sum"] is not None:
                    raise ValueError("bucket line out of place: " + ln)
                if cur["buckets"] and cur["buckets"][-1][0] == "+Inf":
                    raise ValueError("bucket after +Inf")
                used_series_names.add(name)
                cur["buckets"].append((le, v))
            elif name == cur["name"] + "_sum" and not m.group(2):
                if not cur["buckets"] or cur["buckets"][-1][0] != "+Inf" or cur["sum"] is not None:
                    raise ValueError("_sum out of place")
                if v < 0:
                    raise ValueError("negative histogram _sum")
                used_series_names.add(name)
                cur["sum"] = v
            elif name == cur["name"] + "_count" and not m.group(2):
                if cur["sum"] is None or cur["count"] is not None:
                    raise ValueError("_count out of place")
                if v < 0:
                    raise ValueError("negative histogram _count")
                used_series_names.add(name)
                cur["count"] = v
            else:
                raise ValueError("sample %r does not belong to histogram %s" % (ln, cur["name"]))
    for m in out:
        if m["type"] == "histogram":
            if m["count"] is None:
                raise ValueError("histogram %s is incomplete" % m["name"])
            prev = 0
            les = []
            for le, n in m["buckets"]:
                if n < prev:
                    raise ValueError("buckets of %s are not cumulative" % m["name"])
                prev = n
                if le != "+Inf":
                    lv = float(le)
                    if not (lv == lv) or lv == float("inf") or lv == float("-inf"):
                        raise ValueError("non-finite le %r" % le)
                    les.append(lv)
            if les != sorted(set(les)):
                raise ValueError("le values of %s are not ascending" % m["name"])
            if m["buckets"][-1][1] != m["count"]:
                raise ValueError("+Inf != _count in " + m["name"])
        elif m["value"] is None:
            raise ValueError("%s has no sample" % m["name"])
    names = [m["name"] for m in out]
    for need in ("caiman_obs_bad_updates_total", "caiman_obs_log_truncated_total", "caiman_obs_lost_updates_total"):
        if need not in names:
            raise ValueError("self-metric %s missing" % need)
    return out


PROM_METRIC_RE = re.compile(r"^[a-zA-Z_:][a-zA-Z0-9_:]*\Z")
PROM_LABEL_RE = re.compile(r"^[a-zA-Z_][a-zA-Z0-9_]*\Z")
PROM_TYPES = {"counter", "gauge", "histogram", "summary", "untyped"}


def _parse_prom_labels(s):
    labels = []
    i = 0
    n = len(s)
    while i < n:
        while i < n and s[i] in " \t":
            i += 1
        if i >= n:
            break
        eq = s.find("=", i)
        if eq < 0:
            raise ValueError("label missing '=' in %r" % s)
        k = s[i:eq].strip()
        if not PROM_LABEL_RE.match(k):
            raise ValueError("invalid label name %r" % k)
        j = eq + 1
        while j < n and s[j] in " \t":
            j += 1
        if j >= n or s[j] != '"':
            raise ValueError("label value must be quoted in %r" % s)
        j += 1
        val = []
        closed = False
        while j < n:
            ch = s[j]
            if ch == '"':
                j += 1
                closed = True
                break
            if ch == "\n":
                raise ValueError("unescaped newline in label value")
            if ch == "\\":
                j += 1
                if j >= n:
                    raise ValueError("dangling escape in label value")
                esc = s[j]
                if esc == "n":
                    val.append("\n")
                elif esc in ('"', "\\"):
                    val.append(esc)
                else:
                    raise ValueError("invalid escape \\%s in label value" % esc)
            else:
                val.append(ch)
            j += 1
        if not closed:
            raise ValueError("unterminated label value in %r" % s)
        labels.append((k, "".join(val)))
        while j < n and s[j] in " \t":
            j += 1
        if j < n:
            if s[j] != ",":
                raise ValueError("expected ',' between labels in %r" % s)
            j += 1
        i = j
    return labels


def verify_prom_004_spec(text):
    """Independent validator implementing the official Prometheus text exposition 0.0.4 rules."""
    if not isinstance(text, str) or "\r" in text or not text.endswith("\n"):
        raise ValueError("Prometheus 0.0.4 requires LF-only lines ending with a final \\n")
    types = {}
    helps = set()
    families = {}
    for raw in text[:-1].split("\n"):
        ln = raw.strip(" \t")
        if ln == "":
            continue
        if ln.startswith("#"):
            parts = ln[1:].lstrip(" \t").split(None, 2)
            if len(parts) >= 2 and parts[0] == "HELP":
                if not PROM_METRIC_RE.match(parts[1]) or parts[1] in helps:
                    raise ValueError("invalid or duplicate HELP line: %r" % raw)
                helps.add(parts[1])
            elif len(parts) == 3 and parts[0] == "TYPE":
                mname, mtype = parts[1], parts[2]
                if not PROM_METRIC_RE.match(mname) or mtype not in PROM_TYPES:
                    raise ValueError("invalid TYPE line: %r" % raw)
                if mname in types:
                    raise ValueError("duplicate TYPE line for %s" % mname)
                if mname in families:
                    raise ValueError("TYPE after samples for %s" % mname)
                types[mname] = mtype
            elif len(parts) >= 1 and parts[0] in ("HELP", "TYPE"):
                raise ValueError("malformed metadata line: %r" % raw)
            continue
        # Sample line: metric_name[{labels}] value [timestamp]
        b0 = ln.find("{")
        if b0 >= 0:
            sname = ln[:b0]
            # Find closing brace outside quoted label values
            in_q = False
            b1 = -1
            k = b0 + 1
            while k < len(ln):
                if ln[k] == "\\" and in_q:
                    k += 2
                    continue
                if ln[k] == '"':
                    in_q = not in_q
                elif ln[k] == "}" and not in_q:
                    b1 = k
                    break
                k += 1
            if b1 < 0:
                raise ValueError("unclosed '{' in sample: %r" % raw)
            labels = _parse_prom_labels(ln[b0 + 1:b1])
            rest = ln[b1 + 1:].strip(" \t").split()
        else:
            sp = ln.split()
            if not sp:
                raise ValueError("bad sample: %r" % raw)
            sname = sp[0]
            labels = []
            rest = sp[1:]
        if not PROM_METRIC_RE.match(sname) or len(rest) not in (1, 2):
            raise ValueError("invalid sample syntax: %r" % raw)
        val_s = rest[0]
        try:
            val = float(val_s) if val_s not in ("NaN", "+Inf", "-Inf") else float("nan")
        except ValueError:
            raise ValueError("invalid sample float %r" % val_s)
        fam = sname
        for suf in ("_bucket", "_sum", "_count"):
            if sname.endswith(suf) and sname[:-len(suf)] in types and types[sname[:-len(suf)]] == "histogram":
                fam = sname[:-len(suf)]
                break
        if fam in types and fam != sname and sname in types:
            raise ValueError("metric family collision on %s" % sname)
        families.setdefault(fam, []).append((sname, labels, val_s, val))
    for fam, samples in families.items():
        if types.get(fam) == "histogram":
            bk = []
            sums = []
            cnts = []
            for sname, labels, val_s, val in samples:
                if sname == fam + "_bucket":
                    le_vals = [v for k, v in labels if k == "le"]
                    if len(le_vals) != 1:
                        raise ValueError("histogram bucket missing le: %r" % fam)
                    bk.append((le_vals[0], int(val_s)))
                elif sname == fam + "_sum":
                    sums.append(int(val_s))
                elif sname == fam + "_count":
                    cnts.append(int(val_s))
                else:
                    raise ValueError("unexpected sample %s in histogram %s" % (sname, fam))
            if not bk or bk[-1][0] != "+Inf" or len(sums) != 1 or len(cnts) != 1 or bk[-1][1] != cnts[0]:
                raise ValueError("invalid histogram structure for %s" % fam)
    return types, families


def self_test_prom_004():
    good = (
        "# TYPE c counter\n"
        "c 1\n"
        "# TYPE h histogram\n"
        "h_bucket{le=\"1\"} 1\n"
        "h_bucket{le=\"+Inf\"} 2\n"
        "h_sum 7\n"
        "h_count 2\n"
        "# TYPE caiman_obs_bad_updates_total counter\n"
        "caiman_obs_bad_updates_total 0\n"
        "# TYPE caiman_obs_log_truncated_total counter\n"
        "caiman_obs_log_truncated_total 0\n"
        "# TYPE caiman_obs_lost_updates_total counter\n"
        "caiman_obs_lost_updates_total 0\n"
    )
    assert len(parse_exposition(good)) == 5
    verify_prom_004_spec(good)
    bad_cases = [
        good[:-1],  # missing trailing LF
        good.replace("\n", "\r\n"),  # CRLF forbidden
        good.replace("c 1", "c -1"),  # negative counter
        good.replace('h_bucket{le="1"} 1\nh_bucket{le="+Inf"} 2', 'h_bucket{le="1"} 3\nh_bucket{le="+Inf"} 2'),  # non-cumulative
        good.replace('h_bucket{le="1"} 1', 'h_bucket{le="2"} 1\nh_bucket{le="1"} 1'),  # descending le
        good.replace('h_bucket{le="+Inf"} 2\n', ''),  # missing +Inf
        good.replace("h_count 2", "h_count 3"),  # +Inf != _count
        good + "# TYPE c counter\nc 2\n",  # duplicate TYPE
        "c 1\n" + good,  # sample before TYPE
        good + "# TYPE h_count counter\nh_count 0\n",  # histogram suffix collision
        good.rsplit("# TYPE caiman_obs_lost_updates_total", 1)[0],  # missing self-metric
    ]
    for idx, b in enumerate(bad_cases):
        try:
            parse_exposition(b)
        except ValueError:
            pass
        else:
            raise SystemExit("bad Prometheus 0.0.4 vector %d unexpectedly passed parse_exposition" % idx)
    print("prom004 self-test: %d negative vectors rejected" % len(bad_cases))


def as_map(parsed):
    return {m["name"]: m for m in parsed}


# ---------------------------------------------------------------------------------------------------------------------
# the registry model (OBSERVABILITY_DESIGN 3.3 and 3.4; goal D2) and the replay of registry_driver.cm
# ---------------------------------------------------------------------------------------------------------------------
class Reg:
    def __init__(self, max_metrics):
        self.max = min(max(max_metrics, 1), 64)
        self.m = []  # dicts
        self.bad = 0

    def _find(self, name):
        for i, x in enumerate(self.m):
            if x["name"] == name:
                return i
        return -1

    def register(self, name, kind, bounds=None):
        if not NAME_RE.match(name) or len(name) > 64 or name.startswith("caiman_obs_"):
            return -1
        if kind == 3:
            if not (1 <= len(bounds) <= 16) or any(b < 0 for b in bounds) or any(a >= b for a, b in zip(bounds, bounds[1:])):
                return -1
        i = self._find(name)
        if i >= 0:
            x = self.m[i]
            if x["kind"] != kind or (kind == 3 and x["bounds"] != bounds):
                return -1
            return i
        if len(self.m) >= self.max:
            return -1
        x = {"name": name, "kind": kind, "v": 0}
        if kind == 3:
            x.update(bounds=list(bounds), buckets=[0] * (len(bounds) + 1), sum=0, count=0)
        self.m.append(x)
        return len(self.m) - 1

    def _get(self, i, kind):
        if i < 0 or i >= len(self.m) or self.m[i]["kind"] != kind:
            self.bad += 1
            return None
        return self.m[i]

    def add(self, i, n):
        x = self._get(i, 1)
        if x is None:
            return
        if n < 0:
            self.bad += 1
            return
        x["v"] = min(LIM62, x["v"] + n)

    def set(self, i, v):
        x = self._get(i, 2)
        if x is None:
            return
        x["v"] = max(-LIM62, min(LIM62, v))

    def observe(self, i, v):
        x = self._get(i, 3)
        if x is None:
            return
        if v < 0:
            self.bad += 1
            return
        k = len(x["bounds"])
        for j, b in enumerate(x["bounds"]):
            if v <= b:
                k = j
                break
        x["buckets"][k] = min(LIM62, x["buckets"][k] + 1)
        x["count"] = min(LIM62, x["count"] + 1)
        x["sum"] = min(LIM62, x["sum"] + v)


BOUNDS_MS = [1, 2, 5, 10, 25, 50, 100, 250, 500, 1000]
BOUNDS_SIZE = [0, 1, 100, 100000]
BOUNDS_16 = [(i + 1) * 3 for i in range(16)]
I64MAX = (1 << 63) - 1
N_UPDATES = 10000


def replay():
    reg = Reg(16)
    ids = [
        reg.register("req_total", 1),
        reg.register("err_total", 1),
        reg.register("depth", 2),
        reg.register("temp", 2),
        reg.register("lat_ms", 3, BOUNDS_MS),
        reg.register("size", 3, BOUNDS_SIZE),
        reg.register("wide", 3, BOUNDS_16),
    ]
    assert ids == list(range(7)), ids
    r = Lcg(349)
    for _ in range(N_UPDATES):
        a, b, c = r.draw(), r.draw(), r.draw()
        k = a % 12
        if k <= 2:
            reg.add(b % 2, 1)
        elif k <= 4:
            n = 1 << 61 if c % 400 == 0 else c
            reg.add(b % 2, n)
        elif k == 5:
            reg.add(b % 2, -1 - c)
        elif k == 6:
            v = (c - 16384) * 1000003
            if c % 300 == 0:
                v = I64MAX if b % 2 == 0 else -I64MAX
            reg.set(2 + b % 2, v)
        elif k <= 9:
            h = b % 3
            if h == 0:
                v = c % 1500
            elif h == 1:
                v = c
            else:
                v = c % 60
            if c % 500 == 0:
                v = I64MAX
            reg.observe(4 + h, v)
        elif k == 10:
            reg.add(7 + b % 100, 1) if b % 3 == 0 else (reg.set(b % 2, 5) if b % 3 == 1 else reg.add(2 + b % 2, 1))
        else:
            reg.observe(4 + b % 3, -1 - c)
    return reg


def check_registry(outs):
    reg = replay()
    texts = []
    for o in outs:
        raw = open(o, "rb").read().decode()
        texts.append(raw)
        head, _, tail = raw.partition("---\n")
        verify_prom_004_spec(head)
        parsed = parse_exposition(head)
        pm = as_map(parsed)
        mism = 0
        for x in reg.m:
            got = pm.get(x["name"])
            if got is None:
                raise SystemExit("%s: %s missing from the text" % (o, x["name"]))
            if x["kind"] != {"counter": 1, "gauge": 2, "histogram": 3}[got["type"]]:
                raise SystemExit("%s: type of %s" % (o, x["name"]))
            if x["kind"] != 3:
                mism += got["value"] != x["v"]
            else:
                acc = 0
                want = []
                for j, b in enumerate(x["bounds"]):
                    acc += x["buckets"][j]
                    want.append((str(b), acc))
                want.append(("+Inf", acc + x["buckets"][-1]))
                mism += got["buckets"] != want
                mism += got["sum"] != x["sum"] or got["count"] != x["count"]
        order = [m["name"] for m in parsed]
        if order[: len(reg.m)] != [x["name"] for x in reg.m]:
            raise SystemExit("%s: metrics are not in registration order: %r" % (o, order))
        self_m = {n: pm[n]["value"] for n in order if n.startswith("caiman_obs_")}
        if self_m.get("caiman_obs_bad_updates_total") != reg.bad:
            raise SystemExit("%s: bad updates %r, model %d" % (o, self_m, reg.bad))
        # the reader lines after the separator: v ID VALUE / hb ID I N / hs ID SUM COUNT
        for ln in tail.strip().split("\n"):
            f = ln.split()
            x = reg.m[int(f[1])] if f[0] in ("v", "hb", "hs") else None
            if f[0] == "v":
                mism += int(f[2]) != x["v"]
            elif f[0] == "hb":
                mism += int(f[3]) != x["buckets"][int(f[2])]
            elif f[0] == "hs":
                mism += (int(f[2]), int(f[3])) != (x["sum"], x["count"])
            elif f[0] == "bad":
                mism += int(f[1]) != reg.bad
            else:
                raise SystemExit("unknown reader line " + ln)
        if mism:
            raise SystemExit("%s: %d mismatches against the model" % (o, mism))
        print("registry: %s: %d updates, %d metrics, bad updates %d, mismatch count 0" % (o, N_UPDATES, len(reg.m), reg.bad))
    if any(t != texts[0] for t in texts):
        raise SystemExit("the engines print different text")
    print("registry: the text is identical on %d engine outputs (%d bytes)" % (len(texts), len(texts[0])))


def main(argv):
    cmd = argv[1]
    if cmd == "gen-logger":
        gen_logger(argv[2], argv[3])
    elif cmd == "check-logger":
        check_logger(argv[2], argv[3:])
    elif cmd == "gen-invalid":
        gen_invalid(argv[2], argv[3], argv[4])
    elif cmd == "check-invalid":
        check_invalid(argv[2], argv[3])
    elif cmd == "check-registry":
        check_registry(argv[2:])
    elif cmd == "parse-exposition":
        raw = open(argv[2]).read()
        verify_prom_004_spec(raw)
        for m in parse_exposition(raw):
            print(m["name"])
    elif cmd == "check-prom-004":
        self_test_prom_004()
        texts = [open(p, "rb").read().decode("utf-8") for p in argv[2:]]
        for txt in texts:
            parts = txt.split("---\n")
            assert len(parts) >= 1 and all(p != "" for p in parts), parts
            for part in parts:
                verify_prom_004_spec(part)
                parse_exposition(part)
        if any(t != texts[0] for t in texts):
            raise SystemExit("prom-004 edge outputs differ across engines")
        print("prom004 edges: %d payloads x %d engine outputs verified against Prometheus 0.0.4 spec (%d bytes)" % (len(texts[0].split("---\n")), len(texts), len(texts[0])))
    else:
        raise SystemExit("unknown command " + cmd)


if __name__ == "__main__":
    main(sys.argv)
