#!/usr/bin/env python3
"""Migrate the negative (rejects) tests of prototype/src/rule_tests.rs and is_tests.rs to compile-fail .cm files.

Only the simple shape is handled. A `#[test] fn NAME() { ... }` is converted when its body:
  - builds its source from string literals, `let src = ...;` bindings, `format!` of literals and known consts
    (`const X: &str = ...;` items of the same file), or a one-argument wrapper helper (such as `prog(body)` in
    is_tests.rs) applied to one of those; and
  - ends with `rejects(SRC, "Exxxx")` as its last statement.
Rust string escapes are decoded (\\n \\t \\r \\\\ \\" \\' \\0 and backslash-newline continuation). Any other test that
calls `rejects` is printed as `skipped: NAME: reason`. Tests that do not call `rejects` are not negative and are not
reported.

For each converted test the script writes prototype/tests/testing/compile/rules/NAME.cm with the header
`// expect: compile Exxxx` and `// Converted from FILE: NAME (lane 040)`, followed by the source. It runs
caiman-proto on the file, takes the line N of the `error[Exxxx] ... at line N` message with the expected code, and
inserts `//  ^ Exxxx` right after line N. If the expected code is not reported the file is deleted and
`verdict differs: NAME` is printed. The written file is then checked with `caiman-proto test FILE`; a failing runner
check also deletes it. Converted tests get a row in prototype/tests/testing/rules/MAPPING_040.tsv.

Tests whose name is already in column 1 of MAPPING.tsv (or MAPPING_040.tsv) or whose .cm file already exists are
skipped, so repeated runs with --limit take the next batch.

Usage (from the repository root or anywhere):
  python3 tools/rule_migrate.py [--limit N] [--dry-run]
"""

import argparse
import re
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROTO = ROOT / "prototype"
BIN = PROTO / "target" / "release" / "caiman-proto"
SRC_FILES = [PROTO / "src" / "rule_tests.rs", PROTO / "src" / "is_tests.rs"]
RULES_DIR = PROTO / "tests" / "testing" / "rules"
CM_DIR = PROTO / "tests" / "testing" / "compile" / "rules"
MAPPING = RULES_DIR / "MAPPING.tsv"
MAPPING_NEW = RULES_DIR / "MAPPING_040.tsv"
MAPPING_HEADER = "rust_test_name\trust_verdict\tcm_file\trunner_verdict\trust_lines\tcm_lines"

CODE_RE = re.compile(r"^E\d{4}$")
DIAG_RE = re.compile(r"error\[(E\d+)\][^\n]* at line (\d+)")
RUNNER_OK = "test result: ok"


class Unsupported(Exception):
    """The test, or a const or helper it uses, is outside the simple shape. The message is the skip reason."""


# ----- literals -------------------------------------------------------------------------------------------

_SIMPLE_ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "\\": "\\", '"': '"', "'": "'", "0": "\0"}


def decode_rust_string(raw):
    """Decode the text between the quotes of a non-raw Rust string literal.

    Handles \\n \\t \\r \\\\ \\" \\' \\0 and backslash-newline, which drops the newline and the leading
    whitespace of the next line. Any other escape raises Unsupported.
    """
    out = []
    i, n = 0, len(raw)
    while i < n:
        c = raw[i]
        if c != "\\":
            out.append(c)
            i += 1
            continue
        if i + 1 >= n:
            raise Unsupported("dangling backslash in string")
        d = raw[i + 1]
        if d in _SIMPLE_ESCAPES:
            out.append(_SIMPLE_ESCAPES[d])
            i += 2
        elif d in "\r\n":
            j = raw.find("\n", i + 1)
            if j < 0:
                raise Unsupported("bad line continuation")
            j += 1
            while j < n and raw[j] in " \t\r\n":
                j += 1
            i = j
        else:
            raise Unsupported(f"string escape \\{d}")
    return "".join(out)


def format_string(fmt, values):
    """Apply Rust format! to a decoded format string. Only `{}` and `{{` / `}}` are supported."""
    out = []
    i, k, n = 0, 0, len(fmt)
    while i < n:
        c = fmt[i]
        if c == "{":
            if fmt.startswith("{{", i):
                out.append("{")
                i += 2
            elif fmt.startswith("{}", i):
                if k >= len(values):
                    raise Unsupported("format! has more {} than arguments")
                out.append(values[k])
                k += 1
                i += 2
            else:
                raise Unsupported("format! placeholder other than {}")
        elif c == "}":
            if not fmt.startswith("}}", i):
                raise Unsupported("format! stray }")
            out.append("}")
            i += 2
        else:
            out.append(c)
            i += 1
    if k != len(values):
        raise Unsupported("format! has more arguments than {}")
    return "".join(out)


# ----- lexer ----------------------------------------------------------------------------------------------

TOKEN_RE = re.compile(
    r"""
      (?P<ws>\s+)
    | (?P<lc>//[^\n]*)
    | (?P<bc>/\*.*?\*/)
    | (?P<raw>r(?P<h>\#*)"(?P<rawbody>.*?)"(?P=h))
    | (?P<str>"(?:[^"\\]|\\.)*")
    | (?P<chr>'(?:[^'\\\n]|\\[^\n]*?)')
    | (?P<life>'[A-Za-z_]\w*)
    | (?P<id>[A-Za-z_]\w*)
    | (?P<num>\d\w*)
    | (?P<p2>::|->|=>|==|!=|<=|>=|&&|\|\||\.\.)
    | (?P<p1>\S)
    """,
    re.S | re.X,
)


class Tok:
    __slots__ = ("kind", "text", "value", "line")

    def __init__(self, kind, text, value, line):
        self.kind = kind    # IDENT, STR, CHR, LIFE, NUM or PUNCT
        self.text = text    # identifier or punctuation text; "<str>" for string literals
        self.value = value  # decoded string value for STR (or an Unsupported instance); None otherwise
        self.line = line


def lex(text):
    toks = []
    pos, line = 0, 1
    while pos < len(text):
        m = TOKEN_RE.match(text, pos)
        if m is None:
            raise Unsupported("lexer failed")
        kind = m.lastgroup
        if kind == "h":
            kind = "raw"
        span = m.group(0)
        if kind in ("ws", "lc", "bc"):
            pass
        elif kind == "raw" or m.group("raw") is not None:
            toks.append(Tok("STR", "<str>", m.group("rawbody"), line))
        elif kind == "str":
            try:
                value = decode_rust_string(span[1:-1])
            except Unsupported as e:
                value = e
            toks.append(Tok("STR", "<str>", value, line))
        elif kind == "chr":
            toks.append(Tok("CHR", "<chr>", None, line))
        elif kind == "life":
            toks.append(Tok("LIFE", span, None, line))
        elif kind == "id":
            toks.append(Tok("IDENT", span, None, line))
        elif kind == "num":
            toks.append(Tok("NUM", span, None, line))
        else:
            toks.append(Tok("PUNCT", span, None, line))
        line += span.count("\n")
        pos = m.end()
    return toks


def match_close(toks, open_idx, open_ch, close_ch):
    """Index of the token closing the bracket at open_idx."""
    depth = 0
    for k in range(open_idx, len(toks)):
        if toks[k].kind != "PUNCT":
            continue
        if toks[k].text == open_ch:
            depth += 1
        elif toks[k].text == close_ch:
            depth -= 1
            if depth == 0:
                return k
    raise Unsupported(f"unbalanced `{open_ch}`")


def split_args(toks, start, end):
    """Split toks[start:end] at top-level commas. A trailing comma is allowed."""
    parts, cur, depth = [], [], 0
    for t in toks[start:end]:
        if t.kind == "PUNCT" and t.text in "([{":
            depth += 1
        elif t.kind == "PUNCT" and t.text in ")]}":
            depth -= 1
        if t.kind == "PUNCT" and t.text == "," and depth == 0:
            parts.append(cur)
            cur = []
        else:
            cur.append(t)
    if cur:
        parts.append(cur)
    return parts


# ----- file model and evaluation ---------------------------------------------------------------------------

class TestFn:
    def __init__(self, name, body, start_line, end_line, problem=None):
        self.name = name
        self.body = body          # list of Tok, or None when problem is set
        self.start_line = start_line
        self.end_line = end_line
        self.problem = problem


class FileInfo:
    def __init__(self, text):
        self.toks = lex(text)
        self.tests = []
        self.consts = {}          # name -> list of Tok
        self.fns = {}             # name -> (param names, body Toks)
        self._cache = {}
        self._scan()
        self.wrapper = self._find_wrapper()

    def _scan(self):
        t = self.toks
        i, n = 0, len(t)
        while i < n:
            if (i + 4 < n and t[i].text == "#" and t[i + 1].text == "[" and t[i + 2].text == "test"
                    and t[i + 3].text == "]" and t[i + 4].text == "fn"):
                try:
                    name = t[i + 5].text
                    if not (t[i + 6].text == "(" and t[i + 7].text == ")" and t[i + 8].text == "{"):
                        raise Unsupported("unusual test signature")
                    end = match_close(t, i + 8, "{", "}")
                    self.tests.append(TestFn(name, t[i + 9:end], t[i].line, t[end].line))
                    i = end + 1
                except (Unsupported, IndexError) as e:
                    reason = str(e) if isinstance(e, Unsupported) else "unusual test signature"
                    self.tests.append(TestFn(t[i + 5].text if i + 5 < n else "?", None, t[i].line, t[i].line, reason))
                    i += 5
                continue
            if i + 2 < n and t[i].text == "const" and t[i + 1].kind == "IDENT" and t[i + 2].text == ":":
                j = i + 3
                while j < n and t[j].text != "=":
                    j += 1
                k = j + 1
                while k < n and t[k].text != ";":
                    k += 1
                self.consts[t[i + 1].text] = t[j + 1:k]
                i = k + 1
                continue
            if i + 2 < n and t[i].text == "fn" and t[i + 1].kind == "IDENT" and t[i + 2].text == "(":
                close = match_close(t, i + 2, "(", ")")
                params = [t[k].text for k in range(i + 3, close) if t[k].kind == "IDENT" and t[k + 1].text == ":"]
                brace = close + 1
                while brace < n and t[brace].text != "{":
                    brace += 1
                end = match_close(t, brace, "{", "}")
                self.fns[t[i + 1].text] = (params, t[brace + 1:end])
                i = end + 1
                continue
            i += 1

    def _find_wrapper(self):
        """The helper `rejects` passes its source through: None, or the name of a one-argument wrapper fn."""
        if "rejects" not in self.fns:
            return None
        body = self.fns["rejects"][1]
        for k, t in enumerate(body):
            if t.kind == "IDENT" and t.text == "front_end" and k + 2 < len(body) and body[k + 1].text == "(":
                j = k + 2
                if body[j].text == "&":
                    j += 1
                if j + 3 < len(body) and body[j + 1].text == "(" and body[j + 3].text == ")":
                    return body[j].text
                return None
        raise Unsupported("rejects helper has no front_end call")

    def const(self, name):
        if name in self._cache:
            value = self._cache[name]
            if isinstance(value, Unsupported):
                raise value
            return value
        if name not in self.consts:
            raise Unsupported(f"unknown name `{name}`")
        self._cache[name] = Unsupported(f"const `{name}` is cyclic")
        try:
            value = self.eval_full(self.consts[name], {})
        except Unsupported as e:
            self._cache[name] = e
            raise
        self._cache[name] = value
        return value

    def eval_full(self, toks, env):
        value, end = self.eval_expr(toks, 0, env)
        if end != len(toks):
            raise Unsupported(f"trailing tokens near `{toks[end].text}`")
        return value

    def eval_expr(self, toks, p, env):
        """Evaluate the expression starting at toks[p]. Returns (value, index after the expression)."""
        if p >= len(toks):
            raise Unsupported("expected an expression")
        t = toks[p]
        if t.text == "&":
            return self.eval_expr(toks, p + 1, env)
        if t.kind == "STR":
            if isinstance(t.value, Unsupported):
                raise t.value
            return t.value, p + 1
        if t.kind != "IDENT":
            raise Unsupported(f"expression starting with `{t.text}`")
        nxt = toks[p + 1].text if p + 1 < len(toks) else ""
        if nxt == "!":
            if t.text != "format" or toks[p + 2].text != "(":
                raise Unsupported(f"macro `{t.text}!`")
            close = match_close(toks, p + 2, "(", ")")
            args = split_args(toks, p + 3, close)
            if not args or len(args[0]) != 1 or args[0][0].kind != "STR":
                raise Unsupported("format! without a literal format string")
            fmt = args[0][0].value
            if isinstance(fmt, Unsupported):
                raise fmt
            values = [self.eval_full(a, env) for a in args[1:]]
            return format_string(fmt, values), close + 1
        if nxt == "(":
            if t.text not in self.fns:
                raise Unsupported(f"call to `{t.text}`")
            params, body = self.fns[t.text]
            close = match_close(toks, p + 1, "(", ")")
            args = split_args(toks, p + 2, close)
            if len(params) != 1 or len(args) != 1:
                raise Unsupported(f"helper `{t.text}` is not one-argument")
            arg = self.eval_full(args[0], env)
            return self.eval_full(body, {params[0]: arg}), close + 1
        if t.text in env:
            value = env[t.text]
            if isinstance(value, Unsupported):
                raise value
            return value, p + 1
        return self.const(t.text), p + 1

    def wrap(self, source):
        if self.wrapper is None:
            return source
        params, body = self.fns[self.wrapper]
        if len(params) != 1:
            raise Unsupported("wrapper helper is not one-argument")
        return self.eval_full(body, {params[0]: source})

    def parse_test(self, body):
        """(source, code) for a simple negative test, None when the test never calls rejects, else Unsupported."""
        if not any(t.kind == "IDENT" and t.text == "rejects" for t in body):
            return None
        env = {}
        p = 0
        while p < len(body):
            t = body[p]
            if t.text == "let" and t.kind == "IDENT":
                if p + 2 >= len(body) or body[p + 1].kind != "IDENT" or body[p + 2].text != "=":
                    raise Unsupported("let with a pattern or a type")
                end = p + 3
                depth = 0
                while end < len(body) and not (depth == 0 and body[end].text == ";"):
                    if body[end].kind == "PUNCT" and body[end].text in "([{":
                        depth += 1
                    elif body[end].kind == "PUNCT" and body[end].text in ")]}":
                        depth -= 1
                    end += 1
                try:
                    env[body[p + 1].text] = self.eval_full(body[p + 3:end], env)
                except Unsupported as e:
                    env[body[p + 1].text] = e
                p = end + 1
                continue
            if t.kind == "IDENT" and t.text == "rejects" and p + 1 < len(body) and body[p + 1].text == "(":
                close = match_close(body, p + 1, "(", ")")
                rest = body[close + 1:]
                if rest and rest[0].text == ";":
                    rest = rest[1:]
                if rest:
                    raise Unsupported("statements after rejects")
                args = split_args(body, p + 2, close)
                if len(args) != 2:
                    raise Unsupported("rejects arity")
                if len(args[1]) != 1 or args[1][0].kind != "STR":
                    raise Unsupported("rejects code is not a literal")
                code = args[1][0].value
                if isinstance(code, Unsupported):
                    raise code
                if not CODE_RE.match(code):
                    raise Unsupported(f"rejects code `{code}` is not Exxxx")
                source = self.wrap(self.eval_full(args[0], env))
                return source, code
            raise Unsupported(f"statement starting with `{t.text}`")
        raise Unsupported("no rejects call at the end of the test")


# ----- migration -------------------------------------------------------------------------------------------

def run_cli(path):
    r = subprocess.run([str(BIN), str(path)], capture_output=True, text=True, timeout=120)
    return r.stdout + r.stderr


def expected_line(path, code):
    """Line N of the first `error[code] ... at line N` message, or None."""
    for m in DIAG_RE.finditer(run_cli(path)):
        if m.group(1) == code:
            return int(m.group(2))
    return None


def with_caret(text, line, code):
    lines = text.split("\n")
    if line < 1 or line > len(lines):
        return None
    lines.insert(line, f"//  ^ {code}")
    return "\n".join(lines)


def read_names(path):
    if not path.exists():
        return set()
    names = set()
    for row in path.read_text().splitlines()[1:]:
        cols = row.split("\t")
        if cols and cols[0] and cols[0] != "TOTAL":
            names.add(cols[0])
    return names


def runner_passes(path):
    r = subprocess.run([str(BIN), "test", str(path)], capture_output=True, text=True, timeout=300)
    return r.returncode == 0 and RUNNER_OK in (r.stdout + r.stderr)


def migrate_one(name, source, code, src_label, dry_run):
    """Write (or, with dry_run, only check) one compile-fail file. Returns the mapping row or None."""
    header = f"// expect: compile {code}\n// Converted from {src_label}: {name} (lane 040)\n"
    text = header + (source if source.endswith("\n") else source + "\n")
    cm = CM_DIR / f"{name}.cm"
    if dry_run:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d) / f"{name}.cm"
            tmp.write_text(text)
            line = expected_line(tmp, code)
        if line is None:
            print(f"verdict differs: {name}")
            return None
        print(f"would migrate: {name} ({code} at line {line})")
        return None
    CM_DIR.mkdir(parents=True, exist_ok=True)
    cm.write_text(text)
    line = expected_line(cm, code)
    if line is None:
        cm.unlink()
        print(f"verdict differs: {name}")
        return None
    captioned = with_caret(text, line, code)
    if captioned is None:
        cm.unlink()
        print(f"verdict differs: {name} (line {line} out of range)")
        return None
    cm.write_text(captioned)
    if not runner_passes(cm):
        cm.unlink()
        print(f"runner failed after caret insertion: {name}")
        return None
    rel = cm.relative_to(PROTO).as_posix()
    print(f"migrated: {name} ({code} at line {line})")
    return rel, captioned.count("\n")


def main(argv):
    ap = argparse.ArgumentParser(description="Migrate negative rule tests to compile-fail .cm files.")
    ap.add_argument("--limit", type=int, default=None, help="convert at most N tests in this run")
    ap.add_argument("--dry-run", action="store_true", help="check verdicts only; write nothing")
    args = ap.parse_args(argv)
    if not BIN.exists():
        print(f"missing {BIN}; build with: cd prototype && cargo build --release", file=sys.stderr)
        return 2

    done = read_names(MAPPING) | read_names(MAPPING_NEW)
    reasons = Counter()
    stats = Counter()
    migrated = 0
    for src in SRC_FILES:
        info = FileInfo(src.read_text())
        label = src.name
        for tf in info.tests:
            if tf.name in done:
                stats["already in MAPPING"] += 1
                continue
            cm = CM_DIR / f"{tf.name}.cm"
            if cm.exists():
                stats["file exists"] += 1
                continue
            try:
                if tf.body is None:
                    raise Unsupported(tf.problem or "unusual test shape")
                parsed = info.parse_test(tf.body)
            except Unsupported as e:
                reason = str(e)
                print(f"skipped: {tf.name}: {reason}")
                reasons[reason] += 1
                stats["skipped"] += 1
                continue
            if parsed is None:
                stats["not negative"] += 1
                continue
            if args.limit is not None and migrated >= args.limit:
                print(f"limit {args.limit} reached")
                break
            source, code = parsed
            result = migrate_one(tf.name, source, code, label, args.dry_run)
            if result is None:
                stats["verdict differs or failed"] += 1
                continue
            rel, cm_lines = result
            row = f"{tf.name}\trejects:{code}\t{rel}\tpass\t{tf.end_line - tf.start_line + 1}\t{cm_lines}\n"
            if not MAPPING_NEW.exists():
                MAPPING_NEW.write_text(MAPPING_HEADER + "\n")
            with MAPPING_NEW.open("a") as f:
                f.write(row)
            done.add(tf.name)
            migrated += 1
            stats["migrated"] += 1

    print(f"summary: migrated {stats['migrated']}, skipped {stats['skipped']}, "
          f"verdict differs or failed {stats['verdict differs or failed']}, "
          f"already in MAPPING {stats['already in MAPPING']}, file exists {stats['file exists']}, "
          f"not negative {stats['not negative']}")
    for reason, count in reasons.most_common(3):
        print(f"top skip reason ({count}): {reason}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
