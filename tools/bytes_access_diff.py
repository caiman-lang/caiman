#!/usr/bin/env python3
"""Differential corpus of Bytes access patterns (lane 115, B-620, check C2).

Generates small programs under scratch/bytes_access/ (git-ignored): every width, offsets at and beyond the end, negative
indexes, put-then-get round trips, overlapping puts, the fixed-width (i16/i32/i64) forms, slices, capacity writes and push.
Each program runs on: the interpreter (reference), C at -O0 and C at -O2 (both with ASan+UBSan), and, with --base, the C
emitted by a baseline compiler (main) at -O2. All must agree on stdout, exit status and the error line.
Usage: python3 tools/bytes_access_diff.py [--base path/to/caiman-proto-main] [--jobs 6]
Stdlib only. Exit status 0 when every program agrees."""
import argparse, concurrent.futures, os, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, ".."))
PROTO = os.environ.get("CAIMAN_BIN") or os.environ.get("CAIMAN_PROTO") or os.path.join(REPO, "prototype", "target", "release", "caiman-proto")
OUT = os.path.join(REPO, "scratch", "bytes_access")
sys.path.insert(0, HERE)
import cflags

I64MAX = 9223372036854775807
VALUES = [0, 1, 127, 128, 255, 256, 65535, 65536, 305419896, 4294967295, 4294967296, 1311768467463790320, I64MAX, -1, -2, -128, -129, -32768, -2147483648, -9223372036854775807]

def prog(body):
    return "pub fn main() {\n" + body + "}\n"

def safe_programs():
    out = {}
    # round trips: put then get at several offsets, all widths, all values; reads of a different width over the same bytes
    for w in range(1, 9):
        b = "    var b = bytes_new(32);\n"
        for off in (0, 1, 3, 8, 24 - w + 8):
            for v in VALUES:
                b += "    bytes_put_be(b, %d, %d, %d);\n    print(bytes_get_be(b, %d, %d));\n" % (off, w, v, off, w)
        for rw in range(1, 9):
            b += "    print(bytes_get_be(b, 2, %d));\n" % rw
        out["rt_w%d" % w] = prog(b)
    # overlapping puts: later writes win byte by byte
    b = "    var b = bytes_new(16);\n"
    for off, w, v in [(0, 8, I64MAX), (4, 8, -1), (2, 4, 305419896), (3, 2, 4660), (7, 1, 171), (5, 3, 11259375), (1, 7, 72623859790382856), (0, 5, 1099511627775)]:
        b += "    bytes_put_be(b, %d, %d, %d);\n    print(bytes_get_be(b, 0, 8), bytes_get_be(b, 8, 8));\n" % (off, w, v)
    out["overlap"] = prog(b)
    # the fixed-width forms (signed): values wrap through the type's width
    b = "    var b = bytes_new(24);\n"
    for v in [0, 1, -1, 32767, -32768, 255, -255]:
        b += "    bytes_put_i16(b, 1, %d);\n    print(bytes_get_i16(b, 1), bytes_get_be(b, 1, 2));\n" % v
    for v in [0, 1, -1, 2147483647, -2147483648, 65535, -65535]:
        b += "    bytes_put_i32(b, 3, %d);\n    print(bytes_get_i32(b, 3), bytes_get_be(b, 3, 4));\n" % v
    for v in [0, 1, -1, I64MAX, -I64MAX, 4294967296, -4294967296]:
        b += "    bytes_put_i64(b, 5, %d);\n    print(bytes_get_i64(b, 5), bytes_get_be(b, 5, 8));\n" % v
    for v in [0, 1, 127, 128, 255, -1, -128]:
        b += "    bytes_put_be(b, 1, 1, %d);\n    print(widen(bytes_get_i8(b, 1)));\n" % v
    for v in [0, 1, 32767, 32768, 65535, -1]:
        b += "    bytes_put_be(b, 1, 2, %d);\n    print(widen(bytes_get_u16(b, 1)));\n" % v
    for v in [0, 1, 2147483647, 2147483648, 4294967295, -1]:
        b += "    bytes_put_be(b, 3, 4, %d);\n    print(widen(bytes_get_u32(b, 3)));\n" % v
    for v in [0, 1, I64MAX, -I64MAX, -1, -2]:
        b += "    bytes_put_be(b, 5, 8, %d);\n    print(bytes_get_u64(b, 5));\n" % v
    out["signed"] = prog(b)
    # single byte forms, Float bit patterns through the integer fields
    b = "    var b = bytes_new(16);\n    var i = 0;\n    while i < 16 {\n        bytes_put_be(b, i, 1, i * 17 + 3);\n        let x = bytes_get(b, i);\n        bytes_set(b, 15 - i, x);\n        i = i + 1;\n    }\n"
    b += "    i = 0;\n    while i < 16 {\n        print(widen(bytes_get(b, i)));\n        i = i + 1;\n    }\n"
    b += "    i = 0;\n    while i < 9 {\n        print(bytes_get_be(b, i, 8), bytes_get_be(b, i, 4), bytes_get_be(b, i, 2), bytes_get_be(b, i, 1));\n        i = i + 1;\n    }\n"
    out["single_and_loop"] = prog(b)
    # variable widths and offsets (the run-time switch path, not constant-folded)
    b = "    var b = bytes_new(40);\n    var w = 1;\n    while w < 9 {\n        var off = 0;\n        while off + w <= 40 {\n            bytes_put_be(b, off, w, off * 1000003 + w * 77 - 5);\n            print(bytes_get_be(b, off, w));\n            off = off + 7;\n        }\n        w = w + 1;\n    }\n"
    out["variable_width"] = prog(b)
    # capacity writes: a put at off <= len and off + w <= cap extends the length; push appends
    b = "    var b = bytes_with_cap(16);\n    print(bytes_len(b));\n    bytes_put_be(b, 0, 4, 305419896);\n    print(bytes_len(b), bytes_get_be(b, 0, 4));\n    bytes_put_be(b, 4, 8, 72623859790382856);\n    print(bytes_len(b), bytes_get_be(b, 4, 8));\n    bytes_put_be(b, 12, 4, 7);\n    print(bytes_len(b), bytes_get_be(b, 12, 4));\n    bytes_put_be(b, 10, 2, 258);\n    print(bytes_len(b), bytes_get_be(b, 8, 8));\n    bytes_clear(b);\n    bytes_push_be(b, 3, 66051);\n    bytes_push_be(b, 8, -2);\n    bytes_push_be(b, 1, 9);\n    print(bytes_len(b), bytes_get_be(b, 0, 3), bytes_get_be(b, 3, 8), bytes_get_be(b, 11, 1));\n"
    out["capacity_push"] = prog(b)
    # empty buffers: a width-1 put at 0 on an empty buffer is out of range (cap 0), reads of width 1 too
    return out

def err_programs():
    out = {}
    widths = [0, 1, 2, 3, 4, 5, 8, 9, -1]
    offs = [-1, 0, 5, 7, 8, 9, 100, I64MAX, -I64MAX]
    for w in widths:
        for o in offs:
            out["get_w%d_o%d" % (w, o)] = prog("    var b = bytes_new(8);\n    bytes_put_be(b, 0, 8, 1311768467463790320);\n    print(1);\n    print(bytes_get_be(b, %d, %d));\n" % (o, w))
            out["put_w%d_o%d" % (w, o)] = prog("    var b = bytes_new(8);\n    print(1);\n    bytes_put_be(b, %d, %d, 255);\n    print(bytes_get_be(b, 0, 8));\n" % (o, w))
    for o in [-1, 0, 6, 7, 8, 9, I64MAX]:
        for fn, w in (("i8", 1), ("i16", 2), ("u16", 2), ("i32", 4), ("u32", 4), ("i64", 8), ("u64", 8)):
            out["get_%s_o%d" % (fn, o)] = prog("    var b = bytes_new(8);\n    print(1);\n    print(bytes_get_%s(b, %d));\n" % (fn, o))
        for fn, w in (("i16", 2), ("i32", 4), ("i64", 8)):
            out["put_%s_o%d" % (fn, o)] = prog("    var b = bytes_new(8);\n    print(1);\n    bytes_put_%s(b, %d, 5);\n    print(bytes_len(b));\n" % (fn, o))
    # empty buffer
    out["empty_get1"] = prog("    var b = bytes_new(0);\n    print(1);\n    print(bytes_get_be(b, 0, 1));\n")
    out["empty_put1"] = prog("    var b = bytes_new(0);\n    print(1);\n    bytes_put_be(b, 0, 1, 1);\n")
    for fn in ("i8", "u16", "u32", "u64"):
        out["empty_get_%s" % fn] = prog("    var b = bytes_new(0);\n    print(1);\n    print(bytes_get_%s(b, 0));\n" % fn)
    # capacity: off beyond len, off + w beyond cap, exactly at cap
    for o, w in [(0, 8), (0, 9), (4, 8), (4, 12), (5, 1), (16, 1), (15, 1), (15, 2), (-1, 1)]:
        out["cap_put_o%d_w%d" % (o, w)] = prog("    var b = bytes_with_cap(16);\n    bytes_push_be(b, 4, 1);\n    print(1);\n    bytes_put_be(b, %d, %d, 77);\n    print(bytes_len(b));\n" % (o, w))
    # slices: reads check against the slice's own length
    for o, w in [(0, 4), (1, 4), (3, 1), (4, 1), (-1, 1), (0, 5), (0, 8)]:
        out["slice_get_o%d_w%d" % (o, w)] = prog("    var b = bytes_new(16);\n    bytes_put_be(b, 0, 8, 1311768467463790320);\n    let s = slice(b, 2, 4);\n    print(1);\n    print(bytes_get_be(s, %d, %d));\n" % (o, w))
    # push past the limit, width out of range
    out["push_w0"] = prog("    var b = bytes_new(4);\n    print(1);\n    bytes_push_be(b, 0, 1);\n")
    out["push_w9"] = prog("    var b = bytes_new(4);\n    print(1);\n    bytes_push_be(b, 9, 1);\n")
    return out

def run(cmd, env=None, timeout=300):
    r = subprocess.run(cmd, capture_output=True, text=True, env=env, timeout=timeout)
    return r.stdout, r.returncode, (r.stderr.strip().splitlines() or [""])[-1] if r.returncode != 0 else ""

SAN = ["-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-Wall"]

def one(args):
    name, text, base = args
    d = os.path.join(OUT, name); os.makedirs(d, exist_ok=True)
    cm = os.path.join(d, "p.cm"); open(cm, "w").write(text)
    res = {"interp": run([PROTO, cm])}
    env = dict(os.environ, ASAN_OPTIONS="detect_leaks=1")
    variants = [("c-O0-san", PROTO, ["-O0"] + SAN), ("c-O2-san", PROTO, ["-O2", "-fpeel-loops"] + SAN)]
    variants.append(("new-O2", PROTO, cflags.split()))
    if base:
        variants.append(("main-O2", base, cflags.split()))
    for tag, comp, flags in variants:
        c = os.path.join(d, tag + ".c"); exe = os.path.join(d, tag)
        r = subprocess.run([comp, "--emit-c", cm, "-o", c], capture_output=True, text=True)
        if r.returncode != 0:
            res[tag] = ("", 99, "emit failed: " + r.stderr[-200:]); continue
        r = subprocess.run(["gcc"] + flags + ["-o", exe, c, "-lm"], capture_output=True, text=True)
        if r.returncode != 0:
            res[tag] = ("", 98, "gcc failed: " + r.stderr[-300:]); continue
        res[tag] = run([exe], env=env)
    ref = res["interp"]
    bad = [t for t, v in res.items() if v != ref]
    return name, ref, bad, res

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base"); ap.add_argument("--jobs", type=int, default=6); ap.add_argument("--bin", dest="binp")
    a = ap.parse_args()
    global PROTO
    if a.binp:
        PROTO = a.binp
    os.makedirs(OUT, exist_ok=True)
    progs = dict(safe_programs()); progs.update(err_programs())
    jobs = [(n, t, a.base) for n, t in sorted(progs.items())]
    ok_n = err_n = fail = 0
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        for name, ref, bad, res in ex.map(one, jobs):
            if ref[1] == 0: ok_n += 1
            else: err_n += 1
            if bad:
                fail += 1
                print("MISMATCH %s: %s" % (name, bad))
                for t, v in res.items(): print("   %-10s rc=%s err=%r out=%r" % (t, v[1], v[2], v[0][-80:]))
    print("programs %d (run to completion %d, ended in a run-time error %d), mismatches %d" % (len(jobs), ok_n, err_n, fail))
    sys.exit(1 if fail else 0)

if __name__ == "__main__":
    main()
