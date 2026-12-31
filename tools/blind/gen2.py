#!/usr/bin/env python3
"""Lane 036 (blind author round 2): generates the visible samples (lanes/done/036-tasks/Rn/sample) and the hidden
cases (lanes/done/036-hidden/Rn/caseNN). The Python models below are the ground truth, written from the statements
only. Case dir: input files, `steps` (one line per run; R4 and R6 hold paths relative to the case dir, R1/R2/R3/R5
hold literal argument tokens), `expected` (concatenated stdout of all runs). Deterministic (fixed seed).
Usage: python3 tools/blind/gen2.py"""
import os, random, re, shutil, struct

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
TASKS = os.path.join(ROOT, "lanes/done/036-tasks")
HIDDEN = os.path.join(ROOT, "lanes/done/036-hidden")
rnd = random.Random(36)
I64MAX, I64MIN = 2**63 - 1, -2**63

def put(d, name, data):
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, name), "wb") as f:
        f.write(data if isinstance(data, bytes) else data.encode())

def case(base, n, files, steps, expected):
    d = os.path.join(base, f"case{n:02d}")
    for k, v in files.items():
        put(d, k, v)
    put(d, "steps", "\n".join(steps) + "\n")
    put(d, "expected", expected)

def pint(s):
    if not re.fullmatch(r"-?[0-9]+", s):
        return None
    v = int(s)
    return v if I64MIN <= v <= I64MAX else None

# ---------------------------------------------------------------- R1
def r1_run(args):
    out, ok, err = [], 0, 0
    for i, a in enumerate(args, 1):
        r = r1_cmd(a)
        if r.startswith("error "):
            err += 1
        else:
            ok += 1
        out.append(f"{i}: {r}")
    out.append(f"ok {ok} error {err}")
    return "".join(x + "\n" for x in out)

def r1_cmd(a):
    if ":" not in a:
        return "error bad"
    kind, rest = a.split(":", 1)
    f = rest.split(",")
    def ints(lo, hi):
        if not (lo <= len(f) <= hi):
            return None
        v = [pint(x) for x in f]
        return None if any(x is None for x in v) else v
    def fit(v):
        return str(v) if I64MIN <= v <= I64MAX else "error overflow"
    if kind in ("add", "mul", "div"):
        v = ints(2, 2)
        if v is None: return "error bad"
        a_, b_ = v
        if kind == "add": return fit(a_ + b_)
        if kind == "mul": return fit(a_ * b_)
        if b_ == 0: return "error div0"
        q = abs(a_) // abs(b_)
        if (a_ < 0) != (b_ < 0): q = -q
        return fit(q)
    if kind == "neg":
        v = ints(1, 1)
        return "error bad" if v is None else fit(-v[0])
    if kind == "max":
        v = ints(1, 8)
        return "error bad" if v is None else str(max(v))
    if kind == "rep":
        if len(f) != 2 or not re.fullmatch(r"[a-z]+", f[0]): return "error bad"
        n = pint(f[1])
        if n is None or not 1 <= n <= 20: return "error bad"
        return f[0] * n
    if kind == "len":
        if len(f) != 1 or not re.fullmatch(r"[a-z]+", f[0]): return "error bad"
        return str(len(f[0]))
    return "error bad"

def r1_cases():
    c = []  # (adversarial, [runs])
    c.append((0, [["add:2,3", "mul:4,5", "neg:7", "div:9,2", "max:3,9,4", "rep:ab,3", "len:hello"]]))
    c.append((0, [["div:-9,2", "div:9,-2", "div:-9,-2", "div:0,5", "div:7,7"]]))
    c.append((0, [["max:5", "max:-1,-2,-3", "max:1,2,3,4,5,6,7,8"]]))
    c.append((0, [["rep:x,1", "rep:zig,20", "len:a", "len:abcdefghijklmnopqrstuvwxyz"]]))
    c.append((0, [["add:-5,-6", "add:0,0", "mul:-3,4", "mul:0,-9", "neg:-12", "neg:0"]]))
    c.append((0, [["add:1,2"], ["neg:5", "len:run"], ["max:8,8"]]))
    toks = []
    for _ in range(60):
        k = rnd.choice(["add", "mul", "div", "neg", "max", "rep", "len"])
        r = lambda: str(rnd.randint(-1000, 1000))
        w = lambda: "".join(rnd.choice("abcdefgh") for _ in range(rnd.randint(1, 6)))
        toks.append({"add": lambda: f"add:{r()},{r()}", "mul": lambda: f"mul:{r()},{r()}",
                     "div": lambda: f"div:{r()},{r()}", "neg": lambda: f"neg:{r()}",
                     "max": lambda: "max:" + ",".join(r() for _ in range(rnd.randint(1, 8))),
                     "rep": lambda: f"rep:{w()},{rnd.randint(1, 20)}", "len": lambda: f"len:{w()}"}[k]())
    c.append((0, [toks]))
    # adversarial
    c.append((1, [["add:9223372036854775807,1", "add:9223372036854775807,0", "add:-9223372036854775808,-1",
                   "add:-9223372036854775808,9223372036854775807", "mul:3037000500,3037000500", "mul:-9223372036854775808,1",
                   "mul:-9223372036854775808,-1", "neg:-9223372036854775808", "neg:9223372036854775807"]]))
    c.append((1, [["div:-9223372036854775808,-1", "div:-9223372036854775808,1", "div:5,0", "div:0,0",
                   "div:-9223372036854775808,2", "div:9223372036854775807,-1"]]))
    c.append((1, [["add:9223372036854775808,1", "neg:-9223372036854775809", "add:99999999999999999999,1",
                   "max:1,9223372036854775808", "add:007,-0", "max:-0,00"]]))
    c.append((1, [["", ] and ["add", "add:", "add:1", "add:1,2,3", "add:1,", "add:,1", "add:+1,2", "add:1.5,2",
                   "ADD:1,2", "pow:2,3", ":1,2", "neg:", "neg:1,2", "max:", "max:1,2,3,4,5,6,7,8,9", "max:1,,2"]]))
    c.append((1, [["rep:abc,0", "rep:abc,21", "rep:abc,-1", "rep:,3", "rep:Abc,2", "rep:a1,2", "rep:abc", "rep:abc,2,3",
                   "len:", "len:a,b", "len:ABC", "len:a-b", "rep:q,20"]]))
    c.append((1, [["add:1:2", "add:1,2:3", "x", "len:abc:def", "::"]]))
    c.append((1, [["nope"]]))
    return c

def r1_sample():
    return [["add:40,2", "mul:-6,7", "div:-7,2", "max:3,-8,5", "rep:go,3", "len:caiman", "neg:", "sqrt:9", "add:9223372036854775807,1"]]

# ---------------------------------------------------------------- R2
def r2_run(args):
    acc, out = {}, []
    applied = rejected = malformed = 0
    name = lambda s: re.fullmatch(r"[a-z]{1,8}", s) is not None
    def amt(s):
        if re.fullmatch(r"[1-9][0-9]{0,12}", s) and int(s) <= 10**12:
            return int(s)
        return None
    for i, a in enumerate(args, 1):
        f = a.split(":")
        k = f[0]
        res = None  # None = malformed
        st = None
        if k in ("deposit", "withdraw") and len(f) == 3 and name(f[1]) and amt(f[2]):
            m, v = f[1], amt(f[2])
            if k == "deposit":
                acc[m] = acc.get(m, 0) + v; st = f"deposit {m} balance={acc[m]}"
            elif m not in acc: st = "R unknown"
            elif acc[m] < v: st = "R insufficient"
            else:
                acc[m] -= v; st = f"withdraw {m} balance={acc[m]}"
        elif k == "transfer" and len(f) == 4 and name(f[1]) and name(f[2]) and amt(f[3]):
            a_, b_, v = f[1], f[2], amt(f[3])
            if a_ == b_: st = "R same"
            elif a_ not in acc or b_ not in acc: st = "R unknown"
            elif acc[a_] < v: st = "R insufficient"
            else:
                acc[a_] -= v; acc[b_] += v; st = f"transfer {a_}={acc[a_]} {b_}={acc[b_]}"
        elif k == "close" and len(f) == 2 and name(f[1]):
            if f[1] not in acc: st = "R unknown"
            else: st = f"close {f[1]} final={acc.pop(f[1])}"
        elif k == "audit" and len(f) == 1:
            st = f"audit accounts={len(acc)} total={sum(acc.values())}"
        if st is None:
            malformed += 1; out.append(f"{i}: malformed")
        elif st.startswith("R "):
            rejected += 1; out.append(f"{i}: rejected {st[2:]}")
        else:
            applied += 1; out.append(f"{i}: {st}")
    out.append(f"summary applied={applied} rejected={rejected} malformed={malformed}")
    for m in sorted(acc):
        out.append(f"balance {m} {acc[m]}")
    return "".join(x + "\n" for x in out)

def r2_cases():
    c = []
    c.append((0, [["deposit:ann:100", "deposit:bob:50", "withdraw:ann:30", "transfer:ann:bob:20", "audit", "close:bob", "audit"]]))
    c.append((0, [["deposit:a:5", "withdraw:a:6", "withdraw:a:5", "withdraw:a:1", "audit"]]))
    c.append((0, [["deposit:x:10", "deposit:y:10", "transfer:x:y:10", "transfer:x:y:1", "transfer:y:x:20", "audit"]]))
    c.append((0, [["deposit:zed:1", "close:zed", "close:zed", "deposit:zed:7", "audit"]]))
    c.append((0, [["audit"]]))
    c.append((0, [["deposit:p:1", "audit"], ["withdraw:p:1", "deposit:p:2"], ["audit", "close:p"]]))
    names = ["al", "bo", "cy", "di", "ed", "fay"]
    toks = []
    for _ in range(80):
        k = rnd.choice(["deposit", "deposit", "withdraw", "transfer", "close", "audit"])
        n = lambda: rnd.choice(names)
        v = lambda: str(rnd.randint(1, 500))
        toks.append({"deposit": lambda: f"deposit:{n()}:{v()}", "withdraw": lambda: f"withdraw:{n()}:{v()}",
                     "transfer": lambda: f"transfer:{n()}:{n()}:{v()}", "close": lambda: f"close:{n()}",
                     "audit": lambda: "audit"}[k]())
    c.append((0, [toks]))
    c.append((1, [["deposit:a:1000000000000", "deposit:a:1000000000000", "deposit:b:1000000000001", "deposit:b:999999999999",
                   "withdraw:a:2000000000000", "audit"]]))
    c.append((1, [["deposit", "deposit:a", "deposit:a:", "deposit:a:0", "deposit:a:-5", "deposit:a:007", "deposit:a:1.5",
                   "deposit:a:1:2", "deposit::5", "deposit:Abc:5", "deposit:abcdefghi:5", "deposit:abcdefgh:5", "audit"]]))
    c.append((1, [["audit:1", "close", "close:a:b", "transfer:a:b", "transfer:a:b:1:2", "pay:a:5", "DEPOSIT:a:5", ":", "withdraw:a",
                   "transfer:a:a:0", "audit:"]]))
    c.append((1, [["deposit:a:5", "deposit:b:5", "transfer:a:a:1", "transfer:a:c:1", "transfer:c:a:1", "withdraw:c:1", "close:c",
                   "transfer:a:b:6"]]))
    c.append((1, [["close:ghost", "withdraw:ghost:1", "audit"]]))
    c.append((1, [["deposit:a:1", "close:a", "close:a", "transfer:a:a:1", "audit"]]))
    return c

def r2_sample():
    return [["deposit:kim:90", "deposit:lee:10", "transfer:kim:lee:40", "withdraw:lee:100", "withdraw:kim:50", "bogus:1",
             "audit", "close:kim", "deposit:mo:0", "audit"]]

# ---------------------------------------------------------------- R3
def r3_run(args):
    state, amt = "new", 0
    out, fees, T, I, U = [], 0, 0, 0, 0
    for i, e in enumerate(args, 1):
        name, _, pay = e.partition(":")
        has = ":" in e
        valid = False
        if name == "pay" and has and re.fullmatch(r"[1-9][0-9]{0,8}", pay):
            valid = True
        elif name in ("pack", "ship", "deliver", "cancel", "refund", "reset") and not has:
            valid = True
        if not valid:
            U += 1; out.append(f"{i}: {e} unknown"); continue
        new, fee = None, 0
        if state == "new" and name == "pay": new, amt = "paid", int(pay)
        elif state == "new" and name == "cancel": new = "cancelled"
        elif state == "paid" and name == "pack": new = "packed"
        elif state == "paid" and name == "cancel": new, fee = "refunded", 0
        elif state == "packed" and name == "ship": new = "shipped"
        elif state == "packed" and name == "cancel": new, fee = "refunded", min(5, amt)
        elif state == "shipped" and name == "deliver": new = "delivered"
        elif state == "delivered" and name == "refund": new, fee = "refunded", min(10, amt)
        elif state in ("cancelled", "refunded") and name == "reset": new = "new"
        if new is None:
            I += 1; out.append(f"{i}: {e} invalid in {state}"); continue
        line = f"{i}: {e} {state} -> {new}"
        if new == "refunded":
            line += f" refund={amt - fee}"
        fees += fee; T += 1
        if new == "new": amt = 0
        state = new
        out.append(line)
    out.append(f"final {state} fees={fees} transitions={T} invalid={I} unknown={U}")
    return "".join(x + "\n" for x in out)

def r3_cases():
    c = []
    c.append((0, [["pay:100", "pack", "ship", "deliver", "refund"]]))
    c.append((0, [["pay:100", "cancel", "reset", "pay:7", "pack", "cancel"]]))
    c.append((0, [["cancel", "reset", "pay:5", "pack", "ship", "deliver"]]))
    c.append((0, [["pay:3", "pack", "cancel", "reset", "pay:50", "pack", "cancel"]]))
    c.append((0, [["pay:8", "pack", "ship", "deliver", "refund", "reset", "pay:999", "pack", "ship", "deliver", "refund"]]))
    c.append((0, [["pay:1"], ["pack", "ship"], ["deliver", "refund", "refund"]]))
    ev = ["pay:20", "pack", "ship", "deliver", "cancel", "refund", "reset", "pay:4"]
    c.append((0, [[rnd.choice(ev) for _ in range(120)]]))
    c.append((0, [["pack", "ship", "deliver", "refund", "reset", "cancel"]]))
    c.append((1, [["pay", "pay:", "pay:0", "pay:-5", "pay:007", "pay:1000000000", "pay:999999999", "pay:1.5", "pay:1:2", "pay:abc"]]))
    c.append((1, [["pack:1", "ship:", "cancel:x", "PAY:5", "Pack", "fly", ":", "reset:", "refund:5", "deliver:0"]]))
    c.append((1, [["pay:5", "pay:6", "pay:x", "pack", "pay:7", "ship", "ship", "deliver", "deliver", "reset", "refund"]]))
    c.append((1, [["pay:2", "pack", "cancel"], ["cancel"], ["pay:12", "pack", "ship", "deliver", "refund", "refund"]]))
    c.append((1, [["pay:9", "cancel", "cancel", "pack", "refund", "reset", "reset"]]))
    c.append((1, [["zzz"]]))
    return c

def r3_sample():
    return [["pay:30", "pack", "pay:5", "cancel", "reset", "wiggle", "pack:1", "pay:12", "pack", "ship", "deliver", "refund"]]

# ---------------------------------------------------------------- R4
def rec(t, p):
    return bytes([t]) + struct.pack(">H", len(p)) + p
HDR = b"\xca\xfe\x01"

def r4_model(blob):
    if len(blob) < 3 or blob[:2] != b"\xca\xfe":
        return "error header\n"
    if blob[2] != 1:
        return "error version\n"
    out, pos, k = [], 3, 0
    while pos < len(blob):
        rem = len(blob) - pos
        if rem < 3:
            out.append(f"trailing {rem}"); break
        t = blob[pos]; n = struct.unpack(">H", blob[pos + 1:pos + 3])[0]
        if rem - 3 < n:
            out.append(f"truncated need={n} have={rem - 3}"); break
        p = blob[pos + 3:pos + 3 + n]
        if t == 1:
            if all(0x20 <= b <= 0x7E for b in p):
                out.append(f"{k} text " + (p[::-1].decode() if n else "(empty)"))
            else:
                out.append(f"{k} text invalid")
        elif t == 2:
            if n % 4: out.append(f"{k} ints badlen")
            else:
                vs = struct.unpack(">%di" % (n // 4), p)
                out.append(f"{k} ints count={len(vs)} sum={sum(vs)}")
        elif t == 3:
            if n != 8: out.append(f"{k} i64 badlen")
            else: out.append(f"{k} i64 {struct.unpack('>q', p)[0]}")
        else:
            out.append(f"{k} unknown type={t} len={n}")
        k += 1; pos += 3 + n
    out.append(f"records {k}")
    return "".join(x + "\n" for x in out)

def ints(*v): return struct.pack(">%di" % len(v), *v)

def r4_cases():
    c = []  # (adv, blob or None for missing)
    c.append((0, HDR + rec(1, b"hello") + rec(1, b"Caiman 2026!")))
    c.append((0, HDR + rec(2, ints(1, 2, 3)) + rec(2, ints(-5, 5)) + rec(2, b"")))
    c.append((0, HDR + rec(3, struct.pack(">q", 42)) + rec(3, struct.pack(">q", -1)) + rec(3, struct.pack(">q", 0))))
    c.append((0, HDR + rec(1, b"") + rec(2, ints(7)) + rec(9, b"xyz") + rec(1, b"end")))
    c.append((0, HDR))
    words = [b"alpha", b"be ta", b"~gamma~", b" ", b"k=v;x"]
    parts = []
    for _ in range(150):
        k = rnd.choice([1, 1, 2, 3])
        if k == 1: parts.append(rec(1, rnd.choice(words)))
        elif k == 2: parts.append(rec(2, ints(*[rnd.randint(-10**9, 10**9) for _ in range(rnd.randint(0, 6))])))
        else: parts.append(rec(3, struct.pack(">q", rnd.randint(-2**62, 2**62))))
    c.append((0, HDR + b"".join(parts)))
    c.append((0, HDR + rec(1, b"a" * 3000 + b"z")))
    # adversarial
    c.append((1, None))
    c.append((1, b""))
    c.append((1, b"\xca\xfe"))
    c.append((1, b"\xca\xfd\x01" + rec(1, b"x")))
    c.append((1, b"\xca\xfe\x02" + rec(1, b"x")))
    c.append((1, HDR + rec(1, b"ok") + b"\x01\x00"))
    c.append((1, HDR + rec(1, b"ok") + b"\x01\x00\x09abc"))
    c.append((1, HDR + rec(2, ints(2**31 - 1, 2**31 - 1, -2**31)) + rec(3, struct.pack(">q", 2**63 - 1)) + rec(3, struct.pack(">q", -2**63))))
    c.append((1, HDR + rec(1, b"bad\x00byte") + rec(1, b"high\xe9") + rec(1, b"\x7f") + rec(1, b"~ ok") + rec(2, b"\x00\x00\x00") + rec(3, b"\x01\x02") + rec(2, b"\x00" * 5)))
    c.append((1, HDR + rec(1, b"q" * 65535) + rec(0, b"") + rec(255, b"\x01")))
    c.append((1, HDR + b"\x01\xff\xff" + b"abc"))
    c.append((1, HDR + b"\x01"))
    return c

def r4_sample():
    return HDR + rec(1, b"stressed") + rec(2, ints(10, -3, 8)) + rec(3, struct.pack(">q", 1 << 40)) + rec(7, b"\x00\x01") + b"\x02\x00"

# ---------------------------------------------------------------- R5
def r5_run(args):
    if len(args) != 3: return "error args\n"
    n, lim, cap = (pint(a) for a in args)
    if n is None or lim is None or cap is None or not (0 <= n <= 2000000 and 0 <= lim and 1 <= cap <= 1000000):
        return "error args\n"
    s = c = 0; reason = "exhausted"
    for k in range(1, n + 1):
        s += k * k; c += 1
        if s > lim:
            reason = "limit"; break
    return f"consumed {c}\nsum {s}\nreason {reason}\ngenerator stopped\nsquarer stopped\n"

def r5_cases():
    c = []
    c.append((0, [["10", "50", "2"]]))
    c.append((0, [["10", "1000", "3"]]))
    c.append((0, [["100", "0", "1"]]))
    c.append((0, [["1", "0", "4"], ["1", "1", "4"], ["2", "5", "1"]]))
    c.append((0, [["1000", "100000", "8"]]))
    c.append((0, [["5", "55", "2"], ["5", "54", "2"]]))
    c.append((0, [["20000", "1000000000", "16"]]))
    c.append((0, [["2000000", "9223372036854775807", "64"]]))
    c.append((0, [["2000000", "1000", "1"]]))
    c.append((1, [["0", "0", "1"], ["0", "100", "5"]]))
    c.append((1, [["-1", "5", "2"], ["5", "-1", "2"], ["5", "5", "0"], ["5", "5", "-3"], ["2000001", "5", "2"], ["5", "5", "1000001"]]))
    c.append((1, [["5", "5"], ["5", "5", "2", "1"], ["a", "5", "2"], ["5", "x", "2"], ["5", "5", "2.5"], ["5", "5", "+2"], ["99999999999999999999", "1", "1"]]))
    c.append((1, [["2000000", "2666668666667000000", "3"], ["2000000", "2666668666667000001", "3"]]))
    c.append((1, [["3", "14", "1"], ["3", "13", "1"], ["3", "15", "1000000"]]))
    return c

def r5_sample():
    return [["8", "30", "2"], ["4", "100", "1"]]

# ---------------------------------------------------------------- R6
def r6_model(text):
    lines = text.split("\n")
    if lines and lines[-1] == "": lines.pop()
    out, rects, bad, total, big = [], 0, 0, 0, 0
    for i, ln in enumerate(lines, 1):
        p = ln.split(" ")
        w = pint(p[0]) if len(p) == 2 else None
        h = pint(p[1]) if len(p) == 2 else None
        if w is None or h is None:
            bad += 1; out.append(f"{i}: bad line"); continue
        a = min(max(w, 0) * max(h, 0), I64MAX)
        rects += 1; total = min(total + a, I64MAX); big = max(big, a)
        out.append(f"{i}: {w}x{h} area={a}")
    out.append(f"rects {rects} bad {bad} total {total} biggest {big}")
    return "".join(x + "\n" for x in out)

def r6_cases():
    c = []  # (adv, text or None)
    c.append((0, "3 4\n10 10\n1 1\n"))
    c.append((0, "0 5\n5 0\n0 0\n7 8\n"))
    c.append((0, "-3 4\n4 -3\n-3 -3\n2 2\n"))
    c.append((0, "100000 100000\n123456789 987654321\n"))
    c.append((0, "5 6"))
    c.append((0, "".join(f"{rnd.randint(-50, 5000)} {rnd.randint(-50, 5000)}\n" for _ in range(100))))
    c.append((0, "9 9\n\n"[:4]))
    c.append((1, None))
    c.append((1, ""))
    c.append((1, "\n"))
    c.append((1, "3037000499 3037000499\n3037000500 3037000500\n"))
    c.append((1, "9223372036854775807 1\n9223372036854775807 2\n1 1\n"))
    c.append((1, "9223372036854775807 9223372036854775807\n9223372036854775807 9223372036854775807\n-9223372036854775808 5\n"))
    c.append((1, "1 2 3\n1\n a 1\n1  2\n 1 2\n1 2 \n+1 2\n1.0 2\n\n3 4\n"))
    c.append((1, "9223372036854775808 1\n1 -9223372036854775809\n-9223372036854775808 -9223372036854775808\n007 -0\n"))
    c.append((1, "3 4\r\n5 6\r\n"))
    return c

def r6_sample():
    return "2 3\n-1 9\nfoo bar\n40000 50000\n3 3 3\n"

# ---------------------------------------------------------------- driver
def clear(p):
    if os.path.isdir(p): shutil.rmtree(p)

def main():
    manifest = []
    argtasks = {"R1": (r1_run, r1_cases, r1_sample), "R2": (r2_run, r2_cases, r2_sample),
                "R3": (r3_run, r3_cases, r3_sample), "R5": (r5_run, r5_cases, r5_sample)}
    for t, (run, cases, sample) in argtasks.items():
        clear(os.path.join(TASKS, t, "sample")); clear(os.path.join(HIDDEN, t))
        runs = sample()
        sd = os.path.join(TASKS, t, "sample")
        put(sd, "steps", "".join(" ".join(r) + "\n" for r in runs)); put(sd, "expected", "".join(run(r) for r in runs))
        cs = cases()
        for n, (adv, rr) in enumerate(cs, 1):
            assert rr != [runs[0]] , "hidden equals sample"
            assert all(a and a.split() == [a] for r in rr for a in r), "token must be non-empty without whitespace (steps are split on whitespace)"
            case(os.path.join(HIDDEN, t), n, {}, [" ".join(r) for r in rr], "".join(run(r) for r in rr))
        manifest.append((t, len(cs), sum(a for a, _ in cs)))
    for t, model, cases, sample, fname in (("R4", r4_model, r4_cases, r4_sample, "input.bin"), ("R6", r6_model, r6_cases, r6_sample, "input.txt")):
        clear(os.path.join(TASKS, t, "sample")); clear(os.path.join(HIDDEN, t))
        sd = os.path.join(TASKS, t, "sample"); s = sample()
        put(sd, fname, s); put(sd, "steps", fname + "\n"); put(sd, "expected", model(s))
        cs = cases()
        for n, (adv, data) in enumerate(cs, 1):
            if data is None:
                case(os.path.join(HIDDEN, t), n, {}, ["missing-" + fname], "error open\n")
            else:
                case(os.path.join(HIDDEN, t), n, {fname: data}, [fname], model(data))
        manifest.append((t, len(cs), sum(a for a, _ in cs)))
    put(HIDDEN, "MANIFEST.txt", "".join(f"{t} cases={n} adversarial={a}\n" for t, n, a in sorted(manifest)))
    for t, n, a in sorted(manifest):
        print(t, "cases", n, "adversarial", a)

if __name__ == "__main__":
    main()
