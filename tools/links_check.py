#!/usr/bin/env python3
"""Link checker for the Markdown documents (lane 032, DECISIONS 103.20). Stdlib only.

  links_check.py              check every tracked .md; print each unresolved reference; exit 1 if any
  links_check.py --self-test  seeded tests on a throwaway tree
  --root DIR                  another tree (default: the git top level)

What is checked, outside fenced code blocks:
  1. every relative Markdown link `[x](target)` and `[x]: target` (URLs, `#anchors`, `mailto:` are skipped; the
     `#anchor` part is ignored): the target must exist relative to the file;
  2. every backticked token that is a document path: ends in `.md` (or starts with `docs/`), has no wildcard or
     placeholder (`*`, `<`, `{`, `NNN`, `...`), and is not under `scratch/`, `target/` or `lanes/logs/`: it must exist
     relative to the repository root, or relative to the file, or (for a bare `NAME.md`) next to the file.
Paths that are unresolvable by design (lanes that name a file their own worktree creates, deleted files cited as
history) are listed in tools/links_check.allow: `path-or-glob<TAB>reason`, one per line.
"""
import fnmatch
import os
import re
import subprocess
import sys
import tempfile

ALLOW_FILE = "tools/links_check.allow"
SKIP_TOKEN = re.compile(r"[*<>{}$]|NNN|\.\.\.|^~|^\.\.?$|\s")
SKIP_PREFIX = ("scratch/", "target/", "lanes/logs/", "node_modules/")
PATHLIKE = re.compile(r"^[\w.\-/]*(/|\.(md|txt|tsv|json|py|sh|rs|cm|c|h|png|svg|toml|ebnf|out))$")
LINK = re.compile(r"\]\(\s*<?([^)\s>]+)")
REFDEF = re.compile(r"^\[[^\]\n]+\]:[ \t]*<?([^\s>]+)")
TICK = re.compile(r"`([^`\n]+)`")


def git_root():
    try:
        return subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True,
                              text=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return os.getcwd()


def list_files(root):
    try:
        out = subprocess.run(["git", "ls-files"], cwd=root, check=True, capture_output=True, text=True).stdout.split("\n")
        return sorted(f for f in out if f and os.path.exists(os.path.join(root, f)))
    except (OSError, subprocess.CalledProcessError):
        res = []
        for d, dirs, fs in os.walk(root):
            dirs[:] = [x for x in dirs if x not in (".git", "scratch", "target", "node_modules")]
            for f in fs:
                res.append(os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/"))
        return sorted(res)


def load_allow(root):
    pats = []
    p = os.path.join(root, ALLOW_FILE)
    if os.path.isfile(p):
        for line in open(p, encoding="utf-8"):
            if line.strip() and not line.startswith("#"):
                pats.append(line.split("\t")[0].strip())
    return pats


def allowed(pats, file, token):
    for p in pats:
        if ":" in p and not p.startswith("http"):
            f, _, t = p.partition(":")
            if fnmatch.fnmatch(file, f) and fnmatch.fnmatch(token, t):
                return True
        elif fnmatch.fnmatch(token, p):
            return True
    return False


def exists(root, rel):
    return os.path.exists(os.path.join(root, rel))


def check_file(root, rel, text, pats, existing_dirs=None):
    """Yield (line, kind, token) for every unresolved reference."""
    here = os.path.dirname(rel)
    bad = []
    infence = False
    for n, line in enumerate(text.split("\n"), 1):
        if re.match(r"^\s*(```|~~~)", line):
            infence = not infence
            continue
        if infence:
            continue
        targets = [m.group(1) for m in LINK.finditer(line)]
        m = REFDEF.match(line)
        if m:
            targets.append(m.group(1))
        for t in targets:
            if re.match(r"^[A-Za-z][A-Za-z0-9+.\-]*:", t) or t.startswith("#"):
                continue
            path = t.split("#")[0]
            if not path or not PATHLIKE.match(path):
                continue  # `[a](b)` in a formula or a code sample is not a link
            cand = os.path.normpath(os.path.join(here, path)).replace(os.sep, "/")
            if not exists(root, cand) and not allowed(pats, rel, t):
                bad.append((n, "link", t))
        stripped = LINK.sub("", line)
        for m in TICK.finditer(stripped):
            tok = m.group(1).strip()
            if not (tok.endswith(".md") or tok.startswith("docs/")) or tok.startswith("."):
                continue
            if SKIP_TOKEN.search(tok) or tok.startswith(SKIP_PREFIX) or "://" in tok:
                continue
            tok2 = tok.split("#")[0].split(":")[0] if ".md:" in tok or ".md#" in tok else tok
            if tok2.endswith("/") and exists(root, tok2):
                continue
            cands = [tok2, os.path.normpath(os.path.join(here, tok2)).replace(os.sep, "/")]
            if any(exists(root, c) for c in cands):
                continue
            if allowed(pats, rel, tok2) or allowed(pats, rel, tok):
                continue
            bad.append((n, "path", tok))
    return bad


def check(root, out=print):
    pats = load_allow(root)
    files = [f for f in list_files(root) if f.endswith(".md")]
    total = 0
    for f in files:
        try:
            text = open(os.path.join(root, f), encoding="utf-8").read()
        except (OSError, UnicodeDecodeError):
            continue
        for n, kind, tok in check_file(root, f, text, pats):
            out("%s:%d: unresolved %s: %s" % (f, n, kind, tok))
            total += 1
    out("links_check: %d markdown files, %d unresolved" % (len(files), total))
    return total


def self_test():
    fails = []

    def expect(label, cond):
        if not cond:
            fails.append(label)

    with tempfile.TemporaryDirectory() as tmp:
        def w(rel, text):
            p = os.path.join(tmp, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w", encoding="utf-8").write(text)

        w("README.md", "ok [a](docs/a.md#top) `docs/a.md` `bench/x.md` [u](https://x.org/y.md) `scratch/q.md` `<NNN>.md`\n")
        w("docs/a.md", "back [r](../README.md) `README.md` `zz.md`\n```\n`gone.md` [z](nope.md)\n```\n")
        w("docs/b.md", "x\n")
        w("bench/x.md", "x\n")
        out = []
        n = check(tmp, out.append)
        expect("only the unresolved bare name is reported", n == 1 and "docs/a.md:1: unresolved path: zz.md" in out[0])
        w("tools/links_check.allow", "docs/a.md:zz.md\twritten by the lane\n")
        expect("allow-list silences it", check(tmp, lambda s: None) == 0)
        w("docs/c.md", "[bad](../gone.md) `docs/missing.md`\n")
        expect("broken link and path both reported", check(tmp, lambda s: None) == 2)
    if fails:
        for f in fails:
            print("FAIL:", f)
        return 1
    print("self-test: all checks passed")
    return 0


def main(argv):
    if "--self-test" in argv:
        return self_test()
    root = argv[argv.index("--root") + 1] if "--root" in argv else git_root()
    return 1 if check(root) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
