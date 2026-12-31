#!/usr/bin/env python3
"""Lane 065f generator (Opus review round 6, I2): multi-function tail-call shapes, the class that the round-5 generator
(`gen.py`) could not reach.

Each program has a group of 3 to 5 functions with 1 to 4 parameters (Int always; Bool, Float, Str, `borrow Bytes` in
some), a return of Int, Bool, Float, Str or Unit, and self, mutual and ordinary calls between them, in `if`, `match`
arms, nested blocks, early `return` and after a `try`. Some members are self-loop only (a `goto`), some hold a mutual
musttail, and `main` plus a caller function call the group in non-tail position: the shape that made gcc -O2 inline a
`goto` loop into a musttail function (ICE) or a musttail function into a non-tail call site ("cannot tail-call").

    python3 gen2.py OUTDIR [COUNT=3000] [SEED=1] [--shape=rpairs]     write g0.cm .. g<COUNT-1>.cm

`--shape=rpairs` (lane 065g, default off; the default corpus is byte-identical without it) writes the shape that rule R
leaves inlinable: a pure ring of 2 to 5 members that tail-call only the next member (musttail), where members also call
the next member in non-tail position (a plain call site inside the group), plus the callers outside the group.

`--shape=lhelpers` (lane 065h, default off; the default corpus is byte-identical without it) writes tail-call groups of 1 to
5 members that call plain helpers holding a source `while` loop (counter, Bool flip, Float accumulate, Bytes write), in
arguments, conditions, tail position and through one loop-free helper (`lmid`): the shape that made gcc -O2 inline a loop
helper into a musttail function (ICE).
"""
import os
import random
import sys

RETS = ["Int", "Int", "Bool", "Float", "Unit", "Str"]


LHELPERS = [
    "fn hl0(m: Int): Int { var k = m % 7; var c = 0; while k > 0 { k = k - 1; c = c + k; } c }",
    "fn hl1(m: Int, b: Bool): Bool { var k = m % 5; var c = b; while k > 0 { k = k - 1; c = !c; } c }",
    "fn hl2(m: Int): Float { var k = m % 6; var c = 0.5; while k > 0 { k = k - 1; c = c + 0.25; } c }",
    "fn hl3(m: Int): Int { var w = bytes_new(4); var k = 0; while k < 4 { bytes_set(w, k, 9); k = k + 1; } bytes_len(w) + m % 3 }",
    "fn lmid(m: Int): Int { hl0(m + 1) + hl3(m) }",
]


def gen(rnd, rpairs=False, lh=False):
    k = rnd.randint(1, 5) if lh else rnd.choice([2, 2, 3, 4, 5]) if rpairs else rnd.randint(3, 5)
    names = ["g%d" % i for i in range(k)]
    ret = rnd.choice(RETS)
    extra = rnd.sample(["a: Int", "b: Bool", "x: Float", "s: Str"], rnd.randint(0, 3))
    if rnd.random() < 0.2:
        extra.append("w: borrow Bytes")
    params = ["n: Int"] + extra
    pn = [p.split(":")[0] for p in params]
    has = lambda v: v in pn
    shape = "cycle" if rpairs else rnd.choice(["cycle", "chain", "mixed", "mixed"])
    if lh and shape == "mixed" and k < 2:
        shape = "cycle"
    selfonly = set()
    if shape == "mixed":
        selfonly = set(rnd.sample(range(1, k), rnd.randint(1, k - 1)))

    def targets(i):
        if rpairs:
            return [(i + 1) % k]
        if i in selfonly:
            return [i]
        if shape == "cycle":
            return [i, (i + 1) % k]
        if shape == "chain":
            return [i] + ([i + 1] if i + 1 < k else [])
        return [j for j in range(k) if j not in selfonly or j == i]

    def args(i, j):
        out = []
        dec = rnd.choice(["n - 1", "n - 1", "n - 2"])
        if j > i and rnd.random() < 0.3:
            dec = "n"
        for p in pn:
            if p == "n":
                out.append(dec)
            elif p == "a":
                out.append(rnd.choice(["a + 1", "(a * 3 + n) % 1000", "hh(a % 50)", "a"] + (["hl0(a)", "lmid(a) % 100", "hl3(n)"] if lh else [])))
            elif p == "b":
                out.append(rnd.choice(["!b", "b == (n % 2 == 0)", "b"] + (["hl1(n, b)"] if lh else [])))
            elif p == "x":
                out.append(rnd.choice(["x + 0.5", "x * 0.5 + 1.0", "x"] + (["x + hl2(n)"] if lh else [])))
            elif p == "s":
                out.append(rnd.choice(["s", "s + \"y\""]))
            elif p == "w":
                out.append("w")
        return out

    def call(i):
        j = rnd.choice(targets(i))
        return "%s(%s)" % (names[j], ", ".join(args(i, j)))

    def nontail(i):
        c = call(i)
        if lh and rnd.random() < 0.4:
            h = rnd.choice(["hl0(n)", "hl3(n)", "lmid(n)"])
            hb = rnd.choice(["hl1(n, true)", "hl1(n, n % 2 == 0)"])
            hf = rnd.choice(["hl2(n)", "hl2(n + 1)"])
            return {"Int": "%s + %s" % (h, c), "Bool": "%s == %s" % (hb, c), "Float": "%s + %s" % (hf, c),
                    "Str": c + " + \"z\"", "Unit": "{ %s; hl0(n); }" % c}[ret]
        return {"Int": rnd.choice(["1 + %s", "%s - 1"]) % c, "Bool": "!" + c, "Float": "0.5 + " + c,
                "Str": c + " + \"z\"", "Unit": "{ %s; }" % c}[ret]

    def cond():
        opts = ["n %% %d == %d" % (m, rnd.randrange(m)) for m in [rnd.randint(2, 5)]]
        opts += ["bytes_len(bytes_new(n % 4)) == 2", "hh(n) > 2", "tr(n) > 3"]
        if lh:
            opts += ["hl0(n) > 3", "hl1(n, true)", "hl2(n) > 1.0", "lmid(n) % 2 == 0", "hl3(n) > 5"]
        if has("b"):
            opts.append("b")
        if has("x"):
            opts.append("x > 3.0")
        if has("s"):
            opts.append("len(s) > 3")
        if has("w"):
            opts.append("bytes_len(w) > n % 3")
        return rnd.choice(opts)

    def tail(i, d):
        r = rnd.random()
        if d >= 2 or r < 0.3:
            return call(i) if rnd.random() < (0.6 if rpairs else 0.8) else nontail(i)
        if r < 0.5:
            return "if %s { %s } else { %s }" % (cond(), tail(i, d + 1), tail(i, d + 1))
        if r < 0.68:
            return "match n %% 3 { 0 => %s, 1 => %s, _ => %s }" % (tail(i, d + 1), tail(i, d + 1), tail(i, d + 1))
        if r < 0.8:
            return "{ { %s } }" % tail(i, d + 1)
        if r < 0.9:
            return "{ let t = tr(n); if t == 3 { %s } else { %s } }" % (tail(i, d + 1), tail(i, d + 1))
        return "{ if n %% 997 == 0 { print(n); } %s }" % tail(i, d + 1)

    def base(i):
        v = {"Int": "a + %d" % i if has("a") else "%d" % (i + 1),
             "Bool": "b" if has("b") else "n == 0",
             "Float": "x + 0.25" if has("x") else "1.5",
             "Str": "s" if has("s") else "\"e%d\"" % i,
             "Unit": "print(%d)" % i}[ret]
        if has("s") and ret == "Int":
            v = "len(s) + %d" % i
        return v

    fns = []
    rt = "" if ret == "Unit" else ": " + ret
    for i, nm in enumerate(names):
        stmts = []
        for _ in range(rnd.randint(0, 2)):
            if rnd.random() < 0.6:
                stmts.append("if %s { return %s; }" % (cond(), call(i)))
        fns.append("fn %s(%s)%s { if n <= 0 { %s } else { %s %s } }" % (
            nm, ", ".join(params), rt, base(i), " ".join(stmts), tail(i, 0)))
    if lh:
        fns.extend(LHELPERS)
    fns.append("fn hh(m: Int): Int { if m <= 0 { 0 } else { m % 5 } }")
    fns.append("fn rd(m: Int): Result[String, Int] { if m % 3 == 0 { Err(\"bad\") } else { Ok(m * 2) } }")
    fns.append("fn tr(m: Int): Int { let t = try { let q = rd(m)?; Ok(q + 1) }; match t { Ok(v) => v % 7, Err(e) => 1 } }")
    initv = {"n": None, "a": str(rnd.randint(0, 9)), "b": rnd.choice(["true", "false"]), "x": "1.0",
             "s": "\"ab\"", "w": "bb"}

    def entry(nv, g="g0"):
        return "%s(%s)" % (g, ", ".join(nv if p == "n" else initv[p] for p in pn))

    # Callers in non-tail position: the inlining trigger. `cl` calls the group and keeps working after the call.
    j = rnd.randrange(k)
    if ret == "Unit":
        cl = "fn cl(n: Int, bb: borrow Bytes) { %s; print(\"c\"); %s; }" % (entry("n", names[j]), entry("n / 2", names[rnd.randrange(k)]))
        use = lambda nv, g="g0": "%s; print(\"u\");" % entry(nv, g)
        clcall = lambda nv: "cl(%s, bb); print(\"u\");" % nv
    else:
        comb = {"Int": "%s + %s", "Bool": "%s == %s", "Float": "%s + %s", "Str": "%s + %s"}[ret]
        cl = "fn cl(n: Int, bb: borrow Bytes): %s { %s }" % (ret, comb % (entry("n", names[j]), entry("n / 2", names[rnd.randrange(k)])))
        use = lambda nv, g="g0": "print(%s);" % entry(nv, g)
        clcall = lambda nv: "print(cl(%s, bb));" % nv
    fns.append(cl)
    body = ["let bb = bytes_new(rnd_len);"]
    for nv in [str(rnd.randint(0, 6)), str(rnd.randint(100, 3000))]:
        body.append(use(nv, names[rnd.randrange(k)]))
        body.append(clcall(nv))
    body[0] = "let bb = bytes_new(%d);" % rnd.randint(0, 4)
    return "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\n" + "\n".join(fns) + "\npub fn main() { %s }\n" % " ".join(body)


if __name__ == "__main__":
    rpairs = "--shape=rpairs" in sys.argv[1:]
    lh = "--shape=lhelpers" in sys.argv[1:]
    argv = [a for a in sys.argv if not a.startswith("--shape=")]
    out = argv[1]
    count = int(argv[2]) if len(argv) > 2 else 3000
    rnd = random.Random(int(argv[3]) if len(argv) > 3 else 1)
    os.makedirs(out, exist_ok=True)
    for t in range(count):
        with open("%s/g%d.cm" % (out, t), "w") as f:
            f.write(gen(rnd, rpairs, lh))
