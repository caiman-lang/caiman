#!/usr/bin/env python3
"""Check BACKLOG.md. Stdlib only.

Rows look like: | B-012 | item | source | severity | state | stream | category | pri | note |
The header must be exactly HEADER below. The enumerations (streams, categories, priorities) are the schema.

Blocking rules (exit 1):
  - the table header is the schema header; every row has exactly 8 cells after the id
  - ids are `B-` plus three or more digits, unique, in ascending order
  - every row has an item, a source, a severity/value, a state, a stream, a category and a priority
  - state is one of: open, scheduled in lane NNN, parked, done, rejected
  - `scheduled in lane NNN` names an existing lane file (lanes/queue/NNN-*.md or lanes/done/NNN-HANDOFF.md)
  - `parked` has `reopen:` in the note
  - stream is one of F, O, S, B; category is one of CATEGORIES; pri is one of P0, P1, P2, P3
  - a source that is a repository path (before any `#` or ` `) exists
  - ids of the committed version (git HEAD) are never removed (ids are stable and never reused)

Usage:
  python3 tools/backlog_check.py            check BACKLOG.md at the git top level
  python3 tools/backlog_check.py --summary  also print counts by state
  python3 tools/backlog_check.py --root DIR
  python3 tools/backlog_check.py --self-test
"""
import os
import re
import subprocess
import sys
import tempfile

STATES = ("open", "scheduled", "parked", "done", "rejected")
STREAMS = ("F", "O", "S", "B")
CATEGORIES = (
    "language-core", "types-traits", "checker-soundness", "runtime", "codegen",
    "measurement-method", "benchmarks", "profiling", "testing", "tooling-devex",
    "docs-process", "broker-product", "platform", "publication-security", "owner-decision",
)
PRIORITIES = ("P0", "P1", "P2", "P3")
HEADER = "| ID | Item | Source | Severity | State | Stream | Category | Pri | Note |"
LEGACY_HEADER = "| ID | Item | Source | Severity | State | Note |"
ROW = re.compile(r"^\|\s*(B-\d+)\s*\|(.*)\|\s*$")


def read(path):
    try:
        with open(path, encoding="utf-8") as fh:
            return fh.read()
    except OSError:
        return ""


def raw_rows(text):
    """[(id, [cells after the id])] for every table row, whatever its width."""
    out = []
    for ln in text.splitlines():
        m = ROW.match(ln)
        if m:
            out.append((m.group(1), [c.strip() for c in m.group(2).split("|")]))
    return out


def parse(text):
    """[(id, item, source, severity, state, stream, category, pri, note)] for rows with the schema width."""
    return [(i,) + tuple(c) for (i, c) in raw_rows(text) if len(c) == 8]


def parse_legacy(text):
    """[(id, item, source, severity, state, note)] for rows of the 6-column table before the schema change."""
    return [(i,) + tuple(c) for (i, c) in raw_rows(text) if len(c) == 5]


def state_word(state):
    return state.split()[0].lower() if state else ""


def source_path(src):
    tok = re.split(r"[#\s]", src.strip().strip("`"))[0]
    return tok if re.search(r"\.(md|txt|json|py|sh|rs|c|h|cm|tsv|toml)$", tok) else None


def check(root, previous_text=None):
    text = read(os.path.join(root, "BACKLOG.md"))
    raw = raw_rows(text)
    if not raw:
        return ["BACKLOG.md missing or has no B-### rows"], []
    problems = []
    headers = [ln.strip() for ln in text.splitlines() if ln.startswith("| ID |")]
    if headers != [HEADER]:
        problems.append("table header must be exactly: " + HEADER)
    seen, last = set(), 0
    rows = []
    for (i, cells) in raw:
        n = int(i[2:])
        if i in seen:
            problems.append("%s: duplicate id" % i)
        elif n <= last:
            problems.append("%s: ids must be ascending (after B-%03d)" % (i, last))
        seen.add(i)
        last = max(last, n)
        if len(cells) != 8:
            problems.append("%s: expected 8 cells after the id (item, source, severity, state, stream, category, pri, note), got %d" % (i, len(cells)))
            continue
        item, src, sev, state, stream, cat, pri, note = cells
        rows.append((i,) + tuple(cells))
        if not (item and src and sev and state and stream and cat and pri):
            problems.append("%s: item, source, severity, state, stream, category and pri are all required" % i)
            continue
        sw = state_word(state)
        if sw not in STATES:
            problems.append("%s: state %r is not one of %s" % (i, state, ", ".join(STATES)))
        if sw == "scheduled":
            m = re.search(r"lane\s+(\d{3})", state)
            if not m:
                problems.append("%s: `scheduled` must say `scheduled in lane NNN`" % i)
            else:
                nn = m.group(1)
                q = os.path.join(root, "lanes", "queue")
                has = os.path.isdir(q) and any(f.startswith(nn + "-") for f in os.listdir(q))
                if not (has or os.path.exists(os.path.join(root, "lanes", "done", nn + "-HANDOFF.md"))):
                    problems.append("%s: scheduled lane %s has no file in lanes/queue or lanes/done" % (i, nn))
        if sw == "parked" and "reopen:" not in note.lower():
            problems.append("%s: parked needs `reopen:` in the note" % i)
        if stream not in STREAMS:
            problems.append("%s: stream %r is not one of %s" % (i, stream, ", ".join(STREAMS)))
        if cat not in CATEGORIES:
            problems.append("%s: category %r is not one of the %d categories in backlog_check.py" % (i, cat, len(CATEGORIES)))
        if pri not in PRIORITIES:
            problems.append("%s: pri %r is not one of %s" % (i, pri, ", ".join(PRIORITIES)))
        sp = source_path(src)
        if sp and not os.path.exists(os.path.join(root, sp)):
            problems.append("%s: source file %s does not exist" % (i, sp))
    if previous_text:
        gone = [i for (i, _) in raw_rows(previous_text) if i not in seen]
        if gone:
            problems.append("ids removed since the committed version (never remove or reuse ids): " + ", ".join(gone[:10]))
    return problems, rows


def committed(root):
    r = subprocess.run(["git", "-C", root, "show", "HEAD:BACKLOG.md"], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None


def summary(rows):
    c = {}
    for r in rows:
        c[state_word(r[4])] = c.get(state_word(r[4]), 0) + 1
    return ", ".join("%d %s" % (c[k], k) for k in STATES if k in c)


def self_test():
    import unittest

    good = (HEADER + "\n|---|---|---|---|---|---|---|---|---|\n"
            "| B-001 | thing | lanes/done/001-HANDOFF.md#x | high | open | F | language-core | P1 | n |\n")

    class T(unittest.TestCase):
        def mk(self, body, files=()):
            d = tempfile.mkdtemp()
            for f in files:
                p = os.path.join(d, f)
                os.makedirs(os.path.dirname(p), exist_ok=True)
                open(p, "w").close()
            open(os.path.join(d, "BACKLOG.md"), "w").write(body)
            return d

        def test_ok(self):
            d = self.mk(good, ["lanes/done/001-HANDOFF.md"])
            self.assertEqual(check(d)[0], [])

        def test_missing_source_file(self):
            self.assertEqual(len(check(self.mk(good))[0]), 1)

        def test_states(self):
            d = self.mk(good.replace("| open |", "| scheduled in lane 007 |"), ["lanes/done/001-HANDOFF.md"])
            self.assertEqual(len(check(d)[0]), 1)  # lane 007 file missing
            d = self.mk(good.replace("| open |", "| scheduled in lane 007 |"), ["lanes/done/001-HANDOFF.md", "lanes/queue/007-x.md"])
            self.assertEqual(check(d)[0], [])
            d = self.mk(good.replace("| open |", "| parked |"), ["lanes/done/001-HANDOFF.md"])
            self.assertEqual(len(check(d)[0]), 1)
            d = self.mk(good.replace("| open | F | language-core | P1 | n |", "| parked | F | language-core | P3 | reopen: if X |"), ["lanes/done/001-HANDOFF.md"])
            self.assertEqual(check(d)[0], [])
            d = self.mk(good.replace("| open |", "| maybe |"), ["lanes/done/001-HANDOFF.md"])
            self.assertEqual(len(check(d)[0]), 1)

        def test_schema_columns(self):
            f = ["lanes/done/001-HANDOFF.md"]
            d = self.mk(good.replace("| F |", "| X |"), f)
            self.assertTrue(any("stream" in p for p in check(d)[0]))
            d = self.mk(good.replace("| language-core |", "| made-up |"), f)
            self.assertTrue(any("category" in p for p in check(d)[0]))
            d = self.mk(good.replace("| P1 |", "| P9 |"), f)
            self.assertTrue(any("pri" in p for p in check(d)[0]))
            d = self.mk(good.replace("| P1 | n |", "| n |"), f)
            self.assertTrue(any("8 cells" in p for p in check(d)[0]))
            d = self.mk(good.replace(HEADER, LEGACY_HEADER), f)
            self.assertTrue(any("header" in p for p in check(d)[0]))

        def test_ids(self):
            row = "| B-001 | thing | lanes/done/001-HANDOFF.md | high | open | F | language-core | P1 | n |\n"
            d = self.mk(good + row, ["lanes/done/001-HANDOFF.md"])
            self.assertTrue(any("duplicate" in p for p in check(d)[0]))
            d = self.mk(good, ["lanes/done/001-HANDOFF.md"])
            prev = good + "| B-002 | gone | lanes/done/001-HANDOFF.md | low | open | F | language-core | P3 | n |\n"
            self.assertTrue(any("removed" in p for p in check(d, prev)[0]))
            # the committed version may still be in the old six-column layout: its ids still count
            old = "| B-002 | gone | lanes/done/001-HANDOFF.md | low | open | n |\n"
            self.assertTrue(any("removed" in p for p in check(d, old)[0]))

        def test_empty(self):
            self.assertTrue(check(self.mk("nothing"))[0])

    res = unittest.TextTestRunner(verbosity=1).run(unittest.defaultTestLoader.loadTestsFromTestCase(T))
    return 0 if res.wasSuccessful() else 1


def main(argv):
    root, show, st = None, False, False
    it = iter(argv)
    for a in it:
        if a == "--root":
            root = next(it)
        elif a == "--summary":
            show = True
        elif a == "--self-test":
            st = True
        else:
            print(__doc__)
            return 2
    if st:
        return self_test()
    if root is None:
        r = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True)
        root = r.stdout.strip() or os.getcwd()
    problems, rows = check(root, committed(root))
    for p in problems:
        print("backlog_check: " + p)
    if show or not problems:
        print("backlog_check: %d items (%s)" % (len(rows), summary(rows)))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
