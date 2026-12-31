#!/usr/bin/env python3
"""Equivalence harness for `caiman-proto fix --modes` (lane 119, C2 of lanes/queue/119-param-mode-fix-tool.md).

The harness runs the fix tool (--pass4 --write-to) on the selected tracked .cm files and builds
two mirror trees, OUT/old and OUT/new. Every corpus file is in both trees with one extra line
("//"), so line numbers match: it is line 1, or line 2 when the file's line 1 is a `//` comment
(where the tool puts its `// modes: new` marker, lane 300). Each tree is also checked for import lines that do not
resolve inside it. For each selected file it compares the two sides: compile to C (--emit-c),
interpreter output, test-runner output (files with test items), and the C output built with gcc
under ASan and UBSan and run, each side in its own directory. Tool problems (skip, error and broken
lines) and tree problems feed the verdict. A file whose verdict is `exception` is checked again
with --keep-counted-borrow (skip with --no-confirm). Results: OUT/equiv.tsv and OUT/summary.txt.
Exit status: 1 if any file is FAIL, 2 if a step could not run, 3 if a file is unverified (and no
file FAILs), otherwise 0.

Usage (relative paths start at the repository root; --out must be inside scratch/ and must be
absent, empty, or a directory this harness made before):
  python3 tools/fix_modes_equiv.py [--bin BIN] [--out DIR] [--jobs N] [--only REGEX]
                                   [--limit N] [--timeout SECONDS] [--no-confirm]
  python3 tools/fix_modes_equiv.py --self-test
"""

import argparse
import collections
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL_TIMEOUT = 3600      # seconds for one run of the fix tool
TEST_TIMEOUT = 300       # seconds for one run of `BIN test F`
GIT_TIMEOUT = 60         # seconds for git ls-files
PREFIX = b"//\n"         # the extra line of both mirror trees (line 1, or line 2 below a `//` first line, as the marker)
MARKER_LINE = b"// modes: new\n"
SENTINEL_NAME = ".fix_modes_equiv"   # the file that marks an --out directory as made by this harness
SENTINEL_TEXT = b"fix_modes_equiv output directory: the harness may delete and recreate it\n"
NOMAIN = "cgen: unsupported: a program without `main`"
UNSUPPORTED = "cgen: unsupported"
IMPORT_RE = re.compile(r"^import\s+([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*)\s*;$")
COMPILE_OK = ("ok", "nomain", "unsupported")  # statuses whose program the interpreter can run
FN_MAIN = re.compile(rb"\bfn\s+main\b")
TEST_ITEM_RE = re.compile(rb'^\s*(test "|examples )', re.MULTILINE)  # not `bench `: the runner prints NO UNITS for it (B-1776)
DURATION_RE = re.compile(r"\b\d+(\.\d+)?s\b")
UNIT_TIMEOUT_RE = re.compile(r"\b[1-9]\d*\s+timeouts?\b")
EDIT_RE = re.compile(r"^edit (.+?):(\d+): (.*)$")
REVIEW_RE = re.compile(r"^review (.+?):(\d+): (\S+)")
PASS4_RE = re.compile(r"^pass4 (.+?):(\d+): ")
SKIP_RE = re.compile(r"^skip (.+?): (.*)$")
TOOL_ERROR_RE = re.compile(r"^error (.+?): (.*)$")
BROKEN_RE = re.compile(r"^broken (.+?):(\d+): (.*)$")
DIAG_CODE_RE = re.compile(r"^error\[(E\d{4})\]: .* at line (\d+)\b")   # the last `at line N`, as the tool reads it
DIAG_PARSE_RE = re.compile(r"^error: .* at line (\d+)\b")
BROKEN_PREFIX = "broken at line "                 # the reason of a broken report line (parse_report)
DIFFERS = ("differs", "sanitizer")                # part values that are a difference
UNVERIFIED = ("timeout-both", "gcc-fail-both")    # part values that could not be compared
COMPILE_VALUES = ("same", "differs", "timeout-both", "n/a")
INTERP_VALUES = ("same", "differs", "timeout-both", "n/a")
TESTS_VALUES = ("same", "differs", "timeout-both", "n/a")
C_VALUES = ("c-identical", "same", "differs", "sanitizer", "timeout-both", "gcc-fail-both", "n/a")
VERDICTS = ("identical", "exception", "FAIL", "unverified", "unchanged")
TSV = (("file", "file"), ("tool-changed", "changed"), ("compile-old", "compile_old"),
       ("compile-new", "compile_new"), ("first-codes-old", "codes_old"),
       ("first-codes-new", "codes_new"), ("all-codes-same", "codes_same"),
       ("compile", "compile"), ("interp", "interp"), ("c", "c"), ("tests", "tests"),
       ("sanitizer", "sanitizer"), ("verdict", "verdict"), ("confirm", "confirm"),
       ("reason", "reason"))

Run = collections.namedtuple("Run", "rc out err timed_out")
CRun = collections.namedtuple("CRun", "kind rc out summary")  # kind: ran, timeout or nobin


# ---------------------------------------------------------------- processes and files

def run(cmd, cwd, env, timeout):
    """Run a command with stdin from /dev/null. A timeout is recorded in the result, not raised."""
    try:
        done = subprocess.run(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
    except subprocess.TimeoutExpired:
        return Run(None, b"", b"", True)
    return Run(done.returncode, done.stdout, done.stderr, False)


def child_env(out, **extra):
    """Environment for every child process: TMPDIR is OUT/tmp, so temporary files stay inside OUT."""
    return dict(os.environ, TMPDIR=os.path.join(out, "tmp"), **extra)


def read_bytes(path):
    with open(path, "rb") as f:
        return f.read()


def write_bytes(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def write_text(path, text):
    write_bytes(path, text.encode("utf-8"))


def text_of(data):
    """Decode process output for matching; bad bytes become U+FFFD."""
    return data.decode("utf-8", "replace")


def die(message):
    print("fix_modes_equiv: error: " + message, file=sys.stderr)
    return 2


# ---------------------------------------------------------------- pure functions

class FileReport:
    """What the fix tool reported for one file."""

    def __init__(self):
        self.edits = 0        # edit lines
        self.marker = False   # the tool inserted `// modes: new` as line 1
        self.reviews = []     # (kind, verbatim line) for each review line
        self.pass4 = 0        # pass4 lines
        self.problems = []    # (kind, reason): "unverified" for skip lines, "fail" for error and broken

    def counted_borrow_lines(self):
        """Review lines of kind counted-borrow: these excuse a difference."""
        return [line for kind, line in self.reviews if kind == "counted-borrow"]


def parse_report(text):
    """Split the fix tool's stdout into per-file data.

    Returns (files, kinds, summary): files maps a normalised path to a FileReport, kinds counts
    the first word of every line, and summary is the tool's `summary:` line ("" if none).
    A skip line makes its file unverified; an error or broken line makes it FAIL.
    """
    files = {}
    kinds = collections.Counter()
    summary = ""

    def get(path):
        return files.setdefault(os.path.normpath(path), FileReport())

    for line in text.splitlines():
        word = line.split(" ", 1)[0]
        kinds[word] += 1
        if word == "edit":
            m = EDIT_RE.match(line)
            if m:
                rep = get(m.group(1))
                rep.edits += 1
                if m.group(3).startswith("marker"):
                    rep.marker = True
        elif word == "review":
            m = REVIEW_RE.match(line)
            if m:
                get(m.group(1)).reviews.append((m.group(3), line))
        elif word == "pass4":
            m = PASS4_RE.match(line)
            if m:
                get(m.group(1)).pass4 += 1
        elif word == "skip":
            m = SKIP_RE.match(line)
            if m:
                get(m.group(1)).problems.append(("unverified", "skipped by the tool: " + m.group(2)))
        elif word == "error":
            m = TOOL_ERROR_RE.match(line)
            if m:
                get(m.group(1)).problems.append(("fail", "tool error: " + m.group(2)))
        elif word == "broken":
            m = BROKEN_RE.match(line)
            if m:
                get(m.group(1)).problems.append(
                    ("fail", "broken at line %s: %s" % (m.group(2), m.group(3))))
        elif word == "summary:":
            summary = line
    return files, kinds, summary


def counted_lines(files, rel):
    """The counted-borrow review lines the tool reported for rel."""
    rep = files.get(os.path.normpath(rel))
    return rep.counted_borrow_lines() if rep else []


def problems_for(files, tree_problems, rel):
    """The (kind, reason) problems known for rel before comparing: the tool's and the tree's."""
    rep = files.get(os.path.normpath(rel))
    found = list(rep.problems) if rep else []
    if rel in tree_problems:
        found.append(("fail", tree_problems[rel]))
    return found


def parse_diagnostics(stderr_text):
    """(code, line) for each diagnostic line, in order. Parse errors have the code "parse"."""
    found = []
    for line in stderr_text.splitlines():
        m = DIAG_CODE_RE.match(line)
        if m:
            found.append((m.group(1), int(m.group(2))))
            continue
        m = DIAG_PARSE_RE.match(line)
        if m:
            found.append(("parse", int(m.group(1))))
    return found


def tree_root_removed(line, root):
    """The line with the tree root taken out, so that the two sides can be compared."""
    return line.replace(root, "") if root else line


def classify_compile(rc, timed_out, stderr_text, root=""):
    """Status of one `--emit-c` run, as (status, diagnostics, key).

    Every stderr line is checked for the cgen messages, since warnings can come first. A failure
    with no recognised diagnostic gets a key, (return code, first stderr line with the tree root
    removed), which the compile verdict compares instead of the empty diagnostics.
    """
    if timed_out:
        return "timeout", [], None
    if rc == 0:
        return "ok", [], None
    lines = stderr_text.splitlines()
    heads = [line.lstrip() for line in lines]
    if any(h.startswith(NOMAIN) for h in heads):
        return "nomain", [], None
    if any(h.startswith(UNSUPPORTED) for h in heads):
        return "unsupported", [], None
    diags = parse_diagnostics(stderr_text)
    if diags:
        return "fail", diags, None
    first = tree_root_removed(lines[0], root) if lines else ""
    return "fail", [], (rc, first)


def extra_offset(text):
    """The byte offset where the extra line of the mirror trees goes in `text`, as the tool places the
    marker (lane 300): the start of line 2 when line 1 is a `//` comment, else 0. A one-line comment
    without a newline gives its length (insert_line then writes a newline before the line)."""
    first = text.split(b"\n", 1)[0]
    if not first.lstrip().startswith(b"//"):
        return 0
    return len(first) + (1 if b"\n" in text else 0)


def insert_line(text, line, at):
    """`text` with the line `line` (ending in a newline) inserted at byte offset `at`."""
    lead = b"\n" if at > 0 and b"\n" not in text else b""
    return text[:at] + lead + line + text[at:]


def tree_texts(original, written, marker):
    """Bytes of the (old, new) mirror-tree files for one corpus file.

    original: the repository text. written: the fix tool's output for the file, or None when it
    wrote nothing. marker: the tool reported a marker edit, so its output already carries the
    `// modes: new` line (line 1, or line 2 below a `//` first line) and is used as it is. The old
    side gets its extra line at the same place. A missing file in the marker case is reported by
    tree_problem, not here.
    """
    at = extra_offset(original)
    old = insert_line(original, PREFIX, at)
    if written is None:
        return old, old
    if marker:
        return old, written
    return old, insert_line(written, PREFIX, at)


def tree_problem(old, new, marker, wrote, original=None):
    """None when the new side is a fair mirror of the old side, else the reason (a FAIL).

    original: the repository text, which says where the marker goes (extra_offset); without it the
    marker is expected on line 1."""
    if marker and not wrote:
        return "the report has a marker edit but the tool wrote no file"
    if old.count(b"\n") != new.count(b"\n"):
        return "new side has %d lines, old side has %d" % (new.count(b"\n"), old.count(b"\n"))
    at = extra_offset(original) if original is not None else 0
    if marker and not new[at:].startswith(MARKER_LINE):
        return "the marker case does not have the `// modes: new` line at line %d" % (2 if at else 1)
    return None


def include_names(text):
    """The file names of the `import a.b;` lines of one file (`a/b.cm`), read the way the loader reads them (lane 158;
    `include` is gone). The functions below keep their include names: an import is found as an include was, from the
    importing file's directory up to the root."""
    names = []
    for line in text_of(text).splitlines():
        m = IMPORT_RE.match(line.strip())
        if m:
            names.append(m.group(1).replace(".", "/") + ".cm")
    return names


def resolve_include(is_file, rel, name):
    """Where `import a.b;` (name `a/b.cm`) in file rel resolves, searched inside the tree only.

    The search runs from rel's directory up to the tree root, as the compiler does, but never
    leaves the tree. is_file(path) says whether a tree-relative path exists. Returns the path
    found, or None.
    """
    if os.path.isabs(name):
        return None
    d = os.path.dirname(rel)
    while True:
        cand = os.path.normpath(os.path.join(d, name))
        if cand.split(os.sep)[0] != ".." and is_file(cand):
            return cand
        if not d:
            return None
        d = os.path.dirname(d)


def include_problem(start, includes, is_file):
    """None when every include reachable from start resolves inside the tree, else the reason.

    includes maps a tree-relative path to the names in its include lines.
    """
    todo, seen = [start], set()
    while todo:
        rel = todo.pop()
        if rel in seen:
            continue
        seen.add(rel)
        for name in includes.get(rel, []):
            found = resolve_include(is_file, rel, name)
            if found is None:
                return "import outside tree: \"%s\" in %s" % (name, rel)
            todo.append(found)
    return None


def include_closure(start, includes, is_file):
    """The files that start includes, directly or through other files, each once, sorted. start is
    left out. Names resolve as include_problem resolves them (resolve_include, inside the tree)."""
    found, todo, seen = set(), [start], {start}
    while todo:
        rel = todo.pop()
        for name in includes.get(rel, []):
            child = resolve_include(is_file, rel, name)
            if child is not None and child not in seen:
                seen.add(child)
                found.add(child)
                todo.append(child)
    return sorted(found)


def with_includes(files, includes, is_file):
    """The files, then every file they include (through other files) that is not one of them, sorted.
    A tool run takes this list, so each include of a file is planned as an input too: the tool
    reports the counted-borrow lines of an include, and the mirror trees hold its rewrite."""
    extra = set()
    for rel in files:
        extra.update(include_closure(rel, includes, is_file))
    return list(files) + sorted(extra - set(files))


def included_counted(files, deps):
    """The counted-borrow review lines the tool reported for the files in deps (the files a file
    includes)."""
    return [line for dep in deps for line in counted_lines(files, dep)]


def has_test_items(text):
    """True when a line of the file starts a test or examples item (text is bytes); a bench item does not count (B-1776)."""
    return TEST_ITEM_RE.search(text) is not None


def strip_durations(text):
    """Replace each duration such as 5.84s by Ns, so that two test runs can be compared."""
    return DURATION_RE.sub("Ns", text)


def first_of(diags):
    return diags[0] if diags else None


def first_text(diags):
    return "%s:%d" % diags[0] if diags else "-"


def compile_part(old, new):
    """Compile verdict from (status, diagnostics, key) on each side: same, differs or timeout-both.

    Two failures are the same when every diagnostic, (code, line) in order, is the same: a test
    that looks for its code anywhere in the output (the repros_035 runner) changes when a later
    diagnostic does. A failure with no recognised diagnostic is compared by its key. A missing key
    never counts as the same, so None == None cannot make two failures match.
    """
    (so, do, ko), (sn, dn, kn) = old, new
    if so == "timeout" and sn == "timeout":
        return "timeout-both"
    if so != sn:
        return "differs"
    if so == "fail":
        if first_of(do) is None and first_of(dn) is None:
            return "same" if ko is not None and ko == kn else "differs"
        return "same" if do == dn else "differs"
    return "same"


def _compare_runs(old, new, key):
    """Shared rule for the interpreter and test parts. A missing run is n/a; a one-sided timeout differs."""
    if old is None or new is None:
        return "n/a"
    if old.timed_out and new.timed_out:
        return "timeout-both"
    if old.timed_out or new.timed_out:
        return "differs"
    return "same" if key(old) == key(new) else "differs"


def compare_interp(old, new):
    """Interpreter part: stdout bytes and exit code."""
    return _compare_runs(old, new, lambda r: (r.rc, r.out))


def unit_timeout_ms(timeout, test_timeout_ms=None):
    """Unit timeout in ms passed via `--timeout-ms` to `caiman-proto test` (B-1477): > 30000 ms so loaded hosts do not trip the 30s default."""
    if test_timeout_ms is not None:
        return test_timeout_ms
    return max(60000, int(timeout * 4000))


def has_unit_timeout(run_result):
    return run_result is not None and (run_result.timed_out or UNIT_TIMEOUT_RE.search(text_of(run_result.out)) is not None)


def compare_tests(old, new, old_root="", new_root=""):
    """Test-runner part: exit code and stdout, with durations removed and, when the roots are given, each side's own
    mirror directory removed from the paths its diagnostics print (lane 322: a file whose test run fails the same way on
    both sides, as the `@foreign` std files do outside their package, printed two different absolute paths)."""
    if old is None or new is None:
        return "n/a"
    old_to = has_unit_timeout(old)
    new_to = has_unit_timeout(new)
    if old_to and new_to:
        return "timeout-both"
    if old_to or new_to:
        return "differs"

    def strip_root(r, root):
        text = strip_durations(text_of(r.out))
        return text.replace(root + os.sep, "") if root else text
    if not (old_root or new_root):
        return _compare_runs(old, new, lambda r: (r.rc, strip_durations(text_of(r.out))))
    return _compare_runs(old, new, lambda r: (r.rc, strip_root(r, old_root if r is old else new_root)))


BUILD_ID_RE = re.compile(r"\s*\(BuildId: [0-9a-fA-F]+\)")
HEX_RE = re.compile(r"0x[0-9a-fA-F]+")


def sanitizer_summary(stderr_text, side_dir, side):
    """The sanitizer lines of one C run (SUMMARY: lines and runtime errors), sorted, with what
    differs between two runs of the same finding removed: the run's own directory and file names,
    the build id, and hex addresses (heap addresses change from run to run)."""
    lines = []
    for line in stderr_text.splitlines():
        if line.startswith("SUMMARY:") or "runtime error:" in line:
            text = line.replace(side_dir + os.sep, "")
            text = text.replace(side + ".c", "prog.c").replace(side + ".bin", "prog.bin")
            text = BUILD_ID_RE.sub("", text)
            lines.append(HEX_RE.sub("0xN", text))
    return tuple(sorted(lines))


def compare_c(old, new):
    """C part from two CRun results. Differs on output or exit code; sanitizer when the sanitizer
    lines differ (a finding on one side only counts); gcc failures and timeouts are unverified."""
    if old.kind == "ran" and new.kind == "ran":
        if (old.rc, old.out) != (new.rc, new.out):
            return "differs"
        return "sanitizer" if old.summary != new.summary else "same"
    if old.kind == new.kind == "timeout":
        return "timeout-both"
    if old.kind == new.kind == "nobin":
        return "gcc-fail-both"
    return "differs"


def file_verdict(compile_v, interp_v, tests_v, c_v, counted_borrow, problems=(), included_borrow=False):
    """identical, exception, FAIL or unverified for one file.

    problems is a list of (kind, reason). A "fail" problem is always a FAIL, except a broken line
    of a file that includes a file with a counted-borrow line (included_borrow): the counted borrow
    of the include may be what breaks the front end, so the file is an exception candidate for
    the confirm pass. counted_borrow says that the tool reported a counted-borrow review line for
    the file or for a file it includes: a differing part is then an exception, else a FAIL. An
    "unverified" problem, or a part that timed out or failed in gcc on both sides, gives unverified.
    """
    fails = [reason for kind, reason in problems if kind == "fail"]
    if fails:
        if included_borrow and all(reason.startswith(BROKEN_PREFIX) for reason in fails):
            return "exception"
        return "FAIL"
    parts = (compile_v, interp_v, tests_v, c_v)
    if any(p in DIFFERS for p in parts):
        return "exception" if counted_borrow else "FAIL"
    if any(kind == "unverified" for kind, _ in problems) or any(p in UNVERIFIED for p in parts):
        return "unverified"
    return "identical"


def confirmed_row(verdict):
    """(row verdict, confirm label) for the kept-borrow comparison: identical once the counted
    borrows are kept is a confirmed exception; a difference is FAIL; unverified stays unverified."""
    return {"identical": ("exception", "confirmed"),
            "FAIL": ("FAIL", "still-differs"),
            "unverified": ("unverified", "unverified")}[verdict]


def sanitizer_column(crun_old, crun_new):
    """Sanitizer line counts on each side, or '-' when neither side has any or the C was not run."""
    if crun_old is None or crun_new is None or not (crun_old.summary or crun_new.summary):
        return "-"
    return "old=%d new=%d" % (len(crun_old.summary), len(crun_new.summary))


def not_compared_parts():
    """Part values for a file that was not compared (an import outside its tree)."""
    return {"compile_old": "-", "compile_new": "-", "codes_old": "-", "codes_new": "-",
            "codes_same": "-", "compile": "n/a", "interp": "n/a", "tests": "n/a", "c": "n/a",
            "sanitizer": "-"}


def is_strictly_under(path, root):
    """True when path is a directory inside root. Both must be resolved absolute paths."""
    return path != root and os.path.commonpath([path, root]) == root


def out_action(exists, is_dir, entries, sentinel):
    """What may happen to --out: "create" when it is absent or empty, "reset" when this harness
    made it (the sentinel file has its text), otherwise "refuse". Nothing else is ever deleted."""
    if not exists:
        return "create"
    if not is_dir:
        return "refuse"
    if not entries:
        return "create"
    if sentinel is not None and sentinel.startswith(SENTINEL_TEXT):
        return "reset"
    return "refuse"


def side_work_dir(c_dir, side):
    """The directory in which one side's C is built and run: c_dir/old or c_dir/new."""
    return os.path.join(c_dir, side)


def select_files(corpus, only=None, limit=None):
    """Corpus paths matching the --only pattern (re.search), then the first `limit` of them."""
    chosen = [p for p in corpus if only is None or only.search(p)]
    return chosen if limit is None else chosen[:limit]


def exit_status(rows, harness_error):
    """0 when no file FAILs and none is unverified; 1 if any file FAILs; 2 if a step could not
    run; 3 if some file is unverified (and no file FAILs)."""
    verdicts = [r["verdict"] for r in rows]
    if "FAIL" in verdicts:
        return 1
    if harness_error:
        return 2
    if "unverified" in verdicts:
        return 3
    return 0


def tsv_text(rows):
    """equiv.tsv: a header line and one line per selected file (tabs and newlines become spaces)."""
    def cell(value):
        return str(value).replace("\t", " ").replace("\n", " ")

    lines = ["\t".join(name for name, _ in TSV)]
    for r in rows:
        lines.append("\t".join(cell(r[key]) for _, key in TSV))
    return "\n".join(lines) + "\n"


def confirm_note(rows, skipped, error):
    """The line in summary.txt about the confirmation pass."""
    if skipped:
        return "confirm: skipped (--no-confirm)"
    if error:
        return "confirm: NOT RUN (%s); the exception files are unconfirmed" % error
    asked = [r["confirm"] for r in rows if r["confirm"] != "-"]
    return ("exceptions confirmed (identical once counted borrows are kept): %d of %d; "
            "still differ (FAIL): %d; unverified: %d" % (
                asked.count("confirmed"), len(asked), asked.count("still-differs"),
                asked.count("unverified")))


def summary_text(rows, corpus_count, tool_rc, tool_summary, kinds, note, status, extra=()):
    """summary.txt (also printed): counts per verdict and part, then the FAIL, exception and
    unverified files with their reasons."""
    def counts(key, values):
        tally = collections.Counter(r[key] for r in rows)
        return ", ".join("%s %d" % (v, tally.get(v, 0)) for v in values)

    lines = [
        "fix --modes equivalence (lane 119, C2)",
        "corpus: %d tracked .cm files; selected: %d" % (corpus_count, len(rows)),
        "fix tool: exit %s; lines by kind: %s" % (tool_rc, ", ".join(
            "%s %d" % (k, n) for k, n in sorted(kinds.items()) if k)),
        tool_summary or "fix tool: no summary line",
        "changed by the tool: %d" % sum(r["changed"] == "y" for r in rows),
        "verdicts: " + counts("verdict", VERDICTS),
        "compile: " + counts("compile", COMPILE_VALUES),
        "interp: " + counts("interp", INTERP_VALUES),
        "tests: " + counts("tests", TESTS_VALUES),
        "c: " + counts("c", C_VALUES),
        "files with sanitizer lines on a side: %d" % sum(r["sanitizer"] != "-" for r in rows),
        note,
        *extra,
        "exit status: %d" % status,
    ]
    fails = [r for r in rows if r["verdict"] == "FAIL"]
    lines.append("FAIL files: %d" % len(fails))
    for r in fails:
        lines.append("  %s [%s] (compile %s, interp %s, tests %s, c %s; confirm %s)" % (
            r["file"], r["reason"] or "-", r["compile"], r["interp"], r["tests"], r["c"],
            r["confirm"]))
    excs = [r for r in rows if r["verdict"] == "exception"]
    lines.append("exception files: %d" % len(excs))
    for r in excs:
        lines.append("  %s (confirm %s)" % (r["file"], r["confirm"]))
        lines += ["    " + line for line in r["counted"]]
    unver = [r for r in rows if r["verdict"] == "unverified"]
    lines.append("unverified files: %d" % len(unver))
    lines += ["  %s: %s" % (r["file"], r["reason"] or "-") for r in unver]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- per-file comparison

def run_c_side(c_text, c_dir, side, timeout, env):
    """gcc-compile one side's C text with ASan and UBSan, then run it. Each side works in its own
    directory (c_dir/side), so a file one run writes cannot be seen by the other."""
    work = side_work_dir(c_dir, side)
    os.makedirs(work, exist_ok=True)
    c_path = os.path.join(work, side + ".c")
    exe = os.path.join(work, side + ".bin")
    write_bytes(c_path, c_text)
    build = run(["gcc", "-O1", "-DRT_FRAME_POISON", "-fsanitize=undefined,address",
                 "-fno-omit-frame-pointer", "-o", exe, c_path, "-lm"], work, env, timeout)
    if build.timed_out:
        return CRun("timeout", None, None, ())
    if build.rc != 0:
        return CRun("nobin", None, None, ())
    run_env = dict(env, ASAN_OPTIONS="detect_leaks=1", CAIMAN_STACK_MB="1024", CAIMAN_TRACE="on")
    ran = run([exe], work, run_env, timeout)
    if ran.timed_out:
        return CRun("timeout", None, None, ())
    return CRun("ran", ran.rc, ran.out, sanitizer_summary(text_of(ran.err), work, side))


def compare_file(rel, old_root, new_root, c_dir, bin_path, timeout, env, test_timeout_ms=None):
    """Run both sides of one file and return its part values (no verdict yet)."""
    name = os.path.basename(rel)
    roots = {"old": old_root, "new": new_root}
    trees = {side: os.path.dirname(os.path.join(roots[side], rel)) for side in roots}
    trace = dict(env, CAIMAN_TRACE="on")

    # Compile each side to C (--emit-c). Keep the C text for the C part.
    texts, compiled = {}, {}
    for side in ("old", "new"):
        texts[side] = read_bytes(os.path.join(trees[side], name))
        r = run([bin_path, "--emit-c", "--no-line", name], trees[side], trace, timeout)
        status, diags, key = classify_compile(r.rc, r.timed_out, text_of(r.err), roots[side])
        compiled[side] = (status, diags, key, r.out)
    so, do, ko, c_text_old = compiled["old"]
    sn, dn, kn, c_text_new = compiled["new"]

    # Interpreter: only when both programs can run and both have a main.
    old_run = new_run = None
    if (so in COMPILE_OK and sn in COMPILE_OK
            and FN_MAIN.search(texts["old"]) and FN_MAIN.search(texts["new"])):
        old_run = run([bin_path, name], trees["old"], trace, timeout)
        new_run = run([bin_path, name], trees["new"], trace, timeout)

    # Test runner: only for files that hold test items (own timeout, plus --timeout-ms > 30000 for B-1477).
    old_t = new_t = None
    if has_test_items(texts["old"]) or has_test_items(texts["new"]):
        unit_ms = unit_timeout_ms(timeout, test_timeout_ms)
        outer_timeout = max(TEST_TIMEOUT, (unit_ms + 999) // 1000 + 60)
        old_t = run([bin_path, "test", "--timeout-ms", str(unit_ms), name], trees["old"], trace, outer_timeout)
        new_t = run([bin_path, "test", "--timeout-ms", str(unit_ms), name], trees["new"], trace, outer_timeout)

    # C: compare the text first. Only when the texts differ are both built and run with gcc.
    c_v, crun_old, crun_new = "n/a", None, None
    if so == "ok" and sn == "ok":
        if c_text_old == c_text_new:
            c_v = "c-identical"
        else:
            crun_old = run_c_side(c_text_old, c_dir, "old", timeout, env)
            crun_new = run_c_side(c_text_new, c_dir, "new", timeout, env)
            c_v = compare_c(crun_old, crun_new)

    return {
        "compile_old": so, "compile_new": sn,
        "codes_old": first_text(do), "codes_new": first_text(dn),
        "codes_same": ("y" if (do, ko) == (dn, kn) else "n") if so == sn == "fail" else "-",
        "compile": compile_part((so, do, ko), (sn, dn, kn)),
        "interp": compare_interp(old_run, new_run),
        "tests": compare_tests(old_t, new_t, old_root, new_root),
        "c": c_v,
        "sanitizer": sanitizer_column(crun_old, crun_new),
    }


def check_selected(index, rel, out, bin_path, timeout, env, was_changed, counted, inc_counted,
                   problems, includes, test_timeout_ms=None):
    """First pass for one selected file: check its includes, compare OUT/old with OUT/new, and
    give its verdict. counted and inc_counted are the counted-borrow lines of the file and of the
    files it includes; problems holds the tool's and the tree's (kind, reason) pairs for the file."""
    old_root = os.path.join(out, "old")
    c_dir = os.path.join(out, "c", str(index))
    found = list(problems)
    review = list(counted) + list(inc_counted)
    blocked = include_problem(rel, includes, lambda p: os.path.isfile(os.path.join(old_root, p)))
    if blocked:
        found.append(("unverified", blocked))
        parts = not_compared_parts()
    elif not was_changed and not found:
        # The tool did not write this file, so both sides hold the same text, and none of its includes changed (the tool
        # marks every file whose expansion changes): the two programs are the same, nothing to run.
        return dict(not_compared_parts(), file=rel, changed="n", verdict="unchanged", confirm="-", counted=review,
                    reason="")
    else:
        parts = compare_file(rel, old_root, os.path.join(out, "new"), c_dir, bin_path, timeout, env, test_timeout_ms)
    verdict = file_verdict(parts["compile"], parts["interp"], parts["tests"], parts["c"],
                           bool(review), found, included_borrow=bool(inc_counted))
    if verdict != "FAIL":
        shutil.rmtree(c_dir, ignore_errors=True)
    return dict(parts, file=rel, changed="y" if was_changed else "n", verdict=verdict,
                confirm="not-run" if verdict == "exception" else "-", counted=review,
                reason="; ".join(reason for _, reason in found))


def confirm_file(k, rel, out, bin_path, timeout, env, problems, test_timeout_ms=None):
    """Confirm pass for one exception file: compare its old side with the kept-borrow tree."""
    c_dir = os.path.join(out, "c2", str(k))
    parts = compare_file(rel, os.path.join(out, "old"), os.path.join(out, "confirm"), c_dir,
                         bin_path, timeout, env, test_timeout_ms)
    verdict = file_verdict(parts["compile"], parts["interp"], parts["tests"], parts["c"], False,
                           problems)
    if verdict != "FAIL":
        shutil.rmtree(c_dir, ignore_errors=True)
    return rel, verdict


# ---------------------------------------------------------------- trees and passes

def build_trees(out, corpus, files):
    """Write OUT/old and OUT/new for every corpus file.

    Returns (changed, tree_problems, includes): changed is the set of files the tool wrote,
    tree_problems maps a file to its tree_problem reason, and includes maps every file to the
    names in its include lines (read from the old side).
    """
    new_root = os.path.join(out, "new")
    for side in ("old", "new"):
        # Empty .git dirs mark each mirror root, as the spec asks.
        os.makedirs(os.path.join(out, side, ".git"), exist_ok=True)
    changed, tree_problems, includes = set(), {}, {}
    for rel in corpus:
        # Read the tool's file before the new side overwrites it at the same path.
        written_path = os.path.join(new_root, rel)
        written = read_bytes(written_path) if os.path.isfile(written_path) else None
        if written is not None:
            changed.add(rel)
        rep = files.get(os.path.normpath(rel))
        marker = bool(rep and rep.marker)
        original = read_bytes(os.path.join(REPO, rel))
        old_text, new_text = tree_texts(original, written, marker)
        problem = tree_problem(old_text, new_text, marker, written is not None, original)
        if problem:
            tree_problems[rel] = problem
        includes[rel] = include_names(old_text)
        write_bytes(os.path.join(out, "old", rel), old_text)
        write_bytes(os.path.join(new_root, rel), new_text)
    return changed, tree_problems, includes


def build_confirm_tree(out, corpus, run_files, report2):
    """OUT/confirm: the first pass's new side for every corpus file, except that each file of the
    confirm run (the exception files and the files they include) takes its kept-borrow text from
    OUT/new2 (same rules as tree_texts).

    Returns {file: [(kind, reason)]} for the files of the run whose kept-borrow run or tree is bad.
    """
    confirm = os.path.join(out, "confirm")
    os.makedirs(os.path.join(confirm, ".git"), exist_ok=True)
    for rel in corpus:
        write_bytes(os.path.join(confirm, rel), read_bytes(os.path.join(out, "new", rel)))
    problems = {}
    for rel in run_files:
        written_path = os.path.join(out, "new2", rel)
        written = read_bytes(written_path) if os.path.isfile(written_path) else None
        rep = report2.get(os.path.normpath(rel))
        marker = bool(rep and rep.marker)
        original = read_bytes(os.path.join(REPO, rel))
        old_text, new_text = tree_texts(original, written, marker)
        found = list(rep.problems) if rep else []
        problem = tree_problem(old_text, new_text, marker, written is not None, original)
        if problem:
            found.append(("fail", problem))
        if found:
            problems[rel] = found
        write_bytes(os.path.join(confirm, rel), new_text)
    return problems


def confirm_exceptions(out, bin_path, corpus, includes, rows, jobs, timeout, env, test_timeout_ms=None):
    """Re-run the tool with --keep-counted-borrow on the exception files and the files they include,
    compare the kept-borrow new side of each exception file with the old side, and update their rows
    in place. Returns an error message, or None."""
    excs = [r for r in rows if r["verdict"] == "exception"]
    if not excs:
        return None
    exc_files = [r["file"] for r in excs]
    corpus_set = set(corpus)
    run_files = with_includes(exc_files, includes, lambda p: p in corpus_set)
    print("confirm: %d exception files; the tool also gets the %d files they include"
          % (len(exc_files), len(run_files) - len(exc_files)), file=sys.stderr)
    list_path = os.path.join(out, "confirm.txt")
    write_text(list_path, "".join(p + "\n" for p in run_files))
    tool = run([bin_path, "fix", "--modes", "--pass4", "--keep-counted-borrow",
                "--write-to", os.path.join(out, "new2"), "--files-from", list_path],
               REPO, env, TOOL_TIMEOUT)
    write_bytes(os.path.join(out, "report2.txt"), tool.out)
    write_bytes(os.path.join(out, "report2.err"), tool.err)
    if tool.timed_out:
        return "the confirm run of the fix tool timed out"
    if tool.rc not in (0, 1):
        return ("the confirm run of the fix tool exited %s (see report2.err; this build may "
                "lack --keep-counted-borrow)" % tool.rc)
    report2, _, _ = parse_report(text_of(tool.out))
    problems = build_confirm_tree(out, corpus, run_files, report2)
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
        pending = [pool.submit(confirm_file, k, rel, out, bin_path, timeout, env,
                               problems.get(rel, []), test_timeout_ms)
                   for k, rel in enumerate(exc_files)]
        results = dict(job.result() for job in pending)
    for r in excs:
        verdict = results[r["file"]]
        r["verdict"], r["confirm"] = confirmed_row(verdict)
        extra = ""
        if verdict != "identical":
            own = [reason for _, reason in problems.get(r["file"], [])]
            extra = "; ".join(own) or (
                "still differs with counted borrows kept" if verdict == "FAIL"
                else "unverified (timeouts or gcc failures)")
        r["reason"] = "; ".join(x for x in (r["reason"], "confirm: " + extra if extra else "") if x)
    return None


# ---------------------------------------------------------------- command line

def positive_int(text):
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return value


def positive_float(text):
    value = float(text)
    if value <= 0:
        raise argparse.ArgumentTypeError("must be greater than 0")
    return value


def regex(text):
    try:
        return re.compile(text)
    except re.error as err:
        raise argparse.ArgumentTypeError("bad regular expression: %s" % err)


def parse_args(argv):
    p = argparse.ArgumentParser(
        description="Equivalence check of caiman-proto fix --modes over the .cm corpus (lane 119, C2).")
    p.add_argument("--self-test", action="store_true",
                   help="run the built-in checks (no compiler needed) and exit")
    p.add_argument("--bin", default="prototype/target/release/caiman-proto",
                   help="compiler binary (default: %(default)s)")
    p.add_argument("--out", default="scratch/l119/equiv",
                   help="output directory, inside scratch/ (default: %(default)s)")
    p.add_argument("--jobs", type=positive_int, default=4,
                   help="files checked in parallel (default: %(default)s)")
    p.add_argument("--only", type=regex, metavar="REGEX",
                   help="check only the corpus files whose path matches (re.search)")
    p.add_argument("--limit", type=positive_int,
                   help="check only the first N files after --only")
    p.add_argument("--timeout", type=positive_float, default=30.0,
                   help="seconds per process, gcc included (default: %(default)s)")
    p.add_argument("--test-timeout-ms", type=positive_int, default=None,
                   help="per-unit --timeout-ms passed to caiman-proto test (default: derived from --timeout, > 30000)")
    p.add_argument("--no-confirm", action="store_true",
                   help="skip the --keep-counted-borrow check of the exception files")
    return p.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    if args.self_test:
        return self_test()

    bin_path = os.path.abspath(os.path.join(REPO, args.bin))
    out = os.path.realpath(os.path.join(REPO, args.out))
    scratch = os.path.realpath(os.path.join(REPO, "scratch"))
    if not is_strictly_under(out, scratch):
        return die("--out must be a directory inside %s (got %s)" % (scratch, out))
    if not (os.path.isfile(bin_path) and os.access(bin_path, os.X_OK)):
        return die("compiler not found or not executable: %s (build it: cd prototype && "
                   "cargo build --release)" % bin_path)
    if shutil.which("gcc") is None:
        return die("gcc is not on PATH; the C comparison needs it")

    # --out is deleted only when it is absent or empty, or this harness made it (sentinel file).
    entries = sorted(os.listdir(out)) if os.path.isdir(out) else []
    sentinel_path = os.path.join(out, SENTINEL_NAME)
    sentinel = read_bytes(sentinel_path) if os.path.isfile(sentinel_path) else None
    action = out_action(os.path.lexists(out), os.path.isdir(out), entries, sentinel)
    if action == "refuse":
        return die("--out %s exists, is not empty, and was not made by this harness (no %s file); "
                   "not deleting it" % (out, SENTINEL_NAME))
    if action == "reset":
        shutil.rmtree(out)
    os.makedirs(os.path.join(out, "tmp"), exist_ok=True)
    write_bytes(sentinel_path, SENTINEL_TEXT)
    env = child_env(out)

    listed = run(["git", "ls-files", "-z", "--", "*.cm"], REPO, env, GIT_TIMEOUT)
    if listed.timed_out or listed.rc != 0:
        return die("git ls-files failed in %s" % REPO)
    corpus = sorted(os.fsdecode(p) for p in listed.out.split(b"\0") if p)
    # The harness's own output is never corpus, even if git tracks it (OUT is rebuilt below).
    corpus = [p for p in corpus
              if not is_strictly_under(os.path.realpath(os.path.join(REPO, p)), out)]
    selected = select_files(corpus, args.only, args.limit)
    if not selected:
        return die("no corpus file matches --only and --limit")
    # The tool also gets the files the selected files include (through other files), so that it reports their
    # counted-borrow lines and writes their rewrites into the new tree (with_includes).
    corpus_set = set(corpus)
    corpus_includes = {rel: include_names(read_bytes(os.path.join(REPO, rel))) for rel in corpus}
    first_run = with_includes(selected, corpus_includes, lambda p: p in corpus_set)
    print("corpus: %d .cm files; selected: %d; the tool also gets the %d files they include"
          % (len(corpus), len(selected), len(first_run) - len(selected)), file=sys.stderr)
    files_txt = os.path.join(out, "files.txt")
    write_text(files_txt, "".join(p + "\n" for p in first_run))

    # First pass: the fix tool on the selected files, then the two mirror trees.
    tool = run([bin_path, "fix", "--modes", "--pass4", "--write-to", os.path.join(out, "new"),
                "--files-from", files_txt], REPO, env, TOOL_TIMEOUT)
    write_bytes(os.path.join(out, "report.txt"), tool.out)
    write_bytes(os.path.join(out, "report.err"), tool.err)
    if tool.timed_out:
        return die("the fix tool timed out after %d s" % TOOL_TIMEOUT)
    if tool.rc not in (0, 1):  # 1: some file failed to parse or broke; the report says which
        return die("the fix tool exited %s (see %s)" % (tool.rc, os.path.join(out, "report.err")))
    files, kinds, tool_summary = parse_report(text_of(tool.out))
    changed, tree_problems, includes = build_trees(out, corpus, files)
    # Every mirrored file's includes are checked against the old tree (reported in the summary).
    bad_includes = [rel for rel in corpus
                    if include_problem(rel, includes,
                                       lambda p: os.path.isfile(os.path.join(out, "old", p)))]
    include_lines = ["import check: %d of %d mirrored files reach an import outside their tree%s"
                     % (len(bad_includes), len(corpus),
                        ("; first: " + ", ".join(bad_includes[:5])) if bad_includes else "")]

    total = len(selected)
    rows = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        pending = [pool.submit(check_selected, i, rel, out, bin_path, args.timeout, env,
                               rel in changed, counted_lines(files, rel),
                               included_counted(files, include_closure(
                                   rel, includes, lambda p: p in corpus_set)),
                               problems_for(files, tree_problems, rel), includes, args.test_timeout_ms)
                   for i, rel in enumerate(selected)]
        for done, job in enumerate(concurrent.futures.as_completed(pending), 1):
            rows.append(job.result())
            if done % 100 == 0 or done == total:
                print("progress: %d/%d" % (done, total), file=sys.stderr, flush=True)
    rows.sort(key=lambda r: r["file"])

    # Second pass: confirm the exceptions with the counted borrows kept (skipped by --no-confirm).
    confirm_error = None
    if not args.no_confirm:
        confirm_error = confirm_exceptions(out, bin_path, corpus, includes, rows, args.jobs,
                                           args.timeout, env, args.test_timeout_ms)
    note = confirm_note(rows, args.no_confirm, confirm_error)
    status = exit_status(rows, confirm_error is not None)

    write_text(os.path.join(out, "equiv.tsv"), tsv_text(rows))
    text = summary_text(rows, len(corpus), tool.rc, tool_summary, kinds, note, status, include_lines)
    write_text(os.path.join(out, "summary.txt"), text)
    sys.stdout.write(text)
    if confirm_error:
        print("fix_modes_equiv: error: " + confirm_error, file=sys.stderr)
    return status


# ---------------------------------------------------------------- self-test

def expect(got, want, label):
    """Self-test helper: stop with a message when got is not want."""
    if got != want:
        raise SystemExit("self-test failed: %s: got %r, want %r" % (label, got, want))


def self_test():
    """Assertions on the pure functions, with small synthetic inputs. No compiler, git or files."""
    # Tool report: edit, review, pass4 and summary lines, then skip, error and broken lines.
    counted_line = "review a/b.cm:7: counted-borrow `c` of `take`: borrow Link -> Link (a copy)"
    report = "\n".join([
        "edit a/b.cm:1: marker `// modes: new`",
        "edit a/b.cm:5: pass1 borrow `c: borrow Bytes` -> `c: Bytes`",
        counted_line,
        "pass4 a/b.cm:9: own b of f is never moved or mutated (drop candidate)",
        "edit x/y.cm:3: pass2 own `b: Bytes` -> `own b: Bytes`",
        "review x/y.cm:4: type-change `own x: unique T` kept",
        "skip s/t.cm: includes not handled yet",
        "error e/r.cm: the planner failed",
        "broken k/p.cm:4: error[E1401]: type mismatch at line 4",
        "summary: files 5, parsed 4, changed 2, edits 3",
    ]) + "\n"
    files, kinds, summary = parse_report(report)
    expect(sorted(files), ["a/b.cm", "e/r.cm", "k/p.cm", "s/t.cm", "x/y.cm"], "report: files")
    ab, xy = files["a/b.cm"], files["x/y.cm"]
    expect((ab.edits, ab.marker, ab.pass4), (2, True, 1), "report: a/b.cm edits, marker, pass4")
    expect(ab.counted_borrow_lines(), [counted_line], "report: counted-borrow line")
    expect((xy.edits, xy.marker, xy.counted_borrow_lines()), (1, False, []), "report: x/y.cm")
    expect(kinds["edit"], 3, "report: edit line count")
    expect(summary, "summary: files 5, parsed 4, changed 2, edits 3", "report: summary line")
    expect(ab.problems, [], "report: a clean file has no problems")
    expect(files["s/t.cm"].problems,
           [("unverified", "skipped by the tool: includes not handled yet")], "report: skip line")
    expect(files["e/r.cm"].problems, [("fail", "tool error: the planner failed")], "report: error line")
    expect(files["k/p.cm"].problems,
           [("fail", "broken at line 4: error[E1401]: type mismatch at line 4")], "report: broken line")
    expect(problems_for(files, {"x/y.cm": "tree says no"}, "x/y.cm"),
           [("fail", "tree says no")], "report: tree problem joins the tool's")

    # Tool problems reach the verdict.
    expect(file_verdict("same", "same", "n/a", "c-identical", False, [("unverified", "skipped")]),
           "unverified", "verdict: a skipped file is unverified")
    expect(file_verdict("same", "same", "n/a", "c-identical", False, [("fail", "tool error: x")]),
           "FAIL", "verdict: a tool error is FAIL")
    expect(file_verdict("same", "same", "n/a", "c-identical", True, [("fail", "broken at line 4: x")]),
           "FAIL", "verdict: a broken file is FAIL even with a counted-borrow line")
    expect(file_verdict("same", "differs", "n/a", "n/a", True, [("unverified", "skipped")]),
           "exception", "verdict: a difference with a review line is an exception")
    expect(file_verdict("same", "n/a", "n/a", "n/a", False,
                        [("unverified", 'import outside tree: "x.cm" in a.cm')]),
           "unverified", "verdict: import outside tree is unverified")
    expect(exit_status([{"verdict": "FAIL"}], False), 1, "exit: a FAIL is 1")
    expect(exit_status([{"verdict": "FAIL"}], True), 1, "exit: a FAIL beats a harness error")
    expect(exit_status([{"verdict": "identical"}], True), 2, "exit: a harness error is 2")
    expect(exit_status([{"verdict": "unverified"}, {"verdict": "identical"}], False), 3,
           "exit: unverified with no FAIL is 3")
    expect(exit_status([{"verdict": "exception"}, {"verdict": "identical"}], False), 0,
           "exit: exceptions alone are 0")

    # Diagnostics: the line number need not be at the end of the line.
    stderr = ("error[E0202]: use of moved value `b` at line 6\n"
              "note: a hint at line 9\n"
              "error: unexpected token at line 3\n")
    expect(parse_diagnostics(stderr), [("E0202", 6), ("parse", 3)], "diagnostics: codes and parse")
    expect(parse_diagnostics("error[E0102]: `u` is used after it was moved (moved at line 12) at line 13\n"),
           [("E0102", 13)], "diagnostics: the last `at line` is the diagnostic's line")
    expect(parse_diagnostics("error: parse error at line 2: unexpected token\n"), [("parse", 2)],
           "diagnostics: parse error with the line in the middle")

    # Compile status: each stderr line is checked; a failure without diagnostics gets a key.
    expect(classify_compile(0, False, ""), ("ok", [], None), "compile: ok")
    expect(classify_compile(1, False, "cgen: unsupported: a program without `main`\n"),
           ("nomain", [], None), "compile: nomain")
    expect(classify_compile(1, False, "cgen: unsupported: closures\n"),
           ("unsupported", [], None), "compile: unsupported")
    expect(classify_compile(1, False, "warning[W0001]: unused x\ncgen: unsupported: a program "
                                      "without `main`\n", "/t/old"),
           ("nomain", [], None), "compile: nomain after a warning line")
    expect(classify_compile(1, False, "warning[W0002]: x\ncgen: unsupported: closures\n", "/t/old"),
           ("unsupported", [], None), "compile: unsupported after a warning line")
    expect(classify_compile(1, False, "error[E0202]: use of moved value `b` at line 6\n"),
           ("fail", [("E0202", 6)], None), "compile: fail with a code")
    expect(classify_compile(1, False, "error: parse error at line 2: unexpected\n", "/t/old"),
           ("fail", [("parse", 2)], None), "compile: parse error")
    expect(classify_compile(None, True, ""), ("timeout", [], None), "compile: timeout")
    old_key = classify_compile(1, False, "boom /t/old/a.cm failed\n", "/t/old")
    new_key = classify_compile(1, False, "boom /t/new/a.cm failed\n", "/t/new")
    expect(old_key, ("fail", [], (1, "boom /a.cm failed")), "compile: key with the tree root removed")
    expect(compile_part(old_key, new_key), "same", "compile: same failure from both trees")
    expect(compile_part(old_key, classify_compile(1, False, "other\n", "/t/new")), "differs",
           "compile: different failure without diagnostics")
    expect(compile_part(("fail", [], None), ("fail", [], None)), "differs",
           "compile: failures with no key never match")
    expect(compile_part(("ok", [], None), ("ok", [], None)), "same", "compile part: same")
    expect(compile_part(("fail", [("E0202", 6)], None), ("fail", [("E0202", 6), ("parse", 9)], None)),
           "differs", "compile part: first code same, a later diagnostic added")
    expect(compile_part(("fail", [("E0203", 4), ("E0115", 10)], None), ("fail", [("E0203", 4), ("E0201", 10)], None)),
           "differs", "compile part: first code same, a later code changed")
    expect(compile_part(("fail", [("E0203", 4), ("E0115", 10)], None), ("fail", [("E0203", 4), ("E0115", 10)], None)),
           "same", "compile part: every diagnostic the same")
    expect(compile_part(("fail", [("E0202", 6)], None), ("fail", [("E0202", 7)], None)),
           "differs", "compile part: line differs")
    expect(compile_part(("ok", [], None), ("fail", [("parse", 3)], None)), "differs",
           "compile part: status differs")
    expect(compile_part(("timeout", [], None), ("timeout", [], None)), "timeout-both",
           "compile part: timeouts")

    # Trees: line numbers, the marker, and the line-count and marker assertions.
    original = b"fn g(b: borrow Bytes): Int { 0 }\n"
    written = b"// modes: new\nfn g(b: Bytes): Int { 0 }\n"
    old, new = tree_texts(original, written, True)
    expect(old, b"//\nfn g(b: borrow Bytes): Int { 0 }\n", "tree: old side")
    expect(new, written, "tree: marker case keeps the written file")
    expect(old.splitlines()[1], original.splitlines()[0], "tree: old keeps line numbers")
    expect(new.splitlines()[1].startswith(b"fn g"), True, "tree: new keeps line numbers")
    expect(tree_problem(old, new, True, True), None, "tree: a good marker case has no problem")
    expect(tree_texts(b"x\n", b"y\n", False)[1], b"//\ny\n", "tree: written without marker")
    expect(tree_problem(b"//\nx\n", b"//\ny\n", False, True), None, "tree: same line count is fine")
    expect(tree_texts(b"x\n", None, False)[1], b"//\nx\n", "tree: not written")
    old2, new2 = tree_texts(b"x\n", None, True)
    expect(tree_problem(old2, new2, True, False),
           "the report has a marker edit but the tool wrote no file",
           "tree: a marker edit with no file is a problem")
    expect(tree_problem(b"//\nA\nB\n", b"//\nA\n", False, True),
           "new side has 2 lines, old side has 3", "tree: a changed line count is a problem")
    expect(tree_problem(b"//\nA\n", b"//\nA\n", True, True),
           "the marker case does not have the `// modes: new` line at line 1",
           "tree: a marker case without the marker line is a problem")

    # Trees under a `//` first line (lane 300): the marker and the extra line are line 2.
    original = b"// expect: 3\nfn g(b: borrow Bytes): Int { 0 }\n"
    written = b"// expect: 3\n// modes: new\nfn g(b: Bytes): Int { 0 }\n"
    old, new = tree_texts(original, written, True)
    expect(old, b"// expect: 3\n//\nfn g(b: borrow Bytes): Int { 0 }\n", "tree: header, old side")
    expect(new, written, "tree: header, the marker case keeps the written file")
    expect(tree_problem(old, new, True, True, original), None, "tree: header, a good marker case")
    expect(tree_problem(old, b"// modes: new\n// expect: 3\nfn g(b: Bytes): Int { 0 }\n", True, True, original),
           "the marker case does not have the `// modes: new` line at line 2",
           "tree: header, a marker on line 1 is a problem")
    expect(tree_texts(original, b"// expect: 3\nfn g(b: Bytes): Int { 0 }\n", False)[1],
           b"// expect: 3\n//\nfn g(b: Bytes): Int { 0 }\n", "tree: header, written without marker")
    expect(tree_texts(original, None, False)[1], b"// expect: 3\n//\nfn g(b: borrow Bytes): Int { 0 }\n",
           "tree: header, not written")
    expect(extra_offset(b"x\n"), 0, "tree: code first line puts the extra line on line 1")
    expect(extra_offset(b"\n// c\n"), 0, "tree: a blank first line is no comment")
    expect(extra_offset(b"  // c\nx\n"), 7, "tree: an indented comment is a comment")
    expect(insert_line(b"// c", PREFIX, extra_offset(b"// c")), b"// c\n//\n", "tree: a one-line comment")

    # Interpreter and tests: durations removed; one-sided timeouts differ.
    ok_run = Run(0, b"1\n", b"", False)
    expect(compare_interp(None, None), "n/a", "interp: not run")
    expect(compare_interp(ok_run, Run(0, b"1\n", b"", False)), "same", "interp: same")
    expect(compare_interp(ok_run, Run(0, b"2\n", b"", False)), "differs", "interp: stdout")
    expect(compare_interp(ok_run, Run(None, b"", b"", True)), "differs", "interp: one timed out")
    expect(compare_interp(Run(None, b"", b"", True), Run(None, b"", b"", True)),
           "timeout-both", "interp: both timed out")
    expect(strip_durations("test result: ok. 44 passed; 0 failed; 0 todo; 0 errors; 0 engine "
                           "diffs; 44 units, engines interp+c (cc -O0), 5.84s, 384 allocs (C)"),
           "test result: ok. 44 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 44 units, "
           "engines interp+c (cc -O0), Ns, 384 allocs (C)", "durations: 5.84s")
    expect(strip_durations("took 12s, then 0.5s; 3 seconds, 2 passed"),
           "took Ns, then Ns; 3 seconds, 2 passed", "durations: 12s and 0.5s, others untouched")
    t_old = Run(0, b"test result: ok. 44 passed; 5.84s, 384 allocs (C)\n", b"", False)
    t_new = Run(0, b"test result: ok. 44 passed; 6.01s, 384 allocs (C)\n", b"", False)
    expect(compare_tests(t_old, t_new), "same", "tests: durations ignored")
    t_a = Run(1, b"error: bad at /w/old/f.cm line 3\n", b"", False)
    t_b = Run(1, b"error: bad at /w/new/f.cm line 3\n", b"", False)
    expect(compare_tests(t_a, t_b, "/w/old", "/w/new"), "same", "tests: each side's own directory ignored")
    expect(compare_tests(t_a, t_b), "differs", "tests: directories compared when the roots are not given")
    expect(compare_tests(t_old, Run(0, b"test result: FAILED. 43 passed; 6.01s\n", b"", False)),
           "differs", "tests: result differs")
    expect(compare_tests(None, None), "n/a", "tests: not run")
    # B-1477: unit timeouts from caiman-proto test (`N timeouts`) on both sides are timeout-both, not differs.
    u_to_old = Run(1, b"test result: FAILED. 10 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 13 units, engines interp+c (cc -O0), 91.20s, 3 timeouts\n", b"", False)
    u_to_new = Run(1, b"test result: FAILED. 10 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 12 units, engines interp+c (cc -O0), 61.10s, 2 timeouts\n", b"", False)
    expect(compare_tests(u_to_old, u_to_new), "timeout-both", "tests: unit timeouts on both sides are timeout-both")
    expect(file_verdict("same", "same", compare_tests(u_to_old, u_to_new), "c-identical", False),
           "unverified", "verdict: unit timeout-both is unverified, not FAIL")
    expect(unit_timeout_ms(30.0) > 30000, True, "test timeout-ms exceeds default 30000 ms")
    expect(unit_timeout_ms(120.0) > unit_timeout_ms(30.0), True, "test timeout-ms scales with --timeout")
    expect(has_test_items(b'fn main() {}\ntest "adds" {\n'), True, "test items: test line")
    expect(has_test_items(b"  examples x\n"), True, "test items: examples line")
    expect(has_test_items(b"bench m {\n}\n"), False, "test items: a bench-only file (NO UNITS in the runner, B-1776)")
    expect(has_test_items(b'bench m {\n}\ntest "x" {\n}\n'), True, "test items: a test line and a bench line")
    expect(has_test_items(b"fn contest() {}\n"), False, "test items: no match")
    expect(has_test_items(b'let s = "test "\n'), False, "test items: word in a string")

    # Sanitizers: the sorted SUMMARY lines, with the run's own paths removed, on both sides.
    old_err = ("==1==ERROR: AddressSanitizer: heap-buffer-overflow on address 0x1\n"
               "/w/c/3/old/old.c:5:3: runtime error: signed integer overflow\n"
               "SUMMARY: AddressSanitizer: heap-buffer-overflow /w/c/3/old/old.c:12 in f\n")
    new_err = old_err.replace("/w/c/3/old", "/w/c/3/new").replace("old.c", "new.c")
    s_old = sanitizer_summary(old_err, "/w/c/3/old", "old")
    s_new = sanitizer_summary(new_err, "/w/c/3/new", "new")
    expect(s_old, tuple(sorted([
        "prog.c:5:3: runtime error: signed integer overflow",
        "SUMMARY: AddressSanitizer: heap-buffer-overflow prog.c:12 in f"])),
        "sanitizer: summary lines with the run's paths removed")
    expect(s_old == s_new, True, "sanitizer: the same finding on both sides")
    build_old = ("SUMMARY: AddressSanitizer: heap-buffer-overflow "
                 "(/w/c/3/old/old.bin+0x1238) (BuildId: ab12) in main")
    build_new = ("SUMMARY: AddressSanitizer: heap-buffer-overflow "
                 "(/w/c/3/new/new.bin+0x99) (BuildId: cd34) in main")
    expect(sanitizer_summary(build_old, "/w/c/3/old", "old"),
           ("SUMMARY: AddressSanitizer: heap-buffer-overflow (prog.bin+0xN) in main",),
           "sanitizer: build id and offsets are normalised")
    expect(sanitizer_summary(build_old, "/w/c/3/old", "old"),
           sanitizer_summary(build_new, "/w/c/3/new", "new"),
           "sanitizer: build ids and offsets do not make a difference")
    expect(sanitizer_summary("/w/c/3/old/old.c:4:71: runtime error: store to address 0x7bc8fb",
                             "/w/c/3/old", "old"),
           ("prog.c:4:71: runtime error: store to address 0xN",),
           "sanitizer: runtime error lines are normalised")
    expect(sanitizer_summary("/w/c/3/old/old.c:4:71: runtime error: store to address 0x7bc8fb",
                             "/w/c/3/old", "old"),
           sanitizer_summary("/w/c/3/new/new.c:4:71: runtime error: store to address 0x7b419b",
                             "/w/c/3/new", "new"),
           "sanitizer: heap addresses do not make a difference")
    clean = CRun("ran", 0, b"a\n", ())
    expect(compare_c(clean, CRun("ran", 0, b"a\n", ())), "same", "C: same")
    expect(compare_c(CRun("ran", 0, b"a\n", s_old), CRun("ran", 0, b"a\n", s_new)), "same",
           "C: the same sanitizer finding on both sides is the same")
    expect(compare_c(clean, CRun("ran", 0, b"a\n", s_new)), "sanitizer",
           "C: a sanitizer finding on the new side only is a difference")
    expect(compare_c(CRun("ran", 0, b"a\n", s_old), clean), "sanitizer",
           "C: a finding on the old side only is a difference")
    expect(compare_c(clean, CRun("ran", 1, b"a\n", ())), "differs", "C: exit code")
    expect(compare_c(CRun("nobin", None, None, ()), CRun("nobin", None, None, ())),
           "gcc-fail-both", "C: gcc failed on both sides")

    # Verdicts from parts; confirm rows; the exception rule and the review line.
    expect(file_verdict("same", "same", "n/a", "c-identical", False), "identical", "verdict: same")
    expect(file_verdict("same", "n/a", "n/a", "n/a", False), "identical",
           "verdict: compile-fail the same on both sides")
    expect(file_verdict("same", "differs", "n/a", "n/a", False), "FAIL",
           "verdict: differs with no review line")
    expect(file_verdict("same", "n/a", "differs", "n/a", False), "FAIL", "verdict: tests differ")
    expect(file_verdict("same", "differs", "n/a", "n/a", True), "exception",
           "verdict: differs with a counted-borrow line")
    expect(file_verdict("same", "n/a", "n/a", "sanitizer", False), "FAIL",
           "verdict: sanitizer difference")
    expect(file_verdict("timeout-both", "n/a", "n/a", "n/a", False), "unverified",
           "verdict: both timed out")
    expect(file_verdict("same", "differs", "n/a", "n/a", bool(ab.counted_borrow_lines())),
           "exception", "verdict: a/b.cm excused by its own review line")
    expect(file_verdict("same", "differs", "n/a", "n/a", bool(xy.counted_borrow_lines())),
           "FAIL", "verdict: x/y.cm has no counted-borrow line")
    expect(confirmed_row("identical"), ("exception", "confirmed"),
           "confirm: identical once the borrows are kept")
    expect(confirmed_row("FAIL"), ("FAIL", "still-differs"), "confirm: still differs")
    expect(confirmed_row("unverified"), ("unverified", "unverified"),
           "confirm: an unverified confirm run is not an exception")

    # Each side's C runs in its own directory.
    expect(side_work_dir("/x/c/3", "old"), "/x/c/3/old", "C dirs: old side")
    expect(side_work_dir("/x/c/3", "new"), "/x/c/3/new", "C dirs: new side")
    expect(side_work_dir("/x/c/3", "old") != side_work_dir("/x/c/3", "new"), True,
           "C dirs: the two sides are separate")

    # Every child process gets TMPDIR inside OUT.
    expect(child_env("/o/scratch/x")["TMPDIR"], "/o/scratch/x/tmp", "env: TMPDIR is OUT/tmp")
    expect(child_env("/o/scratch/x", CAIMAN_TRACE="on")["CAIMAN_TRACE"], "on",
           "env: extra variables are kept")

    # --out: only absent, empty, or harness-made directories are reset.
    expect(out_action(False, False, [], None), "create", "out: absent")
    expect(out_action(True, False, [], None), "refuse", "out: a plain file is refused")
    expect(out_action(True, True, [], None), "create", "out: empty directory")
    expect(out_action(True, True, ["notes.txt"], None), "refuse", "out: other files are refused")
    expect(out_action(True, True, ["notes.txt", SENTINEL_NAME], SENTINEL_TEXT), "reset",
           "out: a directory with the sentinel is reset")
    expect(out_action(True, True, [SENTINEL_NAME], b"someone else's file\n"), "refuse",
           "out: a sentinel with other text is refused")

    # Includes: names as the front end reads them; resolution inside the tree only.
    expect(include_names(b'import std.data;\n  import a;\nimport x.y ;\nimport bad..z;\ninclude "old.cm";\nfn main() {}\n'),
           ["std/data.cm", "a.cm", "x/y.cm"], "import: names as the loader reads them")
    tree = {"std/data.cm", "lib/util.cm", "a/b/c.cm"}

    def is_file(path):
        return path in tree

    expect(resolve_include(is_file, "a/b/c.cm", "std/data.cm"), "std/data.cm",
           "import: found at the tree root")
    expect(resolve_include(is_file, "a/b/c.cm", "missing.cm"), None, "import: not found")
    expect(resolve_include(is_file, "a/b/c.cm", "../../outside.cm"), None,
           "import: never leaves the tree")
    expect(resolve_include(is_file, "a/b/c.cm", "/etc/passwd"), None,
           "import: an absolute name is not in the tree")
    includes = {"a/b/c.cm": ["std/data.cm"], "std/data.cm": ["nowhere.cm"], "lib/util.cm": []}
    expect(include_problem("a/b/c.cm", includes, is_file),
           'import outside tree: "nowhere.cm" in std/data.cm',
           "import: a bad include reached through another file")
    expect(include_problem("lib/util.cm", includes, is_file), None,
           "import: a file with no bad includes is fine")
    expect(include_problem("a/b/c.cm", {"a/b/c.cm": ["x.cm"]}, is_file),
           'import outside tree: "x.cm" in a/b/c.cm', "import: a direct bad include")

    # Paths and file selection.
    expect(is_strictly_under("/r/scratch/l119/equiv", "/r/scratch"), True, "path: inside scratch")
    expect(is_strictly_under("/r/scratch", "/r/scratch"), False, "path: scratch itself")
    expect(is_strictly_under("/r/scratch2/x", "/r/scratch"), False, "path: sibling prefix")
    expect(is_strictly_under("/r/src", "/r/scratch"), False, "path: outside")
    corpus_t = ["a/x.cm", "b/y.cm", "a/z.cm"]
    expect(select_files(corpus_t), corpus_t, "select: no filter")
    expect(select_files(corpus_t, re.compile("^a/"), 1), ["a/x.cm"], "select: --only then --limit")
    expect(select_files(corpus_t, re.compile("y"), None), ["b/y.cm"], "select: re.search")
    print("self-test: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
