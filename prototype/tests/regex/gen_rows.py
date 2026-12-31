#!/usr/bin/env python3
"""Seeded generator of regex corpus rows for lane 309 (std/regex), subset grammar of D1 to D5.

Usage: python3 gen_rows.py [--seed 309] [--count 2200] [--out generated_rows.tsv]
       python3 gen_rows.py --flags --seed 422 --count 600 --out flag_generated.tsv   (lane 422: inline flag groups)
       python3 gen_rows.py --quant-letters --out DIR   (lane 423: DIR/stack_rows.tsv and DIR/letter_rows.tsv)

Writes rows in the corpus row format (id, flags, pattern, text, expect; tab separated):
  - normal rows (count minus the refused and syntax rows below): valid subset patterns of 1 to 12
    top-level atoms, texts of 0 to 16 bytes over a b c space newline e-acute; expect P (PCRE2 decides);
    flag empty-loop when a quantified group (capturing or not) has a body that can match the empty text,
    computed here from the generator's own tree;
  - about 150 refused-feature rows: one refused construct (back-reference, look-around, named group,
    inline flag, atomic group, possessive quantifier, \\p class, class range above U+007F) inserted into
    a valid pattern; expect "E 2 <offset>" with the offset convention of NOTES.txt;
  - about 60 syntax-error rows: expect "E 1 -";
  - 3 pattern-too-big rows (4,097 bytes or more): expect "X 3 4096" (PCRE2 not consulted).
Ids start at 1001 (the hand rows use 1 to N). Deterministic: the same seed and count give the same file.
Lane 422: the inline flags (?i), (?m), (?-i) and (?i:a) are supported now, so a refused_row that draws one of them
writes the expectation P (PCRE2 answers) instead of "E 2"; the draws, the patterns, the texts and the ids are untouched.
(?s) and (?U) stay "E 2". With --flags the generator writes another file (ids from 6001): valid patterns with flag
groups (?i) (?m) (?-i) (?i-m) (?i:...) (?-m:...) and the like, texts over a b c A B C space newline and e-acute,
every row expect P; flags gen,flag (and empty-loop where a quantified group body can match the empty text).
Lane 423 (--quant-letters, no seed: the rows are a fixed grid): stack_rows.tsv (ids from 8001) is every ordered pair of the 12
quantifier forms (* + ? {2} {2,} {1,3} and each with a lazy ?) on the atoms a and (a): 288 rows. PCRE2 10.49 refuses 264 of
them (E 1 -); the other 24 are the lazy spelling (expect P) and the possessive spelling (E 2 at the +) of one quantifier.
letter_rows.tsv (ids from 8401) is each of the 52 ASCII letters in the four positions (?X)a, (?X:a), (?iX)a and (?i-X)a:
208 rows; the letters PCRE2 accepts are in LETTER_FIRST and LETTER_LATER (taken from the oracle; gen_pcre2 warns on stderr
when a row disagrees), a letter the engine supports (i, m) is a P row, any other accepted letter is E 2 at the open
parenthesis, every other letter is E 1 -.
Percent-encoding: a newline in a text is written %0A; everything else is written as its UTF-8 bytes.
"""
import argparse
import random
import sys

FIRST_ID = 1001
REFUSED = 150
SYNTAX = 60
BIG = 3
SUPPORTED_FLAGS = ("(?i)", "(?m)", "(?i:a)", "(?-i)")  # lane 422: answered by PCRE2, no longer "E 2"
FLAG_FIRST_ID = 6001

ATOM_LIT = ["a", "b", "c", " ", "é"]
ESCAPES = ["\\d", "\\D", "\\w", "\\W", "\\s", "\\S", "\\n", "\\t", "\\r", "\\f", "\\a", "\\e",
           "\\x41", "\\x7f", "\\x2e", "\\x20", "\\.", "\\*", "\\+", "\\?", "\\(", "\\)", "\\[", "\\]",
           "\\{", "\\}", "\\|", "\\^", "\\$", "\\\\"]
CLASS_RANGES = ["a-c", "b-c", "x-z", "0-9", "A-C", "a-z"]
CLASS_CHARS = ["a", "b", "c", " ", "x", "é"]
CLASS_ESCAPES = ["\\d", "\\w", "\\s", "\\D", "\\W", "\\S"]
ANCHORS = ["^", "$", "\\b", "\\B"]
QUANTS = [("*", 0), ("+", 1), ("?", 0), ("*?", 0), ("+?", 1), ("??", 0)]
TEXT_TOKENS = ["a", "b", "c", " ", "\n", "é"]


def gen_quant(rng):
    r = rng.random()
    if r < 0.55:
        return rng.choice(QUANTS)
    kind = rng.random()
    if kind < 0.3:
        n = rng.randint(1, 3)
        return "{%d}" % n, n  # lazy forms of {n} and {n,} are not in the subset
    if kind < 0.6:
        n = rng.randint(0, 2)
        return "{%d,}" % n, n
    n = rng.randint(0, 3)
    m = rng.randint(max(n, 1), 4)
    q = "{%d,%d}" % (n, m)
    if rng.random() < 0.3:
        q += "?"  # lazy {n,m}? is in the subset
    return q, n


def gen_class(rng):
    neg = rng.random() < 0.25
    items = []
    for _ in range(rng.randint(1, 3)):
        r = rng.random()
        if r < 0.4:
            items.append(rng.choice(CLASS_RANGES))
        elif r < 0.75:
            items.append(rng.choice(CLASS_CHARS))
        else:
            items.append(rng.choice(CLASS_ESCAPES))
    return "[" + ("^" if neg else "") + "".join(items) + "]"


def gen_atom(rng, depth):
    kinds = ["lit", "dot", "class", "esc", "group", "anchor"]
    weights = [30, 7, 12, 12, 18 if depth < 3 else 0, 8]
    kind = rng.choices(kinds, weights)[0]
    if kind == "lit":
        return {"kind": "simple", "text": rng.choice(ATOM_LIT), "quant": None, "qmin": 0}
    if kind == "dot":
        return {"kind": "simple", "text": ".", "quant": None, "qmin": 0}
    if kind == "class":
        return {"kind": "simple", "text": gen_class(rng), "quant": None, "qmin": 0}
    if kind == "esc":
        return {"kind": "simple", "text": rng.choice(ESCAPES), "quant": None, "qmin": 0}
    if kind == "anchor":
        return {"kind": "anchor", "text": rng.choice(ANCHORS), "quant": None, "qmin": 0}
    capt = rng.random() < 0.6
    nalts = 1 if rng.random() < 0.7 else rng.choice([2, 3])
    alts = [gen_seq(rng, depth + 1, 1, 3) for _ in range(nalts)]
    atom = {"kind": "group", "text": "", "alts": alts, "capt": capt, "quant": None, "qmin": 0}
    return atom


def gen_seq(rng, depth, lo, hi):
    return [gen_atom(rng, depth) for _ in range(rng.randint(lo, hi))]


def quantify(rng, atom):
    if atom["kind"] == "anchor" or rng.random() >= 0.35:
        return
    q, qmin = gen_quant(rng)
    if atom["kind"] == "group" and body_nullable(atom) and rng.random() >= 0.2:
        return  # keeps the empty-loop share of the corpus small
    atom["quant"], atom["qmin"] = q, qmin


def gen_pattern_tree(rng):
    total = rng.randint(1, 12)
    seq = []
    for _ in range(total):
        atom = gen_atom(rng, 0)
        quantify(rng, atom)
        seq.append(atom)
    alts = [seq]
    if total >= 2 and rng.random() < 0.2:
        cut = rng.randint(1, total - 1)
        alts = [seq[:cut], seq[cut:]]
    return alts


def nullable_seq(seq):
    return all(nullable_atom(a) for a in seq)


def body_nullable(atom):
    return any(nullable_seq(s) for s in atom["alts"])


def nullable_atom(a):
    base = a["kind"] in ("anchor", "flag") or (a["kind"] == "group" and body_nullable(a))
    if a["quant"] is not None:
        return a["qmin"] == 0 or base
    return base


def has_empty_loop(alts):
    """True when some quantified group (capturing or not) has a body that can match the empty text."""
    def walk(seq):
        for a in seq:
            if a["kind"] != "group":
                continue
            if a["quant"] is not None and body_nullable(a):
                return True
            for s in a["alts"]:
                if walk(s):
                    return True
        return False
    return any(walk(s) for s in alts)


def render_seq(seq):
    out = []
    for a in seq:
        if a["kind"] == "group":
            inner = "|".join(render_seq(s) for s in a["alts"])
            body = "(" + ("" if a["capt"] else "?:") + inner + ")"
        else:
            body = a["text"]
        out.append(body + (a["quant"] or ""))
    return "".join(out)


def render_alts(alts):
    return "|".join(render_seq(s) for s in alts)


def encode_text(text):
    return text.replace("\n", "%0A")


def gen_text(rng):
    target = rng.randint(0, 16)
    cur = 0
    out = []
    while cur < target:
        options = [t for t in TEXT_TOKENS if t != "é" or cur + 2 <= target]
        tok = rng.choice(options)
        out.append(tok)
        cur += len(tok.encode("utf-8"))
    return "".join(out)


def blen(s):
    return len(s.encode("utf-8"))


def refused_row(rng):
    """One refused construct inserted into a valid prefix; returns (pattern, expect)."""
    kind = rng.choices(["backref", "look", "named", "inline", "atomic", "possessive", "prop", "range"],
                       [15, 25, 15, 20, 15, 20, 20, 20])[0]
    prefix_atoms = []
    for _ in range(rng.randint(0, 3)):
        atom = gen_atom(rng, 1)
        quantify(rng, atom)
        prefix_atoms.append(atom)
    suffix_atoms = []
    for _ in range(rng.randint(0, 2)):
        atom = gen_atom(rng, 1)
        quantify(rng, atom)
        suffix_atoms.append(atom)
    if kind == "backref":
        head = "(a)" + render_seq(prefix_atoms)
        construct = "\\1"
        off = blen(head)
    elif kind == "look":
        head = render_seq(prefix_atoms)
        construct = rng.choice(["(?=", "(?!", "(?<=", "(?<!"]) + rng.choice(["a", "b", "é"]) + ")"
        off = blen(head)
    elif kind == "named":
        head = render_seq(prefix_atoms)
        construct = rng.choice(["(?<n>", "(?P<n>", "(?'n'", "(?<name>"]) + "a)"
        off = blen(head)
    elif kind == "inline":
        head = render_seq(prefix_atoms)
        construct = rng.choice(["(?i)", "(?s)", "(?m)", "(?i:a)", "(?-i)", "(?U)"])
        off = blen(head)
        if construct in SUPPORTED_FLAGS:
            return head + construct + render_seq(suffix_atoms), "P"
    elif kind == "atomic":
        head = render_seq(prefix_atoms)
        construct = "(?>" + rng.choice(["a", "ab", "b+"]) + ")"
        off = blen(head)
    elif kind == "possessive":
        last = {"kind": "simple", "text": rng.choice(["a", "b", "."]), "quant": None, "qmin": 0}
        last["quant"] = rng.choice(["*", "+", "?"])
        head = render_seq(prefix_atoms + [last])
        construct = "+"
        off = blen(head)
    elif kind == "prop":
        head = render_seq(prefix_atoms)
        construct = rng.choice(["\\p{L}", "\\pL", "\\P{Lu}", "\\p{Greek}", "\\PL"])
        off = blen(head)
    else:
        head = render_seq(prefix_atoms)
        lo, hi = rng.choice([("a", "é"), ("x", "€"), ("é", "ü"), ("Ü", "ÿ")])
        construct = "[" + lo + "-" + hi + "]"
        off = blen(head) + 1
    pattern = head + construct + render_seq(suffix_atoms)
    return pattern, "E 2 %d" % off


def syntax_row(rng):
    base = render_seq([gen_atom(rng, 1) for _ in range(rng.randint(1, 3))])
    choice = rng.randrange(9)
    if choice == 0:
        return base + ")"
    if choice == 1:
        return "(" + base
    if choice == 2:
        return "*" + base
    if choice == 3:
        return base + "x{3,2}"
    if choice == 4:
        return base + "[z-a]"
    if choice == 5:
        return base + "[abc"
    if choice == 6:
        return base + "\\"
    if choice == 7:
        return base + "|*"
    return base + "(*)"



# ---------- lane 422: rows with inline flag groups (--flags) ----------
F_LIT = ["a", "b", "c", "A", "B", "C", " ", "z", "Z", "é"]
F_ESCAPES = ["\\d", "\\w", "\\s", "\\W", "\\x41", "\\x61", "\\x42", "\\n", "\\.", "\\x7a", "\\x5a"]
F_RANGES = ["a-c", "A-C", "b-d", "x-z", "X-Z", "a-z", "Z-a", "0-9", "B-D"]
F_CHARS = ["a", "b", "c", "A", "B", "C", "x", "X", " "]
F_FLAG_TOKENS = ["(?i)", "(?m)", "(?im)", "(?mi)", "(?-i)", "(?-m)", "(?i-m)", "(?m-i)", "(?ii)", "(?i-i)", "(?)", "(?-)", "(?i-)", "(?-im)"]
F_GROUP_FLAGS = ["i", "m", "im", "-i", "-m", "i-m", "m-i", "-im", "mi", ""]
F_ANCHORS = ["^", "$", "^", "$", "\\b", "\\B"]
F_TEXT = ["a", "b", "c", "A", "B", "C", " ", "\n", "\n", "é", "z", "Z"]


def fgen_class(rng):
    neg = rng.random() < 0.3
    items = []
    for _ in range(rng.randint(1, 3)):
        r = rng.random()
        if r < 0.4:
            items.append(rng.choice(F_RANGES))
        elif r < 0.85:
            items.append(rng.choice(F_CHARS))
        else:
            items.append(rng.choice(CLASS_ESCAPES))
    return "[" + ("^" if neg else "") + "".join(items) + "]"


def fgen_atom(rng, depth):
    kinds = ["lit", "dot", "class", "esc", "group", "anchor", "flag"]
    weights = [28, 5, 14, 8, 16 if depth < 3 else 0, 10, 14]
    kind = rng.choices(kinds, weights)[0]
    if kind == "lit":
        return {"kind": "simple", "text": rng.choice(F_LIT), "quant": None, "qmin": 0}
    if kind == "dot":
        return {"kind": "simple", "text": ".", "quant": None, "qmin": 0}
    if kind == "class":
        return {"kind": "simple", "text": fgen_class(rng), "quant": None, "qmin": 0}
    if kind == "esc":
        return {"kind": "simple", "text": rng.choice(F_ESCAPES), "quant": None, "qmin": 0}
    if kind == "anchor":
        return {"kind": "anchor", "text": rng.choice(F_ANCHORS), "quant": None, "qmin": 0}
    if kind == "flag":
        return {"kind": "flag", "text": rng.choice(F_FLAG_TOKENS), "quant": None, "qmin": 0}
    capt = rng.random() < 0.45
    gflags = rng.choice(F_GROUP_FLAGS) if (not capt and rng.random() < 0.6) else ""
    nalts = 1 if rng.random() < 0.65 else rng.choice([2, 3])
    alts = [fgen_seq(rng, depth + 1, 1, 3) for _ in range(nalts)]
    return {"kind": "group", "text": "", "alts": alts, "capt": capt, "gflags": gflags, "quant": None, "qmin": 0}


def fgen_seq(rng, depth, lo, hi):
    return [fgen_atom(rng, depth) for _ in range(rng.randint(lo, hi))]


def fquantify(rng, atom):
    if atom["kind"] in ("anchor", "flag") or rng.random() >= 0.35:
        return
    q, qmin = gen_quant(rng)
    if atom["kind"] == "group" and body_nullable(atom) and rng.random() >= 0.2:
        return
    atom["quant"], atom["qmin"] = q, qmin


def frender_seq(seq):
    out = []
    for a in seq:
        if a["kind"] == "group":
            inner = "|".join(frender_seq(s) for s in a["alts"])
            if a["capt"]:
                body = "(" + inner + ")"
            elif a["gflags"]:
                body = "(?" + a["gflags"] + ":" + inner + ")"
            else:
                body = "(?:" + inner + ")"
        else:
            body = a["text"]
        out.append(body + (a["quant"] or ""))
    return "".join(out)


def fgen_text(rng):
    target = rng.randint(0, 16)
    cur = 0
    out = []
    while cur < target:
        options = [t for t in F_TEXT if t != "é" or cur + 2 <= target]
        tok = rng.choice(options)
        out.append(tok)
        cur += len(tok.encode("utf-8"))
    return "".join(out)


def gen_flag_rows(rng, count):
    rows = []
    n_el = 0
    while len(rows) < count:
        total = rng.randint(1, 9)
        seq = []
        for _ in range(total):
            atom = fgen_atom(rng, 0)
            fquantify(rng, atom)
            seq.append(atom)
        if rng.random() < 0.4:
            seq.insert(0, {"kind": "flag", "text": rng.choice(["(?i)", "(?m)", "(?im)", "(?i)", "(?mi)"]), "quant": None, "qmin": 0})
        alts = [seq]
        if len(seq) >= 2 and rng.random() < 0.2:
            cut = rng.randint(1, len(seq) - 1)
            alts = [seq[:cut], seq[cut:]]
        pattern = "|".join(frender_seq(s) for s in alts)
        if pattern.count("(") - pattern.count("(?") - pattern.count("\\(") > 16:
            continue
        # a flag group may not be followed by a quantifier: a rendered flag token is never quantified (fquantify)
        text = fgen_text(rng)
        el = has_empty_loop(alts)
        n_el += el
        rows.append(("gen,flag,empty-loop" if el else "gen,flag", pattern, encode_text(text), "P"))
    return rows, n_el


# ---------- lane 423: stacked quantifiers and flag letters (--quant-letters) ----------
STACK_FIRST_ID = 8001
LETTER_FIRST_ID = 8401
QUANT_FORMS = ["*", "+", "?", "{2}", "{2,}", "{1,3}"]
# The letters PCRE2 10.49 accepts right after (? (callout C, recursion R) and after a valid flag letter or the dash.
LETTER_FIRST = "aimnrsxCJRU"
LETTER_LATER = "aimnrsxJU"
LETTER_SUPPORTED = "im"
LETTER_POSITIONS = ["(?%s)a", "(?%s:a)", "(?i%s)a", "(?i-%s)a"]


def stack_rows():
    forms = QUANT_FORMS + [q + "?" for q in QUANT_FORMS]
    rows = []
    for atom in ("a", "(a)"):
        for q1 in forms:
            for q2 in forms:
                pat = atom + q1 + q2
                if q1 in QUANT_FORMS and q2 == "?":
                    rows.append(("gen,quant", pat, "aaaa", "P"))  # the lazy spelling of one quantifier
                elif q1 in QUANT_FORMS and q2 == "+":
                    rows.append(("gen,quant", pat, "aaaa", "E 2 %d" % (len(pat) - 1)))  # the possessive spelling: the +
                else:
                    rows.append(("gen,quant", pat, "aaaa", "E 1 -"))
    return rows


def letter_rows():
    letters = [chr(c) for c in range(97, 123)] + [chr(c) for c in range(65, 91)]
    rows = []
    for pos, tmpl in enumerate(LETTER_POSITIONS):
        ok = LETTER_FIRST if pos == 0 else LETTER_LATER
        for c in letters:
            pat = tmpl % c
            if c in LETTER_SUPPORTED:
                expect = "P"
            elif c in ok:
                expect = "E 2 0"
            else:
                expect = "E 1 -"
            rows.append(("gen,letter", pat, "a", expect))
    return rows


def write_quant_letters(outdir):
    import os
    for name, rows, first in (("stack_rows.tsv", stack_rows(), STACK_FIRST_ID), ("letter_rows.tsv", letter_rows(), LETTER_FIRST_ID)):
        with open(os.path.join(outdir, name), "w", encoding="utf-8", newline="\n") as f:
            for i, (flags, pattern, text, expect) in enumerate(rows, first):
                f.write("\t".join([str(i), flags, pattern, text, expect]) + "\n")
        sys.stderr.write("gen_rows: %s, %d rows\n" % (name, len(rows)))


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--seed", type=int, default=309)
    ap.add_argument("--count", type=int, default=2200)
    ap.add_argument("--out", default="generated_rows.tsv")
    ap.add_argument("--flags", action="store_true", help="lane 422: write the inline flag rows instead (ids from 6001)")
    ap.add_argument("--quant-letters", action="store_true",
                    help="lane 423: write stack_rows.tsv and letter_rows.tsv into the directory given by --out")
    args = ap.parse_args(argv)
    if args.quant_letters:
        write_quant_letters(args.out if args.out != "generated_rows.tsv" else ".")
        return
    if args.flags:
        rng = random.Random(args.seed)
        frows, fel = gen_flag_rows(rng, args.count)
        with open(args.out, "w", encoding="utf-8", newline="\n") as f:
            for i, (flags, pattern, text, expect) in enumerate(frows, FLAG_FIRST_ID):
                f.write("\t".join([str(i), flags, pattern, text, expect]) + "\n")
        sys.stderr.write("gen_rows: flags, seed %d, %d rows (%d with empty-loop)\n" % (args.seed, len(frows), fel))
        return
    normal = args.count - REFUSED - SYNTAX - BIG
    if normal < 1:
        ap.error("count too small")
    rng = random.Random(args.seed)
    rows = []  # (flags, pattern, text, expect)
    n_el = 0
    for _ in range(normal):
        alts = gen_pattern_tree(rng)
        pattern = render_alts(alts)
        text = gen_text(rng)
        el = has_empty_loop(alts)
        n_el += el
        flags = "gen,empty-loop" if el else "gen"
        rows.append((flags, pattern, encode_text(text), "P"))
    for _ in range(REFUSED):
        pattern, expect = refused_row(rng)
        rows.append(("gen", pattern, encode_text(gen_text(rng)), expect))
    for _ in range(SYNTAX):
        rows.append(("gen", syntax_row(rng), encode_text(gen_text(rng)), "E 1 -"))
    rows.append(("gen", "a" * 4097, "", "X 3 4096"))
    rows.append(("gen", "ab" * 2049, "", "X 3 4096"))
    rows.append(("gen", "é" * 2049, "", "X 3 4096"))
    with open(args.out, "w", encoding="utf-8", newline="\n") as f:
        for i, (flags, pattern, text, expect) in enumerate(rows, FIRST_ID):
            f.write("\t".join([str(i), flags, pattern, text, expect]) + "\n")
    sys.stderr.write("gen_rows: seed %d, %d rows (%d normal, %d with empty-loop, %d refused, %d syntax, %d too big)\n"
                     % (args.seed, len(rows), normal, n_el, REFUSED, SYNTAX, BIG))


if __name__ == "__main__":
    main(sys.argv[1:])
