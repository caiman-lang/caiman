#!/usr/bin/env python3
"""Check the task-indexed recipes: docs/recipes/NNN-slug.md quote files of examples/recipes, and the compiler agrees. Stdlib only.

Each recipe is a markdown file whose program, output, wrong program and error message are fenced blocks quoted from files
(a marker line, then the block); this tool compares every block with its file, runs the program on the interpreter and with
--run-c, runs the wrong program (it must fail with exactly the stored message), and checks the index, the orphans,
DOCS_MAP.md and the minimum number of verified recipes. The format is docs/recipes/README.md, which wins on any detail.
DECISIONS 117.312.

usage:
  python3 tools/check_recipes.py                 same as --check
  python3 tools/check_recipes.py --check         check every recipe; exit 1 on any failure or when fewer than MIN_RECIPES
                                                 recipes verify; last line "N recipes"
  python3 tools/check_recipes.py --write         write docs/recipes/INDEX.md (id, title, goal, tags, link)
  python3 tools/check_recipes.py --self-test     prove the checker can fail: one good tree, ten seeded breakages
  options: --root DIR (default: the repository top level), --bin PATH (default: CAIMAN_PROTO env var, else
           prototype/target/release/caiman-proto under the root, built with cargo build --release when missing),
           --no-run (text checks only)
"""
import argparse
import difflib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import docs_check  # noqa: E402  (is_mentioned)

RECIPES = "docs/recipes"
EXAMPLES = "examples/recipes"
INDEX = RECIPES + "/INDEX.md"
SKILL_DOC = "docs/CAIMAN_AUTHOR_SKILL.md"
SKILL_MAX_LINES = 220
SKILL_MAX_WORDS = 2200
BIN_REL = "prototype/target/release/caiman-proto"
RECIPE_RE = re.compile(r"^(\d{3}-[a-z0-9]+(?:-[a-z0-9]+)*)\.md$")
SINGLE_FILE_RE = re.compile(r"^(\d{3}-[a-z0-9-]+)\.(cm|expected|wrong\.cm|wrong\.expected_err|args)$")
KEY_RE = re.compile(r"^([A-Z][A-Za-z]*): ?(.*)$")
MARKER_RE = re.compile(r"^(Source|Output|Wrong source|Message): `([^`]+)`$")
FIX_RE = re.compile(r"^Fix diff: `wrong` to `right`$")
SECTIONS = ["Program", "Why it is safe", "Wrong attempt", "Fix", "See also"]
SECTION_MARKERS = {"Program": ["Source", "Output"], "Wrong attempt": ["Wrong source", "Message"], "Fix": ["Fix diff"]}
HEADER_REQUIRED = ["Status", "Area", "Covers", "Tags", "Goal", "Guide", "Wrong"]
HEADER_KEYS = {"Status", "Area", "Covers", "Tags", "Goal", "Guide", "Mode", "Args", "Run", "Wrong"}
MAX_FIX_LINES = 8
TIMEOUT = 120
MIN_RECIPES = 45  # the batch this checker enforces: fewer verified recipes than this fails the run
# The package-size warnings of prototype/src/pkg.rs (W1503, W1504, W1505): their counts move whenever a package changes,
# so a stored message would go stale on every std edit. Only the count is masked; the code and the rest of the line stay,
# and a line one side has and the other lacks still fails.
COUNT_WARN_RES = (
    re.compile(r"^(warning\[W1505\]: package `[^`\n]*` has )\d+( top-level items\b.*)$"),
    re.compile(r"^(warning\[W1504\]: package `[^`\n]*` depends on )\d+( packages\b.*)$"),
    re.compile(r"^(warning\[W1503\]: package `[^`\n]*` is depended on by )\d+( packages\b.*)$"),
)


def repo_root():
    out = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True, check=True).stdout
    return os.path.realpath(out.strip())


def read_text(root, rel):
    """File text, or None when missing."""
    try:
        with open(os.path.join(root, rel), encoding="utf-8", newline="") as fh:
            return fh.read()
    except OSError:
        return None


def ensure_nl(text):
    return text if text == "" or text.endswith("\n") else text + "\n"


def mask(text, root):
    """The three masks of docs/recipes/README.md: the repository root, the seconds at the end of a `test result:` line,
    and the count of a package-size warning (W1503, W1504, W1505), which moves whenever a package changes."""
    text = text.replace(root, "<root>")
    out = []
    for line in text.split("\n"):
        if line.startswith("test result:"):
            matches = list(re.finditer(r"\d+\.\d+s", line))
            if matches:
                m = matches[-1]
                line = line[:m.start()] + "<time>" + line[m.end():]
        for rx in COUNT_WARN_RES:
            m = rx.match(line)
            if m:
                line = m.group(1) + "<n>" + m.group(2)
                break
        out.append(line)
    return "\n".join(out)


def block_matches(marker, block, file_text, root):
    """A block equals its file. The `Message:` block and its file are compared through mask() on both sides, so the
    package-size counts of a stored message need not be the ones the compiler prints today."""
    if marker == "Message":
        return mask(block, root) == mask(ensure_nl(file_text), root)
    return block == ensure_nl(file_text)


def parse_recipe(text):
    """Split a recipe into title, header, sections and fenced blocks. Returns (recipe, errors).

    recipe = {title, header: {key: value}, sections: [name], blocks: {section: [(marker, path, lines)]}, prose: {section: [lines]}}
    A block is a fence line of exactly three backticks directly after a marker line; anything else about fences is an error."""
    errors = []
    lines = text.split("\n")
    rec = {"title": "", "header": {}, "sections": [], "blocks": {}, "prose": {}}
    if not lines or not lines[0].startswith("# "):
        errors.append("the first line is not a `# title` line")
    else:
        rec["title"] = lines[0][2:].strip()
    section = None
    pending = None  # (marker, path, lineno) waiting for its fence
    in_fence = False
    cur = None
    for no, line in enumerate(lines[1:], 2):
        if in_fence:
            if line == "```":
                in_fence = False
                rec["blocks"][section].append(cur)
                cur = None
            else:
                cur[2].append(line)
            continue
        if line.startswith("~~~"):
            errors.append("line %d: a tilde fence (only three-backtick fences are allowed)" % no)
        if line.startswith("```"):
            if line != "```":
                errors.append("line %d: a fence with an info string" % no)
                in_fence = True
                cur = ("?", "", [])
                rec["blocks"].setdefault(section, [])
                continue
            if section is None:
                errors.append("line %d: fenced block before `## Program`" % no)
            if pending is None:
                errors.append("line %d: fenced block without a marker" % no)
                marker, path = "?", ""
            else:
                marker, path = pending[0], pending[1]
            pending = None
            in_fence = True
            cur = (marker, path, [])
            rec["blocks"].setdefault(section, [])
            continue
        if pending is not None:
            errors.append("line %d: marker %s without a block" % (pending[2], pending[0]))
            pending = None
        m = MARKER_RE.match(line)
        if m or FIX_RE.match(line):
            if section is None:
                errors.append("line %d: marker before `## Program`" % no)
        if m:
            pending = (m.group(1), m.group(2), no)
            continue
        if FIX_RE.match(line):
            pending = ("Fix diff", "wrong to right", no)
            continue
        if line.startswith("## "):
            section = line[3:].strip()
            rec["sections"].append(section)
            rec["blocks"].setdefault(section, [])
            rec["prose"].setdefault(section, [])
            continue
        if section is None:
            if line.strip() == "":
                continue
            m = KEY_RE.match(line)
            if m and m.group(1) in HEADER_KEYS:
                if m.group(1) in rec["header"]:
                    errors.append("line %d: header key `%s:` twice" % (no, m.group(1)))
                rec["header"][m.group(1)] = m.group(2).strip()
            else:
                errors.append("line %d: text before `## Program` that is not a header line: %s" % (no, line[:40]))
        else:
            rec["prose"][section].append(line)
    if in_fence:
        errors.append("a fenced block is not closed")
    if pending is not None:
        errors.append("line %d: marker %s without a block" % (pending[2], pending[0]))
    return rec, errors


def fenced_blocks(rec, section):
    """The (marker, path, text) blocks of a section; text is the quoted lines, each with its newline."""
    return [(mk, path, "".join(l + "\n" for l in lines)) for mk, path, lines in rec["blocks"].get(section, [])]


def fix_diff(wrong_text, right_text):
    return "".join(difflib.unified_diff(ensure_nl(wrong_text).splitlines(True), ensure_nl(right_text).splitlines(True),
                                        "wrong", "right"))


def run_engine(binary, args, cwd, timeout=TIMEOUT, root=None):
    """One process, no shell. Returns (exit code or None on timeout, stdout, stderr)."""
    env = dict(os.environ)
    env.pop("CAIMAN_TRACE", None)
    if not env.get("CAIMAN_STD_ROOT") and root:
        std_dir = os.path.join(root, "std")
        if os.path.isdir(std_dir):
            env["CAIMAN_STD_ROOT"] = std_dir
    try:
        p = subprocess.run([binary] + args, cwd=cwd, capture_output=True, timeout=timeout, env=env)
    except subprocess.TimeoutExpired:
        return None, "", "timeout after %d s" % timeout
    return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")


def program_args(root, args_line):
    out = []
    for a in args_line.split():
        out.append(os.path.join(root, a) if os.path.exists(os.path.join(root, a)) else a)
    return out


def engine_runs(root, binary, mode, prog_rel, nnn, args):
    """[(engine name, exit, stdout, stderr)] for one program, run from scratch/recipes_check/NNN."""
    work = os.path.join(root, "scratch", "recipes_check", nnn)
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    prog = os.path.join(root, prog_rel)
    if mode == "test":
        return [("test", *run_engine(binary, ["test", prog] + args, work, root=root))]
    return [("interpreter", *run_engine(binary, [prog] + args, work, root=root)),
            ("C", *run_engine(binary, ["--run-c", prog] + args, work, root=root))]


def short(text, n=160):
    text = text.replace("\n", "\\n")
    return text if len(text) <= n else text[:n] + "..."


def check_recipe(root, rid, binary, run, docs_text):
    """The list of failure reasons of one recipe (empty when it passes)."""
    why = []
    md_rel = "%s/%s.md" % (RECIPES, rid)
    text = read_text(root, md_rel)
    rec, errors = parse_recipe(text)
    why += errors
    h = rec["header"]
    for key in HEADER_REQUIRED:
        if not h.get(key):
            why.append("header line `%s:` missing" % key)
    if h.get("Tags") and not re.match(r"^[a-z0-9-]+( *, *[a-z0-9-]+)*$", h["Tags"]):
        why.append("`Tags:` is not a comma-separated list of lowercase words")
    if h.get("Guide") and not re.match(r"^\d+( *, *\d+)*$", h["Guide"]):
        why.append("`Guide:` is not a comma-separated list of section numbers")
    mode = h.get("Mode", "run")
    if mode not in ("run", "test"):
        why.append("`Mode:` is neither run nor test")
        mode = "run"
    default_run = "%s/%s.cm" % (EXAMPLES, rid)
    entry = h.get("Run", default_run)
    if not (entry == default_run or (entry.startswith("%s/%s/" % (EXAMPLES, rid)) and entry.endswith(".cm"))):
        why.append("`Run:` %s is not %s or a .cm under %s/%s/" % (entry, default_run, EXAMPLES, rid))
    stem = entry[:-3] if entry.endswith(".cm") else entry
    if os.path.isdir(os.path.join(root, EXAMPLES, rid)) and os.path.isfile(os.path.join(root, default_run)):
        why.append("both %s and the directory %s/%s/ exist: one form only" % (default_run, EXAMPLES, rid))
    files = {"program": entry, "expected": stem + ".expected", "wrong": stem + ".wrong.cm",
             "message": stem + ".wrong.expected_err"}
    if h.get("Wrong") and h["Wrong"] != files["wrong"]:
        why.append("`Wrong:` %s is not %s" % (h["Wrong"], files["wrong"]))
    texts = {}
    for key, rel in files.items():
        texts[key] = read_text(root, rel)
        if texts[key] is None:
            why.append("file %s is missing" % rel)
    args_text = read_text(root, stem + ".args")
    if (args_text is None) != ("Args" not in h):
        why.append("`Args:` line and %s.args must both exist or both be absent" % stem)
    elif args_text is not None and args_text.split("\n")[0].strip() != h["Args"]:
        why.append("`Args:` differs from the first line of %s.args" % stem)
    args = program_args(root, h.get("Args", ""))
    # sections
    if rec["sections"] != SECTIONS:
        for name in SECTIONS:
            if name not in rec["sections"]:
                why.append("missing section `## %s`" % name)
        extra = [s for s in rec["sections"] if s not in SECTIONS]
        if extra:
            why.append("unexpected section `## %s`" % extra[0])
        if not [s for s in SECTIONS if s not in rec["sections"]] and not extra:
            why.append("sections are not in the order %s" % ", ".join(SECTIONS))
    safe = [l for l in rec["prose"].get("Why it is safe", []) if l.strip()]
    if "Why it is safe" in rec["sections"] and not 2 <= len(safe) <= 4:
        why.append("`## Why it is safe` has %d non-empty lines, not 2 to 4" % len(safe))
    if "See also" in rec["sections"] and not [l for l in rec["prose"].get("See also", []) if l.strip()]:
        why.append("`## See also` is empty")
    # markers and blocks
    quoted = {"Source": ("program", entry), "Output": ("expected", files["expected"]),
              "Wrong source": ("wrong", files["wrong"]), "Message": ("message", files["message"])}
    seen = {}
    for section in SECTIONS:
        want = SECTION_MARKERS.get(section, [])
        got = fenced_blocks(rec, section)
        if [g[0] for g in got] != want and section in rec["sections"]:
            why.append("`## %s` holds markers %s, expected %s" % (section, [g[0] for g in got], want))
        for mk, path, block in got:
            seen[mk] = (path, block)
    for mk, (key, rel) in quoted.items():
        if mk not in seen:
            continue
        path, block = seen[mk]
        if path != rel:
            why.append("%s marker names %s, expected %s" % (mk, path, rel))
        elif texts[key] is not None and not block_matches(mk, block, texts[key], root):
            why.append("%s block differs from %s" % (mk, rel))
    if "Fix diff" in seen:
        block = seen["Fix diff"][1]
        if texts["program"] is not None and texts["wrong"] is not None:
            want = fix_diff(texts["wrong"], texts["program"])
            changed = [l for l in want.splitlines()[2:] if l[:1] in "+-"]
            if want == "":
                why.append("Fix diff: the wrong program equals the right one")
            elif block != want:
                why.append("Fix diff block differs from the difflib diff of the two files")
            elif len(changed) > MAX_FIX_LINES:
                why.append("Fix diff changes %d lines, at most %d" % (len(changed), MAX_FIX_LINES))
    # DOCS_MAP
    if not docs_check.is_mentioned(md_rel, docs_text):
        why.append("no DOCS_MAP.md row for %s" % md_rel)
    # engines
    if run and texts["program"] is not None and texts["expected"] is not None:
        for name, code, out, err in engine_runs(root, binary, mode, entry, rid[:3], args):
            if code != 0:
                why.append("%s exit %s, expected 0 (stderr: %s)" % (name, code, short(mask(err, root), 100)))
            elif mask(out, root) != texts["expected"]:
                why.append(".expected differs from the %s output (got: %s)" % (name, short(mask(out, root))))
    if run and texts["wrong"] is not None and texts["message"] is not None:
        got = []
        for name, code, out, err in engine_runs(root, binary, mode, files["wrong"], rid[:3], args):
            if code == 0:
                why.append("wrong program compiles and exits 0 on the %s engine" % name)
            got.append((name, mask(out + err, root)))
        if len(got) == 2 and got[0][1] != got[1][1]:
            why.append("the two engines print different messages for the wrong program")
        for name, msg in got:
            if msg != mask(texts["message"], root):
                why.append(".wrong.expected_err differs from the real message of the %s engine (got: %s)" % (name, short(msg)))
                break
    return why


def list_recipes(root):
    d = os.path.join(root, RECIPES)
    if not os.path.isdir(d):
        return []
    return sorted(m.group(1) for m in (RECIPE_RE.match(n) for n in os.listdir(d)) if m)


def find_orphans(root, ids):
    """Paths under examples/recipes that no recipe owns."""
    base = os.path.join(root, EXAMPLES)
    out = []
    if not os.path.isdir(base):
        return out
    for dirpath, _dirs, names in os.walk(base):
        for n in names:
            rel = os.path.relpath(os.path.join(dirpath, n), base).replace(os.sep, "/")
            parts = rel.split("/")
            if len(parts) == 1:
                m = SINGLE_FILE_RE.match(rel)
                if not m or m.group(1) not in ids:
                    out.append(EXAMPLES + "/" + rel)
            elif parts[0] not in ids:
                out.append(EXAMPLES + "/" + rel)
    return sorted(out)


def cell(text):
    return text.replace("|", "\\|")


def render_index(root, ids):
    rows = []
    for rid in ids:
        rec, _ = parse_recipe(read_text(root, "%s/%s.md" % (RECIPES, rid)))
        h = rec["header"]
        rows.append("| %s | %s | %s | %s | [%s.md](%s.md) |" % (
            rid[:3], cell(rec["title"] or rid), cell(h.get("Goal", "")), cell(h.get("Tags", "")), rid, rid))
    return "\n".join(["# Recipe index", "", "Status: current", "Area: recipes", "Generated by: tools/check_recipes.py --write", "",
                      "Task-indexed recipes, one file per task. The format is in [README.md](README.md).", "",
                      "| Id | Title | Goal | Tags | Link |", "|---|---|---|---|---|"] + rows) + "\n"


def ensure_bin(root, binary):
    if os.path.isfile(binary):
        return True
    print("building %s ..." % binary, file=sys.stderr)
    r = subprocess.run(["cargo", "build", "--release"], cwd=os.path.join(root, "prototype"), capture_output=True)
    return r.returncode == 0 and os.path.isfile(binary)


def extract_skill_blocks(text):
    """Extract ```cm / ```caiman fenced blocks from SKILL_DOC. Returns (blocks, errors)."""
    blocks = []
    errors = []
    in_fence = None
    cur = []
    for no, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if in_fence is None:
            if re.match(r"^```(?:cm|caiman)\s*$", stripped):
                in_fence = "cm"
                cur = []
            elif stripped.startswith("```"):
                in_fence = "other"
        elif in_fence == "cm":
            if stripped == "```":
                blocks.append("\n".join(cur) + "\n")
                in_fence = None
                cur = []
            else:
                cur.append(line)
        else:
            if stripped == "```":
                in_fence = None
    if in_fence is not None:
        errors.append("unclosed fenced code block")
    return blocks, errors


def diag_codes(err_text):
    """Return all diagnostic codes reported in --diagnostics=json stderr output."""
    codes = []
    for line in err_text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            doc = json.loads(line)
        except json.JSONDecodeError:
            continue
        for item in doc.get("diagnostics", []):
            code = item.get("code")
            if code:
                codes.append(code)
    return codes


def check_skill(root, binary, run, docs_text):
    """Validate docs/CAIMAN_AUTHOR_SKILL.md size, header, DOCS_MAP row, and ```cm blocks."""
    why = []
    text = read_text(root, SKILL_DOC)
    lines = text.splitlines()
    if len(lines) > SKILL_MAX_LINES:
        why.append("has %d lines, limit %d" % (len(lines), SKILL_MAX_LINES))
    words = len(text.split())
    if words > SKILL_MAX_WORDS:
        why.append("has %d words, limit %d" % (words, SKILL_MAX_WORDS))
    head = "\n".join(lines[:25])
    if not re.search(r"^(?:Status|Estado):\s*(?:current|draft|archived|unclear|superseded)\b", head, re.M):
        why.append("missing Status header in first 25 lines")
    if not re.search(r"^Area:\s*\S", head, re.M):
        why.append("missing Area header in first 25 lines")
    if not re.search(r"^Covers:\s*\S", head, re.M):
        why.append("missing Covers header in first 25 lines")
    if not docs_check.is_mentioned(SKILL_DOC, docs_text):
        why.append("no DOCS_MAP.md row for %s" % SKILL_DOC)
    blocks, parse_errs = extract_skill_blocks(text)
    why.extend(parse_errs)
    if not blocks:
        why.append("no ```cm or ```caiman blocks found")
        return why, 0
    if run:
        work = os.path.join(root, "scratch", "recipes_check", "skill")
        shutil.rmtree(work, ignore_errors=True)
        os.makedirs(work, exist_ok=True)
        for idx, block_text in enumerate(blocks, 1):
            tmp = os.path.join(work, "block_%02d.cm" % idx)
            with open(tmp, "w", encoding="utf-8") as fh:
                fh.write(block_text)
            first = block_text.splitlines()[0].strip() if block_text.splitlines() else ""
            m = re.match(r"^//\s*expect:\s*compile\s+(E\d{4})\b", first)
            if m:
                want_code = m.group(1)
                code, out, err = run_engine(binary, ["--diagnostics=json", tmp], work, root=root)
                if code == 0:
                    why.append("block %d compiled cleanly, expected %s" % (idx, want_code))
                else:
                    found = diag_codes(err)
                    if want_code not in found:
                        why.append("block %d reported %s, expected %s (stderr: %s)" % (
                            idx, found or "none", want_code, short(mask(err, root), 120)))
            elif re.search(r"^\s*(?:test\s+\"|examples\s+[A-Za-z_])", block_text, re.M):
                code, out, err = run_engine(binary, ["test", tmp], work, root=root)
                if code != 0:
                    why.append("block %d test exit %s (out: %s; err: %s)" % (
                        idx, code, short(mask(out, root), 100), short(mask(err, root), 100)))
            else:
                for eng, args in (("interpreter", [tmp]), ("C", ["--run-c", tmp])):
                    code, out, err = run_engine(binary, args, work, root=root)
                    if code != 0:
                        why.append("block %d %s exit %s (err: %s)" % (
                            idx, eng, code, short(mask(err, root), 100)))
    return why, len(blocks)


def check_tree(root, binary, run=True, min_recipes=MIN_RECIPES):
    """Check every recipe of a tree. Returns (output lines, failed).

    `min_recipes` is the number of verified recipes the tree must reach; a recipe another session is still writing
    counts as not verified and must not stop the run."""
    ids = list_recipes(root)
    docs_text = read_text(root, "DOCS_MAP.md") or ""
    lines, failed = [], False
    verified = 0
    for rid in ids:
        try:
            why = check_recipe(root, rid, binary, run, docs_text)
        except Exception as exc:  # a half-written recipe is a failure of that recipe, never of the run
            why = ["unexpected error: %s: %s" % (type(exc).__name__, exc)]
        if why:
            failed = True
            lines.append("FAIL %s: %s" % (rid, "; ".join(why)))
        else:
            verified += 1
            lines.append("ok %s" % rid)
    index = read_text(root, INDEX)
    if index is None:
        failed = True
        lines.append("FAIL index: %s is missing (run --write)" % INDEX)
    else:
        if index != render_index(root, ids):
            failed = True
            lines.append("FAIL index: %s is stale (run --write)" % INDEX)
        if not docs_check.is_mentioned(INDEX, docs_text):
            failed = True
            lines.append("FAIL index: no DOCS_MAP.md row for %s" % INDEX)
    for path in find_orphans(root, ids):
        failed = True
        lines.append("FAIL orphan: %s belongs to no recipe" % path)
    if os.path.isfile(os.path.join(root, SKILL_DOC)):
        skill_why, n_blocks = check_skill(root, binary, run, docs_text)
        if skill_why:
            failed = True
            lines.append("FAIL skill: %s" % "; ".join(skill_why))
        else:
            lines.append("ok skill (%d blocks)" % n_blocks)
    if verified < min_recipes:
        failed = True
        lines.append("FAIL count: %d verified recipes, at least %d required" % (verified, min_recipes))
    lines.append("%d recipes" % len(ids))
    return lines, failed


# ---- self-test ----

GOOD_CM = 'pub fn main() {\n    print("hello");\n}\n'
WRONG_CM = 'pub fn main() {\n    print(hello);\n}\n'
TINY = "001-tiny"


def recipe_md(files):
    """A good recipe text for the files of the tiny tree: every block quotes its file."""
    def q(marker_line, text):
        return "%s\n```\n%s```\n" % (marker_line, ensure_nl(text))
    stem = "%s/%s" % (EXAMPLES, TINY)
    return "\n".join([
        "# Print a greeting", "", "Status: current", "Area: recipes", "Covers: tools/check_recipes.py", "",
        "Tags: print, hello", "Goal: print one line", "Guide: 0", "Wrong: %s.wrong.cm" % stem, "",
        "## Program", "",
        q("Source: `%s.cm`" % stem, files[stem + ".cm"]),
        q("Output: `%s.expected`" % stem, files[stem + ".expected"]),
        "## Why it is safe", "", "`print` only writes a line.", "It needs no effect and borrows nothing.", "",
        "## Wrong attempt", "",
        q("Wrong source: `%s.wrong.cm`" % stem, files[stem + ".wrong.cm"]),
        q("Message: `%s.wrong.expected_err`" % stem, files[stem + ".wrong.expected_err"]),
        "## Fix", "",
        q("Fix diff: `wrong` to `right`", fix_diff(files[stem + ".wrong.cm"], files[stem + ".cm"])),
        "## See also", "", "- guide section 0", ""])


def tiny_files(good=GOOD_CM, out="hello\n", wrong=WRONG_CM, msg=""):
    stem = "%s/%s" % (EXAMPLES, TINY)
    files = {stem + ".cm": good, stem + ".expected": out, stem + ".wrong.cm": wrong, stem + ".wrong.expected_err": msg}
    files["%s/%s.md" % (RECIPES, TINY)] = recipe_md(files)
    return files


def write_tree(root, files):
    shutil.rmtree(root, ignore_errors=True)
    for rel, text in files.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)
    ids = list_recipes(root)
    if INDEX not in files:
        with open(os.path.join(root, INDEX), "w", encoding="utf-8") as fh:
            fh.write(render_index(root, ids))
    if "DOCS_MAP.md" not in files:
        with open(os.path.join(root, "DOCS_MAP.md"), "w", encoding="utf-8") as fh:
            fh.write("| `%s/%s.md` | tiny |\n| `%s` | index |\n" % (RECIPES, TINY, INDEX))


def self_test(binary):
    """Prove the checker passes a good tree and fails every seeded breakage, each for the expected reason."""
    base = os.path.join(repo_root(), "scratch")
    os.makedirs(base, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="recipes_self_", dir=base)
    root = os.path.realpath(os.path.join(tmp, "tree"))
    ok = True
    try:
        # The real message of the wrong program is observed, not typed (README: a stale message is fixed by re-running).
        probe = os.path.join(tmp, "probe")
        os.makedirs(probe)
        with open(os.path.join(probe, "w.cm"), "w") as fh:
            fh.write(WRONG_CM)
        code, out, err = run_engine(binary, [os.path.join(probe, "w.cm")], probe)
        msg = mask(out + err, os.path.realpath(probe))
        if code == 0 or not msg:
            print("self-test: the probe wrong program did not fail; cannot seed the tree")
            return 1
        stem = "%s/%s" % (EXAMPLES, TINY)
        md = "%s/%s.md" % (RECIPES, TINY)

        def good():
            return tiny_files(msg=msg)

        def swap(rel, old, new):
            def f(files):
                assert old in files[rel], (rel, old)
                files[rel] = files[rel].replace(old, new, 1)
                return files
            return f

        def rebuilt(**kw):
            def f(_files):
                return tiny_files(msg=msg, **kw) if "msg" not in kw else tiny_files(**kw)
            return f

        def drop_section(files):
            files[md] = files[md].split("## See also")[0]
            return files

        def stale_index(files):
            files[INDEX] = render_index_of(files) + "| 002 | ghost | ghost | x | x |\n"
            return files

        def render_index_of(files):
            write_tree(os.path.join(tmp, "ri"), files)
            return render_index(os.path.join(tmp, "ri"), [TINY])

        def orphan(files):
            files[EXAMPLES + "/009-ghost.cm"] = GOOD_CM
            return files

        def no_docs_map(files):
            files["DOCS_MAP.md"] = "| `%s` | index |\n" % INDEX
            return files

        # name, mutate(files) -> files, expected reason, needs the engines
        cases = [
            ("program block differs from its file", swap(md, 'print("hello");', 'print("hullo");'), "Source block differs", False),
            (".expected differs from the engines' output", rebuilt(out="bye\n"), ".expected differs", True),
            ("wrong program compiles", rebuilt(wrong=GOOD_CM.replace("hello", "hullo")), "wrong program compiles", True),
            ("Message block differs from .wrong.expected_err", swap(md, msg.split("\n")[0], "error: other"),
             "Message block differs", False),
            (".wrong.expected_err differs from the real message", rebuilt(msg="error: not the real message\n"),
             ".wrong.expected_err differs from the real message", True),
            ("required section missing", drop_section, "missing section", False),
            ("INDEX.md stale", stale_index, "INDEX.md is stale", False),
            ("orphan file under examples/recipes", orphan, "belongs to no recipe", False),
            ("DOCS_MAP row missing", no_docs_map, "no DOCS_MAP.md row", False),
        ]
        write_tree(root, good())
        lines, failed = check_tree(root, binary, True, min_recipes=0)
        if failed:
            print("self-test: the good tree fails:\n  " + "\n  ".join(lines))
            return 1
        print("good tree ok")
        for name, mutate, reason, needs_run in cases:
            write_tree(root, mutate(good()))
            lines, failed = check_tree(root, binary, needs_run, min_recipes=0)
            if failed and any(reason in l for l in lines if l.startswith("FAIL")):
                print("seeded fail ok: " + name)
            else:
                ok = False
                print("seeded fail MISSED: %s (expected %r; got %s)" % (name, reason, "; ".join(lines)))

        # The minimum count, at its real default: the tiny tree holds one verified recipe.
        write_tree(root, good())
        lines, failed = check_tree(root, binary, False)
        if failed and any("verified recipes, at least" in l for l in lines if l.startswith("FAIL")):
            print("seeded fail ok: fewer verified recipes than the minimum")
        else:
            ok = False
            print("seeded fail MISSED: count check (got %s)" % "; ".join(lines))

        # The count of a package-size warning moves whenever std changes, so a stored count must not fail against a newer
        # real one. A stand-in compiler prints the real message with today's count; the stored file holds another one.
        stub = os.path.join(tmp, "stub_caiman.py")
        warn = "warning[W1505]: package `std` has %d top-level items (limit 400)\n"
        with open(stub, "w", encoding="utf-8") as fh:
            fh.write("#!%s\nimport sys\nif any(a.endswith('.wrong.cm') for a in sys.argv[1:]):\n"
                     "    sys.stderr.write(%r + %r)\n    sys.exit(1)\nsys.stdout.write('hello\\n')\n"
                     % (sys.executable, warn % 602, msg))
        os.chmod(stub, 0o755)
        write_tree(root, tiny_files(msg=(warn % 575) + msg))
        lines, failed = check_tree(root, stub, True, min_recipes=0)
        if not failed:
            print("count mask ok: a stored std count passes against a newer real count")
        else:
            ok = False
            print("count mask MISSED: the tree with a changed count failed (%s)" % "; ".join(lines))
        # The mask hides a number, never a line: a warning line the real message lacks still fails.
        write_tree(root, tiny_files(msg=msg))
        lines, failed = check_tree(root, stub, True, min_recipes=0)
        if failed and any(".wrong.expected_err differs from the real message" in l for l in lines if l.startswith("FAIL")):
            print("seeded fail ok: a stored message without the warning line the compiler prints")
        else:
            ok = False
            print("seeded fail MISSED: a missing warning line (got %s)" % "; ".join(lines))

        good_skill = "\n".join([
            "# Caiman Authoring Skill", "", "Status: current", "Area: guide",
            "Covers: tools/check_recipes.py", "",
            "```cm", "// expect: compile E1401", "fn main() { let x: Int = \"no\"; print(x); }", "```", "",
            "```caiman", "fn dbl(x: Int): Int { x * 2 }", 'test "dbl" { check dbl(3) == 6; }', "```", "",
            "```cm", 'pub fn main() { print("skill ok"); }', "```", "",
        ])

        def good_with_skill():
            files = good()
            files[SKILL_DOC] = good_skill
            files["DOCS_MAP.md"] = "| `%s/%s.md` | tiny |\n| `%s` | index |\n| `%s` | skill |\n" % (
                RECIPES, TINY, INDEX, SKILL_DOC)
            return files

        write_tree(root, good_with_skill())
        lines, failed = check_tree(root, binary, True, min_recipes=0)
        if failed or "ok skill (3 blocks)" not in lines:
            ok = False
            print("skill good tree MISSED: got %s" % "; ".join(lines))
        else:
            print("skill good tree ok")

        skill_cases = [
            ("skill broken cm block", swap(SKILL_DOC, 'print("skill ok");', 'print(nope);'), "block 3", True),
            ("skill wrong expected compile code", swap(SKILL_DOC, "E1401", "E0118"), "expected E0118", True),
            ("skill exceeds line cap", lambda f: {**f, SKILL_DOC: f[SKILL_DOC] + ("\n" * 225)}, "lines, limit 220", False),
            ("skill exceeds word cap", lambda f: {**f, SKILL_DOC: f[SKILL_DOC] + (" word" * 2210) + "\n"},
             "words, limit 2200", False),
            ("skill DOCS_MAP row missing",
             lambda f: {**f, "DOCS_MAP.md": "| `%s/%s.md` | tiny |\n| `%s` | index |\n" % (RECIPES, TINY, INDEX)},
             "no DOCS_MAP.md row for " + SKILL_DOC, False),
        ]
        for name, mutate, reason, needs_run in skill_cases:
            write_tree(root, mutate(good_with_skill()))
            lines, failed = check_tree(root, binary, needs_run, min_recipes=0)
            if failed and any(reason in l for l in lines if l.startswith("FAIL skill:")):
                print("seeded fail ok: " + name)
            else:
                ok = False
                print("seeded fail MISSED: %s (expected %r; got %s)" % (name, reason, "; ".join(lines)))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return 0 if ok else 1


def main(argv=None):
    ap = argparse.ArgumentParser(description="Check the task-indexed recipes (docs/recipes/README.md).")
    act = ap.add_mutually_exclusive_group()
    act.add_argument("--check", action="store_true", help="check every recipe (default)")
    act.add_argument("--write", action="store_true", help="write docs/recipes/INDEX.md")
    act.add_argument("--self-test", action="store_true", help="seeded breakages prove the checker can fail")
    ap.add_argument("--root", help="repository root (default: the git top level)")
    ap.add_argument("--bin", help="compiler binary (default: CAIMAN_PROTO or %s under the root)" % BIN_REL)
    ap.add_argument("--no-run", action="store_true", help="text checks only, no engines")
    a = ap.parse_args(argv)
    root = os.path.realpath(a.root) if a.root else repo_root()
    env_bin = os.environ.get("CAIMAN_PROTO", "").strip()
    if a.bin:
        binary = os.path.realpath(a.bin)
    elif env_bin:
        binary = os.path.realpath(env_bin)
    else:
        binary = os.path.join(root, BIN_REL)
    if a.write:
        os.makedirs(os.path.join(root, RECIPES), exist_ok=True)
        with open(os.path.join(root, INDEX), "w", encoding="utf-8") as fh:
            fh.write(render_index(root, list_recipes(root)))
        print("wrote " + INDEX)
        return 0
    if a.self_test:
        if not ensure_bin(root, binary):
            print("FAIL build")
            return 1
        return self_test(binary)
    has_work = bool(list_recipes(root)) or os.path.isfile(os.path.join(root, SKILL_DOC))
    if not a.no_run and has_work and not ensure_bin(root, binary):
        print("FAIL build")
        return 1
    lines, failed = check_tree(root, binary, not a.no_run)
    print("\n".join(lines))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
