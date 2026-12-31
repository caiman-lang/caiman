#!/usr/bin/env python3
"""Lane 046 vocabulary check (PROTOCOL section 5). Runs every layer 0..3 program (originals and mutants) and lists each
stderr line that (a) has a banned word, (b) has an error code outside the layer's code set, or (c) is a `note:` line
on a program that compiled. `note:` lines are collapsed to a count per program. Output: bench/child_test/vocab.tsv
columns: layer program kind(offender class) message (first 200 chars). Usage: vocab_check.py [--set programs] [--write]
Without --write (lane 920, B-2253) the rows are counted and printed and nothing is written; --write rewrites the TSV of the set."""
import os, re, subprocess, sys, collections
HERE = os.path.dirname(os.path.abspath(__file__)); ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
BIN = os.path.join(ROOT, "prototype/target/release/caiman-proto")
BANNED = re.compile(r"\b(borrow(ed)?|unique|moved?|effects?|arena|riverflow|ownership|resource|capabilit(y|ies))\b", re.I)
CODES = {"L0": {"E1401", "E1402"}, "L1": {"E1401", "E1402", "E1403"}}
CODES["L2"] = CODES["L1"] | {"E1406", "E1407", "E1408"}
CODES["L3"] = CODES["L2"] | {"E0112", "E1404", "E1405", "E1411", "E1410"}
args = [a for a in sys.argv[1:] if a != "--write"]
write = len(args) < len(sys.argv) - 1
sset = args[1] if args[:1] == ["--set"] and len(args) > 1 else "programs"
rows, summary = [], collections.OrderedDict()
for L in ("L0", "L1", "L2", "L3"):
    gen = os.path.join(HERE, "gen", sset, L)
    for fn in sorted(os.listdir(gen)):
        p = subprocess.run([BIN, os.path.join(gen, fn)], capture_output=True, text=True, cwd=ROOT, timeout=180)
        prog = fn[:-3]
        notes = 0
        for line in p.stderr.splitlines():
            if line.startswith("note:"):
                notes += 1
                if BANNED.search(line) and notes == 1:
                    rows.append((L, prog, "note-banned-word", line[:200]))
                continue
            m = re.match(r"error\[(E\d+)\]", line)
            cls = []
            if BANNED.search(line): cls.append("banned-word")
            if m and m.group(1) not in CODES[L]: cls.append("code-outside-layer:" + m.group(1))
            if "(R-" in line: cls.append("internal-rule-id")
            if cls: rows.append((L, prog, "+".join(cls), line[:200]))
        if notes and p.returncode == 0:
            rows.append((L, prog, "stderr-noise(compiled ok)", f"{notes} `note: inferred effects of private ...` lines"))
if write:  # lane 920 (B-2253): opt-in. The committed vocab files are round records; a plain run changes nothing tracked.
    with open(os.path.join(ROOT, "bench/child_test/" + ("vocab.tsv" if sset == "programs" else f"vocab_{sset}.tsv")), "w") as f:
        f.write("layer\tprogram\toffence\tmessage\n")
        for r in rows: f.write("\t".join(r) + "\n")
print(len(rows), "offending rows")
by = collections.Counter((r[0], r[2].split(":")[0]) for r in rows)
for k, v in sorted(by.items()): print(k, v)
