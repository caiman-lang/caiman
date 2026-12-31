#!/usr/bin/env python3
"""Check .github/labels.yml, the labels for issues and PRs. Stdlib only (no YAML library).

Lane 872 (E3). Source: docs/plans/ENGINEERING_SYSTEM.md sections 1.1 to 1.3.

The file is a fixed flat YAML subset that this tool parses itself. Every line is one of:
  # comment (the '#' at column 0)        an empty line
  - name: "..."                          starts an entry
    color: "rrggbb"                      then, in this order, with 2 spaces of indent
    description: "..."
    was: "..."                           optional: the old name, for a rename
Every value is in double quotes; inside a value only \\" and \\\\ are escapes. Any other line is refused
with its line number.

Blocking rules (exit 1):
  - names are unique (compared without case, as GitHub does), not empty, no space at either end, no leading '-'
  - no name contains skip, no-ci or override, in any case (labels only add checks, section 1.2)
  - each color is 6 lowercase hex digits, without '#'
  - each description has 1 to 100 characters
  - every label belongs to exactly one group of section 1.1, and each group has its size (GROUPS, 52 in all)
  - the area: names equal CATEGORIES of tools/backlog_check.py: missing and extra are reported apart
  - a 'was' name is not a current name, is not used twice and is not the entry's own name

Usage:
  python3 tools/labels_check.py              check .github/labels.yml of this repository
  python3 tools/labels_check.py --file PATH  check another file
  python3 tools/labels_check.py --self-test  seed bad copies of the file in a temporary folder; each must fail
Exit: 0 pass, 1 problems, 2 usage error or unreadable file.
"""
import argparse
import os
import re
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_PATH = os.path.join(os.path.dirname(HERE), ".github", "labels.yml")
MAX_DESCRIPTION = 100
FORBIDDEN = ("skip", "no-ci", "override")
COLOR = re.compile(r"^[0-9a-f]{6}$")
STR = r'((?:[^"\\\x00-\x1f\x7f]|\\["\\])*)'
ENTRY = re.compile(r'^- name: "' + STR + r'"$')
FIELD = re.compile(r'^  (color|description|was): "' + STR + r'"$')
FIELD_ORDER = ("color", "description", "was")

# Group sizes of docs/plans/ENGINEERING_SYSTEM.md section 1.1, in its order. kind "prefix": the name starts
# with the given text; kind "names": the name is one of the given names.
GROUPS = (
    ("type", 8, "prefix", "type:"),
    ("area", 15, "prefix", "area:"),
    ("priority", 4, "names", ("P0", "P1", "P2", "P3")),
    ("platform", 4, "prefix", "platform:"),
    ("tier", 3, "prefix", "tier:"),
    ("status", 7, "prefix", "status:"),
    ("contributor", 2, "names", ("good first issue", "help wanted")),
    ("semver", 4, "prefix", "semver:"),
    ("ci", 2, "prefix", "ci:"),
    ("system", 3, "names", ("backlog", "nightly-red", "dependencies")),
)
TOTAL = sum(g[1] for g in GROUPS)   # 52


def unescape(s):
    return re.sub(r'\\(["\\])', r"\1", s)


def quote(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def entry_text(name, color, description, was=None):
    text = '- name: %s\n  color: %s\n  description: %s\n' % (quote(name), quote(color), quote(description))
    if was is not None:
        text += '  was: %s\n' % quote(was)
    return text


def parse(text):
    """Return (entries, errors). Never raises on any str input."""
    entries = []
    errors = []
    cur = None

    def close(entry):
        if entry is None:
            return
        for key in ("color", "description"):
            if key not in entry:
                errors.append("line %d: the entry has no '%s'" % (entry["line"], key))
        if "color" in entry and "description" in entry:
            entries.append(entry)

    for n, line in enumerate(text.split("\n"), 1):
        if line == "" or line.startswith("#"):
            continue
        m = ENTRY.match(line)
        if m:
            close(cur)
            cur = {"name": unescape(m.group(1)), "line": n}
            continue
        m = FIELD.match(line)
        if m:
            key = m.group(1)
            if cur is None:
                errors.append("line %d: '%s' before the first '- name:' line" % (n, key))
            elif key in cur:
                errors.append("line %d: '%s' is given twice in the entry of line %d" % (n, key, cur["line"]))
            elif any(k in cur for k in FIELD_ORDER[FIELD_ORDER.index(key) + 1:]):
                errors.append("line %d: '%s' is out of order (the order is name, color, description, was)"
                              % (n, key))
            else:
                cur[key] = unescape(m.group(2))
            continue
        errors.append("line %d: not in the labels subset: %s" % (n, repr(line[:60])))
    close(cur)
    return entries, errors


def group_of(name):
    out = []
    for gname, _size, kind, arg in GROUPS:
        if kind == "prefix" and name.startswith(arg):
            out.append(gname)
        elif kind == "names" and name in arg:
            out.append(gname)
    return out


def load_categories():
    """CATEGORIES of tools/backlog_check.py (the 15 backlog categories)."""
    if HERE not in sys.path:
        sys.path.insert(0, HERE)
    import backlog_check
    return tuple(backlog_check.CATEGORIES)


def check(text, categories=None):
    """Return a list of problem strings (empty means pass). Never prints, never starts a process."""
    entries, errors = parse(text)
    if errors:
        return errors
    if categories is None:
        categories = load_categories()
    problems = []
    seen = {}
    for e in entries:
        name = e["name"]
        where = "line %d: label %r" % (e["line"], name)
        if name == "":
            problems.append("line %d: empty name" % e["line"])
        else:
            if name != name.strip():
                problems.append(where + ": the name has a space at one end")
            if name.startswith("-"):
                problems.append(where + ": the name starts with '-'")
            for w in FORBIDDEN:
                if w in name.lower():
                    problems.append(where + ": the name contains the forbidden word %r (no label skips a check)" % w)
            key = name.casefold()
            if key in seen:
                problems.append(where + ": duplicate name (first at line %d)" % seen[key])
            else:
                seen[key] = e["line"]
        if not COLOR.match(e["color"]):
            problems.append(where + ": bad color %r (6 lowercase hex digits, no '#')" % e["color"])
        n = len(e["description"])
        if n == 0:
            problems.append(where + ": empty description")
        elif n > MAX_DESCRIPTION:
            problems.append(where + ": description is %d characters (at most %d)" % (n, MAX_DESCRIPTION))
        gs = group_of(name)
        if len(gs) != 1:
            problems.append(where + ": belongs to %d groups (exactly 1 of: %s)"
                            % (len(gs), ", ".join(g[0] for g in GROUPS)))
    for gname, size, _kind, _arg in GROUPS:
        have = sum(1 for e in entries if gname in group_of(e["name"]))
        if have != size:
            problems.append("group %s has %d labels, section 1.1 says %d" % (gname, have, size))
    if len(entries) != TOTAL:
        problems.append("the file has %d labels, the group sizes add up to %d" % (len(entries), TOTAL))
    areas = [e["name"][len("area:"):] for e in entries if e["name"].startswith("area:")]
    for c in categories:
        if c not in areas:
            problems.append("area missing: %s (in CATEGORIES of tools/backlog_check.py, no area:%s label)" % (c, c))
    reported = set()
    for a in areas:
        if a not in categories and a not in reported:
            reported.add(a)
            problems.append("area extra: %s (label area:%s, not in CATEGORIES of tools/backlog_check.py)" % (a, a))
    names = {x["name"].casefold() for x in entries}
    was_seen = {}
    for e in entries:
        if "was" not in e:
            continue
        w = e["was"]
        where = "line %d: label %r" % (e["line"], e["name"])
        if w == "" or w != w.strip() or w.startswith("-"):
            problems.append(where + ": bad 'was' name %r" % w)
        elif w.casefold() == e["name"].casefold():
            problems.append(where + ": 'was' is the label's own name")
        elif w.casefold() in names:
            problems.append(where + ": 'was' name %r is a current label name" % w)
        elif w.casefold() in was_seen:
            problems.append(where + ": 'was' name %r is already used at line %d" % (w, was_seen[w.casefold()]))
        else:
            was_seen[w.casefold()] = e["line"]
    return problems


def _swap(text, old, new):
    if text.count(old) != 1:
        raise ValueError("self-test seed: %r occurs %d times in the labels file" % (old, text.count(old)))
    return text.replace(old, new)


def seeded(text):
    """List of (case, bad_text, expected): one seeded fault each, expected is a substring of a problem."""
    if not text.endswith("\n"):
        text += "\n"
    return [
        ("duplicate-name", text + entry_text("type:bug", "d73a4a", "A second type:bug."),
         "duplicate name"),
        ("bad-color", _swap(text, '  color: "d73a4a"\n', '  color: "d73a4g"\n'),
         "bad color 'd73a4g'"),
        ("description-101",
         _swap(text, '  description: "Documentation only."\n', '  description: "' + "x" * 101 + '"\n'),
         "description is 101 characters"),
        ("missing-area",
         _swap(text, entry_text("area:profiling", "5319e7", "Profiling tools and records."), ""),
         "area missing: profiling"),
        ("skip-label", text + entry_text("ci:skip-windows", "1d76db", "Seeded bad label."),
         "forbidden word 'skip'"),
        ("extra-area", text + entry_text("area:made-up", "5319e7", "Seeded bad label."),
         "area extra: made-up"),
    ]


def self_test(path):
    try:
        text = read_text(path)
    except (OSError, UnicodeDecodeError) as err:
        print("labels_check: cannot read %s: %s" % (path, err), file=sys.stderr)
        return 2
    failed = 0
    with tempfile.TemporaryDirectory(prefix="labels_selftest_") as tmp:
        good = os.path.join(tmp, "good.yml")
        with open(good, "w", encoding="utf-8", newline="") as fh:
            fh.write(text)
        good_text = read_text(good)
        problems = check(good_text)
        if not problems:
            print("self-test good: PASS (%d labels, 0 problems)" % len(parse(good_text)[0]))
        else:
            failed += 1
            print("self-test good: FAIL (%d problems, first: %s)" % (len(problems), problems[0]))
        try:
            cases = seeded(text)
        except ValueError as err:
            print("self-test: FAIL (%s)" % err)
            return 1
        for case, bad, expected in cases:
            bad_path = os.path.join(tmp, "bad_%s.yml" % case)
            with open(bad_path, "w", encoding="utf-8", newline="") as fh:
                fh.write(bad)
            problems = check(read_text(bad_path))
            hit = [p for p in problems if expected in p]
            if hit:
                print("self-test %s: PASS (refused: %s)" % (case, hit[0]))
            elif not problems:
                failed += 1
                print("self-test %s: FAIL (the bad file passed)" % case)
            else:
                failed += 1
                print("self-test %s: FAIL (expected a problem with %r, got: %s)" % (case, expected, problems[0]))
    total = 1 + len(cases)
    if failed == 0:
        print("LABELS SELF-TEST: PASS %d cases" % total)
        return 0
    print("LABELS SELF-TEST: FAIL %d of %d cases" % (failed, total))
    return 1


def read_text(path):
    with open(path, encoding="utf-8", newline="") as fh:
        return fh.read()


def main(argv=None):
    ap = argparse.ArgumentParser(prog="labels_check.py",
                                 description="Check .github/labels.yml (ENGINEERING_SYSTEM.md section 1.3).")
    ap.add_argument("--file", metavar="PATH", default=DEFAULT_PATH)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test(args.file)
    try:
        text = read_text(args.file)
    except (OSError, UnicodeDecodeError) as err:
        print("labels_check: cannot read %s: %s" % (args.file, err), file=sys.stderr)
        return 2
    problems = check(text)
    for p in problems:
        print("labels_check: " + p)
    if problems:
        print("LABELS: FAIL %d problems" % len(problems))
        return 1
    print("LABELS: PASS %d labels" % len(parse(text)[0]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
