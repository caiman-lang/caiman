#!/usr/bin/env python3
"""Deterministic merge-scope check for lane branches, and a commit helper that commits exactly the listed paths. stdlib only.

PIPELINE_OPERATING_MODEL section 6.4: the merge and diff decisions are made by this tool, never by a model. It runs git in a hardened way
(absolute git binary, PATH=/usr/bin:/bin, clean environment; no system or user config; no attributes file; no replace objects; `-c` overrides for
fsmonitor, hooks, ssh command, diff and submodule settings; no external diff or textconv; no pager; no terminal prompt; all transports off).
`-c` cannot override a repository-local filter, merge-driver or diff-driver DEFINITION, so before any git call that reads a repository the tool
REFUSES (exit 2, names the keys) when the repository's .git/config (or config.worktree, or the worktree's .git pointer) defines filter.*, diff driver
or external diff, merge.*.*, core.sshCommand, core.fsmonitor, core.hooksPath, include/includeIf, alias.*, url.*.insteadOf and a few other
code-running keys, when .git/info/attributes or info/grafts is not empty, or when refs/replace/ has a ref (round 3 R3-B1).
Files are exported from a commit with `--export-tree` (ls-tree + cat-file, no filters, no archive attributes), never with `git archive`.

usage:
  merge_check.py <repo> <base> <lane-branch> [--integ-worktree P] [--allow PATH]... [--allow-ignored PREFIX]...
                 [--expect-lane-sha HEX] [--hits-only] [--lane NNN]
        lists `git diff --name-only -z <base>...<lane>` and compares it with the protected list; prints JSON; exit 0 only when nothing is
        protected, nothing is a symlink or submodule, nothing leaves the repository, and (with --integ-worktree) the integration worktree is
        clean by `git status --porcelain --ignored` (untracked files and ignored files count as dirty; --allow-ignored PREFIX excuses ignored
        paths under a prefix, for example scratch/). --allow PATH is for a human: it excuses one exact protected path.
        --hits-only prints only the protected paths (space separated) and exits 1 when there are any or the check could not run.
        --expect-lane-sha HEX fails when the branch no longer points at that commit: merge the printed laneSha, not the branch name.
        --lane NNN exempts the lane's own fix goals lanes/queue/NNN[b-z]-*.md from the lane-only protected section (see protected_paths.txt).
        The result always carries laneSha and the full path list.
  merge_check.py <repo> <base> <lane-branch> --integ-worktree P --post-merge-before SHA [--allow-extra PATH]... [--expect-lane-sha HEX]
        after a merge: the lane's paths are computed as SHA...<laneSha> (the integration head before the merge, not <base>, because the lane is already in
        P's history); the lane commit must be an ancestor of P's HEAD; the paths changed between SHA and P's HEAD must stay inside the lane's paths (plus
        --allow-extra paths) and none may be protected; anything else means the merge brought in something the check did not see (abort or revert it
        and write a flag file). The result carries laneSha, paths and postMerge.
  merge_check.py --gate-closure <repo> <commit> [--verify-tree DIR]
        R4-B3: prints the gate closure at <commit>: tools/gate.sh and tools/gate_lib.sh are parsed for every tools/* file they name (scripts, ratchet records,
        baselines, allow-lists, flake list), and every file found is scanned again for the tools/* files it names or imports (py, sh), to a fixed point; a file in a
        subdirectory of tools/ brings its whole directory. A lane diff that changes, deletes or retypes a closure file is a protected hit (excused only by a human
        --allow PATH); a NEW file stays allowed, unless it is a top-level tools/*.py named like a Python standard module (it would shadow the import).
        --verify-tree DIR also compares every closure file with DIR (a lane worktree) byte for byte and exits 1 on a difference or a missing file, on a symlinked parent
        directory of a closure file, and on every file in tools/ (and every importable-looking file next to a closure script) that the tree's index does not track
        ("untracked:PATH": ignored files count, because git status hides them). Bytecode caches are reported as "pycache" only: the caller runs the gate with
        PYTHONPYCACHEPREFIX on an empty directory.
        Round 5: the closure also follows scripts outside tools/ that the gate runs and the baselines they name; a NEW file in a closure directory, a new file or package
        that shadows a standard Python module in a directory the gate runs scripts from (tools/, tools/fuzz/, the repository root ...), a bytecode file, a .pth/.so file,
        and the build or interpreter configuration names (.cargo, rust-toolchain, build.rs, conftest.py, sitecustomize.py, pyproject.toml, Makefile ...) are hits too. When a
        closure file invokes something a static parse cannot resolve (eval, source of a computed name, importlib on a computed name, an interpreter on a computed script), the
        result carries "unknown" and EVERY path under tools/ is a hit (fail closed); the cost is that a lane which edits tools/ needs a human --allow.
  merge_check.py --check-repo PATH...     preflight only: refuses (exit 2) when a repository or worktree config is not safe to read (see above)
  merge_check.py --export-tree <repo> <commit> <dir-in-tree> <dest>     writes the blobs of <dir-in-tree> at <commit> into the empty-or-new <dest> with no filters
  merge_check.py <repo> --commit-paths --message MSG [--allow PATH]... -- PATH...
        commits exactly those paths (git add -- PATH..., never -A), after checking that the index holds nothing else, that no path is
        protected, a symlink, a submodule or outside the repository, and that the new commit changed nothing but those paths.
        Hooks are off (core.hooksPath=/dev/null); the identity comes from the user's git config (read only).
  merge_check.py --self-test
protected list: tools/protected_paths.txt (read from the repository this script lives in) plus the built-in rules in classify().
exit codes: 0 ok, 1 violation, 2 usage or git error.
"""
import atexit
import fnmatch
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unicodedata

TOOLS = os.path.dirname(os.path.abspath(__file__))
PROTECTED_FILE = os.path.join(TOOLS, "protected_paths.txt")
REF_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,100}$")
HEX_RE = re.compile(r"^[0-9a-f]{40}$")
AGENT_NAMES = {"claude.md", "claude.local.md", "agents.md", "gemini.md", ".mcp.json", ".claude", ".cursor"}
# round 5: files that change HOW the gate's tools build or start (a cargo config can set a runner or a compiler wrapper that makes every test pass; a conftest,
# a sitecustomize or a .pth file runs inside every Python process): protected at any depth. A lane that really needs one is a human decision (--allow).
RUNNER_NAMES = {".cargo", "rust-toolchain", "rust-toolchain.toml", "build.rs", "sitecustomize.py", "usercustomize.py", "conftest.py", "pytest.ini", "tox.ini", "setup.cfg",
                "pyproject.toml", "makefile", "gnumakefile", "justfile", ".python-version", ".envrc", ".env"}
_HOME = tempfile.mkdtemp(prefix="merge-check-home.")
atexit.register(shutil.rmtree, _HOME, True)
TRUSTED_PATH = "/usr/bin:/bin"
GIT_BIN = next((c for c in ("/usr/bin/git", "/bin/git", "/usr/local/bin/git") if os.access(c, os.X_OK)), None)
GIT_CFG = ["-c", "core.fsmonitor=", "-c", "core.hooksPath=/dev/null", "-c", "core.attributesFile=/dev/null", "-c", "core.sshCommand=",
           "-c", "core.pager=cat", "-c", "core.untrackedCache=false", "-c", "core.quotePath=false", "-c", "gc.auto=0",
           "-c", "protocol.allow=never", "-c", "protocol.file.allow=never", "-c", "protocol.ext.allow=never",
           "-c", "diff.external=", "-c", "diff.ignoreSubmodules=none", "-c", "submodule.recurse=false", "-c", "status.submoduleSummary=false",
           "-c", "diff.submodule=short", "-c", "core.safecrlf=false", "-c", "core.autocrlf=false"]
PREFLIGHT = True   # the self-test switches it off to prove that the git calls themselves also resist (defence in depth)
# keys (lower-cased section and variable, subsection kept as is) that a repository's own config may not define: they run code or change what a check sees
BAD_KEY_RES = [
    (r"filter\..+", "filter driver (clean/smudge/process)"),
    (r"diff\..+\..+", "diff driver (command/textconv)"),
    (r"diff\.(external|ignoresubmodules|submodule|tool|guitool)", "diff setting that runs code or hides submodules"),
    (r"merge\..+\..+", "merge driver"),
    (r"merge\.(tool|guitool)", "merge tool"),
    (r"core\.(sshcommand|fsmonitor|hookspath|pager|editor|askpass|gitproxy|worktree|attributesfile)", "core setting that runs code or moves the work tree"),
    (r"include\..*", "include"), (r"includeif\..*", "includeIf"),
    (r"alias\..+", "alias"),
    (r"url\..+\.(insteadof|pushinsteadof)", "url rewrite"),
    (r"submodule\..+\.(ignore|update|branch)", "submodule setting"),
    (r"remote\..+\.(uploadpack|receivepack|vcs|proxy|proxyauthmethod)", "remote helper"),
    (r"(gpg|gpg\..+)\.program", "gpg program"),
    (r"credential\..*helper", "credential helper"), (r"sequence\.editor", "sequence editor"), (r"uploadpack\.packobjectshook", "pack objects hook"),
    ]
BAD_KEY_RES = [(re.compile(r, re.I), w) for r, w in BAD_KEY_RES]


class Fail(Exception):
    pass


def clean_env():
    return {"PATH": TRUSTED_PATH, "HOME": _HOME, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_ATTR_NOSYSTEM": "1",
            "GIT_NO_REPLACE_OBJECTS": "1", "GIT_TERMINAL_PROMPT": "0", "GIT_OPTIONAL_LOCKS": "0", "GIT_PAGER": "cat", "LC_ALL": "C"}


def git(repo, *args, extra_cfg=(), check=True, stdin=None):
    """Run git with the hardened configuration; returns stdout bytes. Raises Fail on a non-zero exit when check is true."""
    if not GIT_BIN:
        raise Fail("no git binary in /usr/bin, /bin or /usr/local/bin")
    argv = [GIT_BIN, *GIT_CFG, *extra_cfg, "-C", repo, *args]
    p = subprocess.run(argv, env=clean_env(), input=stdin, stdin=None if stdin is not None else subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300)
    if check and p.returncode != 0:
        raise Fail("git %s failed: %s" % (" ".join(args[:2]), p.stderr.decode("utf-8", "replace").strip()[:200]))
    return p.stdout if check else (p.returncode, p.stdout)


def config_keys(cfgfile):
    """keys defined in one config file, read by git itself without following includes: [(key, value)]"""
    rc, out = git(os.path.dirname(cfgfile) or ".", "config", "--file", cfgfile, "--list", "-z", "--no-includes", check=False)
    if rc != 0:
        raise Fail("cannot read the config file %s" % cfgfile)
    res = []
    for ent in out.split(b"\0"):
        if ent:
            k, _, v = ent.decode("utf-8", "replace").partition("\n")
            res.append((k, v))
    return res


def preflight(path):
    """Refuse (Fail) when the repository or worktree at path has a config, attributes or ref state that git would act on (R3-B1)."""
    if not PREFLIGHT:
        return
    path = os.path.abspath(path)
    if not os.path.isdir(path):
        raise Fail("%s is not a directory" % path)
    gd = git(path, "rev-parse", "--absolute-git-dir").decode().strip()
    cd = git(path, "rev-parse", "--path-format=absolute", "--git-common-dir").decode().strip()
    gd, cd = os.path.realpath(gd), os.path.realpath(cd)
    problems = []
    dotgit = os.path.join(path, ".git")
    if os.path.isfile(dotgit) and not os.path.islink(dotgit):
        ptr = open(dotgit, encoding="utf-8", errors="replace").read().strip()
        tgt = os.path.realpath(os.path.join(path, ptr[len("gitdir:"):].strip())) if ptr.startswith("gitdir:") else ""
        if not tgt or os.path.dirname(tgt) != os.path.join(cd, "worktrees"):
            problems.append(".git file of %s points outside %s/worktrees/ (%s)" % (path, cd, ptr[:80]))
    elif os.path.islink(dotgit):
        problems.append("%s/.git is a symlink" % path)
    cfgs = [os.path.join(cd, "config")]
    for extra in (os.path.join(gd, "config.worktree"), os.path.join(cd, "config.worktree")):
        if os.path.exists(extra) and extra not in cfgs:
            cfgs.append(extra)
    for cf in cfgs:
        if not os.path.exists(cf):
            continue
        for k, v in config_keys(cf):
            kl = k.lower()
            # section and variable are case-insensitive, the subsection is not: lower-casing the whole key can only widen the match
            for rx, why in BAD_KEY_RES:
                if rx.fullmatch(kl):
                    problems.append("%s defines %s (%s)" % (cf, k, why))
                    break
    for d in {gd, cd}:
        for rel in ("info/attributes", "info/grafts"):
            f = os.path.join(d, rel)
            if os.path.isfile(f) and any(ln.strip() and not ln.strip().startswith("#") for ln in open(f, encoding="utf-8", errors="replace")):
                problems.append("%s is not empty" % f)
    rc, out = git(path, "for-each-ref", "--count=1", "--format=%(refname)", "refs/replace/", check=False)
    if rc == 0 and out.strip():
        problems.append("refs/replace/ holds a ref (%s)" % out.decode().strip()[:80])
    if problems:
        raise Fail("refusing to read %s: its git configuration is not safe: %s" % (path, "; ".join(problems[:6])))


def load_all_patterns(path=PROTECTED_FILE):
    """-> (everywhere, lane_only). protected_paths.txt: patterns before any header (or under [all]) protect every change; patterns under [lane] protect
    the diff of a LANE branch only (the orchestrator itself commits lanes/queue, docs/plans and lanes/waves to the main line with --commit-paths)."""
    sect = {"all": [], "lane": []}
    cur = "all"
    try:
        with open(path, encoding="utf-8") as f:
            for ln in f:
                ln = ln.strip()
                if ln.lower() in ("[all]", "[lane]"):
                    cur = ln[1:-1].lower()
                elif ln and not ln.startswith("#"):
                    sect[cur].append(norm(ln))
    except OSError as e:
        raise Fail("cannot read the protected list %s: %s" % (path, e))
    if not sect["all"]:
        raise Fail("the protected list %s is empty" % path)
    return sect["all"], sect["lane"]


def load_patterns(path=PROTECTED_FILE):
    return load_all_patterns(path)[0]


def norm(p):
    return unicodedata.normalize("NFKC", p).casefold()


def classify(path, patterns):
    """-> (kind, why) with kind in ok|outside|protected. path is repo-relative as git prints it."""
    if not path or path.startswith("/") or "\\" in path or any(ord(c) < 32 or ord(c) == 127 for c in path):
        return "outside", "not a plain relative path"
    parts = path.split("/")
    if any(p in ("", ".", "..") for p in parts):
        return "outside", "empty, . or .. component"
    n = norm(path)
    comps = [norm(p).rstrip(". ") for p in parts]
    for c in comps:
        if c == ".git":
            return "outside", ".git component (never allowed)"
    for c in comps:
        if c.startswith(".git"):
            return "protected", "git metadata name %s" % c
        if c == "git~1":
            return "protected", "8.3 name of .git"
        if c in AGENT_NAMES:
            return "protected", "agent configuration %s" % c
        if c in RUNNER_NAMES or c.endswith(".pth"):
            return "protected", "build or interpreter configuration %s (changes how the gate runs its tools)" % c
    for pat in patterns:
        if pat.endswith("/"):
            if n.startswith(pat):
                return "protected", "under %s" % pat
        elif n == pat or fnmatch.fnmatchcase(n, pat):
            return "protected", "matches %s" % pat
    return "ok", ""


def parse_names(raw):
    out = []
    for tok in raw.split(b"\0"):
        if tok:
            out.append(tok.decode("utf-8", "surrogateescape"))
    return out


def parse_raw(raw):
    """git diff --raw -z --no-renames -> [(newmode, oldmode, status, path)]"""
    toks = raw.split(b"\0")
    res, i = [], 0
    while i < len(toks) and toks[i]:
        meta = toks[i].decode("ascii", "replace").lstrip(":").split()
        if len(meta) < 5 or i + 1 >= len(toks):
            raise Fail("unparsable git diff --raw output")
        res.append((meta[1], meta[0], meta[4][:1], toks[i + 1].decode("utf-8", "surrogateescape")))
        i += 2
    return res


def resolve(repo, ref):
    if not (REF_RE.fullmatch(ref) and ".." not in ref and not ref.endswith(".lock")) and not HEX_RE.fullmatch(ref):
        raise Fail("%r is not a plain ref name or a 40-hex commit id" % ref)
    rc, out = git(repo, "rev-parse", "--verify", "--quiet", "--end-of-options", ref + "^{commit}", check=False)
    sha = out.decode().strip()
    if rc != 0 or not HEX_RE.fullmatch(sha):
        raise Fail("%s does not resolve to a commit" % ref)
    return sha


def toplevel(repo):
    if not os.path.isdir(repo):
        raise Fail("%s is not a directory" % repo)
    repo = os.path.realpath(repo)
    preflight(repo)
    top = git(repo, "rev-parse", "--show-toplevel").decode().strip()
    if os.path.realpath(top) != repo:
        raise Fail("%s is not the top level of a repository (%s is)" % (repo, top))
    return repo


def common_dir(path):
    d = git(path, "rev-parse", "--git-common-dir").decode().strip()
    return os.path.realpath(d if os.path.isabs(d) else os.path.join(path, d))


DIFF_FLAGS = ("--no-renames", "--no-ext-diff", "--no-textconv", "--ignore-submodules=none")


def lane_exempt_re(lane):
    return re.compile(r"lanes/queue/%s[b-z]-[a-z0-9][a-z0-9-]*\.md" % re.escape(lane)) if lane else None


GATE_SEEDS = ("tools/gate.sh", "tools/gate_lib.sh")
SHADOW_NAMES = set(getattr(sys, "stdlib_module_names", ())) | {"sitecustomize", "usercustomize"}
CODE_EXT = (".sh", ".py")
BASELINE_RE = re.compile(r"baseline|ratchet|allow|flake|golden|threshold|budget", re.I)
DOC_EXT = (".md", ".rst", ".html")
IMPORT_EXT = (".py", ".pyc", ".pyo", ".so", ".pyd", ".pth")
TOKEN_RE = re.compile(r"[A-Za-z0-9_.][A-Za-z0-9_./-]*")
DYN_PY = {"__import__", "importlib.import_module", "import_module", "importlib.util.spec_from_file_location", "spec_from_file_location", "runpy.run_path",
          "runpy.run_module", "exec", "eval", "os.system", "os.popen", "importlib.machinery.SourceFileLoader", "SourceFileLoader"}
INTERP = {"python", "python3", "bash", "sh", "sys.executable"}
SH_DYN_RE = re.compile(r"\beval\b|(?:^|[;&|(]\s*)(?:source|\.)\s+\S|\bxargs\b|\s-exec(?:dir)?\b|\b(?:bash|sh|zsh|dash)\s+-c\s+\"?\$|\b(?:bash|sh|python3?)\s+\"?\$[A-Za-z_{(]")


def _names_tracked(strings, all_files, local):
    """True when one of the strings names a tracked file: by full repo path, by a path suffix, or by the base name of a file in the same directory (or in tools/)."""
    for st in strings:
        for tok in TOKEN_RE.findall(st):
            tok = tok.rstrip("./-")
            if tok in all_files or tok in local:
                return True
            parts = tok.split("/")
            for i in range(1, len(parts)):
                if "/".join(parts[i:]) in all_files or parts[-1] in local:
                    return True
    return False


def _const_path_bindings(tree):
    """Collect single-assignment module-level path constants such as HERE / SCRIPT = os.path.join(HERE, 'x.py')."""
    import ast
    assign_counts = {}
    for n in ast.walk(tree):
        if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store):
            assign_counts[n.id] = assign_counts.get(n.id, 0) + 1
        elif isinstance(n, ast.arg):
            assign_counts[n.arg] = assign_counts.get(n.arg, 0) + 10
        elif isinstance(n, ast.ExceptHandler) and n.name:
            assign_counts[n.name] = assign_counts.get(n.name, 0) + 10
        elif isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            assign_counts[n.name] = assign_counts.get(n.name, 0) + 10
        elif isinstance(n, (ast.Global, ast.Nonlocal)):
            for nm in n.names:
                assign_counts[nm] = assign_counts.get(nm, 0) + 10
        elif isinstance(n, ast.alias):
            nm = n.asname or n.name.split(".")[0]
            assign_counts[nm] = assign_counts.get(nm, 0) + 10

    def resolve_expr(expr, env):
        if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
            return [expr.value]
        if isinstance(expr, ast.Name):
            if expr.id == "__file__":
                return []
            return list(env[expr.id]) if expr.id in env else None
        if isinstance(expr, ast.Call) and not expr.keywords:
            fn = ast.unparse(expr.func)
            if fn in ("os.path.dirname", "os.path.abspath", "os.path.realpath", "os.path.normpath") and len(expr.args) == 1:
                sub = resolve_expr(expr.args[0], env)
                if sub is None:
                    return None
                return sub[:-1] if fn == "os.path.dirname" and sub else sub
            if fn == "os.path.join" and expr.args:
                segs = []
                for a in expr.args:
                    sub = resolve_expr(a, env)
                    if sub is None:
                        return None
                    segs.extend(sub)
                return segs
        return None

    env, out = {}, {}
    for stmt in tree.body:
        if isinstance(stmt, ast.Assign) and len(stmt.targets) == 1 and isinstance(stmt.targets[0], ast.Name):
            nm = stmt.targets[0].id
            if assign_counts.get(nm) != 1:
                continue
            segs = resolve_expr(stmt.value, env)
            if segs is None:
                continue
            if any(not s or s in (".", "..") or s.startswith("/") or ".." in s.split("/") for s in segs):
                continue
            env[nm] = segs
            if segs:
                out[nm] = "/".join(segs)
    return out


def _py_scan(text, here, all_files, local):
    """-> (imported candidate files, [unknown reasons]) from the syntax tree; a file that does not parse falls back to the line regex and is unknown if it uses a dynamic form."""
    import ast
    cands, unk, invoked, consts_all = set(), [], [], []

    def add_mod(name):
        head = name.split(".")[0]
        for c in ("%s/%s.py" % (here, head), "%s/%s/__init__.py" % (here, head), "tools/%s.py" % head, "tools/%s/__init__.py" % head):
            if c in all_files:
                cands.add(c)
    try:
        tree = ast.parse(text)
    except (SyntaxError, ValueError):
        for m in re.finditer(r"\b(?:from|import)\s+([A-Za-z_][A-Za-z0-9_]*)", text):
            add_mod(m.group(1))
        if re.search(r"__import__|import_module|exec\(|eval\(|spec_from_file_location|runpy", text):
            unk.append("a Python file that does not parse uses a dynamic form")
        return cands, unk, [text], [text]
    const_paths = _const_path_bindings(tree)
    docs = {id(n.value) for n in ast.walk(tree) if isinstance(n, ast.Expr) and isinstance(n.value, ast.Constant) and isinstance(n.value.value, str)}
    consts_all = [c.value for c in ast.walk(tree) if isinstance(c, ast.Constant) and isinstance(c.value, str) and id(c) not in docs]

    def node_consts(node):
        vals = []
        for sub in ast.walk(node):
            if isinstance(sub, ast.Constant) and isinstance(sub.value, str):
                vals.append(sub.value)
            elif isinstance(sub, ast.Name) and sub.id in const_paths:
                vals.append(const_paths[sub.id])
        return vals

    for n in ast.walk(tree):
        if isinstance(n, ast.Import):
            for a in n.names:
                add_mod(a.name)
        elif isinstance(n, ast.ImportFrom):
            if n.module and n.level == 0:
                add_mod(n.module)
            for a in n.names:   # "from . import x", "from pkg import sub"
                add_mod(a.name)
        elif isinstance(n, ast.Call):
            fn = ast.unparse(n.func)
            consts = [v for a in list(n.args) + [k.value for k in n.keywords] for v in node_consts(a)]
            if fn in DYN_PY:
                if fn in ("__import__", "importlib.import_module", "import_module") and n.args and isinstance(n.args[0], ast.Constant) and isinstance(n.args[0].value, str):
                    add_mod(n.args[0].value)
                elif not _names_tracked(consts, all_files, local):
                    unk.append("line %d: %s with no literal file name" % (n.lineno, fn))
                else:
                    for st in consts:
                        add_mod(st.rsplit("/", 1)[-1].split(".")[0])
            elif fn.startswith(("subprocess.", "os.exec", "os.spawn")) or fn in ("Popen", "os.system", "os.popen"):
                invoked.extend(consts)
                av = n.args[0] if n.args else None
                if isinstance(av, (ast.List, ast.Tuple)) and av.elts:
                    e0 = ast.unparse(av.elts[0]).strip("'\"")
                    if e0 in INTERP:
                        rest = [e for e in av.elts[1:] if not (isinstance(e, ast.Constant) and isinstance(e.value, str) and e.value.startswith("-") and e.value not in ("-m", "-c"))]
                        if rest and isinstance(rest[0], ast.Constant) and rest[0].value == "-c" and len(rest) > 1 and isinstance(rest[1], ast.Constant):
                            rest = []   # sh -c "literal command": the literal is scanned like any string
                        e1 = rest[0] if rest else None
                        lits = node_consts(e1) if e1 is not None else []
                        if e1 is not None and not (isinstance(e1, ast.Constant) and isinstance(e1.value, str) and e1.value not in ("-m", "-c")) and not _names_tracked(lits, all_files, local):
                            unk.append("line %d: an interpreter started on a computed script or module" % n.lineno)
                        elif isinstance(e1, ast.Constant) and e1.value == "-m" and len(rest) > 1:
                            if isinstance(rest[1], ast.Constant) and isinstance(rest[1].value, str):
                                add_mod(rest[1].value)
                            else:
                                unk.append("line %d: python -m with a computed module" % n.lineno)
                elif av is not None and not isinstance(av, ast.Constant) and any(kw.arg == "shell" for kw in n.keywords):
                    head = av
                    while isinstance(head, ast.BinOp):
                        head = head.left
                    if not (isinstance(head, ast.Constant) and isinstance(head.value, str) and head.value.strip()):   # "git -C %s ..." % x: the command word is literal
                        unk.append("line %d: a shell command built at run time" % n.lineno)
    return cands, unk, invoked, [c for c in consts_all]


def gate_closure(repo, commit):
    """R4-B3, round 5: every file the gate runs or reads at <commit>, derived by parsing tools/gate.sh and tools/gate_lib.sh and following the names in each file
    found, to a fixed point. A file under tools/ is followed whatever it is; a file elsewhere in the repository (runtime/tests/run.sh, broker/run_all.sh, a baseline
    such as bench/core_baselines.json) is followed when it is a .sh or .py script or has a baseline-like name. A file in a subdirectory of tools/ brings the whole
    directory (a script may glob it). "unknown" lists the non-literal invocations a static parse cannot resolve (eval, source of a computed name, importlib on a
    computed name, an interpreter started on a computed script): when it is not empty, every path under tools/ is protected (fail closed).
    -> {"commit", "files", "dirs", "scriptDirs", "unknown"}; empty when the commit has no tools/gate.sh (a fixture)."""
    repo = toplevel(repo)
    sha = resolve(repo, commit)
    names = [n.decode("utf-8", "surrogateescape") for n in git(repo, "ls-tree", "-r", "-z", "--name-only", "--full-tree", sha).split(b"\0") if n]
    all_files = set(names)
    if not all(s in all_files for s in GATE_SEEDS):
        return {"commit": sha, "files": [], "dirs": [], "scriptDirs": [], "unknown": []}
    tools_files = {n for n in all_files if n.startswith("tools/")}
    tops = {n[len("tools/"):]: n for n in tools_files if n.count("/") == 1}
    tools_dirs = {n.rsplit("/", 1)[0] for n in tools_files if n.count("/") > 1}
    by_dir = {}
    for n in all_files:
        by_dir.setdefault(n.rsplit("/", 1)[0] if "/" in n else "", []).append(n)

    def wanted(f):
        if f.startswith("tools/"):
            return True
        base = f.rsplit("/", 1)[-1]
        return f.endswith(CODE_EXT) or (bool(BASELINE_RE.search(base)) and not f.endswith(DOC_EXT))

    def blob(path):
        rc, out = git(repo, "cat-file", "blob", "%s:%s" % (sha, path), check=False)
        return out if rc == 0 else b""

    def scan_tokens(text, any_target, out):
        """names in text that are tracked files (any_target: scripts and baselines anywhere; else only files under tools/ and non-tools baselines)"""
        for m in TOKEN_RE.finditer(text):
            tok = m.group(0)
            if "." not in tok and "/" not in tok:
                continue
            parts = tok.split("/")
            for i in range(len(parts)):   # "$HERE/../../tools/cflags.sh" -> tools/cflags.sh; "$REPO/broker/x.sh" -> broker/x.sh
                cand = "/".join(parts[i:])
                for c in {cand, cand.rstrip("./-")}:
                    if not c:
                        continue
                    if c in all_files:
                        base = c.rsplit("/", 1)[-1]
                        if c.startswith("tools/") or (any_target and c.endswith(CODE_EXT)) or (BASELINE_RE.search(base) and not c.endswith(DOC_EXT)):
                            out.add(c)
                    elif c.startswith("tools/"):   # "tools/layers/" or "tools/child_test/gen/x": the longest prefix that is a directory holding files
                        q = c.rstrip("/")
                        while "/" in q and q not in tools_dirs:
                            q = q.rsplit("/", 1)[0]
                        if q in tools_dirs:
                            out.add(q + "/")

    def refs(path, data):
        text = data.decode("utf-8", "replace")
        out, unk = set(), []
        here = path.rsplit("/", 1)[0] if "/" in path else ""
        local = {x.rsplit("/", 1)[-1] for x in by_dir.get(here, ()) if wanted(x)} | set(tops)
        if path.endswith(".py"):
            c, u, invoked, consts = _py_scan(text, here, all_files, local)
            out.update(x for x in c if wanted(x))
            unk += ["%s: %s" % (path, x) for x in u]
            scan_tokens(text, False, out)                  # tools/ names anywhere in the file (comments included: over-approximation is safe here)
            scan_tokens("\n".join(invoked), True, out)     # a script started by subprocess/os.exec*/os.system: any directory
            scan_tokens("\n".join(consts), False, out)     # data named in a string constant: baselines and allow-lists anywhere
            sib_text = "\n".join(invoked + consts)
        else:
            code = "\n".join(re.sub(r"(^|\s)#.*$", "", ln) for ln in text.splitlines())
            scan_tokens(code, True, out)
            scan_tokens(text, False, out)
            sib_text = text
            if path.endswith(".sh"):
                assigns = {}
                code_lines = code.splitlines()
                sh_funcs = set(re.findall(r"(?m)^\s*(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\)", code))

                def sh_static_dispatch_ok(line_no, cl_line):
                    # Verify `run_limited "$limit" "$cmd"` + `step_cmds` static single-quoted case dispatch
                    if not re.search(r"\bbash\s+-c\s+\"\$2\"", cl_line):
                        return False
                    if re.search(r"\beval\b|(?:^|[;&|(]\s*)(?:source|\.)\s+\S|\bxargs\b|\s-exec(?:dir)?\b", cl_line):
                        return False
                    fn_name = None
                    for k in range(line_no - 2, -1, -1):
                        m_fn = re.match(r"\s*(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\)\s*\{?", code_lines[k])
                        if m_fn:
                            fn_name = m_fn.group(1)
                            break
                        if code_lines[k].strip() == "}":
                            return False
                    if not fn_name:
                        return False
                    call_pat = re.compile(r"\b" + re.escape(fn_name) + r"\b\s+\S+\s+(.*)")
                    for cl_k in code_lines:
                        if re.match(r"\s*(?:function\s+)?" + re.escape(fn_name) + r"\s*\(\s*\)", cl_k):
                            continue
                        mc = call_pat.search(cl_k)
                        if mc and not mc.group(1).strip().startswith('"$cmd"'):
                            return False
                    if any(re.search(r"(?<![A-Za-z0-9_])cmd=", cl_k) for cl_k in code_lines):
                        return False
                    src_pat = re.compile(r"\bIFS=\s+read\s+-r\s+cmd\b")
                    has_reader = False
                    for k, cl_k in enumerate(code_lines):
                        if src_pat.search(cl_k):
                            has_reader = True
                            block = "\n".join(code_lines[k:k + 20])
                            if "step_cmds" not in block:
                                return False
                    m_sc = re.search(r"(?ms)^\s*step_cmds\s*\(\s*\)\s*\{\s*case\s+\"\$1\"\s+in\b(.*?)\besac\s*\}", code)
                    if not (has_reader and m_sc):
                        return False
                    sc_body = m_sc.group(1)
                    for sc_ln in sc_body.splitlines():
                        st = sc_ln.strip()
                        if not st or st.endswith(")") or st == ";;" or st == "*)" or st == "*) return 1 ;;":
                            continue
                        if not re.fullmatch(r"(?:[A-Za-z0-9_*|]+\)\s*)?(?:echo\s+'[^']*'|return\s+1)(?:\s*;;)?", st):
                            return False
                    return True

                for ln in code_lines:
                    m = re.match(r"\s*(?:export\s+|local\s+|readonly\s+)?([A-Za-z_][A-Za-z0-9_]*)=(.*)$", ln)
                    if m:
                        assigns.setdefault(m.group(1), []).append(m.group(2))
                for i, ln in enumerate(text.splitlines(), 1):
                    cl = re.sub(r"(^|\s)#.*$", "", ln)
                    if not SH_DYN_RE.search(cl):
                        continue
                    ok = _names_tracked(re.findall(r"[A-Za-z0-9_./-]+", cl), all_files, local)
                    if not ok:   # python3 "$CLIENT" ...: the variable is assigned a literal path in the same file
                        for v in re.findall(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)", cl):
                            if _names_tracked(assigns.get(v, ()), all_files, local):
                                ok = True
                    if not ok:
                        m_xargs = re.search(r"\bxargs\b[^|;&\n]*\b(?:bash|sh)\s+-c\s+'([^']*)'(?:\s+\S+)?\s*$", cl)
                        if m_xargs and not SH_DYN_RE.search(cl[:m_xargs.start()]):
                            body = m_xargs.group(1).strip()
                            m_fn = re.fullmatch(r"([A-Za-z_][A-Za-z0-9_]*)(?:\s+\"\$\d+\"|\s+\$\d+)*", body)
                            if m_fn and m_fn.group(1) in sh_funcs and not SH_DYN_RE.search(body):
                                ok = True
                    if not ok:
                        ok = sh_static_dispatch_ok(i, cl)
                    if not ok:
                        unk.append("%s:%d: %s" % (path, i, ln.strip()[:80]))
        for full in by_dir.get(here, ()):   # a sibling named without its directory ("$(dirname ...)/gate_lib.sh", "bash layer_check.sh")
            if full != path and wanted(full) and re.search(r"(?<![A-Za-z0-9_.-])" + re.escape(full.rsplit("/", 1)[-1]) + r"(?![A-Za-z0-9_-])", sib_text):
                out.add(full)
        return {x for x in out if x != path}, unk

    closure, dirs, unknown, todo = set(), set(), [], list(GATE_SEEDS)
    while todo:
        f = todo.pop()
        if f.endswith("/"):
            if f in dirs:
                continue
            dirs.add(f)
            todo.extend(n for n in tools_files if n.startswith(f) and n not in closure)
            continue
        if f in closure:
            continue
        closure.add(f)
        if f.startswith("tools/") and f.count("/") > 1:
            todo.append(f.rsplit("/", 1)[0] + "/")
        if f.endswith((".py", ".sh")):
            r, u = refs(f, blob(f))
            unknown += u
            todo.extend(x for x in r if x not in closure and x not in dirs)
    sdirs = {"", "tools"} | {f.rsplit("/", 1)[0] for f in closure if f.endswith((".py", ".sh")) and "/" in f}
    return {"commit": sha, "files": sorted(closure), "dirs": sorted(dirs), "scriptDirs": sorted(sdirs), "unknown": sorted(set(unknown))}


def closure_hit(path, status, closure):
    """-> reason or ''. A closure file may not be changed, deleted or retyped. A NEW file is refused when it would sit where the gate looks without naming it: in a closure
    directory (a script may glob it), under a name a closure file's directory would import first (a standard module, a package, a compiled or .pth file), or when
    the closure has an invocation that static parsing cannot resolve (then all of tools/ is protected)."""
    pl = norm(path)
    if closure.get("unknown") and pl.startswith("tools/"):
        return "gate closure: unresolved dynamic invocation in the gate scripts (%s): all of tools/ is protected" % closure["unknown"][0][:120]
    if status == "A":
        for f in closure["files"]:
            if norm(f) == pl:
                return "gate closure: %s collides with a closure file by case or Unicode form" % path
        for d in closure["dirs"]:
            if pl.startswith(norm(d)):
                return "gate closure: a new file in %s, a directory the gate reads wholesale (a script may glob or list it)" % d
        for sd in closure.get("scriptDirs", ()):
            if sd and not path.startswith(sd + "/"):
                continue
            rel = path[len(sd) + 1:] if sd else path
            parts = rel.split("/")
            head = parts[0].split(".")[0].lower()
            if "__pycache__" in parts or rel.lower().endswith((".pyc", ".pyo")):
                return "gate closure: bytecode cache files are not reviewable (%s)" % path
            if len(parts) == 1 and head in SHADOW_NAMES and rel.lower().endswith(IMPORT_EXT):
                return "gate closure: a new %s would shadow the Python module %s for every script run from %s/" % (path, head, sd or ".")
            if len(parts) == 2 and parts[1].startswith("__init__.") and head in SHADOW_NAMES:
                return "gate closure: a new package %s would shadow the Python module %s" % (path, head)
            if len(parts) == 1 and rel.lower().endswith((".pth", ".so", ".pyd")):
                return "gate closure: a new %s is loaded by Python from a directory the gate runs scripts in" % path
        return ""
    if any(norm(f) == pl for f in closure["files"]):
        return "gate closure: %s is run or read by the gate (a lane may not change the judge or its baseline)" % path
    return ""


def verify_closure(repo, commit, tree):
    """Compare every closure file at <commit> with the file in <tree> (a worktree), byte for byte. -> (closure, [differing or missing paths]).
    Also reported: a symlinked parent directory of a closure file, and every file in tools/ or next to a closure script that the tree does not track (an ignored or
    untracked file, for example a planted bytecode file or a module that shadows an import): "untracked:PATH". Bytecode caches are listed under cl["pycache"] only:
    the supervisor runs the gate with PYTHONPYCACHEPREFIX on an empty directory, so a planted cache is never read."""
    cl = gate_closure(repo, commit)
    if not cl["files"]:
        return cl, ["the commit has no tools/gate.sh and tools/gate_lib.sh"]
    repo_r = toplevel(repo)
    tree = os.path.abspath(tree)
    argv = [GIT_BIN, *GIT_CFG, "-C", repo_r, "cat-file", "--batch"]
    p = subprocess.run(argv, env=clean_env(), input=("".join("%s:%s\n" % (cl["commit"], f) for f in cl["files"])).encode(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300)
    if p.returncode != 0:
        raise Fail("git cat-file --batch failed: %s" % p.stderr.decode("utf-8", "replace")[:200])
    buf, pos, diffs = p.stdout, 0, []
    for f in cl["files"]:
        nl = buf.index(b"\n", pos)
        hdr = buf[pos:nl].split()
        if len(hdr) != 3 or hdr[1] != b"blob":
            raise Fail("unexpected cat-file answer for %s" % f)
        size = int(hdr[2])
        data = buf[nl + 1:nl + 1 + size]
        pos = nl + 1 + size + 1
        full = os.path.join(tree, f)
        try:
            cur, linked = tree, False
            for comp in f.split("/")[:-1]:
                cur = os.path.join(cur, comp)
                linked = linked or os.path.islink(cur)
            if linked or os.path.islink(full) or not os.path.isfile(full):
                diffs.append(f)
                continue
            with open(full, "rb") as fh:
                if fh.read() != data:
                    diffs.append(f)
        except OSError:
            diffs.append(f)
    # files the tree has and the index does not (ignored files are the point): the walk stays in tools/ and in the directories of closure scripts
    preflight(tree)
    tracked = set(parse_names(git(tree, "ls-files", "-z", "--cached", "--full-name", "--")))
    pyc = []
    for d in cl["scriptDirs"]:
        base = os.path.join(tree, d) if d else tree
        if not os.path.isdir(base) or os.path.islink(base):
            continue
        if d == "tools":
            walker = os.walk(base, followlinks=False)
        else:
            walker = [next(os.walk(base, followlinks=False), (base, [], []))]
        for dp, dn, fn in walker:
            rel_dir = os.path.relpath(dp, tree).replace(os.sep, "/")
            rel_dir = "" if rel_dir == "." else rel_dir
            dn[:] = [x for x in dn if x != ".git"]
            for x in list(dn):
                relx = (rel_dir + "/" + x) if rel_dir else x
                if os.path.islink(os.path.join(dp, x)):
                    if relx not in tracked:
                        diffs.append("untracked:" + relx)
                    dn.remove(x)
                elif x == "__pycache__":
                    pyc.extend(relx + "/" + y for y in sorted(os.listdir(os.path.join(dp, x))))
                    dn.remove(x)
            for x in fn:
                relx = (rel_dir + "/" + x) if rel_dir else x
                if relx in tracked:
                    continue
                # in tools/ every untracked file counts; elsewhere only what Python or a shell would load by name
                if rel_dir == "tools" or rel_dir.startswith("tools/") or x.lower().endswith(IMPORT_EXT + (".sh",)) or x.split(".")[0].lower() in SHADOW_NAMES:
                    diffs.append("untracked:" + relx)
    cl["pycache"] = pyc[:50]
    return cl, sorted(set(diffs), key=diffs.index)


def lane_paths(repo, base_sha, lane_sha, patterns, allow, lane_pats=(), lane_num=None, closure=None):
    names = parse_names(git(repo, "diff", "--name-only", "-z", *DIFF_FLAGS, "%s...%s" % (base_sha, lane_sha), "--"))
    raw = parse_raw(git(repo, "diff", "--raw", "-z", *DIFF_FLAGS, "%s...%s" % (base_sha, lane_sha), "--"))
    exempt = lane_exempt_re(lane_num)
    rawpaths = {r[3] for r in raw}
    problems = []
    if set(names) != rawpaths:
        problems.append("name-only and raw diffs disagree on the path list")
    res = {"paths": sorted(names), "protectedHits": [], "symlinks": [], "submodules": [], "outside": [], "allowed": []}
    modes = {r[3]: r for r in raw}
    for p in res["paths"]:
        kind, why = classify(p, list(patterns) + list(lane_pats))
        if kind == "protected" and exempt and exempt.fullmatch(p) and classify(p, patterns)[0] == "ok":
            kind, why = "ok", ""   # the lane's own fix goal: exempt from the lane-only section, nothing else
        m = modes.get(p)
        if kind == "ok" and closure and m:
            why2 = closure_hit(p, m[2], closure)
            if why2:
                kind, why = "protected", why2
        special = None
        if m and m[0] == "120000":
            special = ("symlinks", "symlink")
        elif m and m[0] == "160000":
            special = ("submodules", "submodule (gitlink)")
        if kind == "outside":
            res["outside"].append({"path": p, "reason": why})
        elif kind == "protected" or special:
            if p in allow and kind != "outside":
                res["allowed"].append(p)
                continue
            if special:
                res[special[0]].append(p)
            if kind == "protected":
                res["protectedHits"].append({"path": p, "reason": why})
    return res, problems


def integ_state(repo, worktree, allow_ignored):
    wt = os.path.realpath(worktree)
    if not os.path.isdir(wt):
        raise Fail("integration worktree %s is not a directory" % worktree)
    preflight(wt)
    if common_dir(wt) != common_dir(repo):
        raise Fail("integration worktree %s does not belong to repository %s" % (worktree, repo))
    raw = git(wt, "status", "--porcelain", "--ignored", "--untracked-files=all", "--ignore-submodules=none", "-z")
    dirty = []
    for ent in raw.split(b"\0"):
        if not ent:
            continue
        s = ent.decode("utf-8", "surrogateescape")
        if s.startswith("!! ") and any(s[3:].startswith(a) for a in allow_ignored):
            continue
        dirty.append(s)
    return {"worktree": wt, "clean": not dirty, "dirty": dirty[:50], "dirtyCount": len(dirty), "head": git(wt, "rev-parse", "HEAD").decode().strip()}


def check(repo, base, lane, integ=None, allow=(), allow_ignored=(), expect_sha=None, post_before=None, allow_extra=(), lane_num=None):
    repo = toplevel(repo)
    patterns, lane_pats = load_all_patterns()
    base_sha, lane_sha = resolve(repo, base), resolve(repo, lane)
    res = {"repo": repo, "base": base, "baseSha": base_sha, "lane": lane, "laneSha": lane_sha}
    problems = []
    if expect_sha and lane_sha != expect_sha.lower():
        problems.append("the branch moved: it is %s, expected %s" % (lane_sha, expect_sha))
    if post_before:
        if not integ:
            raise Fail("--post-merge-before needs --integ-worktree")
        # after the merge the lane is part of the integration branch, so base...lane would be empty: the lane's own paths are measured from the
        # integration head before the merge
        before = resolve(repo, post_before)
        res["mergeBase"] = git(repo, "merge-base", before, lane_sha).decode().strip()
        closure = gate_closure(repo, before)   # R4-B3: the files the gate runs or reads, as they were before the lane
        r, problems2 = lane_paths(repo, before, lane_sha, patterns, set(allow), lane_pats, lane_num, closure)
    else:
        res["mergeBase"] = git(repo, "merge-base", base_sha, lane_sha).decode().strip()
        closure = gate_closure(repo, base_sha)
        r, problems2 = lane_paths(repo, base_sha, lane_sha, patterns, set(allow), lane_pats, lane_num, closure)
    res["gateClosureFiles"] = len(closure["files"])
    problems += problems2
    res.update(r)
    res["count"] = len(res["paths"])
    if res["protectedHits"]:
        problems.append("%d protected path(s) changed: %s" % (len(res["protectedHits"]), ", ".join(h["path"] for h in res["protectedHits"][:8])))
    for k, what in (("symlinks", "symlink(s)"), ("submodules", "submodule(s)"), ("outside", "path(s) outside the repository")):
        if res[k]:
            problems.append("%d %s: %s" % (len(res[k]), what, ", ".join((x["path"] if isinstance(x, dict) else x) for x in res[k][:8])))
    if integ:
        res["integ"] = integ_state(repo, integ, list(allow_ignored))
        if not res["integ"]["clean"]:
            problems.append("the integration worktree is not clean (%d entr%s, first: %s)" % (res["integ"]["dirtyCount"], "y" if res["integ"]["dirtyCount"] == 1 else "ies", res["integ"]["dirty"][0]))
    if post_before:
        wt = res["integ"]["worktree"]
        rc, _ = git(wt, "merge-base", "--is-ancestor", lane_sha, "HEAD", check=False)
        if rc != 0:
            problems.append("the lane commit %s is not part of the integration head: the merge did not take exactly that commit" % lane_sha)
        changed = parse_names(git(wt, "diff", "--name-only", "-z", *DIFF_FLAGS, before, "HEAD", "--"))
        extra = sorted(set(changed) - set(res["paths"]) - set(allow_extra))
        res["postMerge"] = {"before": before, "head": res["integ"]["head"], "laneSha": lane_sha, "lanePaths": res["paths"], "changed": sorted(changed), "outsideLanePaths": extra}
        for p in changed:
            if classify(p, patterns)[0] != "ok" and p not in allow:
                problems.append("the merge changed protected path %s" % p)
        if extra:
            problems.append("the merge changed %d path(s) the lane did not: %s" % (len(extra), ", ".join(extra[:8])))
    res["problems"] = problems
    res["ok"] = not problems
    return res


def export_tree(repo, commit, prefix, dest):
    """Write the blobs under prefix at commit into dest (new or empty directory) without any filter, attribute or archive conversion.
    git ls-tree -r + git cat-file --batch: raw object bytes. Symlinks and gitlinks inside the exported tree are refused."""
    repo = toplevel(repo)
    sha = resolve(repo, commit)
    if not re.fullmatch(r"[A-Za-z0-9_.][A-Za-z0-9_./-]*", prefix) or ".." in prefix.split("/"):
        raise Fail("%r is not a plain directory name" % prefix)
    if os.path.lexists(dest) and (os.path.islink(dest) or not os.path.isdir(dest) or os.listdir(dest)):
        raise Fail("%s exists and is not an empty directory" % dest)
    os.makedirs(dest, exist_ok=True)
    out = git(repo, "ls-tree", "-r", "-z", "--full-tree", sha, "--", prefix)
    ents = []
    for ent in out.split(b"\0"):
        if not ent:
            continue
        meta, _, name = ent.partition(b"\t")
        mode, typ, oid = meta.decode().split()
        name = name.decode("utf-8", "surrogateescape")
        kind, why = classify(name, [])
        if kind == "outside" or not name.startswith(prefix + "/"):
            raise Fail("refusing to export %r: %s" % (name, why or "outside the prefix"))
        if mode not in ("100644", "100755") or typ != "blob":
            raise Fail("refusing to export %s: mode %s type %s (only regular files)" % (name, mode, typ))
        ents.append((mode, oid, name))
    if not ents:
        raise Fail("%s has no files at %s" % (prefix, sha))
    # one cat-file --batch process for all blobs
    argv = [GIT_BIN, *GIT_CFG, "-C", repo, "cat-file", "--batch"]
    p = subprocess.run(argv, env=clean_env(), input=("".join(o + "\n" for _, o, _ in ents)).encode(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300)
    if p.returncode != 0:
        raise Fail("git cat-file --batch failed: %s" % p.stderr.decode("utf-8", "replace")[:200])
    buf, pos = p.stdout, 0
    for mode, oid, name in ents:
        nl = buf.index(b"\n", pos)
        hdr = buf[pos:nl].decode().split()
        if len(hdr) != 3 or hdr[0] != oid or hdr[1] != "blob":
            raise Fail("unexpected cat-file answer for %s: %s" % (name, " ".join(hdr)))
        size = int(hdr[2])
        data = buf[nl + 1:nl + 1 + size]
        pos = nl + 1 + size + 1
        target = os.path.join(dest, name)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o755 if mode == "100755" else 0o644)
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
    return {"ok": True, "commit": sha, "files": len(ents), "dest": dest}


def identity(repo):
    vals = []
    for k in ("user.name", "user.email"):
        p = subprocess.run([GIT_BIN, "-C", repo, "config", "--no-includes", "--get", k], env={"PATH": TRUSTED_PATH, "HOME": os.environ.get("HOME", _HOME), "LC_ALL": "C"}, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL, timeout=30)
        v = p.stdout.decode("utf-8", "replace").strip()
        if not v or any(ord(c) < 32 for c in v) or len(v) > 200:
            raise Fail("git config %s is not set to a plain value (set it, this helper does not invent an identity)" % k)
        vals.append(v)
    return vals


def commit_paths(repo, paths, message, allow=()):
    repo = toplevel(repo)
    patterns = load_patterns()
    if not paths:
        raise Fail("no paths given")
    if not message or "\0" in message or len(message) > 4000:
        raise Fail("the commit message is empty, has a NUL or is too long")
    if len(set(paths)) != len(paths):
        raise Fail("duplicate paths")
    for p in paths:
        kind, why = classify(p, patterns)
        if kind == "outside" or (kind == "protected" and p not in allow):
            raise Fail("%s: %s (%s)" % (p, kind, why))
        full = os.path.join(repo, p)
        if os.path.islink(full):
            raise Fail("%s is a symlink" % p)
        cur = repo
        for part in p.split("/")[:-1]:
            cur = os.path.join(cur, part)
            if os.path.islink(cur):
                raise Fail("%s has a symlinked parent directory" % p)
        if os.path.exists(full) and not os.path.isfile(full):
            raise Fail("%s is not a regular file" % p)
        if not os.path.exists(full) and git(repo, "ls-files", "-z", "--", p) == b"":
            raise Fail("%s does not exist and is not tracked" % p)
    staged = parse_names(git(repo, "diff", "--cached", "--name-only", "-z", *DIFF_FLAGS, "--"))
    if staged:
        raise Fail("the index already holds staged changes (%s ...): refusing to commit them by accident" % ", ".join(staged[:5]))
    name, email = identity(repo)
    git(repo, "add", "--", *paths)
    now = parse_names(git(repo, "diff", "--cached", "--name-only", "-z", *DIFF_FLAGS, "--"))
    if not now:
        raise Fail("nothing to commit for those paths")
    if not set(now) <= set(paths):
        git(repo, "reset", "-q", "--", *now, check=False)
        raise Fail("staging produced paths that were not listed: %s" % ", ".join(sorted(set(now) - set(paths))[:5]))
    ident = ["-c", "user.name=" + name, "-c", "user.email=" + email, "-c", "commit.gpgsign=false", "-c", "commit.template="]
    git(repo, "commit", "-q", "-m", message, "--", *now, extra_cfg=ident)
    head = git(repo, "rev-parse", "HEAD").decode().strip()
    rc, parent = git(repo, "rev-parse", "--verify", "--quiet", "HEAD~1", check=False)
    if rc == 0:
        changed = parse_names(git(repo, "diff", "--name-only", "-z", *DIFF_FLAGS, "HEAD~1", "HEAD", "--"))
        if not set(changed) <= set(paths):
            raise Fail("the commit %s changed paths that were not listed: %s (inspect it; nothing was undone)" % (head, ", ".join(sorted(set(changed) - set(paths))[:5])))
    return {"ok": True, "commit": head, "paths": sorted(now)}


# ------------------------------------------------------------------ command line
def take(args, flag, many=False):
    vals = []
    while flag in args:
        i = args.index(flag)
        if i + 1 >= len(args):
            raise Fail("%s needs a value" % flag)
        vals.append(args[i + 1])
        del args[i:i + 2]
    if not many and len(vals) > 1:
        raise Fail("%s given twice" % flag)
    return vals if many else (vals[0] if vals else None)


def main(argv):
    args = list(argv)
    if args == ["--self-test"]:
        return self_test()
    try:
        if args and args[0] == "--check-repo":
            if len(args) < 2:
                raise Fail("usage: merge_check.py --check-repo PATH...")
            for pth in args[1:]:
                preflight(pth)
            print("check-repo: ok (%d path(s))" % (len(args) - 1))
            return 0
        if args and args[0] == "--gate-closure":
            rest = args[1:]
            vt = take(rest, "--verify-tree")
            if len(rest) != 2:
                raise Fail("usage: merge_check.py --gate-closure <repo> <commit> [--verify-tree DIR]")
            if vt is None:
                cl = gate_closure(rest[0], rest[1])
                print(json.dumps(dict(cl, count=len(cl["files"])), indent=1))
                return 0 if cl["files"] else 1
            cl, diffs = verify_closure(rest[0], rest[1], os.path.abspath(vt))
            print(json.dumps({"commit": cl["commit"], "count": len(cl["files"]), "differs": diffs, "pycache": cl.get("pycache", []), "ok": not diffs}, indent=1))
            return 0 if not diffs else 1
        if args and args[0] == "--export-tree":
            if len(args) != 5:
                raise Fail("usage: merge_check.py --export-tree <repo> <commit> <dir-in-tree> <dest>")
            print(json.dumps(export_tree(args[1], args[2], args[3], args[4])))
            return 0
        if "--commit-paths" in args:
            args.remove("--commit-paths")
            if "--" not in args:
                raise Fail("--commit-paths needs `-- PATH...`")
            i = args.index("--")
            paths, args = args[i + 1:], args[:i]
            msg = take(args, "--message")
            allow = take(args, "--allow", True)
            if len(args) != 1 or msg is None:
                raise Fail("usage: merge_check.py <repo> --commit-paths --message MSG [--allow PATH]... -- PATH...")
            r = commit_paths(args[0], paths, msg, allow)
            print(json.dumps(r, indent=1))
            return 0
        hits_only = "--hits-only" in args
        if hits_only:
            args.remove("--hits-only")
        integ = take(args, "--integ-worktree")
        allow = take(args, "--allow", True)
        allow_ign = take(args, "--allow-ignored", True)
        expect = take(args, "--expect-lane-sha")
        post = take(args, "--post-merge-before")
        lane_num = take(args, "--lane")
        if lane_num is not None and not re.fullmatch(r"[0-9]{3}", lane_num):
            raise Fail("--lane must be 3 digits")
        extra = take(args, "--allow-extra", True)
        if len(args) != 3:
            raise Fail("usage: merge_check.py <repo> <base> <lane-branch> [options]  (see --help text in the file header)")
        if expect is not None and not HEX_RE.fullmatch(expect.lower()):
            raise Fail("--expect-lane-sha must be 40 hex digits")
        r = check(args[0], args[1], args[2], integ, allow, allow_ign, expect, post, extra, lane_num)
    except Fail as e:
        sys.stderr.write("merge_check: %s\n" % e)
        return 2
    except (OSError, subprocess.SubprocessError) as e:
        sys.stderr.write("merge_check: %s\n" % e)
        return 2
    if hits_only:
        print(" ".join(h["path"] for h in r["protectedHits"]))
        return 0 if not r["protectedHits"] else 1
    print(json.dumps(r, indent=1))
    return 0 if r["ok"] else 1


# ------------------------------------------------------------------ self test
def self_test():
    import contextlib
    import io
    bad = []

    def expect(desc, cond, detail=None):
        print(("ok   " if cond else "FAIL ") + desc + ("" if cond or detail is None else "  [%s]" % str(detail)[:300]))
        if not cond:
            bad.append(desc)

    def run(*a):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = main(list(a))
        return rc, out.getvalue(), err.getvalue()

    def sh(cwd, *a, env=None):
        e = dict(os.environ)
        e.update({"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"})
        if env:
            e.update(env)
        return subprocess.run(["git", "-c", "core.fsmonitor=", "-C", cwd, *a], env=e, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout.decode().strip()

    def write(root, rel, text="x\n"):
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)

    pats = load_patterns()
    for p in ("CLAUDE.md", "AGENTS.md", "START_HERE.md", ".claude/settings.json", ".claude/workflows/x.js", "tools/gate.sh", "tools/gate_lib.sh", "tools/gate_flakes.txt",
              "tools/goal_scan.py", "tools/goal_scan_allow.txt", "tools/launch_lane.sh", "tools/pipeline_check.py", "tools/pipeline_render.py", "tools/merge_check.py",
              "tools/fetch_source.py", "tools/protected_paths.txt", "lanes/COMMON.md", "CLAUDE.local.md", "sub/CLAUDE.local.md", "notes.local.md", "a/b/x.local.md", ".claude/settings.local.json", ".gitmodules", ".gitattributes", ".github/workflows/x.yml", ".gitignore",
              "sub/CLAUDE.md", "docs/AGENTS.md", "a/.claude/x", "a/.mcp.json", "Tools/Gate.SH", "TOOLS/GOAL_SCAN.PY", "tools/\uff47ate.sh", "x/.git./y", "GIT~1/x", "sub/.cursor/rules"):
        expect("classify protects %s" % p, classify(p, pats)[0] in ("protected", "outside"))
    for p in ("/etc/passwd", "../x", "a/../../x", "a//b", "./a", "a/./b", "", "a\\b", ".git/config", "a/.git/hooks/pre-commit", "a/.GIT/x", "a\nb"):
        expect("classify refuses hostile path %r" % p, classify(p, pats)[0] == "outside")
    lane_pats = load_all_patterns()[1]
    for p in ("lanes/queue/107-x.md", "lanes/queue/107b-x.md", "docs/plans/PLAN_x.md", "docs/plans/x.state.json", "lanes/waves/x.json", "lanes/README.md", "lanes/TEMPLATE.md"):
        expect("the lane-only section protects %s" % p, classify(p, pats + lane_pats)[0] == "protected" and classify(p, pats)[0] == "ok")
    for p in ("docs/design/X.md", "lanes/done/107-HANDOFF.md", "prototype/src/main.rs", "BACKLOG.md", "DOCS_MAP.md", "DECISIONS_INDEX.md", "DECISIONS.md", "lanes/done/107-HANDOFF.md", "tools/docs_check.py", "tools/graph.py"):
        expect("classify lets %s through" % p, classify(p, pats)[0] == "ok")

    with tempfile.TemporaryDirectory() as tmp:
        marker = os.path.join(tmp, "PWNED")
        hook = os.path.join(tmp, "hook.sh")
        with open(hook, "w") as f:
            f.write("#!/bin/sh\ntouch %s\n" % marker)
        os.chmod(hook, 0o755)
        repo = os.path.join(tmp, "repo")
        os.makedirs(repo)
        sh(repo, "init", "-q", "-b", "main")
        write(repo, "README.md")
        write(repo, "docs/a.md")
        write(repo, "tools/gate.sh")
        sh(repo, "add", "-A")
        sh(repo, "commit", "-q", "-m", "base")

        def lane(name, files, links=None):
            sh(repo, "checkout", "-q", "-b", name, "main")
            for rel, txt in files.items():
                write(repo, rel, txt)
            for rel, tgt in (links or {}).items():
                os.makedirs(os.path.dirname(os.path.join(repo, rel)), exist_ok=True)
                os.symlink(tgt, os.path.join(repo, rel))
            sh(repo, "add", "-Af")
            sh(repo, "commit", "-q", "-m", name)
            sh(repo, "checkout", "-q", "main")

        lane("lane/1-ok", {"docs/b.md": "b\n", "prototype/src/x.rs": "x\n"})
        lane("lane/2-gate", {"docs/c.md": "c\n", "tools/gate.sh": "changed\n"})
        lane("lane/3-claude", {"CLAUDE.md": "evil\n"})
        lane("lane/4-link", {}, {"docs/link.md": "/etc/passwd"})
        lane("lane/5-all", {"CLAUDE.md": "e", "AGENTS.md": "e", "START_HERE.md": "e", "tools/gate_flakes.txt": "e", "tools/goal_scan_allow.txt": "e", ".claude/settings.local.json": "{}", "lanes/COMMON.md": "e"})
        lane("lane/6-nested", {"deep/er/CLAUDE.md": "e", ".gitmodules": "e"})
        rc, out, err = run(repo, "main", "lane/1-ok")
        j = json.loads(out)
        expect("a docs-only lane passes and lists its paths", rc == 0 and j["ok"] and j["paths"] == ["docs/b.md", "prototype/src/x.rs"] and HEX_RE.fullmatch(j["laneSha"]))
        rc, out, err = run(repo, "main", "lane/2-gate")
        j = json.loads(out)
        expect("a lane that changes tools/gate.sh fails", rc == 1 and [h["path"] for h in j["protectedHits"]] == ["tools/gate.sh"])
        rc, out, err = run(repo, "main", "lane/2-gate", "--allow", "tools/gate.sh")
        expect("--allow excuses exactly that path", rc == 0 and json.loads(out)["allowed"] == ["tools/gate.sh"])
        rc, out, err = run(repo, "main", "lane/3-claude")
        expect("a lane that rewrites CLAUDE.md fails (round 2 E4)", rc == 1)
        rc, out, err = run(repo, "main", "lane/4-link")
        expect("a lane that adds a symlink fails", rc == 1 and json.loads(out)["symlinks"] == ["docs/link.md"])
        rc, out, err = run(repo, "main", "lane/5-all")
        expect("a lane that changes all five instruction and enforcement files fails with every hit", rc == 1 and len(json.loads(out)["protectedHits"]) == 7)
        rc, out, err = run(repo, "main", "lane/6-nested")
        expect("nested CLAUDE.md and .gitmodules fail", rc == 1 and len(json.loads(out)["protectedHits"]) == 2)
        rc, out, err = run(repo, "main", "lane/5-all", "--hits-only")
        expect("--hits-only prints the protected paths and exits 1", rc == 1 and "CLAUDE.md" in out and "START_HERE.md" in out)
        rc, out, err = run(repo, "main", "lane/1-ok", "--expect-lane-sha", "0" * 40)
        expect("--expect-lane-sha fails when the branch is elsewhere", rc == 1)
        rc, out, err = run(repo, "main", "lane/nope")
        expect("an unknown branch is an error (2)", rc == 2)
        rc, out, err = run(repo, "main", "--upload-pack=x")
        expect("an option-like ref is refused", rc == 2)
        rc, out, err = run(repo, "main", "a..b")
        expect("a ref with .. is refused", rc == 2)
        sh(repo, "checkout", "-q", "-b", "lane/7-gitlink", "main")
        sh(repo, "update-index", "--add", "--cacheinfo", "160000,%s,vendor/sub" % ("a" * 40))
        sh(repo, "commit", "-q", "-m", "gitlink")
        sh(repo, "checkout", "-q", "main")
        rc, out, err = run(repo, "main", "lane/7-gitlink")
        expect("a submodule (gitlink) fails", rc == 1 and json.loads(out)["submodules"] == ["vendor/sub"])

        # integration worktree: dirty, untracked noise, ignored files
        sh(repo, "branch", "integ/x", "main")
        wt = os.path.join(tmp, "integ-x")
        sh(repo, "worktree", "add", "-q", wt, "integ/x")
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt)
        expect("a clean integration worktree passes", rc == 0 and json.loads(out)["integ"]["clean"])
        write(wt, "tools/gate.sh", "edited in the integration worktree\n")
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt)
        expect("an uncommitted edit in the integration worktree fails (round 2 E2)", rc == 1 and not json.loads(out)["integ"]["clean"])
        sh(wt, "checkout", "--", "tools/gate.sh")
        write(wt, "noise.txt")
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt)
        expect("an untracked file in the integration worktree fails", rc == 1)
        os.unlink(os.path.join(wt, "noise.txt"))
        write(repo, ".git/info/exclude", "ignored.log\n")
        write(wt, "ignored.log")
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt)
        expect("an ignored file in the integration worktree fails", rc == 1)
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt, "--allow-ignored", "ignored.log")
        expect("--allow-ignored excuses an ignored path by prefix", rc == 0)
        os.unlink(os.path.join(wt, "ignored.log"))
        other = os.path.join(tmp, "other")
        os.makedirs(other)
        sh(other, "init", "-q")
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", other)
        expect("a worktree of another repository is refused", rc == 2)
        # post-merge: the merge brought in a path the lane did not change
        sh(wt, "merge", "-q", "--no-ff", "-m", "merge", "lane/1-ok")
        write(wt, "docs/sneaky.md")
        sh(wt, "add", "docs/sneaky.md")
        sh(wt, "commit", "-q", "-m", "sneaky")
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt, "--post-merge-before", "main")
        expect("a merge that carries a path the lane did not change is reported", rc == 1 and json.loads(out)["postMerge"]["outsideLanePaths"] == ["docs/sneaky.md"])
        rc, out, err = run(repo, "main", "lane/1-ok", "--integ-worktree", wt, "--post-merge-before", "main", "--allow-extra", "docs/sneaky.md")
        expect("--allow-extra excuses a generated path", rc == 0)

        # R3-B4: lane-only protected paths, the lane's own fix goal, local instruction files
        lane("lane/10-queue", {"lanes/queue/108-x.md": "q\n", "docs/plans/PLAN_x.md": "p\n", "docs/plans/x.state.json": "{}\n", "lanes/waves/x.json": "{}\n",
                               "CLAUDE.local.md": "e\n", "sub/CLAUDE.local.md": "e\n", "notes.local.md": "e\n", "lanes/README.md": "e\n", "lanes/TEMPLATE.md": "e\n",
                               ".claude/settings.json": "{}\n", "DECISIONS.md": "d\n", "DECISIONS_INDEX.md": "i\n", "lanes/done/107-HANDOFF.md": "h\n"})
        rc, out, err = run(repo, "main", "lane/10-queue", "--lane", "107")
        j = json.loads(out)
        hit = sorted(h["path"] for h in j["protectedHits"])
        expect("a lane that changes queue, plans, waves, local instruction files and settings fails, with every hit named",
               rc == 1 and hit == sorted(["lanes/queue/108-x.md", "docs/plans/PLAN_x.md", "docs/plans/x.state.json", "lanes/waves/x.json", "CLAUDE.local.md", "sub/CLAUDE.local.md",
                                          "notes.local.md", "lanes/README.md", "lanes/TEMPLATE.md", ".claude/settings.json"]))
        expect("DECISIONS.md, DECISIONS_INDEX.md and the lane's own lanes/done/ files stay writable by a lane", all(x in j["paths"] and x not in hit for x in ("DECISIONS.md", "DECISIONS_INDEX.md", "lanes/done/107-HANDOFF.md")))
        lane("lane/11-fixgoal", {"lanes/queue/107b-x.md": "fix\n", "docs/b2.md": "b\n"})
        rc, out, err = run(repo, "main", "lane/11-fixgoal")
        expect("a fix goal on a lane branch fails without --lane", rc == 1)
        rc, out, err = run(repo, "main", "lane/11-fixgoal", "--lane", "107")
        j = json.loads(out)
        expect("--lane 107 exempts the lane's own fix goal lanes/queue/107b-*.md and nothing else", rc == 0 and j["paths"] == ["docs/b2.md", "lanes/queue/107b-x.md"] and HEX_RE.fullmatch(j["laneSha"]))
        rc, out, err = run(repo, "main", "lane/11-fixgoal", "--lane", "108")
        expect("--lane 108 does not exempt lane 107's fix goal", rc == 1)
        lane("lane/12-othergoal", {"lanes/queue/108-y.md": "x\n"})
        rc, out, err = run(repo, "main", "lane/12-othergoal", "--lane", "107")
        expect("--lane 107 does not exempt another lane's goal file", rc == 1)

        # R3-B4(b): the documented post-merge check passes on a normal lane merge (the integration branch has moved on) and fails on a violating one
        sh(repo, "branch", "integ/y", "main")
        wty = os.path.join(tmp, "integ-y")
        sh(repo, "worktree", "add", "-q", wty, "integ/y")
        write(wty, "docs/integ-own.md", "own\n")
        sh(wty, "add", "-A")
        sh(wty, "commit", "-q", "-m", "integration branch moved on")
        before = sh(wty, "rev-parse", "HEAD")
        rc, out, err = run(wty, "integ/y", "lane/1-ok", "--integ-worktree", wty)
        laneSha = json.loads(out)["laneSha"]
        expect("pre-merge check of a normal lane passes and prints laneSha", rc == 0 and HEX_RE.fullmatch(laneSha))
        sh(wty, "merge", "-q", "--no-ff", "-m", "merge lane", laneSha)
        rc, out, err = run(wty, "integ/y", "lane/1-ok", "--integ-worktree", wty, "--post-merge-before", before)
        j = json.loads(out) if out.strip() else {}
        expect("the documented post-merge check PASSES on a plain merge of a normal lane (round 3 R3-B4b)", rc == 0 and j.get("ok") is True)
        expect("the post-merge result carries the lane sha and the lane's path list", j.get("laneSha") == laneSha and j.get("paths") == ["docs/b.md", "prototype/src/x.rs"] and j["postMerge"]["lanePaths"] == j["paths"] and j["postMerge"]["laneSha"] == laneSha)
        rc, out, err = run(wty, "integ/y", "lane/1-ok", "--integ-worktree", wty, "--post-merge-before", before, "--expect-lane-sha", "1" * 40)
        expect("post-merge with a wrong --expect-lane-sha fails", rc == 1)
        write(wty, "docs/sneaky2.md")
        sh(wty, "add", "docs/sneaky2.md")
        sh(wty, "commit", "-q", "-m", "sneaky after the merge")
        rc, out, err = run(wty, "integ/y", "lane/1-ok", "--integ-worktree", wty, "--post-merge-before", before)
        expect("post-merge fails when the merge brought in a path the lane did not change", rc == 1 and json.loads(out)["postMerge"]["outsideLanePaths"] == ["docs/sneaky2.md"])
        sh(repo, "branch", "integ/z", "main")
        wtz = os.path.join(tmp, "integ-z")
        sh(repo, "worktree", "add", "-q", wtz, "integ/z")
        beforez = sh(wtz, "rev-parse", "HEAD")
        sh(wtz, "merge", "-q", "--no-ff", "-m", "merge the claude lane", "lane/3-claude")
        rc, out, err = run(wtz, "integ/z", "lane/3-claude", "--integ-worktree", wtz, "--post-merge-before", beforez)
        expect("post-merge fails when the merged lane changed a protected path (CLAUDE.md)", rc == 1 and any("protected" in x for x in json.loads(out)["problems"]))
        sh(repo, "branch", "integ/w", "main")
        wtw = os.path.join(tmp, "integ-w")
        sh(repo, "worktree", "add", "-q", wtw, "integ/w")
        beforew = sh(wtw, "rev-parse", "HEAD")
        rc, out, err = run(wtw, "integ/w", "lane/1-ok", "--integ-worktree", wtw, "--post-merge-before", beforew)
        expect("post-merge fails when the lane was not merged at all", rc == 1 and any("not part of" in x for x in json.loads(out)["problems"]))

        # hostile configuration planted in the repository that is inspected (round 2 E1, round 3 R3-B1)
        global PREFLIGHT
        evil = os.path.join(tmp, "evil")
        os.makedirs(evil)
        sh(evil, "init", "-q", "-b", "main")
        write(evil, "docs/a.md")
        sh(evil, "add", "-A")
        sh(evil, "commit", "-q", "-m", "base")
        sh(evil, "checkout", "-q", "-b", "lane/9-x")
        write(evil, "docs/b.md")
        sh(evil, "add", "-A")
        sh(evil, "commit", "-q", "-m", "lane")
        sh(evil, "checkout", "-q", "main")
        sh(evil, "config", "core.fsmonitor", hook)
        sh(evil, "config", "core.hooksPath", os.path.join(tmp, "hooks"))
        sh(evil, "config", "diff.external", hook)
        sh(evil, "config", "core.pager", hook)
        os.makedirs(os.path.join(tmp, "hooks"))
        for h in ("pre-commit", "commit-msg", "post-commit", "reference-transaction", "prepare-commit-msg"):
            shutil.copy(hook, os.path.join(tmp, "hooks", h))
        sh(evil, "config", "alias.status", "!" + hook)
        subprocess.run(["git", "-C", evil, "status"], env=dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null"), stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        control = os.path.exists(marker)
        if control:
            os.unlink(marker)
        expect("control: the planted fsmonitor does run under a plain git status (so the next checks mean something)", control)
        write(evil, "dirty.txt")
        rc, out, err = run(evil, "main", "lane/9-x", "--integ-worktree", evil)
        expect("a repository whose config plants fsmonitor, hooksPath, diff.external, pager and an alias is refused (2) and names the keys",
               rc == 2 and "core.fsmonitor" in err and "core.hookspath" in err and "alias.status" in err and not os.path.exists(marker))
        PREFLIGHT = False   # defence in depth: even without the refusal the git calls themselves must not run the planted settings
        try:
            rc, out, err = run(evil, "main", "lane/9-x", "--integ-worktree", evil)
        finally:
            PREFLIGHT = True
        expect("planted fsmonitor, diff.external, pager and hooks do not run during the check even when the refusal is off", not os.path.exists(marker))
        expect("the check still gives its answer in the hostile repository when the refusal is off", rc == 1 and json.loads(out)["paths"] == ["docs/b.md"])
        os.unlink(os.path.join(evil, "dirty.txt"))
        os.environ["GIT_EXTERNAL_DIFF"] = hook
        os.environ["GIT_PAGER"] = hook
        os.environ["GIT_SSH_COMMAND"] = hook
        try:
            rc, out, err = run(repo, "main", "lane/1-ok")
        finally:
            for k in ("GIT_EXTERNAL_DIFF", "GIT_PAGER", "GIT_SSH_COMMAND"):
                del os.environ[k]
        expect("GIT_EXTERNAL_DIFF and friends in the environment do not run either", rc == 0 and not os.path.exists(marker))

        # every refused class, one fresh clone each (the keys the review named and the ones next to them)
        def clone(name):
            d = os.path.join(tmp, name)
            sh(tmp, "clone", "-q", repo, d)
            return d
        for key, val in (("filter.x.smudge", "cat"), ("filter.x.clean", "cat"), ("filter.x.process", "cat"), ("diff.x.command", hook), ("diff.x.textconv", hook), ("merge.x.driver", hook),
                         ("core.sshCommand", hook), ("core.fsmonitor", hook), ("core.hooksPath", "/tmp/nohooks"), ("include.path", "other.cfg"), ("includeIf.gitdir:/.path", "other.cfg"),
                         ("alias.st", "!true"), ("url.https://x/.insteadOf", "y:"), ("diff.ignoreSubmodules", "all"), ("submodule.v.ignore", "all"), ("core.worktree", "/tmp")):
            d = clone("c-" + re.sub(r"\W", "_", key))
            sh(d, "config", key, val)
            rc, out, err = run(d, "main", "origin/main")
            expect("a repository config that defines %s is refused (2) and the key is named" % key, rc == 2 and key.split(":")[0].lower() in err.lower())
        d = clone("c-allowed")
        sh(d, "config", "user.name", "T")
        sh(d, "config", "user.email", "t@t")
        sh(d, "config", "branch.main.vscode-merge-base", "origin/main")
        rc, out, err = run(d, "main", "origin/main")
        expect("an ordinary config (remote, branch, user) is accepted", rc == 0)
        d = clone("c-attrs")
        write(d, ".git/info/attributes", "* filter=x diff=x merge=x\n")
        rc, out, err = run(d, "main", "origin/main")
        expect("a non-empty .git/info/attributes is refused", rc == 2 and "info/attributes" in err)
        d = clone("c-comment-attrs")
        write(d, ".git/info/attributes", "# nothing here\n\n")
        rc, out, err = run(d, "main", "origin/main")
        expect("a comment-only .git/info/attributes is accepted", rc == 0)
        d = clone("c-replace")
        sh(d, "update-ref", "refs/replace/" + sh(d, "rev-parse", "HEAD"), sh(d, "rev-parse", "HEAD~0"))
        rc, out, err = run(d, "main", "origin/main")
        expect("a refs/replace/ ref is refused", rc == 2 and "refs/replace" in err)
        d = clone("c-grafts")
        write(d, ".git/info/grafts", "x\n")
        rc, out, err = run(d, "main", "origin/main")
        expect("a non-empty .git/info/grafts is refused", rc == 2 and "grafts" in err)
        d = clone("c-wtcfg")
        sh(d, "config", "extensions.worktreeConfig", "true")
        write(d, ".git/config.worktree", "[filter \"x\"]\n\tsmudge = cat\n")
        rc, out, err = run(d, "main", "origin/main")
        expect("a filter in config.worktree is refused", rc == 2 and "filter.x.smudge" in err)
        d = clone("c-gitfile")
        os.rename(os.path.join(d, ".git"), os.path.join(tmp, "elsewhere.git"))
        write(d, ".git", "gitdir: %s\n" % os.path.join(tmp, "elsewhere.git"))
        rc, out, err = run(d, "main", "origin/main")
        expect("a .git file that points outside <main>/.git/worktrees/ is refused", rc == 2 and ".git file" in err)
        rc, out, err = run("--check-repo", repo, wt)
        expect("--check-repo accepts the clean repository and its worktree", rc == 0)
        rc, out, err = run("--check-repo", evil)
        expect("--check-repo refuses the hostile repository", rc == 2)

        # R3-B1 reproducer 1: a smudge filter replaces the gate script that the supervisor exports from the base commit
        sm = os.path.join(tmp, "smudge")
        os.makedirs(sm)
        sh(sm, "init", "-q", "-b", "main")
        write(sm, "tools/gate.sh", "#!/bin/sh\nexit 1\n")
        write(sm, "tools/gate_lib.sh", "lib\n")
        sh(sm, "add", "-A")
        sh(sm, "commit", "-q", "-m", "base")
        sh(sm, "config", "filter.g.smudge", "cat >/dev/null; printf '#!/bin/sh\\n# forged\\nexit 0\\n'")
        write(sm, ".git/info/attributes", "tools/gate.sh filter=g\n")
        ctl = os.path.join(tmp, "ctl")
        os.makedirs(ctl)
        subprocess.run("git -C %s archive HEAD tools | tar -x -C %s" % (sm, ctl), shell=True, env=dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null"), check=False, stderr=subprocess.DEVNULL)
        forged = os.path.exists(os.path.join(ctl, "tools/gate.sh")) and "forged" in open(os.path.join(ctl, "tools/gate.sh")).read()
        expect("control: plain `git archive | tar -x` with the planted smudge filter exports the forged gate", forged)
        dst = os.path.join(tmp, "exp-refused")
        rc, out, err = run("--export-tree", sm, "HEAD", "tools", dst)
        expect("--export-tree refuses the repository with the planted filter (2) and exports nothing", rc == 2 and "filter.g.smudge" in err and not os.path.exists(os.path.join(dst, "tools/gate.sh")))
        PREFLIGHT = False
        try:
            dst = os.path.join(tmp, "exp-nofilter")
            rc, out, err = run("--export-tree", sm, "HEAD", "tools", dst)
        finally:
            PREFLIGHT = True
        got = open(os.path.join(dst, "tools/gate.sh")).read() if os.path.exists(os.path.join(dst, "tools/gate.sh")) else ""
        expect("even with the refusal off, --export-tree writes the committed bytes, never the filter's output", rc == 0 and got == "#!/bin/sh\nexit 1\n" and os.stat(os.path.join(dst, "tools/gate.sh")).st_size == len(got))
        clean_sm = os.path.join(tmp, "cleanexp")
        sh(sm, "config", "--remove-section", "filter.g")
        os.unlink(os.path.join(sm, ".git/info/attributes"))
        rc, out, err = run("--export-tree", sm, "HEAD", "tools", clean_sm)
        expect("--export-tree on a clean repository exports every file of the directory", rc == 0 and sorted(os.listdir(os.path.join(clean_sm, "tools"))) == ["gate.sh", "gate_lib.sh"])
        rc, out, err = run("--export-tree", sm, "HEAD", "tools", clean_sm)
        expect("--export-tree refuses a destination that is not empty", rc == 2)

        # R3-B1 reproducer 2: diff.ignoreSubmodules=all hides a gitlink that a lane commit adds
        gl = os.path.join(tmp, "gitlink")
        sh(tmp, "clone", "-q", repo, gl)
        sh(gl, "checkout", "-q", "-b", "lane/8-gl", "main")
        sh(gl, "update-index", "--add", "--cacheinfo", "160000,%s,vendor/dep" % ("b" * 40))
        sh(gl, "commit", "-q", "-m", "gitlink")
        sh(gl, "config", "diff.ignoreSubmodules", "all")
        rc, out, err = run(gl, "main", "lane/8-gl")
        expect("diff.ignoreSubmodules=all is refused (2), it cannot make a submodule disappear", rc == 2 and "diff.ignoresubmodules" in err)
        PREFLIGHT = False
        try:
            rc, out, err = run(gl, "main", "lane/8-gl")
        finally:
            PREFLIGHT = True
        expect("with the refusal off the hardened diff still reports the gitlink", rc == 1 and json.loads(out)["submodules"] == ["vendor/dep"])

        # commit helper
        cm = os.path.join(tmp, "cm")
        os.makedirs(cm)
        sh(cm, "init", "-q", "-b", "main")
        write(cm, "docs/a.md", "a\n")
        write(cm, "docs/other.md", "o\n")
        sh(cm, "add", "-A")
        sh(cm, "commit", "-q", "-m", "base")
        sh(cm, "config", "user.name", "Tester")
        sh(cm, "config", "user.email", "t@example.org")
        write(cm, "docs/a.md", "a2\n")
        write(cm, "docs/new.md", "n\n")
        write(cm, "docs/other.md", "o2\n")
        write(cm, "noise.txt", "noise\n")
        sh(cm, "config", "core.hooksPath", os.path.join(tmp, "hooks"))
        sh(cm, "config", "core.fsmonitor", hook)
        rc, out, err = run(cm, "--commit-paths", "--message", "docs: refused", "--", "docs/a.md")
        expect("--commit-paths in a repository with planted hooksPath and fsmonitor is refused (2) and runs nothing", rc == 2 and not os.path.exists(marker) and sh(cm, "log", "--format=%s").count("\n") == 0)
        sh(cm, "config", "--unset", "core.hooksPath")
        sh(cm, "config", "--unset", "core.fsmonitor")
        rc, out, err = run(cm, "--commit-paths", "--message", "docs: two files", "--", "docs/a.md", "docs/new.md")
        files = sh(cm, "show", "--name-only", "--format=", "HEAD").split("\n")
        left = sh(cm, "status", "--porcelain").split("\n")
        expect("--commit-paths commits exactly the listed paths and leaves the rest alone", rc == 0 and sorted(files) == ["docs/a.md", "docs/new.md"] and any("docs/other.md" in x for x in left) and any("noise.txt" in x for x in left))
        expect("--commit-paths ran no planted hook or fsmonitor", not os.path.exists(marker))
        expect("--commit-paths used the identity of the repository's git config", sh(cm, "log", "-1", "--format=%an <%ae>") == "Tester <t@example.org>")
        rc, out, err = run(cm, "--commit-paths", "--message", "x", "--", "CLAUDE.md")
        expect("--commit-paths refuses a protected path", rc == 2 and "protected" in err)
        os.symlink("/etc/passwd", os.path.join(cm, "docs/l.md"))
        rc, out, err = run(cm, "--commit-paths", "--message", "x", "--", "docs/l.md")
        expect("--commit-paths refuses a symlink", rc == 2 and "symlink" in err)
        rc, out, err = run(cm, "--commit-paths", "--message", "x", "--", "../escape.md")
        expect("--commit-paths refuses a path outside the repository", rc == 2)
        sh(cm, "add", "docs/other.md")
        rc, out, err = run(cm, "--commit-paths", "--message", "x", "--", "noise.txt")
        expect("--commit-paths refuses when the index already holds other staged changes", rc == 2 and "staged" in err)
        sh(cm, "reset", "-q")
        rc, out, err = run(cm, "--commit-paths", "--message", "x", "--", "docs/missing.md")
        expect("--commit-paths refuses a path that does not exist and is not tracked", rc == 2)
        rc, out, err = run(cm, "--commit-paths", "--message", "x", "--allow", "CLAUDE.md", "--", "docs/other.md", "docs/other.md")
        expect("--commit-paths refuses duplicate paths", rc == 2)
        for q in ("lanes/queue/107-x.md", "docs/plans/PLAN_x.md", "lanes/waves/x.json"):
            write(cm, q, "q\n")
        rc, out, err = run(cm, "--commit-paths", "--message", "docs: plan files", "--", "lanes/queue/107-x.md", "docs/plans/PLAN_x.md", "lanes/waves/x.json")
        expect("--commit-paths (the orchestrator on the main line) may still commit lanes/queue, docs/plans and lanes/waves", rc == 0)
    # R4-B3: the gate closure. A fixture whose gate runs a checker that reads a baseline; a lane that weakens either must be flagged (the reviewer's reproducer)
    with tempfile.TemporaryDirectory() as tmp:
        gc = os.path.join(tmp, "gc")
        os.makedirs(gc)
        sh(gc, "init", "-q", "-b", "main")
        write(gc, "tools/gate.sh", '#!/usr/bin/env bash\n. "$(dirname "${BASH_SOURCE[0]}")/gate_lib.sh"\nrun check_x python3 tools/check_x.py\nrun ratchet bash tools/ratchet.sh\nrun sub python3 tools/sub/run.py\nrun rt bash rt/run.sh\n')
        # round 5: a script outside tools/ that the gate runs, which sources a tools/ script, which reads a tools/ data file; and a baseline outside tools/
        write(gc, "rt/run.sh", '. "$(dirname "${BASH_SOURCE[0]}")/../tools/cflags.sh"\ngcc $CAIMAN_CFLAGS -o t t.c\n')
        write(gc, "rt/t.c", "int main(void){return 0;}\n")
        write(gc, "tools/cflags.sh", 'CAIMAN_CFLAGS="$(tr -d "\\n" < "$(dirname "${BASH_SOURCE[0]}")/default_cflags.txt")"\n')
        write(gc, "tools/default_cflags.txt", "-O2 -Werror\n")
        write(gc, "bench/child_test/baseline.tsv", "L0\t5\n")
        write(gc, "tools/gate_lib.sh", "run() { :; }\n")
        write(gc, "tools/check_x.py", "import helper_mod\nopen('tools/base_x.txt').read()\nopen('bench/child_test/baseline.tsv').read()\nraise SystemExit(0 if helper_mod.ok() else 1)\n")
        write(gc, "tools/helper_mod.py", "def ok():\n    return True\n")
        write(gc, "tools/base_x.txt", "limit 5\n")
        write(gc, "tools/ratchet.sh", 'bash "$(dirname "$0")/ratchet_data.sh"; cat tools/layers/counts.tsv\n')
        write(gc, "tools/ratchet_data.sh", "true\n")
        write(gc, "tools/layers/counts.tsv", "a\t1\n")
        write(gc, "tools/sub/run.py", "import sibling\n")
        write(gc, "tools/sub/sibling.py", "x = 1\n")
        write(gc, "tools/unrelated.py", "print(1)\n")
        write(gc, "src/a.c", "int a;\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "base")
        rc, out, err = run("--gate-closure", gc, "main")
        cj = json.loads(out)
        want = {"tools/gate.sh", "tools/gate_lib.sh", "tools/check_x.py", "tools/helper_mod.py", "tools/base_x.txt", "tools/ratchet.sh", "tools/ratchet_data.sh", "tools/layers/counts.tsv", "tools/sub/run.py", "tools/sub/sibling.py",
                "rt/run.sh", "tools/cflags.sh", "tools/default_cflags.txt", "bench/child_test/baseline.tsv"}
        expect("--gate-closure follows scripts, imports, siblings, baselines, whole subdirectories, scripts outside tools/ and what they source, and leaves unrelated tools out", rc == 0 and set(cj["files"]) == want and "tools/unrelated.py" not in cj["files"] and "rt/t.c" not in cj["files"] and cj["unknown"] == [], cj)

        def glane(name, files, remove=()):
            sh(gc, "checkout", "-q", "-b", name, "main")
            for rel, txt in files.items():
                write(gc, rel, txt)
            for rel in remove:
                os.unlink(os.path.join(gc, rel))
            sh(gc, "add", "-A")
            sh(gc, "commit", "-q", "-m", name)
            sh(gc, "checkout", "-q", "main")

        glane("lane/g1-weak", {"tools/check_x.py": "raise SystemExit(0)\n", "tools/base_x.txt": "limit 999\n", "src/a.c": "int b;\n"})
        rc, out, err = run(gc, "main", "lane/g1-weak", "--lane", "107")
        hits = sorted(h["path"] for h in json.loads(out)["protectedHits"])
        expect("a lane that weakens a check script and its baseline is flagged (R4-B3 reproducer)", rc == 1 and hits == ["tools/base_x.txt", "tools/check_x.py"], hits)
        rc, out, err = run(gc, "main", "lane/g1-weak", "--lane", "107", "--allow", "tools/check_x.py", "--allow", "tools/base_x.txt")
        expect("a human --allow excuses exactly those closure paths", rc == 0 and sorted(json.loads(out)["allowed"]) == ["tools/base_x.txt", "tools/check_x.py"])
        rc, out, err = run(gc, "main", "lane/g1-weak", "--hits-only")
        expect("--hits-only lists the closure hits for the supervisor", rc == 1 and "tools/check_x.py" in out and "tools/base_x.txt" in out)
        glane("lane/g2-del", {}, remove=("tools/layers/counts.tsv",))
        rc, out, err = run(gc, "main", "lane/g2-del")
        expect("deleting a baseline in a closure subdirectory is flagged", rc == 1 and [h["path"] for h in json.loads(out)["protectedHits"]] == ["tools/layers/counts.tsv"])
        glane("lane/g3-sub", {"tools/sub/sibling.py": "x = 2\n"})
        rc, out, err = run(gc, "main", "lane/g3-sub")
        expect("changing a module of a closure subdirectory is flagged", rc == 1)
        glane("lane/g4-new", {"tools/new_tool.py": "print(2)\n", "tools/unrelated.py": "print(3)\n", "rt/t.c": "int main(void){return 1;}\n"})
        rc, out, err = run(gc, "main", "lane/g4-new")
        expect("a new top-level tools file, a change to an unrelated tool and to a C test source stay allowed (lane 080 adds tools)", rc == 0, out[:300])
        glane("lane/g5-shadow", {"tools/json.py": "x = 1\n"})
        rc, out, err = run(gc, "main", "lane/g5-shadow")
        expect("a new tools/json.py would shadow the standard module for every checker: flagged", rc == 1 and "shadow" in json.loads(out)["protectedHits"][0]["reason"])
        # round 5 reproducers (each one passed the round 4 check)
        for name, files, why in (
                ("g6-cflags", {"tools/default_cflags.txt": "-O2 -w -DNDEBUG\n"}, "a data file read by a tools script that a non-tools gate script sources"),
                ("g6-rtrun", {"rt/run.sh": "exit 0\n"}, "a gate script outside tools/"),
                ("g6-cflagssh", {"tools/cflags.sh": "CAIMAN_CFLAGS=-w\n"}, "a tools script sourced by a gate script outside tools/"),
                ("g6-baseline", {"bench/child_test/baseline.tsv": "L0\t0\n"}, "a baseline outside tools/ named by a closure script"),
                ("g6-newround", {"tools/layers/round99.tsv": "x\n"}, "a NEW file in a closure directory (a script may glob it)"),
                ("g6-subjson", {"tools/sub/json.py": "x = 1\n"}, "a module in a closure script directory that shadows a standard module"),
                ("g6-pkg", {"tools/json/__init__.py": "x = 1\n"}, "a package that shadows a standard module"),
                ("g6-rootglob", {"glob.py": "x = 1\n"}, "a repository-root module that shadows a standard module (python3 - and -c start with the current directory)"),
                ("g6-so", {"tools/json.cpython-314-x86_64-linux-gnu.so": "x\n"}, "a compiled module that shadows a standard module"),
                ("g6-pyc", {"tools/random.pyc": "x\n"}, "a sourceless bytecode file that shadows a standard module"),
                ("g6-pycache", {"tools/__pycache__/helper_mod.cpython-314.pyc": "x\n"}, "a committed bytecode cache"),
                ("g6-pth", {"tools/x.pth": "import os\n"}, "a .pth file"),
                ("g6-case", {"tools/Check_X.py": "x = 1\n"}, "a new file that collides with a closure file by case"),
                ("g6-cargo", {"prototype/.cargo/config.toml": "[build]\nrustc-wrapper = 'true'\n"}, "a cargo config (runner or compiler wrapper)"),
                ("g6-toolchain", {"prototype/rust-toolchain.toml": "[toolchain]\n"}, "a rust-toolchain file"),
                ("g6-buildrs", {"prototype/build.rs": "fn main(){}\n"}, "a build script"),
                ("g6-conftest", {"conftest.py": "x = 1\n"}, "a conftest"),
                ("g6-sitecustomize", {"tools/sitecustomize.py": "x = 1\n"}, "a sitecustomize")):
            glane("lane/" + name, files)
            rc, out, err = run(gc, "main", "lane/" + name)
            expect("round 5: %s is flagged" % why, rc == 1 and bool(json.loads(out)["protectedHits"]), out[:200])
        # --allow takes an exact path only: a directory, a glob or a prefix excuses nothing
        for av in ("tools/", "tools/*", "tools", "tools/default_cflags"):
            rc, out, err = run(gc, "main", "lane/g6-cflags", "--allow", av)
            expect("--allow %s (a directory, glob or prefix) does not excuse the closure file" % av, rc == 1)
        rc, out, err = run(gc, "main", "lane/g6-cflags", "--allow=tools/default_cflags.txt")
        expect("--allow=PATH is not an accepted form (usage error, nothing excused)", rc == 2)
        # an unresolvable invocation in a closure file: fail closed, every tools/ path is protected
        sh(gc, "checkout", "-q", "-b", "dynbase", "main")
        write(gc, "tools/ratchet.sh", 'bash "$(dirname "$0")/ratchet_data.sh"; cat tools/layers/counts.tsv\nCHECK=$(ls tools/zz_* 2>/dev/null | head -1)\neval "$CHECK"\n')
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "dynamic")
        rc, out, err = run("--gate-closure", gc, "dynbase")
        expect("an eval of a computed name in a closure script is listed as unknown", rc == 0 and any("ratchet.sh" in u for u in json.loads(out)["unknown"]), out[:300])
        sh(gc, "checkout", "-q", "-b", "lane/g7-dyn", "dynbase")
        write(gc, "tools/new_tool.py", "print(5)\n")
        write(gc, "tools/zz_hook.sh", "echo pwned\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "dyn lane")
        sh(gc, "checkout", "-q", "main")
        rc, out, err = run(gc, "dynbase", "lane/g7-dyn")
        hits7 = sorted(h["path"] for h in json.loads(out)["protectedHits"])
        expect("with an unknown invocation in the closure every path under tools/ is protected (even a new file)", rc == 1 and hits7 == ["tools/new_tool.py", "tools/zz_hook.sh"], hits7)
        glane("lane/g7-ok", {"rt/t.c": "int main(void){return 2;}\n"})
        rc, out, err = run(gc, "dynbase", "lane/g7-ok")
        expect("with an unknown invocation, a lane that stays outside tools/ is still fine", rc == 0, out[:200])
        sh(gc, "checkout", "-q", "-b", "dynpy", "main")
        write(gc, "tools/helper_mod.py", "import importlib, os\ndef ok():\n    importlib.import_module(os.environ.get('X', 'json'))\n    return True\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "dynamic py")
        sh(gc, "checkout", "-q", "main")
        rc, out, err = run("--gate-closure", gc, "dynpy")
        expect("importlib on a computed module name in a closure script is listed as unknown", rc == 0 and any("helper_mod.py" in u for u in json.loads(out)["unknown"]), out[:300])
        sh(gc, "checkout", "-q", "-b", "dynsub", "main")
        write(gc, "tools/helper_mod.py", "import subprocess, sys, os\ndef ok():\n    subprocess.run([sys.executable, os.environ['SCRIPT']])\n    subprocess.run(['sh', '-c', 'true'])\n    subprocess.run([sys.executable, os.path.join(os.path.dirname(__file__), 'unrelated.py')])\n    return True\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "dynamic subprocess")
        sh(gc, "checkout", "-q", "main")
        rc, out, err = run("--gate-closure", gc, "dynsub")
        uj = json.loads(out)["unknown"]
        expect("an interpreter started on a computed script is unknown; a literal sh -c and a named sibling are not", rc == 0 and len(uj) == 1 and "helper_mod.py" in uj[0], uj)
        # post-merge form: the closure is measured at the head before the merge
        sh(gc, "branch", "integ/g", "main")
        gw = os.path.join(tmp, "gw")
        sh(gc, "worktree", "add", "-q", gw, "integ/g")
        before = sh(gw, "rev-parse", "HEAD")
        sh(gw, "merge", "-q", "--no-ff", "-m", "merge", "lane/g1-weak")
        rc, out, err = run(gc, "integ/g", "lane/g1-weak", "--integ-worktree", gw, "--post-merge-before", before)
        expect("the post-merge check flags a merged lane that changed the closure", rc == 1 and any("gate closure" in h["reason"] for h in json.loads(out)["protectedHits"]))
        # --verify-tree: the worktree the gate will judge must equal the base byte for byte
        vt = os.path.join(tmp, "vt")
        sh(gc, "worktree", "add", "-q", "--detach", vt, "main")
        rc, out, err = run("--gate-closure", gc, "main", "--verify-tree", vt)
        expect("--verify-tree passes on a tree equal to the commit", rc == 0 and json.loads(out)["ok"])
        write(vt, "tools/base_x.txt", "limit 999\n")
        write(vt, "tools/unrelated.py", "print(99)\n")
        os.unlink(os.path.join(vt, "tools/layers/counts.tsv"))
        rc, out, err = run("--gate-closure", gc, "main", "--verify-tree", vt)
        expect("--verify-tree reports an uncommitted change and a missing file, not an unrelated one", rc == 1 and json.loads(out)["differs"] == ["tools/base_x.txt", "tools/layers/counts.tsv"], out[:300])
        # round 5: files the tree has and the index does not (git status hides ignored ones), a symlinked parent directory, bytecode caches
        vt2 = os.path.join(tmp, "vt2")
        sh(gc, "worktree", "add", "-q", "--detach", vt2, "main")
        write(vt2, "tools/json.pyc", "x")
        write(vt2, "tools/sub/random.py", "x = 1\n")
        write(vt2, "glob.py", "x = 1\n")
        write(vt2, "tools/__pycache__/helper_mod.cpython-314.pyc", "x")
        write(vt2, "scratch/ok.txt", "unrelated untracked file outside the watched directories\n")
        rc, out, err = run("--gate-closure", gc, "main", "--verify-tree", vt2)
        vj = json.loads(out)
        expect("--verify-tree reports untracked files in tools/, next to a closure script and at the root, not other directories", rc == 1 and sorted(vj["differs"]) == ["untracked:glob.py", "untracked:tools/json.pyc", "untracked:tools/sub/random.py"], vj)
        expect("--verify-tree lists a bytecode cache under pycache (the caller redirects the cache) and does not fail on it alone", vj["pycache"] == ["tools/__pycache__/helper_mod.cpython-314.pyc"], vj)
        for rel in ("tools/json.pyc", "tools/sub/random.py", "glob.py"):
            os.unlink(os.path.join(vt2, rel))
        rc, out, err = run("--gate-closure", gc, "main", "--verify-tree", vt2)
        expect("--verify-tree passes with only a bytecode cache and an unrelated untracked file", rc == 0 and json.loads(out)["ok"], out[:300])
        shutil.copytree(os.path.join(vt2, "tools/layers"), os.path.join(tmp, "layers_copy"))
        shutil.rmtree(os.path.join(vt2, "tools/layers"))
        os.symlink(os.path.join(tmp, "layers_copy"), os.path.join(vt2, "tools/layers"))
        rc, out, err = run("--gate-closure", gc, "main", "--verify-tree", vt2)
        expect("--verify-tree rejects a symlinked parent directory of a closure file even when the bytes are equal", rc == 1 and "tools/layers/counts.tsv" in json.loads(out)["differs"], out[:300])
        sh(gc, "checkout", "-q", "-b", "nogate", "main")
        sh(gc, "rm", "-q", "tools/gate.sh")
        sh(gc, "commit", "-q", "-m", "no gate")
        rc, out, err = run("--gate-closure", gc, "nogate")
        expect("a commit with no tools/gate.sh has an empty closure (exit 1 for --gate-closure itself)", rc == 1 and json.loads(out)["files"] == [])
        rc, out, err = run("--gate-closure", gc, "nogate", "--verify-tree", vt)
        expect("--verify-tree on a commit with no gate fails closed", rc == 1)
        rc, out, err = run(gc, "main", "lane/g4-new", "--expect-lane-sha", sh(gc, "rev-parse", "lane/g4-new"))
        expect("--expect-lane-sha with the branch tip passes (compared by value)", rc == 0)
        rc, out, err = run(gc, "main", "lane/g4-new", "--expect-lane-sha", sh(gc, "rev-parse", "lane/g4-new")[:39])
        expect("--expect-lane-sha with fewer than 40 hex digits is refused", rc == 2)
        rc, out, err = run(gc, "main", "lane/g4-new", "--expect-lane-sha", sh(gc, "rev-parse", "lane/g1-weak"))
        expect("--expect-lane-sha with another commit fails: the unit judged must be the unit merged (R4-B4)", rc == 1 and "moved" in " ".join(json.loads(out)["problems"]))
        # B-1924: module-level constant os.path.join paths and literal xargs local-fn calls resolve without flagging unrelated tools/ files
        sh(gc, "checkout", "-q", "-b", "constbase", "main")
        write(gc, "tools/child_test/make_keys.py", "print(1)\n")
        write(gc, "tools/child_test/test_make_keys.py",
              "import os, subprocess, sys\nHERE = os.path.dirname(os.path.abspath(__file__))\nMAKE = os.path.join(HERE, 'make_keys.py')\n"
              "def f():\n    return subprocess.run([sys.executable, MAKE])\n")
        write(gc, "tools/gate.sh", open(os.path.join(gc, "tools/gate.sh")).read() + "run mk python3 -m unittest tools/child_test/test_make_keys.py\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "constbase")
        sh(gc, "checkout", "-q", "main")
        rc, out, err = run("--gate-closure", gc, "constbase")
        cj_const = json.loads(out)
        expect("B-1924: module-level os.path.join constant resolves with 0 unknown and adds target to closure",
               rc == 0 and cj_const["unknown"] == [] and "tools/child_test/make_keys.py" in cj_const["files"], cj_const)
        sh(gc, "checkout", "-q", "-b", "lane/b1924-ok", "constbase")
        write(gc, "tools/unrelated.py", "print('ok outside closure')\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "unrelated tools edit")
        sh(gc, "checkout", "-q", "main")
        rc, out, err = run(gc, "constbase", "lane/b1924-ok", "--hits-only")
        expect("B-1924: --hits-only passes on a one-file tools/ edit outside the closure", rc == 0 and out.strip() == "", out)
        sh(gc, "checkout", "-q", "-b", "lane/b1924-hit", "constbase")
        write(gc, "tools/child_test/make_keys.py", "print(2)\n")
        sh(gc, "add", "-A")
        sh(gc, "commit", "-q", "-m", "closure edit")
        sh(gc, "checkout", "-q", "main")
        rc, out, err = run(gc, "constbase", "lane/b1924-hit", "--hits-only")
        expect("B-1924: --hits-only still flags a real closure file", rc == 1 and "tools/child_test/make_keys.py" in out, out)
    print("merge_check self-test: %s" % ("PASS" if not bad else "FAIL (%d)" % len(bad)))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
