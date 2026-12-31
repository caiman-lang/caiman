#!/usr/bin/env python3
"""The corpora of lane 348 check C1. The malformed texts and their expected (code, line) were worked out on paper from
the note and the decisions of DECISIONS 117.348; `model.py` has to agree with them (a self-check in the Rust test)."""
import model as m

H = b"ruleset version=1 name=t threshold=50 cooldown_ms=0\n"
R = b"rule a weight=10 when wcount >= 1\n"
C = lambda s: H + b"rule a weight=1 when " + s + b"\nend\n"


def _many_rules(n):
    return H + b"".join(b"rule r%d weight=1 when amount > 0\n" % i for i in range(n)) + b"end\n"


# (text, code, line)
MALFORMED = [
    (b"", 14, 1),                                                                   # empty text
    (b"\n\n", 14, 3),                                                               # blank lines only
    (b"# only a comment\n", 14, 2),
    (b"rule a weight=1 when amount > 0\n" + H + b"end\n", 14, 1),                  # a rule before the header
    (H + H + b"end\n", 14, 2),                                                      # a second header
    (C(b"balance > 0"), 1, 2),                                                      # unknown feature
    (C(b"Amount > 0"), 1, 2),                                                       # features are lower case
    (C(b"amount = 5"), 2, 2),                                                       # = for ==
    (C(b"amount <> 5"), 2, 2),
    (C(b"amount => 5"), 2, 2),
    (C(b"amount ! 5"), 2, 2),
    (C(b"wcount 5"), 2, 2),                                                         # no operator
    (C(b"amount * wcount * psum > 1"), 2, 2),                                       # a third factor: the operator is missing
    (C(b"amount > 1 and amount > 2 and amount > 3 and amount > 4 and amount > 5"), 4, 2),  # a fifth condition
    (_many_rules(33), 5, 34),                                                       # 33 rules: the 33rd is line 34
    (H + b"rule a weight=0 when amount > 0\nend\n", 6, 2),
    (H + b"rule a weight=1001 when amount > 0\nend\n", 6, 2),
    (H + b"rule a when amount > 0\nend\n", 6, 2),
    (H + b"rule a weight=abc when amount > 0\nend\n", 6, 2),
    (H + b"rule a weight=99999999999999999999 when amount > 0\nend\n", 6, 2),
    (b"ruleset version=1 name=t threshold=0 cooldown_ms=0\nend\n", 9, 1),
    (b"ruleset version=1 name=t threshold=32001 cooldown_ms=0\nend\n", 9, 1),
    (b"ruleset version=1 name=t threshold=5 cooldown_ms=86400001\nend\n", 9, 1),
    (b"ruleset version=0 name=t threshold=5 cooldown_ms=0\nend\n", 9, 1),
    (b"ruleset version=2147483648 name=t threshold=5 cooldown_ms=0\nend\n", 9, 1),
    (b"ruleset version=1 name=t threshold=5 cooldown_ms=0 color=red\nend\n", 9, 1),
    (b"ruleset version=1 threshold=5 cooldown_ms=0\nend\n", 9, 1),                    # name missing
    (b"ruleset version=1 version=2 name=t threshold=5 cooldown_ms=0\nend\n", 9, 1),  # a repeated field
    (b"ruleset version=1 name=t threshold=abc cooldown_ms=0\nend\n", 9, 1),
    (b"ruleset version=1 name=t threshold=12345678901234567890 cooldown_ms=0\nend\n", 9, 1),
    (b"ruleset version=1 name=T threshold=5 cooldown_ms=0\nend\n", 7, 1),             # a capital letter in the set name
    (H + b"rule Velocity weight=1 when amount > 0\nend\n", 7, 2),
    (H + b"rule a" + b"b" * 24 + b" weight=1 when amount > 0\nend\n", 7, 2),           # 25 characters
    (H + b"rule my-rule weight=1 when amount > 0\nend\n", 7, 2),
    (H + b"rule weight=1 when amount > 0\nend\n", 6, 2),                             # no name: `weight` is the name, then `weight` is missing
    (H + b"rule a weight=1 when amount > 0\nrule a weight=2 when amount > 1\nend\n", 8, 3),
    (C(b"amount > 12345678901234567890"), 3, 2),                                     # a 20-digit number
    (C(b"amount > 1000000000000000000"), 3, 2),                                      # 19 digits
    (C(b"amount > -5"), 3, 2),
    (C(b"amount > 12ab"), 3, 2),
    (H + R, 10, 3),                                                                  # missing end
    (H + R + b"\n\n", 10, 5),
    (b"ruleset version=1 name=t threshold=5 cooldown_ms=0", 10, 2),                   # no line feed, no end
    (H + b"end\nrule b weight=1 when amount > 0\n", 11, 3),
    (H + b"end\nx\n", 11, 3),
    (b"#" * 16385, 12, 1),                                                           # 16 KiB plus one byte
    (H + b"rule a weight=1 amount > 0\nend\n", 14, 2),                               # no `when`
    (H + b"rule a weight=1 when\nend\n", 14, 2),
    (C(b"amount > 0 and"), 14, 2),                                                   # a dangling `and`
    (C(b"amount > 0 or amount > 1"), 14, 2),
    (C(b"amount * 5 > 3"), 14, 2),                                                   # feature * integer is not a term
    (C(b"5 * 5 > 1"), 14, 2),
    (C(b"> 5"), 14, 2),
    (H + b"end now\n", 14, 2),
    (H + b"frobnicate\nend\n", 14, 2),
    (b"ruleset version=1 name=t threshold=5 cooldown_ms=0\r\nrule a weight=1 when amount > 0\r\n"
     b"rule b weight=1 when nope > 0\r\nend\r\n", 1, 3),                              # CR LF
    (b"# c\n\n" + H + b"\n# x\nrule a weight=1 when zzz > 0\nend\n", 1, 6),          # comments and blank lines count
]
assert len(MALFORMED) >= 40


def _spell(i):
    """Twelve spellings of one rule set (version 7, threshold 50, cooldown 60000, two rules)."""
    base = [
        b"ruleset version=7 name=base threshold=50 cooldown_ms=60000\n"
        b"rule velocity weight=60 when wcount >= 5\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\n"
        b"end\n",
        # 1 CR LF
        b"ruleset version=7 name=base threshold=50 cooldown_ms=60000\r\n"
        b"rule velocity weight=60 when wcount >= 5\r\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\r\nend\r\n",
        # 2 comments and blank lines
        b"# the baseline\n\nruleset version=7 name=base threshold=50 cooldown_ms=60000   # header\n\n"
        b"rule velocity weight=60 when wcount >= 5 # five events\n# another\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\n\nend # done\n",
        # 3 keyword case
        b"RULESET Version=7 NAME=base Threshold=50 Cooldown_Ms=60000\n"
        b"Rule velocity Weight=60 WHEN wcount >= 5\n"
        b"RULE outlier WEIGHT=50 When pcount >= 5 AND amount >= 20000 And amount * pcount > 5 * psum\nEND\n",
        # 4 tabs and extra spaces
        b"ruleset\tversion=7\t name=base   threshold=50 \tcooldown_ms=60000\n"
        b"  rule   velocity weight=60   when   wcount   >=   5  \n"
        b"\trule outlier weight=50 when pcount >= 5 and\tamount >= 20000 and amount  *  pcount > 5\t*\tpsum\n end \n",
        # 5 no spaces around operators
        b"ruleset version=7 name=base threshold=50 cooldown_ms=60000\n"
        b"rule velocity weight=60 when wcount>=5\n"
        b"rule outlier weight=50 when pcount>=5 and amount>=20000 and amount*pcount>5*psum\nend\n",
        # 6 header fields in another order, spaces around =
        b"ruleset cooldown_ms = 60000 threshold = 50 name = base version = 7\n"
        b"rule velocity weight = 60 when wcount >= 5\n"
        b"rule outlier weight = 50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\nend\n",
        # 7 no final line feed
        b"ruleset version=7 name=base threshold=50 cooldown_ms=60000\nrule velocity weight=60 when wcount >= 5\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\nend",
        # 8 leading zeros in numbers
        b"ruleset version=007 name=base threshold=050 cooldown_ms=060000\n"
        b"rule velocity weight=060 when wcount >= 005\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 020000 and amount * pcount > 5 * psum\nend\n",
        # 9 a different set name (the set name is not part of the table)
        b"ruleset version=7 name=other_name_9 threshold=50 cooldown_ms=60000\n"
        b"rule velocity weight=60 when wcount >= 5\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\nend\n",
        # 10 mixed line ends and a lone CR as space
        b"ruleset version=7 name=base threshold=50 cooldown_ms=60000\r\n"
        b"rule velocity weight=60 when wcount >= 5\n"
        b"rule outlier weight=50 when pcount >= 5 and\ramount >= 20000 and amount * pcount > 5 * psum\r\nend\n",
        # 11 a comment after end and blank lines at the end
        b"ruleset version=7 name=base threshold=50 cooldown_ms=60000\n"
        b"rule velocity weight=60 when wcount >= 5\n"
        b"rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum\n"
        b"end\n# nothing after this\n\n\n",
    ]
    return base[i]


SPELLINGS = [_spell(i) for i in range(12)]


def _pad_valid():
    """A valid text of exactly 16,384 bytes (the limit)."""
    base = H + b"rule a weight=1 when amount > 0\nend\n"
    pad = 16384 - len(base)
    return base + b"#" * (pad - 1) + b"\n"


EXTRA_VALID = [
    _pad_valid(),
    _many_rules(32),                                                                 # 32 rules
    b"ruleset version=2147483647 name=big threshold=32000 cooldown_ms=86400000\nrule a weight=1000 when "
    b"amount > 999999999999999999 and psum != 5 * wsum and 3 * since <= wcount and amount * amount < since * since\n"
    b"end\n",
    b"ruleset version=1 name=zero threshold=1 cooldown_ms=0\nend\n",                  # no rules
    b"ruleset version=1 name=a_1 threshold=1 cooldown_ms=0\nrule " + b"n" * 24 + b" weight=1 when 0 == 0\nend\n",
]

# the valid rule sets for the round trip, the digests and the evaluation
FEAT_NAMES = m.FEATURES
OPS = ["<", "<=", ">", ">=", "==", "!="]
LITS = [0, 1, 2, 3, 5, 10, 100, 20000, 65536, 2 ** 31, 2 ** 40, 10 ** 12, 10 ** 18 - 1]


def random_sets(n, seed=348):
    s = seed
    out = []

    def rnd(k):
        nonlocal s
        s = m.lcg(s)
        return (s // 8) % k

    def term():
        k = rnd(4)
        f = lambda: FEAT_NAMES[rnd(6)]
        lit = lambda: str(LITS[rnd(len(LITS))] if rnd(3) else rnd(100000))
        if k == 0:
            return lit()
        if k == 1:
            return f()
        if k == 2:
            return "%s * %s" % (f(), f())
        return "%s * %s" % (lit(), f())

    for i in range(n):
        if i % 50 == 0:
            # Exact-threshold boundary sets (B-1226): score equals threshold on matching vectors so `>=` vs `>` changes output.
            thr = [1, 50, 100, 500, 1000][(i // 50) % 5]
            ver = 1 + rnd(1000000)
            lines = ["ruleset version=%d name=s%d threshold=%d cooldown_ms=0" % (ver, i, thr)]
            if thr >= 2 and (i // 50) % 2 == 1:
                w0 = thr // 2
                w1 = thr - w0
                lines.append("rule r0_eq weight=%d when amount >= 0" % w0)
                lines.append("rule r1_eq weight=%d when since >= 0" % w1)
            else:
                lines.append("rule r0_eq weight=%d when amount >= 0" % thr)
            lines.append("end")
            out.append(("\n".join(lines) + "\n").encode())
            continue
        nr = [0, 1, 2, 3, 4, 8, 16, 32][rnd(8)] if rnd(10) < 3 else rnd(5)
        ver = [1, 2, 2 ** 31 - 1][rnd(3)] if rnd(2) else 1 + rnd(1000000)
        thr = [1, 50, 100, 32000][rnd(4)] if rnd(2) else 1 + rnd(32000)
        cd = [0, 1, 60000, 86400000][rnd(4)] if rnd(2) else rnd(86400001)
        up = lambda w: w.upper() if rnd(5) == 0 else w
        lines = ["%s version=%d name=s%d threshold=%d cooldown_ms=%d" % (up("ruleset"), ver, i, thr, cd)]
        for j in range(nr):
            nc = 1 + rnd(4)
            conds = " {} ".format(up("and")).join("%s %s %s" % (term(), OPS[rnd(6)], term()) for _ in range(nc))
            w = [1, 1000][rnd(2)] if rnd(4) == 0 else 1 + rnd(1000)
            lines.append("%s r%d_%s weight=%d %s %s" % (up("rule"), j, "x" * rnd(3), w, up("when"), conds))
        lines.append(up("end"))
        sep = "\r\n" if rnd(5) == 0 else "\n"
        out.append((sep.join(lines) + sep).encode())
    return out


if __name__ == "__main__":
    bad = 0
    for i, (t, code, line) in enumerate(MALFORMED):
        try:
            m.parse(t)
            got = (0, 0)
        except m.Err as e:
            got = (e.code, e.line)
        if got != (code, line):
            bad += 1
            print("MALFORMED %d: model says %s, hand says %s" % (i, got, (code, line)))
    ref = m.parse(SPELLINGS[0])
    for i, t in enumerate(SPELLINGS):
        if m.parse(t) != ref:
            bad += 1
            print("SPELLING %d differs" % i)
    for t in EXTRA_VALID + SPELLINGS + random_sets(200):
        tab = m.parse(t)
        if m.parse(m.to_text(tab)) != tab:
            bad += 1
            print("round trip failed")
    print("corpus self-check:", "ok" if not bad else "%d problems" % bad, len(MALFORMED), "malformed")
    raise SystemExit(1 if bad else 0)
