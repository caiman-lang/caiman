#!/usr/bin/env python3
"""The universe of the coverage matrix (lane 040, DECISIONS 103.22, docs/design/TESTING_DESIGN.md section 3.1).

Rules come from docs/spec/CORE_CALCULUS.md (plus the rule ids that only docs/spec/ERROR_CODES.md names) and codes from
docs/spec/ERROR_CODES.md, never from test names, so an untested
rule or code is a row of empty cells. Standard library only.

  matrix_universe.py            print the counts
  matrix_universe.py --json     print the universe as JSON
"""
import json, os, re, sys

RULE = re.compile(r"R-[A-Z]+-\d+")
RANGE = re.compile(r"(R-[A-Z]+)-(\d+) to (R-[A-Z]+)-(\d+)")
BOLD = re.compile(r"\*\*(R-[^*]+)\*\*")
CODE_ROW = re.compile(r"^\|\s*(E\d{4})\s*\|([^|]*)\|")


def root_default():
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def expand(span):
    """Rule ids in one bold span: single ids and `R-X-1 to R-X-3` ranges of one family."""
    ids = set()
    for fa, a, fb, b in RANGE.findall(span):
        if fa == fb and int(a) <= int(b):
            ids |= {"%s-%d" % (fa, n) for n in range(int(a), int(b) + 1)}
    ids |= set(RULE.findall(span))
    return ids


def parse_rules(text):
    """Rule ids defined in the calculus: every id inside a bold span (`**R-MAT-5**`, `**R-FLT-1 to R-FLT-3, R-TXT-1**`)."""
    ids = set()
    for m in BOLD.finditer(text):
        ids |= expand(m.group(1))
    return ids


def parse_codes(text):
    """code -> sorted rule ids, from the table rows of docs/spec/ERROR_CODES.md."""
    out = {}
    for line in text.split("\n"):
        m = CODE_ROW.match(line)
        if m:
            out[m.group(1)] = sorted(set(RULE.findall(m.group(2))))
    return out


def family(rule):
    return rule.split("-")[1]


def load(root=None):
    """The universe of one checkout: {"rules": [...], "codes": {code: [rules]}}."""
    root = root or root_default()
    cal = open(os.path.join(root, "docs/spec/CORE_CALCULUS.md"), encoding="utf-8").read()
    err = open(os.path.join(root, "docs/spec/ERROR_CODES.md"), encoding="utf-8").read()
    codes = parse_codes(err)
    # a few rules (R-CTX-*, R-SIZE-*) are defined only in the error-code table (the calculus is at its word cap)
    rules = sorted(parse_rules(cal) | {r for rs in codes.values() for r in rs})
    return {"rules": rules, "codes": codes}


def main(argv):
    u = load()
    if "--json" in argv:
        print(json.dumps(u, indent=1, sort_keys=True))
    else:
        fams = {}
        for r in u["rules"]:
            fams[family(r)] = fams.get(family(r), 0) + 1
        print("rules: %d in %d families; codes: %d" % (len(u["rules"]), len(fams), len(u["codes"])))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
