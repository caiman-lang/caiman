#!/usr/bin/env python3
"""Lane 028: generates the visible samples (lanes/done/028-tasks/Tn/sample) and the hidden cases
(lanes/done/028-hidden/Tn/caseNN) with reference outputs computed in Python. Deterministic (fixed seed).
A case dir holds: input files, `steps` (one line of arguments per run, paths relative to the case dir),
and `expected` (the concatenated stdout of all steps). Usage: python3 tools/blind/gen.py"""
import json, os, random, shutil, struct, sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
TASKS = os.path.join(ROOT, "lanes/done/028-tasks")
HIDDEN = os.path.join(ROOT, "lanes/done/028-hidden")
rnd = random.Random(28)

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

# ---- T1 framed-record parser
def t1_ref(blob):
    out, pos, i = [], 0, 0
    while True:
        if len(blob) - pos >= 4:
            n = struct.unpack(">I", blob[pos:pos + 4])[0]
            if len(blob) - pos - 4 >= n:
                out.append(f"{i} {n} {blob[pos + 4:pos + 4 + n].decode()}")
                pos += 4 + n; i += 1
                continue
        break
    if pos < len(blob):
        out.append(f"partial {len(blob) - pos}")
    out.append(f"records {i}")
    return "\n".join(out) + "\n"

def frames(payloads, tail=b""):
    return b"".join(struct.pack(">I", len(p)) + p for p in payloads) + tail

def t1_all():
    words = ["alpha", "beta", "gamma=1", "k:v", "hello world", "x", "", "zz top", "0123456789" * 30]
    cases = {
        1: frames([b"hello", b"world"]),
        2: b"",
        3: frames([b"a"]) + b"\x00\x00",
        4: frames([b"first", b"", b"third record"], struct.pack(">I", 10) + b"abc"),
        5: frames([w.encode() for w in rnd.choices(words, k=200)]),
        6: frames([b"only"], b"\x00"),
        7: frames([b"z" * 70000, b"after"]),
    }
    return cases

# ---- T2 JSON -> framed ETL
def t2_ref(text):
    try:
        arr = json.loads(text)
        assert isinstance(arr, list) and all(isinstance(o, dict) for o in arr)
    except Exception:
        return "invalid\n"
    kept, blob = [], b""
    for o in arr:
        if isinstance(o.get("id"), int) and isinstance(o.get("name"), str) and isinstance(o.get("score"), int) \
                and not isinstance(o.get("score"), bool) and o["score"] >= 50:
            body = f"{o['id']},{o['name']},{o['score']}".encode()
            blob += struct.pack(">I", len(body)) + body
            kept.append(o)
    out = "".join(f"{o['id']}|{o['name']}|{o['score']}\n" for o in kept)
    out += f"kept {len(kept)} of {len(arr)}\nbytes {len(blob)}\n"
    return out

def t2_all():
    big = [{"id": i, "name": f"user{i}", "score": rnd.randint(0, 100), "tags": ["a", "b"][: i % 3]} for i in range(1, 121)]
    return {
        1: ('[{"id":1,"name":"ann","score":90},{"id":2,"name":"bob","score":10},{"id":3,"name":"cy","score":50}]'),
        2: ('[ {"score": 77, "name": "say \\"hi\\"", "id": 5, "extra": {"k": [1,2,3]}},\n {"id": 6, "name": "back\\\\slash", "score": 51} ]'),
        3: '[]',
        4: '[{"id":1,"name":"a","score":60},{"id":2,"name":"missing score"},{"name":"no id","score":99},{"id":4,"name":"ok","score":50}]',
        5: json.dumps(big, indent=1),
        6: '[{"id":1,"name":"caf\\u00e9","score":88}]',
        7: '[{"id":1,"name":"x","score":60},',
        8: '{"id":1}',
        9: '  [\n\t{"id": -4, "name": "neg", "score": 100}, {"id": 12345678901, "name": "big", "score": 50}]\n',
    }

# ---- T3 producer/consumer: expected is arithmetic
def t3_ref(n):
    return f"sum {n * (n + 1) // 2}\ncount {n}\nproducer stopped\n"

# ---- T4 key-value log
def kv_run(state, cmds):
    """state = {'log': [(op,key,val)]}; returns output lines. A run replays state['log'] first."""
    log = state["log"]
    idx = {}
    for op, k, v in log:
        if op == "S": idx[k] = v
        else: idx.pop(k, None)
    out = []
    for line in cmds:
        parts = line.split(" ", 2)
        c = parts[0]
        if c == "SET" and len(parts) == 3 and parts[1]:
            log.append(("S", parts[1], parts[2])); idx[parts[1]] = parts[2]; out.append("ok")
        elif c == "GET" and len(parts) == 2:
            out.append(idx.get(parts[1], "(nil)"))
        elif c == "DEL" and len(parts) == 2:
            if parts[1] in idx:
                log.append(("D", parts[1], "")); del idx[parts[1]]; out.append("1")
            else:
                out.append("0")
        elif c == "COUNT" and len(parts) == 1:
            out.append(str(len(idx)))
        elif c == "RECORDS" and len(parts) == 1:
            out.append(str(len(log)))
        elif c == "COMPACT" and len(parts) == 1:
            first = []
            seen = set()
            for k in idx:  # any order is fine for the program; the log length is what is observable
                first.append(("S", k, idx[k]))
            state["log"] = log = first
            out.append(f"compacted {len(log)}")
        else:
            out.append("error")
    return out

def t4_all():
    runs = {
        1: [["SET a 1", "SET b two words", "GET a", "GET b", "GET c", "COUNT", "RECORDS"]],
        2: [["SET k v1", "SET k v2", "SET k v3", "GET k", "RECORDS", "COUNT", "DEL k", "DEL k", "GET k", "COUNT", "RECORDS", "COMPACT", "RECORDS"]],
        3: [["SET x 10", "SET y 20", "DEL x"], ["GET x", "GET y", "COUNT", "RECORDS", "SET z 30"], ["COUNT", "GET z", "COMPACT", "RECORDS", "GET y"], ["COUNT", "GET y", "GET z"]],
        4: [["SET", "SET a", "GET", "FOO bar", "COUNT extra", "", "get a", "SET a  spaced  value ", "GET a"]],
        5: [[f"SET key{i % 40} value-{i}" for i in range(300)] + [f"DEL key{i}" for i in range(0, 40, 3)] + ["COUNT", "RECORDS", "GET key7", "GET key9", "COMPACT", "RECORDS", "COUNT", "GET key39"], ["COUNT", "RECORDS", "GET key7"]],
        6: [[], ["COUNT", "RECORDS"]],
    }
    return runs

# ---- T5 packaged program
CATALOG = {1: ("pen", 150), 2: ("notebook", 425), 3: ("stapler", 1299), 4: ("tape", 275), 5: ("folder", 99)}

def t5_ref(lines):
    out, sub = [], 0
    for line in lines:
        code, qty = (int(x) for x in line.split())
        if code not in CATALOG:
            out.append(f"unknown code {code}"); continue
        name, price = CATALOG[code]
        cents = price * qty
        if qty >= 10:
            cents -= cents // 10
        out.append(f"{name} x {qty} = {cents}")
        sub += cents
    tax = sub * 8 // 100
    out += [f"subtotal {sub}", f"tax {tax}", f"total {sub + tax}"]
    return "\n".join(out) + "\n"

def t5_all():
    return {
        1: ["1 3", "2 1"],
        2: ["5 10", "3 2", "4 9", "2 25"],
        3: [],
        4: ["9 1", "0 5", "1 1", "-2 3"],
        5: ["1 100", "2 100", "3 100", "4 100", "5 100", "3 10", "3 9"],
    }

def main():
    for d in (TASKS, HIDDEN):
        for t in os.listdir(d) if os.path.isdir(d) else []:
            p = os.path.join(d, t)
            if os.path.isdir(p):
                for sub in ("sample", ) if d == TASKS else (".",):
                    q = os.path.join(p, sub)
                    if os.path.isdir(q) and (d == HIDDEN or sub == "sample"):
                        shutil.rmtree(q)
    # samples (visible): distinct from hidden
    s = os.path.join(TASKS, "T1", "sample")
    blob = frames([b"temp=21", b"humidity=40", b"x"], b"\x00\x00\x00\x09ab")
    put(s, "input.bin", blob); put(s, "steps", "input.bin\n"); put(s, "expected", t1_ref(blob))
    s = os.path.join(TASKS, "T2", "sample")
    txt = '[{"id": 10, "name": "dee", "score": 75}, {"id": 11, "name": "eli \\"e\\"", "score": 49}, {"id": 12, "name": "fay", "score": 50, "tags": ["x"]}]'
    put(s, "input.json", txt); put(s, "steps", "input.json\n"); put(s, "expected", t2_ref(txt))
    s = os.path.join(TASKS, "T3", "sample")
    put(s, "steps", "7\n"); put(s, "expected", t3_ref(7))
    s = os.path.join(TASKS, "T4", "sample")
    st = {"log": []}
    cm1 = ["SET alpha 1", "SET beta hello there", "GET beta", "DEL alpha", "COUNT", "RECORDS"]
    cm2 = ["GET alpha", "GET beta", "COMPACT", "RECORDS"]
    o = kv_run(st, cm1) + kv_run(st, cm2)
    put(s, "run1.txt", "\n".join(cm1) + "\n"); put(s, "run2.txt", "\n".join(cm2) + "\n")
    put(s, "steps", "run1.txt sample.log\nrun2.txt sample.log\n"); put(s, "expected", "\n".join(o) + "\n")
    s = os.path.join(TASKS, "T5", "sample")
    lines = ["2 2", "1 12", "7 1"]
    put(s, "order.txt", "\n".join(lines) + "\n"); put(s, "steps", "order.txt\n"); put(s, "expected", t5_ref(lines))
    # hidden
    b = os.path.join(HIDDEN, "T1")
    for n, blob in t1_all().items():
        case(b, n, {"input.bin": blob}, ["input.bin"], t1_ref(blob))
    case(b, 8, {}, ["does-not-exist.bin"], "error cannot read\n")
    b = os.path.join(HIDDEN, "T2")
    for n, txt in t2_all().items():
        case(b, n, {"input.json": txt}, ["input.json"], t2_ref(txt))
    b = os.path.join(HIDDEN, "T3")
    for n, k in enumerate([0, 1, 5, 100, 5000, 20000], 1):
        case(b, n, {}, [str(k)], t3_ref(k))
    b = os.path.join(HIDDEN, "T4")
    for n, runs in t4_all().items():
        st = {"log": []}; files = {}; steps = []; out = []
        for r, cmds in enumerate(runs, 1):
            files[f"run{r}.txt"] = "".join(c + "\n" for c in cmds)
            steps.append(f"run{r}.txt kv.log")
            out += kv_run(st, cmds)
        case(b, n, files, steps, "".join(x + "\n" for x in out))
    b = os.path.join(HIDDEN, "T5")
    for n, lines in t5_all().items():
        case(b, n, {"order.txt": "".join(l + "\n" for l in lines)}, ["order.txt"], t5_ref(lines))
    print("generated")

if __name__ == "__main__":
    main()
