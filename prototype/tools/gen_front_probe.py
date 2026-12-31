#!/usr/bin/env python3
"""Front-end probe generators (lane 432; the P6B note sections 3.3 and 3.4 as one script).

Status: current
Area: tooling
Covers: B-1041, B-1042

Usage:
  gen_front_probe.py chain N ORDER MODE   ORDER: caller_first | callee_first
                                          MODE:  declared | inferred
  gen_front_probe.py trait K SHAPE        SHAPE: generic | hand | base

chain: N private functions, `f_i` calls `f_{i+1}`, the last calls `now()`.
trait: trait `Step` with K structs and impls; SHAPE says how the 9-line body that
calls `t.step(s)` is used (one generic function, K hand-written copies, or only
the structs and impls as the base).

The generated programs are never tracked (DECISIONS 117.54); write them under
git-ignored scratch/.
"""
import sys


def chain(n, order, mode):
    if order not in ("caller_first", "callee_first"):
        raise SystemExit("ORDER must be caller_first or callee_first")
    if mode not in ("declared", "inferred"):
        raise SystemExit("MODE must be declared or inferred")
    fns = []
    for i in range(1, n + 1):
        w = " with Clock" if mode == "declared" else ""
        body = "now()" if i == n else f"f{i+1}(x + 1)"
        fns.append(f"fn f{i}(x: Int): Int{w} {{ {body} }}")
    if order == "callee_first":
        fns.reverse()
    return "\n".join(fns) + "\nfn main() with Clock { print(f1(0)); }\n"


def trait(k, shape):
    if shape not in ("generic", "hand", "base"):
        raise SystemExit("SHAPE must be generic, hand or base")
    out = ["trait Step {\n    fn step(self, acc: Int): Int;\n}"]
    for i in range(k):
        out.append(
            f"struct S{i} {{ v: Int }}\nimpl Step for S{i} {{\n"
            f"    fn step(self, acc: Int): Int {{ acc + {i} * self.v }}\n}}"
        )
    body = (
        "    var s = acc;\n    var j = 0;\n    while j < 4 {\n"
        "        s = s + j;\n        if s > 1000 { s = s - 1000; }\n"
        "        j = j + 1;\n    }\n    t.step(s)"
    )
    if shape == "generic":
        out.append("fn run[T: Step](t: T, acc: Int): Int {\n" + body + "\n}")
    elif shape == "hand":
        for i in range(k):
            out.append(f"fn run{i}(t: S{i}, acc: Int): Int {{\n" + body + "\n}")
    calls = []
    for i in range(k):
        if shape == "generic":
            calls.append(f"    a = run(S{i} {{ v: {i} }}, a);")
        elif shape == "hand":
            calls.append(f"    a = run{i}(S{i} {{ v: {i} }}, a);")
        elif i == 0:
            calls.append(f"    a = S{i} {{ v: {i} }}.step(a);")
    out.append("fn main() {\n    var a = 0;\n" + "\n".join(calls) + "\n    print(a);\n}")
    return "\n".join(out) + "\n"


def main(argv):
    if len(argv) == 5 and argv[1] == "chain":
        sys.stdout.write(chain(int(argv[2]), argv[3], argv[4]))
    elif len(argv) == 4 and argv[1] == "trait":
        sys.stdout.write(trait(int(argv[2]), argv[3]))
    else:
        sys.stderr.write(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
