#!/usr/bin/env python3
"""Classify BACKLOG.md rows: stream, category and priority, by one documented rule table. Stdlib only.

The rule table is RULES below. Each rule is (name, regex, category). The regex is matched
(case-insensitively) against the item text and the source of a row, joined. The FIRST matching rule
wins, so the table runs most specific first. A row that no rule matches gets the fallback
(stream S, category docs-process, priority P2) and is listed as unclassified.

Stream comes from the category (CATEGORY_STREAM). Three categories are flexible: runtime, codegen
and owner-decision are stream O when the row talks about cost or speed (OPT_RE), else stream F.

Priority (priority()), first rule that applies:
  - state parked                                   -> P3 (a parked item waits for its reopen trigger)
  - note says the gate is blocked or a wrong result is on main   -> P0
  - severity high, or value:high                   -> P1
  - value:medium, or severity medium               -> P2
  - value:low, or severity low                     -> P3
  - anything else                                  -> P2
State done or rejected keeps the computed priority (it does not matter for the views).

Usage:
  python3 tools/backlog_rules.py                 print the counts per stream, category and priority (dry run)
  python3 tools/backlog_rules.py --unclassified FILE   also write the unmatched rows (id and item) to FILE
  python3 tools/backlog_rules.py --migrate       rewrite BACKLOG.md: add the Stream, Category and Pri columns
  python3 tools/backlog_rules.py --self-test
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import backlog_check as bc  # noqa: E402

STREAMS = bc.STREAMS
CATEGORIES = bc.CATEGORIES
PRIORITIES = bc.PRIORITIES

CATEGORY_STREAM = {
    "language-core": "F", "types-traits": "F", "checker-soundness": "F",
    "measurement-method": "O", "benchmarks": "O", "profiling": "O",
    "testing": "S", "tooling-devex": "S", "docs-process": "S", "platform": "S",
    "publication-security": "S", "broker-product": "B",
    "runtime": None, "codegen": None, "owner-decision": None,  # None: O if OPT_RE matches, else F
}

OPT_RE = re.compile(
    r"speed|faster|perf|alloc|cost|cycle|\bus\b|latency|throughput|bench|profil|measur|lever|"
    r"instruction|ceiling|percent|%|\bMiB\b|\bMB\b|peak|kernel|gcc|-O\d|-f[a-z]|inline|unroll|peel|"
    r"fusion|zero|copy|syscall|\bCPU\b|req/s|bar\b|frames|pool|memory-bound|core\b",
    re.I)

# (name, item regex, source regex or None, category). A row matches a rule when the item text matches the
# item regex or the source matches the source regex (None: that half never matches). First match wins;
# the table is most specific first. The source regexes are path rules; topic words are matched in the item only,
# so a lane file name never decides a row.
RULES = [
    ("owner decision", r"owner decision|owner-decision|open question|owner (to )?decid|owner reads|"
                       r"owner says|left open|for the owner|owner.*decides|^Decide|architect decid|"
                       r"architect decision|decide with architect|cut from v1|cut from",
     r"^DECISIONS\.md\s+## Open", "owner-decision"),
    ("publication and host data", r"\bpublish|host address|secret|credential|password|login|privacy|"
                                  r"license|copyright|NOTICE|author metadata|DRAFT",
     r"PUBLISH_AUDIT", "publication-security"),
    ("benchmark source paths", None, r"^bench/|/bench/", "benchmarks"),
    ("compiler levers", r"inliner|escape analysis|devirtualiz|bounds-check|check elimination|range facts|"
                        r"loop facts", None, "codegen"),
    ("runtime levers", r"zeroing|zeroed|\bframes?\b|\bCRC\b|crc32|sendfile|arena|syscall|\bcopy\b|copies|"
                       r"read-ahead|buffer|\btimers?\b", None, "runtime"),
    ("broker and Kafka", r"broker|kafka|\bProduce\b|\bFetch\b|\bH[1-4]\b|tmpfs|Disk series|\bB4\b|"
                         r"\bserve\b|Redpanda|customer", r"^broker/", "broker-product"),
    ("profile and instruction sources", r"instructions", r"PROFILE_", "measurement-method"),
    ("measurement method", r"measurement|methodolog|host W\b|noise|interval|pre-regist|prediction|"
                           r"calibrat|statistic|rate base|open.loop|\bW\b|twin|\bbars?\b|laptop|\bload\b", None,
     "measurement-method"),
    ("benchmark suites", r"\bbench|corpus|suite|kernel|\bfib\b|leetcode|\bK[0-9]\b", None, "benchmarks"),
    ("profiling and allocation tooling", r"profil|callgrind|pprof|counters?\b|allocation|heap stat|"
                                         r"resource record", None, "profiling"),
    ("leaks and memory safety in C", r"leak|double.?free|\bown\(|\bBytes\b|\bfree|use.after", None, "runtime"),
    ("checker soundness", r"soundness|\bE0\d{3}\b|checker|alias|\bmoves?\b|borrow|\blend\b|wrong result|E01\d|"
                          r"with_cap|reference detection|token-based",
     None, "checker-soundness"),
    ("tests and fixtures", r"\btests?\b|fixture|oracle|fuzz|matrix|coverage|flaky|hang|shrink|assert|test_|"
                           r"differential|simulator|replay",
     None, "testing"),
    ("runtime", r"runtime|rt_[a-z_]+|channel|scheduler|allocator|debug-heap|\bheap\b|frames?\b|suspend|"
                r"\bpool\b|syscall|copies|zeroing|\bCRC\b|memory-bound|sendfile|EPOLL|epoll|socket|connect|"
                r"deadline|IPv6|\bDNS\b|\bUDP\b|buffer|try_recv|\brecv|file_open|IoError|disagree|"
                r"cache misses|tcp", r"runtime/|rt_[a-z_]*\.h", "runtime"),
    ("codegen and lowering", r"\bgcc\b|-O\d|-f[a-z-]+|\bC backend|\bemit|codegen|lowering|\bMIR\b|inliner|"
                             r"check elimination|fusion|peel|unroll", None, "codegen"),
    ("traits, generics and types", r"trait|generic|\bdyn\b|sealed|registry|type param|\bstructs?\b|"
                                   r"\benum\b|List\[|Convert\[|\bFloat\b|derivation|wire type|schema", None,
     "types-traits"),
    ("language features", r"syntax|grammar|keyword|pattern|var param|parameter|\bslices?\b|loop|recursion|"
                          r"tail call|closure|iterator|import|operator|literal|feature|language|mutation|"
                          r"\bmatch\b|parse|visibility|\bpub\b|manifest|package|effect|handler|"
                          r"for x in|\bJSON\b|UTF-8|bare return|list type|\bGap G", None, "language-core"),
    ("platform boundary", r"platform|windows|\bmacos\b|\barm\b|\bffi\b|wslc?\b|adapter|\bport\b|\btarget\b|"
                          r"IOCP|kqueue|backend", None, "platform"),
    ("docs, gate, board and lane process", r"\bdocs?\b|documentation|\blanes?\b|\bgate\b|\bboard\b|handoff|"
                                            r"\bprocess\b|index|backlog|header|README|START_HERE|AGENTS|"
                                            r"supervisor|changelog|guide|DECISIONS|DOCS_MAP|\.md\b|worktree|"
                                            r"images?\b|\btars?\b|git init|scratch",
     r"^docs/|^DOCS_MAP|^BOARD|^BACKLOG|^README|^AGENTS|^START_HERE", "docs-process"),
    ("tools and developer experience", r"tools/|\btool\b|lint|formatter|diagnostic|error message|\bCLI\b|"
                                       r"caiman one|warning", r"^tools/", "tooling-devex"),
]


FALLBACK = ("unclassified", "docs-process")
NOTE_P0 = re.compile(r"blocked gate|gate is (red|blocked|broken)|wrong result on main|on main is wrong", re.I)


def classify(item, source):
    """(rule name, category) for the first matching rule, or (None, FALLBACK category)."""
    for name, item_rx, src_rx, cat in RULES:
        if (item_rx and re.search(item_rx, item, re.I)) or (src_rx and re.search(src_rx, source)):
            return name, cat
    return None, FALLBACK[1]


def stream_for(category, item, source):
    s = CATEGORY_STREAM.get(category)
    if s is None:
        s = "O" if OPT_RE.search(item + " " + source) else "F"
    return s


def priority(state, sev, note):
    """sev is the severity column (high, medium, low, value:high ...)."""
    st = (state or "").split()[0].lower() if state else ""
    if st == "parked":
        return "P3"
    if NOTE_P0.search(note or ""):
        return "P0"
    sev = (sev or "").lower()
    if sev in ("high", "value:high"):
        return "P1"
    if sev in ("medium", "value:medium"):
        return "P2"
    if sev in ("low", "value:low"):
        return "P3"
    return "P2"


def classify_row(row):
    """row = (id, item, source, sev, state, note) -> dict with stream, category, pri, rule."""
    rid, item, src, sev, state, note = row
    rule, cat = classify(item, src)
    return {
        "id": rid, "rule": rule, "category": cat,
        "stream": stream_for(cat, item, src),
        "pri": priority(state, sev, note),
        "unmatched": rule is None,
    }


def counts(results, key):
    out = {}
    for r in results:
        out[r[key]] = out.get(r[key], 0) + 1
    return out


def self_test():
    import unittest

    class T(unittest.TestCase):
        def test_rules_first_match(self):
            self.assertEqual(classify("Owner decision: enable the lane supervisor", "lanes/x.md")[1], "owner-decision")
            self.assertEqual(classify("own(x) on a borrow parameter likely double-frees in C", "lanes/done/002-HANDOFF.md#open-findings")[1], "runtime")
            self.assertEqual(classify("checker misses alias", "DECISIONS.md")[1], "checker-soundness")
            self.assertEqual(classify("Kafka disk sweep", "lanes/done/014.md")[1], "broker-product")
            self.assertEqual(classify("something", "bench/x.md")[1], "benchmarks")

        def test_priority(self):
            self.assertEqual(priority("open", "high", ""), "P1")
            self.assertEqual(priority("open", "value:medium", ""), "P2")
            self.assertEqual(priority("open", "value:low", ""), "P3")
            self.assertEqual(priority("parked", "high", "reopen: x"), "P3")
            self.assertEqual(priority("open", "high", "gate is blocked by this"), "P0")

        def test_stream_flexible(self):
            self.assertEqual(stream_for("runtime", "frames cost 5 us", "x"), "O")
            self.assertEqual(stream_for("runtime", "channel close bug", "x"), "F")

        def test_fallback(self):
            self.assertIsNone(classify("zzz qqq", "nothing.md")[0])

    res = unittest.TextTestRunner(verbosity=0).run(unittest.defaultTestLoader.loadTestsFromTestCase(T))
    return 0 if res.wasSuccessful() else 1


def main(argv):
    if "--self-test" in argv:
        return self_test()
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    path = os.path.join(root, "BACKLOG.md")
    with open(path, encoding="utf-8") as fh:
        text = fh.read()
    if not bc.parse_legacy(text):
        return report_stored(bc.parse(text))
    rows = bc.parse_legacy(text)
    results = []
    for (rid, item, src, sev, state, note) in rows:
        r = classify_row((rid, item, src, sev, state, note))
        r["state"] = state
        r["row"] = (rid, item, src, sev, state, note)
        results.append(r)
    unm = [r for r in results if r["unmatched"]]
    if "--unclassified" in argv:
        out = argv[argv.index("--unclassified") + 1]
        os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
        with open(out, "w", encoding="utf-8") as fh:
            fh.write("# rows no rule in tools/backlog_rules.py matches (stream S, docs-process, P2); refine the rules or set by hand\n")
            for r in unm:
                fh.write("%s\t%s\n" % (r["id"], r["row"][1]))
    for key in ("stream", "category", "pri"):
        c = counts(results, key)
        print(key + ": " + ", ".join("%s %d" % (k, c[k]) for k in sorted(c)))
    print("unclassified: %d" % len(unm))
    if "--migrate" in argv:
        new = migrate_text(text, results)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(new)
        print("migrated BACKLOG.md")
    return 0


def report_stored(rows):
    """The table is already migrated: print the counts stored in its columns."""
    for idx, key in ((5, "stream"), (6, "category"), (7, "pri")):
        c = counts([{key: r[idx]} for r in rows], key)
        print(key + ": " + ", ".join("%s %d" % (k, c[k]) for k in sorted(c)))
    print("unclassified: 0 (table already migrated; %d rows)" % len(rows))
    return 0


def migrate_text(text, results):
    """Rewrite the table: header and separator with the new columns, each row with Stream, Category, Pri."""
    by_id = {r["id"]: r for r in results}
    out = []
    for ln in text.split("\n"):
        if ln == bc.LEGACY_HEADER:
            out.append(bc.HEADER)
            continue
        if ln == "|---|---|---|---|---|---|":
            out.append("|---|---|---|---|---|---|---|---|---|")
            continue
        m = bc.ROW.match(ln)
        if m and m.group(1) in by_id:
            r = by_id[m.group(1)]
            cells = [c.strip() for c in m.group(2).split("|")]
            if len(cells) != 5:
                raise ValueError("%s: expected 5 cells before migration, got %d" % (m.group(1), len(cells)))
            item, src, sev, state, note = cells
            out.append("| %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
                m.group(1), item, src, sev, state, r["stream"], r["category"], r["pri"], note))
            continue
        out.append(ln)
    return "\n".join(out)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
