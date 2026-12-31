#!/usr/bin/env python3
"""The stub compiler of the tests of tools/own_grid (lane 575): it plays the compiler, gcc and the built program for scripted cells.

Three modes, one per command line the runner uses:
  stub.py compiler SIDE ARGS..   what `BIN ARGS..` does (interpreter, --run-mir, --emit-c [--from-mir], --emit-mir)
  stub.py gcc ARGS..             what `gcc ARGS..` does: reads the stub C text, writes a "built program" (a Python script)
  the built program              prints what the cell's script says, as the real program would (stdout, stderr, exit status)

The script is a JSON file named by $OWN_GRID_STUB: {"cells": {CELL_ID: {"base": B, "head": H}}, "all": {"base": B, "head": H}}.
A behaviour (B or H) is a dict, every key optional (a cell that is not scripted is clean on both sides):
  (spec key "unmatched": {"base": B, "head": H} is the behaviour of a single-cell program that no scripted cell writes)
  chk          "E0104": the checker refuses (the interpreter, --run-mir and --emit-c exit 1 with `error[E0104]`)
  ref_delta    added to the interpreter's printed number (the reference changes between the sides)
  mir          "nl" (exit 2, not lowered to MIR yet), "verify" (exit 3), "wrong" (a wrong number), "crash" (SIGSEGV)
  emit         "refuse": --emit-c exits 1 (`cgen: unsupported`);  mirc: "refuse" or "differs" for --emit-c --from-mir
  c_tag        a string written into the emitted C: sides with another tag emit other text (the cell is then affected)
  c            what the built program does: {"report": "heap-use-after-free" | "ubsan", "builds": "G" | "F" | "both",
               "leak": N (live grows by N a turn: live = 6 + N * count), "live": [at a, at b], "wrong": true, "exit": N,
               "hang": true, "signal": true, "werr": true (gcc fails under -Werror, naming the cell's source line),
               "cc_fail": true, "only_batch": true (the behaviour applies only to a batch program)}
The count of a program is 200 for `a`, 400 for `b` (arg(0) of a standalone program, arg(1) of a batch program) and else the
literal of `let n = N;`. The reference prints the count. $OWN_GRID_STUB_LOG, when set, gets one JSON line per emit and gcc call.
"""
import sys
sys.dont_write_bytecode = True
import json, os, re, signal, stat, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
COUNT = {"a": 200, "b": 400}


def _spec():
    return json.load(open(os.environ["OWN_GRID_STUB"]))


def _log(rec):
    p = os.environ.get("OWN_GRID_STUB_LOG")
    if p:
        with open(p, "a") as f:
            f.write(json.dumps(rec, sort_keys=True) + "\n")


def behaviour(spec, side, cid):
    b = dict(spec.get("all", {}).get(side, {}))
    b.update(spec.get("cells", {}).get(cid, {}).get(side, {}))
    return b


def _norm(t):
    return re.sub(r"let n = [^;]*;", "let n = N;", t)


def identify(text, spec):
    """-> {k: cell id} for the scripted cells whose program is, or is inside, this text (k = 0 for a single-cell program)."""
    import gen
    found = {}
    ids = list(spec.get("cells", {}))
    if "fn c0(n: Int)" in text:
        lines = set(text.split("\n"))
        for cid in ids:
            c = gen.parse_id(cid)
            for k in range(60):
                if ("fn c%d(n: Int)" % k) not in text:
                    break
                if all(f in lines for f in gen.cell_fns(c, k)[1]):
                    found[k] = cid
                    break
        return found
    nt = _norm(text)
    for cid in ids:
        if _norm(gen.program(gen.parse_id(cid))) == nt:
            found[0] = cid
            return found
    return found


def _mode(text):
    if "fn c0(n: Int)" in text:
        return "batch"
    m = re.search(r"let n = ([^;]*);", text)
    if m and 'arg(0) == "b"' in m.group(1):
        return "argform"
    return "literal"


def _literal(text):
    m = re.search(r"let n = (\d+);", text)
    return int(m.group(1)) if m else 5


def _split_args(argv):
    """-> (flags, program path, program args, -o value)"""
    prog, out, rest, flags, i = None, None, [], [], 0
    while i < len(argv):
        a = argv[i]
        if a == "-o":
            out = argv[i + 1]
            i += 2
            continue
        if prog is None and a.endswith(".cm"):
            prog = a
        elif prog is not None:
            rest.append(a)
        else:
            flags.append(a)
        i += 1
    return flags, prog, rest, out


def _count(mode, text, pargs):
    if mode == "batch":
        return COUNT.get(pargs[1] if len(pargs) > 1 else "", 5)
    if mode == "argform":
        return COUNT.get(pargs[0] if pargs else "", 5)
    return _literal(text)


def compiler(side, argv):
    spec = _spec()
    flags, prog, pargs, out = _split_args(argv)
    text = open(prog).read()
    mode = _mode(text)
    cells = identify(text, spec)
    beh = {k: behaviour(spec, side, c) for k, c in cells.items()}
    if not cells and mode != "batch" and spec.get("unmatched"):
        beh = {0: dict(spec["unmatched"].get(side, {}))}   # a program no scripted cell writes
    count = _count(mode, text, pargs)
    # a batch run (interpreter or MIR executor) picks the cell from arg(0)
    sel = 0
    if mode == "batch" and pargs and re.fullmatch(r"c\d+", pargs[0]):
        sel = int(pargs[0][1:])
    b = beh.get(sel, {})
    chk = next((x.get("chk") for x in beh.values() if x.get("chk")), None) if mode != "batch" else b.get("chk")
    if chk:
        sys.stderr.write("error[%s]: stub refusal\n" % chk)
        return 1
    if "--emit-c" in flags:
        _log(dict(op="emit", side=side, prog=os.path.basename(prog), mode=mode, from_mir="--from-mir" in flags,
                  ncells=len(re.findall(r"(?m)^fn c\d+\(n: Int\)", text)), cells=sorted(cells.values())))
        if any(x.get("emit") == "refuse" for x in beh.values()):
            sys.stderr.write("cgen: unsupported: stub node type\n")
            return 1
        if "--from-mir" in flags:
            if "arg(" in text:
                sys.stderr.write("mir-emit: unsupported: builtin:arg\n")
                return 1
            if any(x.get("mirc") == "refuse" for x in beh.values()):
                sys.stderr.write("mir-emit: unsupported: local:type:stub\n")
                return 1
        tags = [x.get("c_tag", "same") + (x.get("mirc_tag", "") if "--from-mir" in flags else "") +
                ("+differs" if "--from-mir" in flags and x.get("mirc") == "differs" else "") for _, x in sorted(beh.items())]
        lines = {}
        for k in range(60):
            for i, l in enumerate(text.split("\n")):
                if l.startswith("fn c%d(n: Int)" % k):
                    lines[k] = i + 1
                    break
        state = dict(mode=mode, n=_literal(text), prog=os.path.abspath(prog), lines=lines,
                     cells={str(k): x.get("c", {}) for k, x in beh.items()})
        with open(out, "w") as f:
            f.write("/* stub C of %s */\n/* tags: %s */\n#line 1 \"%s\"\n/* STUB %s */\n" % ("mirc" if "--from-mir" in flags else "astc",
                                                                                  tags, os.path.abspath(prog), json.dumps(state)))
            f.write("/* std %s */\n" % os.environ.get("CAIMAN_STD_ROOT", ""))
        return 0
    if "--emit-mir" in flags:
        sys.stdout.write("mir stub %s\n" % [x.get("c_tag", "same") for _, x in sorted(beh.items())])
        return 0
    if "--run-mir" in flags:
        m = b.get("mir")
        if m == "nl":
            sys.stderr.write("error: stub is not lowered to MIR yet\n")
            return 2
        if m == "verify":
            sys.stderr.write("mir verify: stub\n")
            return 3
        if m == "crash":
            os.kill(os.getpid(), signal.SIGSEGV)
        if m == "wrong":
            sys.stdout.write("%d\n" % -1)
            return 0
    elif flags:
        sys.stderr.write("stub: unknown flags %r\n" % flags)
        return 64
    sys.stdout.write("%d\n" % (count + b.get("ref_delta", 0)))
    return 0


def gcc(argv):
    _log(dict(op="gcc", args=[a for a in argv if not a.endswith(".c") and "/" not in a]))
    out = argv[argv.index("-o") + 1]
    cfile = next(a for a in argv if a.endswith(".c"))
    text = open(cfile).read()
    st = json.loads(re.search(r"/\* STUB (.*) \*/", text).group(1))
    werror = "-Werror" in argv
    bad = [int(k) for k, c in st["cells"].items() if c.get("werr")]
    if werror and bad:
        for k in sorted(bad):
            sys.stderr.write("%s:%d:1: error: 'memset' offset [0, 15] is out of the bounds [0, 0] [-Werror=array-bounds=]\n" %
                             (st["prog"], st["lines"].get(str(k), st["lines"].get(k, 1))))
        return 1
    if any(c.get("cc_fail") for c in st["cells"].values()):
        sys.stderr.write("cc1: error: stub failure\n")
        return 1
    flags = set(argv)
    st["build"] = "G" if "-DRT_FRAME_POISON" in flags else "F"
    st["flags_ok"] = ("-fsanitize=address,undefined" in flags and "-fno-sanitize-recover=all" in flags)
    with open(out, "w") as f:
        f.write("#!%s\nimport sys\nsys.dont_write_bytecode = True\nsys.path.insert(0, %r)\nimport stub\nstub.exe_main(%r, sys.argv[1:])\n" %
                (sys.executable, HERE, st))
    os.chmod(out, os.stat(out).st_mode | stat.S_IXUSR)
    return 0


def exe_main(st, argv):
    if os.environ.get("CAIMAN_STATS") != "1" or "detect_leaks=1" not in os.environ.get("ASAN_OPTIONS", ""):
        sys.stderr.write("stub: the run lacks CAIMAN_STATS=1 or ASAN_OPTIONS=detect_leaks=1\n")
        sys.exit(99)
    mode = st["mode"]
    if mode == "batch":
        k, count = int(argv[0][1:]), COUNT.get(argv[1] if len(argv) > 1 else "", 5)
    elif mode == "argform":
        k, count = 0, COUNT.get(argv[0] if argv else "", 5)
    else:
        k, count = 0, st["n"]
    c = dict(st["cells"].get(str(k), {}))
    if c.get("only_batch") and mode != "batch":
        c = {}
    build = st["build"]
    if c.get("hang"):
        time.sleep(3600)
    if c.get("signal"):
        os.kill(os.getpid(), signal.SIGSEGV)
    sys.stdout.write("%d\n" % (-1 if c.get("wrong") else count))
    sys.stdout.flush()
    live = 6 + c.get("leak", 0) * count
    if "live" in c:
        live = c["live"][0 if count == 200 else 1]
    if build == "G":
        live += 1000   # the arena guard keeps blocks live: live counts are read from build F
    sys.stderr.write("stats: allocs=%d frees=%d live=%d bytes_new=0\n" % (live + 4, 4, live))
    rep = c.get("report")
    if rep and c.get("builds", "both") in ("both", build):
        if rep == "ubsan":
            sys.stderr.write("stub.c:1:1: runtime error: signed integer overflow\n")
        else:
            sys.stderr.write("==1==ERROR: AddressSanitizer: %s on address 0x1 at pc 0x2\nSUMMARY: AddressSanitizer: %s\n" % (rep, rep))
        sys.exit(1)
    sys.exit(c.get("exit", 0))


def make_bins(d):
    """Writes the three commands the runner takes (--base-bin, --head-bin, --cc) and two empty std roots into directory d."""
    os.makedirs(d, exist_ok=True)
    me = os.path.join(HERE, "stub.py")
    paths = {}
    for name, args in (("base_bin", "compiler base"), ("head_bin", "compiler head"), ("cc", "gcc")):
        p = os.path.join(d, name)
        with open(p, "w") as f:
            f.write('#!/bin/sh\nexec %s %s %s "$@"\n' % (sys.executable, me, args))
        os.chmod(p, 0o755)
        paths[name] = p
    for s in ("base_std", "head_std"):
        os.makedirs(os.path.join(d, s), exist_ok=True)
        paths[s] = os.path.join(d, s)
    return paths


if __name__ == "__main__":
    if sys.argv[1] == "compiler":
        sys.exit(compiler(sys.argv[2], sys.argv[3:]))
    if sys.argv[1] == "gcc":
        sys.exit(gcc(sys.argv[2:]))
    sys.exit(64)
