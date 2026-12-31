#!/usr/bin/env python3
"""Move the root Markdown documents into docs/ folders and rewrite every reference (lane 032). Stdlib only.

  docs_move.py              dry run: print the plan, a summary and the ambiguous cases (add --refs for every rewrite)
  docs_move.py --apply      git mv the files, rewrite references, regenerate the generated files; idempotent
  docs_move.py --check      gate rule: every .md at the repo root is on the allow-list, or the script fails
  docs_move.py --verify-paths REF FILE  check that FILE differs from FILE at REF only in moved paths (C4)
  docs_move.py --self-test  seeded tests on a throwaway tree (move, idempotence, rejection of a new root file)
  --root DIR                work on another tree (default: the git top level)

Destination of a root .md: an exact row of docs/layout.tsv (old, new, category, reason), else the name rules in
RULES below, else it is reported as unplaced (nothing guessed). A row stays in docs/layout.tsv after the move, so a
re-run on a newer main still rewrites stale references to the old path. Apply appends the rows it creates by rule.

Reference rules (text files only, tracked or untracked, never binary):
  - markdown link targets `](target)` and `[x]: target` are relative to the file; they are recomputed for a moved
    target and for every link inside a moved file;
  - every other mention (backticks, prose, code strings, comments) of a moved file name that is not part of a longer
    path or word is a repository-root path and becomes the new root path; a `../` prefix is accepted only when it
    resolves to the root from the file's directory, `$VAR/` prefixes are kept;
  - what cannot be decided (a `../` prefix that does not reach the root, a basename shared by two tracked files, a
    link whose target does not exist) is reported as ambiguous and left alone.
"""
import os
import re
import subprocess
import sys
import tempfile

LAYOUT = "docs/layout.tsv"

# Files that stay at the root (documents only; build manifests and non-markdown files are never moved).
ALLOW = ["README.md", "AGENTS.md", "CLAUDE.md", "START_HERE.md", "DECISIONS.md", "DECISIONS_INDEX.md",
         "DOCS_MAP.md", "BOARD.md", "BACKLOG.md", "CHANGELOG.md"]

# Name rules, first match wins: (regex on the file name, destination folder).
RULES = [
    (r"^PROFILE_.*\.md$", "docs/measurements"),
    (r"^RESULTS_.*\.md$", "docs/measurements"),
    (r"^.*_REVIEW\.md$|^REVIEW.*\.md$|^.*_REPORT\.md$", "docs/reviews"),
    (r"^.*_SPEC\.md$|^SPEC_.*\.md$", "docs/spec"),
    (r"^.*_DESIGN.*\.md$|^DESIGN_.*\.md$", "docs/design"),
    (r"^(NEXT_GOAL.*|GOAL_.*|PLAN_.*|.*_ROADMAP|.*_PLAN|SQUEEZE_.*)\.md$", "docs/plans"),
]

GENERATORS = [  # run after the move; each must succeed
    ["python3", "tools/core_map.py"],
    ["python3", "tools/core_map.py", "matrix"],
    ["python3", "tools/board.py", "--write"],
    ["python3", "tools/backlog.py", "report"],
]

TEXT_SKIP_PREFIXES = ("scratch/", "target/", "node_modules/", "lanes/logs/", ".git/")


def git_root():
    try:
        return subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True,
                              text=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return os.getcwd()


def list_files(root):
    """Tracked plus untracked-not-ignored files (relative, posix). Walk fallback when there is no repository."""
    try:
        out = subprocess.run(["git", "ls-files", "--cached", "--others", "--exclude-standard"], cwd=root,
                             check=True, capture_output=True, text=True).stdout.split("\n")
        files = sorted(set(f for f in out if f and os.path.isfile(os.path.join(root, f))))
        return files
    except (OSError, subprocess.CalledProcessError):
        res = []
        for d, dirs, fs in os.walk(root):
            dirs[:] = [x for x in dirs if x not in (".git", "scratch", "target", "node_modules")]
            for f in fs:
                res.append(os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/"))
        return sorted(res)


def is_git(root):
    return os.path.exists(os.path.join(root, ".git"))


def read_layout(root):
    rows = []
    p = os.path.join(root, LAYOUT)
    if os.path.isfile(p):
        for line in open(p, encoding="utf-8"):
            line = line.rstrip("\n")
            if not line.strip() or line.startswith("#"):
                continue
            cols = line.split("\t")
            if len(cols) < 2:
                continue
            cols += [""] * (4 - len(cols))
            rows.append(tuple(cols[:4]))
    return rows


def rule_dest(name):
    for rx, folder in RULES:
        if re.match(rx, name):
            return folder + "/" + name, folder.split("/")[-1], "name rule " + rx
    return None


class Plan:
    pass


def make_plan(root):
    files = list_files(root)
    fileset = set(files)
    layout = read_layout(root)
    explicit = {}
    for old, new, cat, why in layout:
        explicit[old] = (new, cat, why)
    plan = Plan()
    plan.files = files
    plan.moves = []        # (old, new, category, reason, from_rule)
    plan.unplaced = []
    plan.conflicts = []
    plan.kept = []
    for f in files:
        if "/" in f or not f.endswith(".md"):
            continue
        if f in ALLOW:
            plan.kept.append(f)
            continue
        if f in explicit:
            new, cat, why = explicit[f]
            from_rule = False
        else:
            r = rule_dest(f)
            if r is None:
                plan.unplaced.append(f)
                continue
            new, cat, why = r
            from_rule = True
        if new in fileset:
            plan.conflicts.append((f, new))
            continue
        plan.moves.append((f, new, cat, why, from_rule))
    # the full old->new map: every layout row (already moved or not) plus the moves decided now
    plan.map = {old: new for old, new, _c, _w in layout}
    for old, new, _c, _w, _r in plan.moves:
        plan.map[old] = new
    # basenames shared by two tracked files make a bare mention ambiguous
    base = {}
    for f in files:
        base.setdefault(os.path.basename(f), []).append(f)
    plan.shared = {n: ps for n, ps in base.items() if len(ps) > 1 and n in plan.map}
    return plan


def build_regex(names):
    alt = "|".join(re.escape(n) for n in sorted(names, key=len, reverse=True))
    link = r"(?P<lead>\]\(\s*<?)(?P<lt>[^)\s>]+)"
    refdef = r"(?m:^(?P<rlead>\[[^\]\n]+\]:[ \t]*<?)(?P<rt>[^\s>]+))"
    mention = (r"(?<![\w./\-])(?P<pre>(?:\.{1,2}/)+|\$\{?[A-Za-z_]\w*\}?/)?(?P<name>" + alt + r")(?!\w)")
    return re.compile(link + "|" + refdef + "|" + mention)


def norm(p):
    return os.path.normpath(p).replace(os.sep, "/")


def rewrite_text(old_path, new_path, text, mp, regex, existing, dirs, report, origin=None):
    """Return the new text. old_path/new_path: repository paths of the file before and after the move."""
    old_dir = os.path.dirname(old_path)
    new_dir = os.path.dirname(new_path)
    moving = old_path != new_path
    # a file that moved in an earlier run may still hold links written for its old place
    bases = [old_dir] if moving else [new_dir] + ([os.path.dirname(origin)] if origin and os.path.dirname(origin) != new_dir else [])
    is_md = old_path.endswith(".md")

    def link_target(target, m):
        if re.match(r"^[A-Za-z][A-Za-z0-9+.\-]*:", target) or target.startswith("#") or target.startswith("/"):
            return None
        tgt, hash_, anchor = target.partition("#")
        if not tgt:
            return None
        cand = None
        for base in bases:
            c = norm(os.path.join(base, tgt))
            if c in mp or c in existing or c in dirs:
                cand = c
                break
        if cand is None:
            if not re.match(r"^[\w.\-/]*(/|\.(md|txt|tsv|json|py|sh|rs|cm|c|h|png|svg|toml|ebnf|out))$", tgt):
                return None  # prose such as [a](b) in a formula
            report("ambiguous", old_path, text, m.start(), "link target does not resolve: " + target)
            return None
        dest = mp.get(cand, cand)
        if not moving and dest == cand:
            return None
        rel = os.path.relpath(dest, new_dir or ".").replace(os.sep, "/")
        if tgt.endswith("/") and not rel.endswith("/"):
            rel += "/"
        if rel == tgt:
            return None
        return rel + (hash_ + anchor)

    def sub(m):
        if not is_md and (m.group("lt") is not None or m.group("rt") is not None):
            return m.group(0)  # `](` and `[x]:` are only links in Markdown
        if m.group("lt") is not None:
            newt = link_target(m.group("lt"), m)
            if newt is None:
                return m.group(0)
            report("link", old_path, text, m.start(), m.group("lt") + " -> " + newt)
            return m.group("lead") + newt
        if m.group("rt") is not None:
            newt = link_target(m.group("rt"), m)
            if newt is None:
                return m.group(0)
            report("link", old_path, text, m.start(), m.group("rt") + " -> " + newt)
            return m.group("rlead") + newt
        pre = m.group("pre") or ""
        name = m.group("name")
        if pre and not pre.startswith("$"):
            ups = pre.count("../")
            depth = len([p for p in old_dir.split("/") if p]) if old_dir else 0
            ok = (ups == depth) if ups else (depth == 0)
            if not ok:
                report("ambiguous", old_path, text, m.start(), "prefix %s does not reach the root: %s%s" % (pre, pre, name))
                return m.group(0)
        new = pre + mp[name]
        report("mention", old_path, text, m.start(), pre + name + " -> " + new)
        return new

    return regex.sub(sub, text)


def is_text_candidate(path):
    return path not in (LAYOUT, "tools/docs_move.py") and not path.startswith(TEXT_SKIP_PREFIXES)


def run_rewrite(root, plan, apply_, verbose_refs, out):
    files = plan.files
    mp = plan.map
    if not mp:
        return 0, 0, []
    moved_to_old = {new: old for old, new in mp.items()}
    # state after the moves: existing paths are those of the post-move tree
    post = set(files)
    for old, new, *_ in plan.moves:
        post.discard(old)
        post.add(new)
    pre = set(files)
    existing = pre | post | set(mp.keys())
    dirs = set()
    for f in existing:
        d = os.path.dirname(f)
        while d:
            dirs.add(d)
            d = os.path.dirname(d)
    names = [n for n in mp if "/" not in n]
    if not names:
        return {"link": 0, "mention": 0}, [], []
    regex = build_regex(names)
    amb = []
    counts = {"link": 0, "mention": 0}
    changed = []

    for f in files:
        if not is_text_candidate(f):
            continue
        new_path = mp.get(f, f)
        full = os.path.join(root, f)
        try:
            raw = open(full, "rb").read()
            text = raw.decode("utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        if not any(n in text for n in mp) and "](" not in text and not f.endswith(".md"):
            continue

        def report(kind, path, txt, pos, msg, _f=f):
            line = txt.count("\n", 0, pos) + 1
            if kind == "ambiguous":
                amb.append("%s:%d: %s" % (_f, line, msg))
                return
            counts[kind] += 1
            if verbose_refs:
                out("  %s:%d: %s" % (_f, line, msg))

        # a file that already moved (a re-run) is its own old location; a file moving now starts at f
        new_text = rewrite_text(f, new_path, text, mp, regex, existing, dirs, report, moved_to_old.get(f))
        if new_text != text:
            changed.append((f, new_path, new_text))
    return counts, changed, amb


def do_apply(root, plan, changed):
    for old, new, cat, why, from_rule in plan.moves:
        os.makedirs(os.path.dirname(os.path.join(root, new)), exist_ok=True)
        if is_git(root):
            r = subprocess.run(["git", "mv", old, new], cwd=root, capture_output=True, text=True)
            if r.returncode != 0:  # untracked file: plain rename
                os.rename(os.path.join(root, old), os.path.join(root, new))
        else:
            os.rename(os.path.join(root, old), os.path.join(root, new))
    for f, new_path, new_text in changed:
        target = os.path.join(root, new_path)
        with open(target, "w", encoding="utf-8", newline="") as fh:
            fh.write(new_text)
    rows = [m for m in plan.moves if m[4]]
    if rows:
        p = os.path.join(root, LAYOUT)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        new_file = not os.path.isfile(p)
        with open(p, "a", encoding="utf-8") as fh:
            if new_file:
                fh.write("# old\tnew\tcategory\treason\n")
            for old, new, cat, why, _r in rows:
                fh.write("%s\t%s\t%s\t%s\n" % (old, new, cat, why))


def report_plan(root, plan, out):
    out("allow-listed at the root: %s" % ", ".join(plan.kept))
    out("to move: %d" % len(plan.moves))
    for old, new, cat, why, from_rule in plan.moves:
        out("  %s -> %s [%s%s]" % (old, new, cat, ", by rule" if from_rule else ""))
    for f in plan.unplaced:
        out("UNPLACED (no row in %s, no name rule): %s" % (LAYOUT, f))
    for f, new in plan.conflicts:
        out("CONFLICT (destination exists): %s -> %s" % (f, new))
    for n, ps in sorted(plan.shared.items()):
        out("AMBIGUOUS basename %s is shared by: %s" % (n, ", ".join(ps)))


def cmd_check(root, out=print):
    bad = []
    for f in list_files(root):
        if "/" not in f and f.endswith(".md") and f not in ALLOW:
            bad.append(f)
    for f in bad:
        out("root .md not on the allow-list: %s (run tools/docs_move.py --apply, or add a row to %s)" % (f, LAYOUT))
    if bad:
        out("docs_move --check: %d file(s) at the root outside the allow-list" % len(bad))
        return 1
    out("docs_move --check: root has only the allow-listed .md files (%d)" % len([f for f in list_files(root)
                                                                                 if "/" not in f and f.endswith(".md")]))
    return 0


def cmd_run(root, apply_, refs, out=print):
    plan = make_plan(root)
    report_plan(root, plan, out)
    counts, changed, amb = run_rewrite(root, plan, apply_, refs, out)
    out("references: %d link targets, %d mentions to rewrite in %d files" % (counts["link"], counts["mention"], len(changed)))
    for a in amb:
        out("AMBIGUOUS %s" % a)
    problems = len(plan.unplaced) + len(plan.conflicts) + len(plan.shared) + len(amb)
    if not apply_:
        out("dry run: nothing changed (use --apply)")
        return 1 if (plan.unplaced or plan.conflicts) else 0
    do_apply(root, plan, changed)
    rc = 0
    for cmd in GENERATORS:
        if not os.path.isfile(os.path.join(root, cmd[1])):
            continue
        r = subprocess.run(cmd, cwd=root, capture_output=True, text=True)
        out("regenerate %s: %s" % (" ".join(cmd[1:]), "ok" if r.returncode == 0 else "FAILED rc=%d %s" % (r.returncode, r.stderr[-300:])))
        if r.returncode != 0:
            rc = 1
    out("applied: %d moved, %d files rewritten, %d problems to resolve by hand" % (len(plan.moves), len(changed), problems))
    return 1 if (rc or plan.unplaced or plan.conflicts) else 0


def mask_paths(text, layout):
    """Replace every old or new path of the layout (as a whole path or word) by one placeholder per file."""
    key = {}
    for old, new, _c, _w in layout:
        key[old] = old
        key[new] = old
    alt = "|".join(re.escape(n) for n in sorted(key, key=len, reverse=True))
    if not alt:
        return text
    return re.sub(r"(?<![\w./\-])(?:" + alt + r")(?!\w)", lambda m: "@P:" + key[m.group(0)] + "@", text)


def cmd_verify_paths(root, ref, path, out=print):
    """C4: FILE now differs from FILE at REF only in the moved paths."""
    old = subprocess.run(["git", "show", ref + ":" + path], cwd=root, capture_output=True, text=True).stdout
    new = open(os.path.join(root, path), encoding="utf-8").read()
    layout = read_layout(root)
    same = mask_paths(old, layout) == mask_paths(new, layout)
    out("%s differs from %s only in moved paths: %s" % (path, ref, "YES" if same else "NO"))
    return 0 if same else 1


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

        def r(rel):
            return open(os.path.join(tmp, rel), encoding="utf-8").read()

        w("README.md", "see [p](PROFILE_X.md) and `FOO_DESIGN.md` and `lanes/done/PROFILE_X.md`\n")
        w("PROFILE_X.md", "back to [r](README.md) and [b](bench/a.txt) and `bench/a.txt`\n")
        w("FOO_DESIGN.md", "mentions PROFILE_X.md#sec and PROFILE_X.md.\n")
        w("bench/a.txt", "x\n")
        w("bench/t.py", 'open(os.path.join(root, "FOO_DESIGN.md"))  # ../FOO_DESIGN.md\n')
        w("lanes/done/n.md", "[d](../../PROFILE_X.md) `PROFILE_X.md` `../PROFILE_X_2.md` NOPE_PROFILE_X.md\n")
        w("docs/layout.tsv", "# old\tnew\tcategory\treason\nFOO_DESIGN.md\tdocs/design/FOO_DESIGN.md\tdesign\ttest\n")
        out = []
        rc = cmd_run(tmp, True, False, out.append)
        expect("apply ok", rc == 0)
        expect("profile moved by rule", os.path.isfile(os.path.join(tmp, "docs/measurements/PROFILE_X.md")))
        expect("design moved by row", os.path.isfile(os.path.join(tmp, "docs/design/FOO_DESIGN.md")))
        expect("root link rewritten", "[p](docs/measurements/PROFILE_X.md)" in r("README.md"))
        expect("root mention rewritten", "`docs/design/FOO_DESIGN.md`" in r("README.md"))
        expect("longer path untouched", "`lanes/done/PROFILE_X.md`" in r("README.md"))
        expect("links inside a moved file recomputed", "[r](../../README.md)" in r("docs/measurements/PROFILE_X.md")
               and "[b](../../bench/a.txt)" in r("docs/measurements/PROFILE_X.md"))
        expect("anchor and trailing dot kept", "docs/measurements/PROFILE_X.md#sec and docs/measurements/PROFILE_X.md." in r("docs/design/FOO_DESIGN.md"))
        expect("code string rewritten", '"docs/design/FOO_DESIGN.md"' in r("bench/t.py") and "# ../docs/design/FOO_DESIGN.md" in r("bench/t.py"))
        n = r("lanes/done/n.md")
        expect("relative link from a subdirectory", "[d](../../docs/measurements/PROFILE_X.md)" in n)
        expect("word-embedded name untouched", "NOPE_PROFILE_X.md" in n and "../PROFILE_X_2.md" in n)
        first = {f: r(f) for f in list_files(tmp) if f.endswith((".md", ".py", ".tsv"))}
        out2 = []
        cmd_run(tmp, True, False, out2.append)
        second = {f: r(f) for f in list_files(tmp) if f.endswith((".md", ".py", ".tsv"))}
        expect("second apply changes nothing (idempotent)", first == second)
        expect("check passes", cmd_check(tmp, lambda s: None) == 0)
        w("NEWDOC.md", "x\n")
        expect("seeded new root .md rejected by --check", cmd_check(tmp, lambda s: None) == 1)
        out3 = []
        rc3 = cmd_run(tmp, False, False, out3.append)
        expect("new unplaced file is reported, not guessed", rc3 == 1 and any("UNPLACED" in x and "NEWDOC.md" in x for x in out3))
        w("PROFILE_Y.md", "y\n")
        w("OLD.md", "points at `PROFILE_Y.md` and `PROFILE_X.md`\n")
        os.remove(os.path.join(tmp, "NEWDOC.md"))
        out4 = []
        cmd_run(tmp, True, False, out4.append)
        expect("late file placed by rule and stale old path rewritten",
               os.path.isfile(os.path.join(tmp, "docs/measurements/PROFILE_Y.md"))
               and "`docs/measurements/PROFILE_Y.md` and `docs/measurements/PROFILE_X.md`" in r("OLD.md") or not os.path.isfile(os.path.join(tmp, "OLD.md")))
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
    if "--check" in argv:
        return cmd_check(root)
    if "--verify-paths" in argv:
        i = argv.index("--verify-paths")
        return cmd_verify_paths(root, argv[i + 1], argv[i + 2])
    return cmd_run(root, "--apply" in argv, "--refs" in argv)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
