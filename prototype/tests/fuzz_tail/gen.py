#!/usr/bin/env python3
"""Generator of the lane 065e fuzz corpus (Opus review round 5, finding 1): groups of 2 to 3 one-parameter functions that
mix self tail calls, mutual tail calls and non-tail calls. Seed 5 and 200 programs wrote the review's `fz1/`; 43 of those
crashed gcc -O2 before 065e and are committed here as `f<N>.cm` (list in `ice_ids.txt`) with the output of main's build
(`f<N>.expected`).

    python3 gen.py OUTDIR [COUNT=200] [SEED=5]     write f0.cm .. f<COUNT-1>.cm
"""
import os
import random
import sys

names = ["fa", "fb", "fc"]


def body(me, k):
    def callexpr(tail):
        tgt = random.choice(names[:k])
        c = "%s(n - 1)" % (tgt,)
        if not tail and random.random() < 0.5:
            return "1 + " + c
        return c

    br = []
    for _ in range(random.randint(1, 3)):
        m = random.randint(2, 7)
        kind = random.random()
        if kind < 0.3:
            br.append("if n %% %d == 0 { return %s; }" % (m, callexpr(True)))
        elif kind < 0.5:
            br.append("if n %% %d == 1 { return %s; }" % (m, callexpr(False)))
    tail = callexpr(random.random() < 0.7)
    if random.random() < 0.4:
        tail = "if n %% %d == 0 { %s } else { %s }" % (random.randint(2, 5), callexpr(True), callexpr(random.random() < 0.6))
    return ("fn %s(n: Int): Int { if n " + random.choice(["<=", "=="]) + " 0 { 3 } else { %s %s } }") % (me, " ".join(br), tail)


def program(index):
    k = random.randint(2, 3)
    return "\n".join(body(n, k) for n in names[:k]) + "\npub fn main() { print(fa(%d)); }\n" % random.randint(5, 2000)


if __name__ == "__main__":
    out = sys.argv[1]
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 200
    random.seed(int(sys.argv[3]) if len(sys.argv) > 3 else 5)
    os.makedirs(out, exist_ok=True)
    for t in range(count):
        with open("%s/f%d.cm" % (out, t), "w") as f:
            f.write(program(t))
