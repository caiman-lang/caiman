#!/usr/bin/env python3
"""Lane 170 (B-459): shows that each Part B mutant of a child-test set needs ONE repair.
For every pair gen/<set>/L<n>/fNN.cm (the mutant) and fNN.orig.cm (the original) it checks that
  (a) the two differ by exactly one token (one token inserted, deleted or replaced; the tokens are those of tools/layer_check.py), and
  (b) the key of the original, key/<set>/L<n>/fNN.out, is not ERROR (the original runs; its repair is the answer).
Usage: single_repair.py [--set programs_v4] [--note programs_v3]   (prints one line per set: `<set>: K of N pairs`; exit 1 when the
  main set has a pair that fails; the --note set is only reported). Reads files only; needs no compiler."""
import os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOK = re.compile(r'"(?:[^"\\\n]|\\.)*"|[A-Za-z_][A-Za-z_0-9]*|\d+(?:\.\d+)?|=>|->|==|!=|<=|>=|&&|\|\||\.\.|::|[^\sA-Za-z_0-9]')


def tokens(text):
    return TOK.findall(re.sub(r"//[^\n]*", "", text))


def one_token_apart(a, b):
    """True when token lists a and b differ by one insertion, one deletion or one replacement."""
    if a == b:
        return False
    if len(a) == len(b):
        return sum(x != y for x, y in zip(a, b)) == 1
    if abs(len(a) - len(b)) != 1:
        return False
    s, l = (a, b) if len(a) < len(b) else (b, a)
    i = 0
    while i < len(s) and s[i] == l[i]:
        i += 1
    return s[i:] == l[i + 1:]


def check_set(name):
    good, total = 0, 0
    for layer in range(4):
        d = os.path.join(HERE, "gen", name, f"L{layer}")
        for fn in sorted(os.listdir(d)) if os.path.isdir(d) else []:
            m = re.fullmatch(r"(f\d+)\.orig\.cm", fn)
            if not m:
                continue
            fid = m.group(1)
            total += 1
            orig = open(os.path.join(d, fn)).read()
            mut = open(os.path.join(d, fid + ".cm")).read()
            key = open(os.path.join(HERE, "key", name, f"L{layer}", fid + ".out")).read().strip()
            ok_tok = one_token_apart(tokens(orig), tokens(mut))
            ok_key = key != "ERROR" and key != ""
            if ok_tok and ok_key:
                good += 1
            else:
                print(f"  {name} L{layer}/{fid}: " + ("" if ok_tok else "not exactly one token apart; ") + ("" if ok_key else "the key of the original is ERROR or empty"))
    return good, total


def main():
    a = sys.argv[1:]
    main_set, note_set = "programs_v4", "programs_v3"
    while a:
        if a[0] == "--set":
            main_set, a = a[1], a[2:]
        elif a[0] == "--note":
            note_set, a = a[1], a[2:]
        else:
            raise SystemExit("usage: single_repair.py [--set S] [--note S]")
    g, t = check_set(main_set)
    print(f"{main_set}: {g} of {t} pairs are one token apart with a clean original")
    if note_set:
        g2, t2 = check_set(note_set)
        print(f"note: {note_set}: {g2} of {t2} pairs are one token apart with a clean original")
    return 0 if t and g == t else 1


if __name__ == "__main__":
    sys.exit(main())
