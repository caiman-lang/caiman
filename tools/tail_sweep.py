#!/usr/bin/env python3
"""Deadline sweep of tail calls (lane 065e, finding 2). Stdlib only.

An `on_unwind` handler with a deadline of D operations calls a function that ends in a tail call. For every D from 1 to the
end of the run, the output of the new build (interpreter, MIR, C at -O0 and -O2) must equal the output of main's build
(`git archive 2730a40`, interpreter and C at -O0). The C is compiled once per shape with a sentinel deadline, and the
sentinel is patched in a copy of the binary for each D.

  python3 tools/tail_sweep.py --new BIN --base BIN [--shape NAME ...]      compare with a live build of main
  python3 tools/tail_sweep.py --new BIN --base BIN --write-golden FILE     record main's outputs
  python3 tools/tail_sweep.py --new BIN --golden FILE [--shape NAME ...]   compare with the recorded outputs (the gate)

Exit 0 when every deadline of every shape agrees. Generated files go to a temporary directory.
"""
import argparse
import concurrent.futures
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile

SENT = 6510615555426900570
GCC = ["gcc", "-w"]

TMPL = """resource type Link closes AppError { fd: Int, on_unwind(self) deadline DL {
    print("start");
    let a = CALL;
    print(a);
    discard self.close();
} }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
fn ev(n: Int): Bool { if n == 0 { true } else { od(n - 1) } }
fn od(n: Int): Bool { if n == 0 { false } else { ev(n - 1) } }
fn cnt(n: Int, acc: Int): Int { if n == 0 { acc } else { cnt(n - 1, acc + 1) } }
fn cm(n: Int, acc: Int): Int { match n { 0 => acc, _ => cm(n - 1, acc + 2) } }
fn cr(n: Int, acc: Int): Int { if n > 0 { if n % 2 == 0 { return cr(n - 1, acc + 3); } return cr(n - 1, acc + 1); } acc }
fn cb(n: Int, acc: Int): Int { if n == 0 { acc } else { { { cb(n - 1, acc + 5) } } } }
fn a3(n: Int): Int { if n == 0 { 1 } else { b3(n - 1) } }
fn b3(n: Int): Int { if n == 0 { 2 } else { c3(n - 1) } }
fn c3(n: Int): Int { if n <= 0 { 3 } else { a3(n - 1) } }
fn mx(n: Int, f: Float): Float { if n == 0 { f } else { if n % 3 == 0 { mx(n - 1, f + 0.5) } else { my(n - 1, f * 1.0) } } }
fn my(n: Int, f: Float): Float { mx(n, f + 1.0) }
fn pr(n: Int): Int { if n == 0 { print("end"); 7 } else { pr(n - 1) } }
fn pa(n: Int): Int { if n == 0 { print("pa"); 1 } else { pb(n - 1) } }
fn pb(n: Int): Int { if n == 0 { print("pb"); 2 } else { pa(n - 1) } }
fn ma(n: Int): Int { if n == 0 { 1 } else { 1 + mc(n - 1) } }
fn mc(n: Int): Int { if n <= 0 { 3 } else { if n % 5 == 0 { mc(n - 1) } else { ma(n - 1) } } }
fn holder() with Suspend {
    let c = Link{fd: DEPTH};
    yield();
    discard c.close();
}
pub fn main() with Spawn, Suspend {
    let h = spawn holder();
    yield();
    cancel(h);
    yield();
    print("main done")
}
"""

# name, the call in the handler, the depth, the largest deadline swept (past the end of the run for the shape)
SHAPES = [
    ("self", "cnt(self.fd, 0)", 6, 110),
    ("mutual", "ev(self.fd)", 6, 110),
    ("match", "cm(self.fd, 0)", 6, 130),
    ("return", "cr(self.fd, 0)", 6, 160),
    ("blocks", "cb(self.fd, 0)", 6, 130),
    ("cycle3", "a3(self.fd)", 7, 120),
    ("float", "mx(self.fd, 0.0)", 6, 200),
    ("print_self", "pr(self.fd)", 6, 110),
    ("print_mutual", "pa(self.fd)", 6, 110),
    ("mixed", "ma(self.fd)", 9, 200),
    ("twice", "cnt(self.fd, 0) + cnt(self.fd, 1)", 5, 160),
    ("nested", "1 + cnt(self.fd, 0)", 5, 110),
]


def run(cmd, timeout=30):
    try:
        p = subprocess.run(cmd, capture_output=True, timeout=timeout)
        return p.stdout.decode(errors="replace") + "|rc=%d" % p.returncode
    except subprocess.TimeoutExpired:
        return "|timeout"


def build_c(bin_, src, out, opt):
    c = out + ".c"
    e = subprocess.run([bin_, "--emit-c", src, "-o", c], capture_output=True)
    if e.returncode != 0:
        raise SystemExit("--emit-c failed for %s: %s" % (src, e.stderr.decode()[:300]))
    g = subprocess.run(GCC + [opt, "-o", out, c, "-lm"], capture_output=True)
    if g.returncode != 0:
        raise SystemExit("gcc %s failed for %s: %s" % (opt, src, g.stderr.decode()[:300]))
    return out


def patched_runs(binary, dmax, tmp, tag):
    data = open(binary, "rb").read()
    needle = struct.pack("<q", SENT)
    if data.count(needle) != 1:
        raise SystemExit("the sentinel deadline appears %d times in %s (expected 1)" % (data.count(needle), binary))
    pos = data.index(needle)

    def one(d):
        p = os.path.join(tmp, "%s_%d" % (tag, d))
        with open(p, "wb") as f:
            f.write(data[:pos] + struct.pack("<q", d) + data[pos + 8:])
        os.chmod(p, 0o755)
        if sys.platform == "darwin":  # patching invalidates the ad-hoc signature; re-sign or the kernel kills it
            subprocess.run(["codesign", "-f", "-s", "-", p], capture_output=True, check=True)
        r = run([p])
        os.unlink(p)
        return r

    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as ex:
        return list(ex.map(one, range(1, dmax + 1)))


def sweep_engine(bin_, shape, tmp, engines):
    name, call, depth, dmax = shape
    text = TMPL.replace("CALL", call).replace("DEPTH", str(depth))
    sentinel_src = os.path.join(tmp, "%s_sent.cm" % name)
    with open(sentinel_src, "w") as f:
        f.write(text.replace("DL", str(SENT)))
    out = {}
    if "interp" in engines or "mir" in engines:
        def one(d, mir):
            p = os.path.join(tmp, "%s_%d_%s.cm" % (name, d, "m" if mir else "i"))
            with open(p, "w") as f:
                f.write(text.replace("DL", str(d)))
            r = run([bin_, "--run-mir", p] if mir else [bin_, p])
            os.unlink(p)
            return r

        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as ex:
            if "interp" in engines:
                out["interp"] = list(ex.map(lambda d: one(d, False), range(1, dmax + 1)))
            if "mir" in engines:
                out["mir"] = list(ex.map(lambda d: one(d, True), range(1, dmax + 1)))
    for opt in ("-O0", "-O2"):
        if "c" + opt in engines:
            b = build_c(bin_, sentinel_src, os.path.join(tmp, "%s_c%s" % (name, opt)), opt)
            out["c" + opt] = patched_runs(b, dmax, tmp, "%s%s" % (name, opt))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--new", required=True)
    ap.add_argument("--base")
    ap.add_argument("--golden")
    ap.add_argument("--write-golden")
    ap.add_argument("--shape", action="append")
    ap.add_argument("--engines", default="interp,mir,c-O0,c-O2", help="the engines of the new build to compare")
    a = ap.parse_args()
    shapes = [s for s in SHAPES if not a.shape or s[0] in a.shape]
    if not shapes:
        raise SystemExit("no such shape")
    golden = json.load(open(a.golden)) if a.golden else {}
    tmp = tempfile.mkdtemp(prefix="tail_sweep_")
    bad = 0
    record = {}
    try:
        for shape in shapes:
            name = shape[0]
            if a.base:
                base = sweep_engine(a.base, shape, tmp, ["interp", "c-O0"])
                if base["interp"] != base["c-O0"]:
                    d = [i + 1 for i, (x, y) in enumerate(zip(base["interp"], base["c-O0"])) if x != y]
                    print("%s: main's own interpreter and C differ at D=%s (not a tail call finding)" % (name, d[:8]))
                want = base["interp"]
                record[name] = want
            else:
                want = golden[name]
            new = sweep_engine(a.new, shape, tmp, a.engines.split(","))
            shape_bad = 0
            for eng, got in new.items():
                diff = [i + 1 for i, (x, y) in enumerate(zip(want, got)) if x != y]
                if diff:
                    shape_bad += 1
                    print("%s %s: %d of %d deadlines differ from main, D=%s" % (name, eng, len(diff), len(want), diff[:12]))
                    i = diff[0] - 1
                    print("    D=%d main=%r new=%r" % (diff[0], want[i], got[i]))
            distinct = len(set(want))
            print("%s: %d deadlines, %d distinct outputs, %s" % (name, len(want), distinct, "MATCH" if not shape_bad else "DIFFER"))
            bad += shape_bad
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    if a.write_golden:
        with open(a.write_golden, "w") as f:
            json.dump(record, f, indent=0, sort_keys=True)
        print("wrote", a.write_golden)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
