#!/usr/bin/env python3
"""Surface 1 (lane 068): hostile .cm source into the compiler and the interpreter.

    python3 tools/security/fuzz_front.py [--count N] [--seed S] [--jobs J] [--out DIR] [--budget SECONDS]

Structure-aware mutation of the seed corpus (tests/programs, examples, repros_065, repros_035, fuzz_corpus) plus
generated hostile shapes (deep nesting, huge literals, long names, NULs, invalid UTF-8, unterminated tokens). Each input
runs through `--emit-c` (lexer, parser, checker, MIR, cgen) and, for one input in four, through the interpreter with a
short limit. Classes: panic (Rust panic), signal (SIGSEGV, SIGABRT, stack overflow), oom (allocation failure or address
space limit), hang (compile step over the time limit), run-timeout (interpreter, informational: a valid program may loop).
Findings are saved to OUT/findings/ with the input and the class. Python 3 standard library only.
"""
import shutil, argparse, concurrent.futures as cf, hashlib, json, os, random, re, resource, subprocess, sys, tempfile, time

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
BIN = os.environ.get("CAIMAN_BIN", os.path.join(ROOT, "prototype", "target", "release", "caiman-proto"))
SEED_DIRS = ["prototype/tests/programs", "examples", "prototype/tests/repros_065", "prototype/tests/repros_035",
             "prototype/tests/fuzz_corpus", "prototype/tests/arena_r10_repros", "prototype/tests/t3_review_repros"]
COMPILE_LIMIT = 20       # seconds per --emit-c
RUN_LIMIT = 5            # seconds per interpreter run
MEM_LIMIT = 4 << 30      # address space per child


def limits():
    resource.setrlimit(resource.RLIMIT_AS, (MEM_LIMIT, MEM_LIMIT))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def seeds(gen_n=0, tmp=None):
    out = []
    for g in range(1, gen_n + 1):                       # lane 026 generator: valid, typed, feature-rich programs
        d = os.path.join(tmp, "g%d" % g)
        subprocess.run([sys.executable, os.path.join(ROOT, "tools", "fuzz", "gen.py"), str(g), "-o", d], capture_output=True)
        for dp, _, fs in os.walk(d):
            for f in fs:
                if f.endswith(".cm"):
                    out.append(open(os.path.join(dp, f), "rb").read())
    for d in SEED_DIRS:
        for dp, _, fs in os.walk(os.path.join(ROOT, d)):
            for f in fs:
                if f.endswith(".cm"):
                    p = os.path.join(dp, f)
                    if os.path.getsize(p) < 60000:
                        out.append(open(p, "rb").read())
    return out


TOKENS = [b"fn", b"let", b"var", b"unique", b"borrow", b"match", b"if", b"else", b"while", b"for", b"return", b"struct",
          b"enum", b"trait", b"impl", b"with", b"own", b"arena", b"spawn", b"join", b"{", b"}", b"(", b")", b"[", b"]", b";",
          b",", b"::", b"=>", b"->", b"?", b"..", b"0", b"-1", b"99999999999999999999999", b"\"", b"'", b"//", b"/*", b"\\",
          b"Bytes", b"Int", b"Str", b"Vec", b"Channel", b"Result", b"Option", b"dyn", b"is", b"musttail", b"goto"]


def hostile(rng):
    n = rng.choice([100, 1000, 10000, 100000, 1000000])
    k = rng.randrange(14)
    if k == 0: return b"fn main() { let x = " + b"(" * n + b"1" + b")" * n + b"; }\n"
    if k == 1: return b"fn main() { " + b"{ " * n + b"}" * n + b" }\n"
    if k == 2: return b"fn main() { let x = " + b"1 + " * n + b"1; }\n"
    if k == 3: return b"fn main() { let x = " + b"-" * n + b"1; }\n"
    if k == 4: return b"fn " + b"a" * n + b"() {}\nfn main() { " + b"a" * n + b"(); }\n"
    if k == 5: return b"fn main() { let x = " + b"9" * n + b"; }\n"
    if k == 6: return b"fn main() { let s = \"" + b"a" * n + b"\n"
    if k == 7: return b"fn main() { " + b"\x00" * min(n, 5000) + b" }\n"
    if k == 8: return b"fn main() { let s = \"\xff\xfe\xc0\x80\xed\xa0\x80\"; }\n"
    if k == 9: return b"fn main() { " + b"if true { " * n + b"} " * n + b"}\n"
    if k == 10: return b"fn main() { " + b"match 1 { 1 => " * n + b"1" + b", _ => 0 }" * n + b" }\n"
    if k == 11: return b"fn main() { let x = [" + b"[" * n + b"]" * n + b"]; }\n"
    if k == 12: return b"".join(b"fn f%d() { f%d(); }\n" % (i, i + 1) for i in range(min(n, 20000))) + b"fn main() { f0(); }\n"
    return b"struct S { " + b"a: S, " * min(n, 5000) + b"}\nfn main() {}\n"


def mutate(rng, pool):
    src = bytearray(rng.choice(pool))
    for _ in range(rng.choice([1, 1, 2, 3, 5, 8])):
        if not src:
            src = bytearray(rng.choice(pool)); continue
        k = rng.randrange(11)
        i = rng.randrange(len(src))
        if k == 0: src[i] ^= 1 << rng.randrange(8)
        elif k == 1: src[i] = rng.randrange(256)
        elif k == 2: del src[i:i + rng.choice([1, 2, 8, 40, 200])]
        elif k == 3: src[i:i] = rng.choice(TOKENS) + b" "
        elif k == 4: src = src[:i]                                   # truncate
        elif k == 5:                                                 # duplicate a slice
            j = min(len(src), i + rng.choice([5, 40, 300])); src[i:i] = src[i:j] * rng.choice([2, 5, 50])
        elif k == 6:                                                 # splice from another seed
            o = rng.choice(pool); a = rng.randrange(len(o)); src[i:i] = o[a:a + rng.choice([20, 200, 1000])]
        elif k == 7:                                                 # swap a token for another
            m = list(re.finditer(rb"[A-Za-z_][A-Za-z_0-9]*|[0-9]+", bytes(src)))
            if m:
                t = rng.choice(m); src[t.start():t.end()] = rng.choice(TOKENS)
        elif k >= 9:                                                 # identifier confusion: a name from the same file
            ids = re.findall(rb"[A-Za-z_][A-Za-z_0-9]*", bytes(src))
            m = list(re.finditer(rb"[A-Za-z_][A-Za-z_0-9]*", bytes(src)))
            if ids and m:
                t = rng.choice(m); src[t.start():t.end()] = rng.choice(ids)
        else: src[i:i] = rng.choice([b"\x00", b"\xff", b"\r\n", b"\t", b"\xe2\x80\xae", b"\\u{110000}"])
    return bytes(src)


def classify(rc, err, timed_out, what):
    e = err.decode("utf-8", "replace")
    if timed_out:
        return "hang" if what == "compile" else "run-timeout"
    if "panicked at" in e or rc == 101:
        return "panic"
    if "memory allocation of" in e or "capacity overflow" in e or "out of memory" in e.lower():
        return "oom"
    if rc is not None and rc < 0:
        return "signal(%d)" % -rc
    if "has overflowed its stack" in e or rc in (134, 139):
        return "signal(stack)"
    return None


def sig(cls, err):
    e = err.decode("utf-8", "replace")
    m = re.search(r"panicked at ([^\n]*)", e)
    e = re.sub(r"thread .main. \(\d+\)", "thread main", e)
    return cls + ":" + (re.sub(r"\d+", "N", m.group(1)) if m else e[:60].replace("\n", " "))


def run_one(idx, data, tmp, interp):
    f = os.path.join(tmp, "in%d.cm" % idx)
    open(f, "wb").write(data)
    res = []
    jobs = [("compile", [BIN, "--emit-c", f, "-o", os.path.join(tmp, "o%d.c" % idx)], COMPILE_LIMIT)]
    if interp:
        jobs.append(("run", [BIN, f], RUN_LIMIT))
    for what, cmd, lim in jobs:
        try:
            p = subprocess.run(cmd, capture_output=True, timeout=lim, preexec_fn=limits, env=dict(os.environ, CAIMAN_TRACE="off"))
            cls = classify(p.returncode, p.stderr, False, what)
            err = p.stderr
        except subprocess.TimeoutExpired as ex:
            cls, err = classify(None, ex.stderr or b"", True, what), ex.stderr or b""
        if cls:
            res.append((what, cls, sig(cls, err), err[-400:]))
    for x in ("o%d.c" % idx,):
        try: os.unlink(os.path.join(tmp, x))
        except OSError: pass
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--count", type=int, default=3000)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--gen", type=int, default=150, help="programs from tools/fuzz/gen.py added to the seeds")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--budget", type=int, default=1800, help="wall seconds; stops early")
    ap.add_argument("--out", default=os.path.join(ROOT, "scratch", "l068", "front"))
    a = ap.parse_args()
    rng = random.Random(a.seed)
    os.makedirs(os.path.join(a.out, "findings"), exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="fz", dir=a.out)
    pool = seeds(a.gen, tmp)
    print("fuzz_front: seeds=%d count=%d seed=%d jobs=%d budget=%ds bin=%s" % (len(pool), a.count, a.seed, a.jobs, a.budget, BIN), flush=True)
    inputs = []
    for i in range(a.count):
        inputs.append(hostile(rng) if i % 10 == 0 else mutate(rng, pool))
    t0 = time.time(); tally = {}; sigs = {}; done = 0
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        futs = {}
        it = iter(enumerate(inputs))
        def feed():
            try:
                i, d = next(it)
            except StopIteration:
                return False
            futs[ex.submit(run_one, i, d, tmp, i % 4 == 0)] = (i, d); return True
        for _ in range(a.jobs * 2): feed()
        while futs:
            for fu in cf.as_completed(list(futs)):
                i, d = futs.pop(fu); done += 1
                for what, cls, s, err in fu.result():
                    tally[cls] = tally.get(cls, 0) + 1
                    if cls != "run-timeout" and s not in sigs:
                        sigs[s] = i
                        h = hashlib.sha1(d).hexdigest()[:10]
                        open(os.path.join(a.out, "findings", "%s_%s.cm" % (cls.replace("(", "").replace(")", ""), h)), "wb").write(d)
                        open(os.path.join(a.out, "findings", "%s_%s.txt" % (cls.replace("(", "").replace(")", ""), h)), "w").write("%s\n%s\n%s" % (what, s, err.decode("utf-8", "replace")))
                if time.time() - t0 < a.budget: feed()
                if done % 200 == 0: print("  %d done, %s" % (done, tally), flush=True)
                break
    print(json.dumps({"inputs_run": done, "seconds": round(time.time() - t0), "classes": tally, "distinct": len(sigs), "signatures": sorted(sigs)}, indent=1))
    try:
        shutil.rmtree(tmp)
    except OSError: pass
    return 1 if any(k != "run-timeout" for k in tally) else 0


if __name__ == "__main__":
    sys.exit(main())
