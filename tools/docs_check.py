#!/usr/bin/env python3
"""List tracked Markdown files that DOCS_MAP.md does not mention.

Exit 0 when every tracked *.md is mentioned in DOCS_MAP.md, 1 otherwise.
Called by tools/gate.sh and tools/cheap_steps.sh. Stdlib only.

Usage:
  python3 tools/docs_check.py              check the repository at the git top level
  python3 tools/docs_check.py --root DIR   check another tree (uses git ls-files if DIR is a repo, else a walk)
  python3 tools/docs_check.py --self-test  run the checks against a temporary directory
"""
import os
import re
import subprocess
import sys
import tempfile

EXCLUDED_PREFIXES = ("scratch/", "target/", "node_modules/", "relay-protocol/work/")
DOCS_MAP = "DOCS_MAP.md"


def list_markdown(root):
    """Return repo-relative paths of tracked *.md files (walk if root is not a git repo)."""
    try:
        out = subprocess.run(
            ["git", "-C", root, "ls-files", "*.md"],
            check=True, capture_output=True, text=True,
        ).stdout
        paths = out.splitlines()
    except (OSError, subprocess.CalledProcessError):
        paths = []
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in (".git",) and not d.startswith(".")]
            for name in filenames:
                if name.endswith(".md"):
                    rel = os.path.relpath(os.path.join(dirpath, name), root)
                    paths.append(rel.replace(os.sep, "/"))
    return sorted(
        p for p in paths
        if not p.startswith(EXCLUDED_PREFIXES) and p != DOCS_MAP
    )


def is_mentioned(path, text):
    """True if the repo-relative path appears as a whole path token in text."""
    pattern = r"(?<![A-Za-z0-9_./-])" + re.escape(path) + r"(?![A-Za-z0-9_./-])"
    return re.search(pattern, text) is not None


def unmapped(paths, docs_text):
    return [p for p in paths if not is_mentioned(p, docs_text)]


def check(root):
    """Return (tracked count, list of unmapped paths). Missing DOCS_MAP.md maps nothing."""
    paths = list_markdown(root)
    docs_path = os.path.join(root, DOCS_MAP)
    if os.path.isfile(docs_path):
        with open(docs_path, encoding="utf-8") as fh:
            docs_text = fh.read()
    else:
        docs_text = ""
    return len(paths), unmapped(paths, docs_text)


def self_test():
    failures = []

    def expect(label, cond):
        if not cond:
            failures.append(label)

    # Pure matching rules.
    expect("exact path matches", is_mentioned("a.md", "see `a.md` here"))
    expect("sub-path does not satisfy root name", not is_mentioned("README.md", "see `bench/README.md`"))
    expect("longer name does not satisfy shorter", not is_mentioned("a.md", "see `ba.md`"))
    expect("folder path matches", is_mentioned("lanes/done/x.md", "| `lanes/done/x.md` |"))

    # A throwaway tree with no git repository, so the walk fallback is used.
    with tempfile.TemporaryDirectory() as tmp:
        os.makedirs(os.path.join(tmp, "lanes", "done"))
        os.makedirs(os.path.join(tmp, "scratch"))
        for rel in ("a.md", "b.md", "lanes/done/c.md", "scratch/skip.md"):
            with open(os.path.join(tmp, rel), "w", encoding="utf-8") as fh:
                fh.write("# " + rel + "\n")
        with open(os.path.join(tmp, DOCS_MAP), "w", encoding="utf-8") as fh:
            fh.write("| `a.md` | yes |\n| `lanes/done/c.md` | yes |\n")

        count, missing = check(tmp)
        expect("walk finds three markdown files outside scratch", count == 3)
        expect("only b.md is unmapped", missing == ["b.md"])

        with open(os.path.join(tmp, DOCS_MAP), "a", encoding="utf-8") as fh:
            fh.write("| `b.md` | yes |\n")
        count, missing = check(tmp)
        expect("zero unmapped after mapping b.md", missing == [])

    # Exit status: 1 when something is unmapped, 0 when nothing is.
    with tempfile.TemporaryDirectory() as tmp:
        with open(os.path.join(tmp, "z.md"), "w", encoding="utf-8") as fh:
            fh.write("x\n")
        code_bad = main(["--root", tmp])
        with open(os.path.join(tmp, DOCS_MAP), "w", encoding="utf-8") as fh:
            fh.write("`z.md`\n")
        code_ok = main(["--root", tmp])
        expect("exit 1 when unmapped", code_bad == 1)
        expect("exit 0 when all mapped", code_ok == 0)

    if failures:
        for label in failures:
            print("FAIL:", label)
        return 1
    print("self-test: all checks passed")
    return 0


def main(argv):
    if "--self-test" in argv:
        return self_test()
    root = None
    if "--root" in argv:
        root = argv[argv.index("--root") + 1]
    if root is None:
        try:
            root = subprocess.run(
                ["git", "rev-parse", "--show-toplevel"],
                check=True, capture_output=True, text=True,
            ).stdout.strip()
        except (OSError, subprocess.CalledProcessError):
            root = os.getcwd()
    total, missing = check(root)
    for path in missing:
        print("unmapped:", path)
    print("tracked markdown: %d, unmapped: %d" % (total, len(missing)))
    return 1 if missing else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
