#!/usr/bin/env python3
"""Helper of prototype/tests/rules_348.rs:

    run_ref.py driver OUT.cm        writes parse_driver.cm with the full corpora between its CORPUS markers
    run_ref.py expect-parse         prints the lines the driver must print (from model.py, and the hand table)
    run_ref.py expect-stream MODE SEED N [ACTIVE [SHADOW]]
    run_ref.py selfcheck            model against the hand-worked corpus (exit 1 on a difference)
"""
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import corpus  # noqa: E402
import model as m  # noqa: E402

N_RAND = 2000


def esc(b):
    s = b.decode("latin-1")
    return s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t")


def corpus_text(texts):
    for t in texts:
        assert b"~" not in t
    return "~".join(esc(t) for t in texts)


def sets():
    return corpus.random_sets(N_RAND)


def driver(out):
    src = open(os.path.join(HERE, "parse_driver.cm")).read()
    block = ("// CORPUS-BEGIN\nfn corp_mal(): Str {\n    \"%s\"\n}\n\nfn corp_spell(): Str {\n    \"%s\"\n}\n\n"
             "fn corp_rand(): Str {\n    \"%s\"\n}\n// CORPUS-END" % (
                 corpus_text([t for t, _, _ in corpus.MALFORMED]),
                 corpus_text(corpus.SPELLINGS + corpus.EXTRA_VALID),
                 corpus_text(sets())))
    src2 = re.sub(r"// CORPUS-BEGIN.*// CORPUS-END", lambda _: block, src, flags=re.S)
    assert src2 != src
    open(out, "w").write(src2)


def expect_parse():
    lines = []
    for i, (t, code, line) in enumerate(corpus.MALFORMED):
        lines.append("mal %d code= %d line= %d out= 0" % (i, code, line))
    ref = m.parse(corpus.SPELLINGS[0])
    for i, t in enumerate(corpus.SPELLINGS + corpus.EXTRA_VALID):
        tab = m.parse(t)
        lines.append("spell %d code= 0 eq= %d digest= %d" % (i, 1 if tab == ref else 0, m.digest(tab)))
    for i, t in enumerate(sets()):
        tab = m.parse(t)
        assert m.parse(m.to_text(tab)) == tab
        lines.append("set %d len= %d digest= %d ver= %d rules= %d rt= 1 chk= %d" % (
            i, len(tab), m.digest(tab), m.version(tab), m.rd(tab, 32), m.eval_hash(tab, 348 + i)))
    return lines


def selfcheck():
    bad = 0
    for i, (t, code, line) in enumerate(corpus.MALFORMED):
        try:
            m.parse(t)
            got = (0, 0)
        except m.Err as e:
            got = (e.code, e.line)
        if got != (code, line):
            bad += 1
            print("malformed %d: model %s, hand %s" % (i, got, (code, line)))
    ref = m.parse(corpus.SPELLINGS[0])
    for i, t in enumerate(corpus.SPELLINGS):
        if m.parse(t) != ref:
            bad += 1
            print("spelling %d differs" % i)
    print("malformed %d, spellings %d, random sets %d: %s" % (len(corpus.MALFORMED), len(corpus.SPELLINGS), N_RAND,
                                                              "ok" if not bad else "%d problems" % bad))
    return bad


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[0] == "driver":
        driver(a[1])
    elif a[0] == "expect-parse":
        print("\n".join(expect_parse()))
    elif a[0] == "expect-stream":
        mode, seed, n = a[1], int(a[2]), int(a[3])
        if mode == "v1":
            print("\n".join(m.run_v1(seed, n)))
        else:
            act = m.SETS[a[4]]
            sh = m.SETS[a[5]] if len(a) > 5 else None
            print("\n".join(m.run_stream(seed, n, act, sh)))
    elif a[0] == "expect-life":
        print("\n".join(m.life_run(int(a[1]), int(a[2]))))
    elif a[0] == "selfcheck":
        sys.exit(1 if selfcheck() else 0)
