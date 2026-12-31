#!/usr/bin/env python3
"""Lane 045: the complexity ratchet (SIMPLICITY_DOCTRINE sections 6 and 7, DECISIONS 103.61).

Counts six things from the sources and compares them with tools/layers/complexity_counts.tsv (committed): reserved keywords
(prototype/src/parser.rs KEYWORDS), loader directive words (prototype/src/loader.rs DIRECTIVES), contextual words (tools/layers/contextual_words.txt, a curated list, each word checked to
occur quoted in the sources), grammar productions (GRAMMAR.ebnf), error codes (docs/spec/ERROR_CODES.md) and warning codes
(W-numbers in docs/spec/ERROR_CODES.md and the lint sources). A count may not grow past its recorded value. It also fails over a cap
(keywords 35, contextual words 10 as a target, error codes 120, warnings 40) unless the recorded value is itself above the cap
(a debt already on the books, printed as OVER BUDGET and never allowed to grow).
A count rises only by editing the counts file in a commit whose message names a decision id (`decision 103.62`): `--git BASE`
checks every commit in BASE..HEAD that raised a value.

Usage: complexity_ratchet.py [--root DIR] [--git BASE] [--print] [--self-test]. Exit 0 only when nothing grew."""
import argparse, os, re, subprocess, sys, tempfile, shutil

HERE = os.path.dirname(os.path.abspath(__file__))
COUNTS = "tools/layers/complexity_counts.tsv"
CAPS = {"reserved_keywords": 35, "contextual_words": 10, "error_codes": 120, "warning_codes": 40}


def read(root, rel):
    with open(os.path.join(root, rel), encoding="utf-8") as f:
        return f.read()


def count(root):
    src = read(root, "prototype/src/parser.rs")
    m = re.search(r"const KEYWORDS: &\[&str\] = &\[(.*?)\];", src, re.S)
    kws = re.findall(r'"([^"]+)"', m.group(1)) if m else []
    d = re.search(r"const DIRECTIVES: &\[&str\] = &\[(.*?)\];", read(root, "prototype/src/loader.rs"), re.S)
    dirs = re.findall(r'"([^"]+)"', d.group(1)) if d else []
    ctx = [w.strip() for w in read(root, "tools/layers/contextual_words.txt").splitlines() if w.strip() and not w.startswith("#")]
    sources = "".join(read(root, p) for p in ("prototype/src/parser.rs", "prototype/src/types.rs", "prototype/src/checker.rs", "prototype/src/lexer.rs"))
    missing = [w for w in ctx if f'"{w}"' not in sources and f"`{w}`" not in sources and w not in sources]
    prods = len(re.findall(r"^[A-Za-z][A-Za-z0-9_-]*\s*=", read(root, "GRAMMAR.ebnf"), re.M))
    codes_doc = read(root, "docs/spec/ERROR_CODES.md")
    errs = set(re.findall(r"^\| (E\d{4}) \|", codes_doc, re.M))
    warns = set(re.findall(r"\bW\d{4}\b", codes_doc))
    for p in ("prototype/src/lint_size.rs", "prototype/src/lint_cli.rs", "prototype/src/pkg.rs"):
        if os.path.exists(os.path.join(root, p)):
            warns |= set(re.findall(r"\bW\d{4}\b", read(root, p)))
    return {"reserved_keywords": len(kws), "directive_words": len(dirs), "contextual_words": len(ctx), "grammar_productions": prods,
            "error_codes": len(errs), "warning_codes": len(warns)}, missing


def recorded(text):
    out = {}
    for line in text.splitlines():
        if line.startswith("#") or not line.strip() or line.startswith("name\t"):
            continue
        c = line.split("\t")
        out[c[0]] = int(c[1])
    return out


def check(root):
    now, missing = count(root)
    rec = recorded(read(root, COUNTS))
    problems = []
    for k, v in now.items():
        r = rec.get(k)
        cap = CAPS.get(k)
        tag = ""
        if r is None:
            problems.append(f"{k}: no recorded value in {COUNTS}")
            continue
        if v > r:
            problems.append(f"{k}: {v} is above the recorded {r}; raise it in {COUNTS} in a commit that names a decision id, or remove something")
        if cap is not None and v > cap and v > r:
            problems.append(f"{k}: {v} is above the cap {cap}")
        if cap is not None and r > cap:
            tag = f" OVER BUDGET (cap {cap}, debt recorded)"
        elif v < r:
            tag = " (below the recorded value: lower it in the counts file)"
        print(f"ratchet {k}: {v} (recorded {r}{', cap ' + str(cap) if cap else ''}){tag}")
    for w in missing:
        problems.append(f"contextual word `{w}` is listed but occurs nowhere in the sources")
    return problems


def git_check(root, base):
    """Every commit in base..HEAD that raised a recorded value must name a decision id."""
    log = subprocess.run(["git", "-C", root, "log", "--format=%H", f"{base}..HEAD", "--", COUNTS], capture_output=True, text=True)
    if log.returncode != 0:
        return [f"git log {base}..HEAD failed: {log.stderr.strip()}"]
    problems = []
    for h in log.stdout.split():
        def at(rev):
            p = subprocess.run(["git", "-C", root, "show", f"{rev}:{COUNTS}"], capture_output=True, text=True)
            return recorded(p.stdout) if p.returncode == 0 else {}
        # A merge raises a value only if it is above every parent: taking main's already-raised value is not a raise.
        parents = subprocess.run(["git", "-C", root, "log", "-1", "--format=%P", h], capture_output=True, text=True).stdout.split()
        before, after = {}, at(h)
        for p in parents or [h + "^"]:
            for k, v in at(p).items():
                before[k] = max(v, before.get(k, v))
        raised = [k for k, v in after.items() if v > before.get(k, v)]
        if raised:
            msg = subprocess.run(["git", "-C", root, "log", "-1", "--format=%B", h], capture_output=True, text=True).stdout
            if not re.search(r"\bdecisions?\s+\d+\.\d+", msg, re.I):
                problems.append(f"commit {h[:8]} raised {', '.join(raised)} without a decision id in its message")
    return problems


def selftest():
    """Seeded failures on a scratch copy of the five inputs: each must be caught."""
    root = os.path.abspath(os.path.join(HERE, ".."))
    files = ["prototype/src/parser.rs", "prototype/src/types.rs", "prototype/src/checker.rs", "prototype/src/lexer.rs", "GRAMMAR.ebnf",
             "docs/spec/ERROR_CODES.md", COUNTS, "tools/layers/contextual_words.txt"]
    for p in ("prototype/src/lint_size.rs", "prototype/src/lint_cli.rs", "prototype/src/pkg.rs", "prototype/src/loader.rs"):
        files.append(p)
    def scratch():
        d = tempfile.mkdtemp(prefix="ratchet_")
        for f in files:
            os.makedirs(os.path.dirname(os.path.join(d, f)), exist_ok=True)
            shutil.copy(os.path.join(root, f), os.path.join(d, f))
        return d
    def edit(d, rel, fn):
        p = os.path.join(d, rel)
        s = open(p).read()
        t = fn(s)
        assert t != s, "seed did not change " + rel
        open(p, "w").write(t)
    cases = [
        ("a new reserved keyword", "prototype/src/parser.rs", lambda s: s.replace('"match", "continue"', '"match", "zzkw", "continue"', 1)),
        ("a new directive word", "prototype/src/loader.rs", lambda s: s.replace('&["import"];', '&["import", "zzdir"];', 1)),
        ("a new contextual word", "tools/layers/contextual_words.txt", lambda s: s + "\nzzctx\n"),
        ("a new error code", "docs/spec/ERROR_CODES.md", lambda s: s + "\n| E9999 | R-ZZ-1 | seeded |\n"),
        ("a new warning code", "docs/spec/ERROR_CODES.md", lambda s: s + "\nW9999\n"),
        ("a new grammar production", "GRAMMAR.ebnf", lambda s: s + "\nZzProduction = \"zz\" ;\n"),
    ]
    bad = 0
    d0 = scratch()
    clean = check_quiet(d0)
    if clean:
        print("self-test: the unchanged copy already fails:", clean)
        bad += 1
    shutil.rmtree(d0)
    for name, rel, fn in cases:
        d = scratch()
        edit(d, rel, fn)
        got = check_quiet(d)
        ok = bool(got)
        print(f"self-test: seeded {name}: {'caught' if ok else 'NOT CAUGHT'}")
        bad += 0 if ok else 1
        shutil.rmtree(d)
    bad += git_selftest()
    return 1 if bad else 0


def git_selftest():
    """A commit that raises a recorded value is refused without a decision id and accepted with one."""
    d = tempfile.mkdtemp(prefix="ratchet_git_")
    def g(*args):
        return subprocess.run(["git", "-C", d, "-c", "user.name=t", "-c", "user.email=t@t", *args], capture_output=True, text=True)
    g("init", "-q")
    os.makedirs(os.path.join(d, "tools/layers"))
    f = os.path.join(d, COUNTS)
    open(f, "w").write("name\tvalue\tcap\tnote\nerror_codes\t100\t120\tx\n")
    g("add", "-A"); g("commit", "-qm", "base")
    g("tag", "base")
    open(f, "w").write("name\tvalue\tcap\tnote\nerror_codes\t101\t120\tx\n")
    g("add", "-A"); g("commit", "-qm", "feat: one more code")
    refused = bool(git_check(d, "base"))
    g("commit", "-q", "--amend", "-m", "feat: one more code, decision 103.62")
    accepted = not git_check(d, "base")
    shutil.rmtree(d)
    print(f"self-test: raise without a decision id: {'caught' if refused else 'NOT CAUGHT'}; with one: {'accepted' if accepted else 'WRONGLY REFUSED'}")
    return 0 if refused and accepted else 1


def check_quiet(root):
    import io, contextlib
    with contextlib.redirect_stdout(io.StringIO()):
        return check(root)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=os.path.abspath(os.path.join(HERE, "..")))
    ap.add_argument("--git", default="")
    ap.add_argument("--print", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        return selftest()
    if a.print:
        now, _ = count(a.root)
        for k, v in now.items():
            print(f"{k}\t{v}")
        return 0
    problems = check(a.root)
    if a.git:
        problems += git_check(a.root, a.git)
    for p in problems:
        print("RATCHET FAIL", p)
    print("ratchet: " + ("FAIL" if problems else "PASS"))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
