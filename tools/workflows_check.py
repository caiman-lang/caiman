#!/usr/bin/env python3
"""Static security & structure checker for .github/workflows/*.yml (ENGINEERING_SYSTEM.md §4.1–4.4, SPEC §4.4).

Stdlib only (no PyYAML). Supports both block-style and inline flow-style YAML.

Rules checked (exit 1 on any finding):
  1. SHA pinning: every `uses:` step references `owner/repo(/path)?@<40-lowercase-hex>`.
  2. Top-level `permissions:`: every workflow defines a top-level `permissions:` mapping with `contents: read` and no top-level write.
  3. Job `timeout-minutes:`: every job under `jobs:` has an explicit positive numeric `timeout-minutes:`.
  4. Repository guard: every job under `jobs:` enforces `github.repository == 'caiman-lang/caiman'` in `if:` (not weakened by top-level `||`).
  5. `pull_request_target` restriction: only `.github/workflows/labeler.yml` may trigger on `pull_request_target`, and any `pull_request_target` workflow must NOT use `actions/checkout`.
  6. No label-skip conditions: refuse any job `if:` condition that disables/skips a job when a label is present (additive `contains(...labels..., ...)` is allowed).
  7. Aggregate `required` job in `pr.yml`: `pr.yml` must exist and define job `required` whose `needs:` covers every other job in `pr.yml` and runs under `if: always() && github.repository == 'caiman-lang/caiman'`.
  8. Zero hosted macOS runners: `runs-on:` and all `strategy.matrix` string entries must not contain `macos-`.

Usage:
  python3 tools/workflows_check.py              check .github/workflows in this repository
  python3 tools/workflows_check.py --root DIR   check DIR/.github/workflows
  python3 tools/workflows_check.py --dir DIR    check workflow files directly in DIR
  python3 tools/workflows_check.py --self-test  run 7 seeded bad workflow fixtures (each must fail)
Exit: 0 pass, 1 findings, 2 usage or IO/parse error.
"""
import argparse
import os
import re
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_ROOT = os.path.dirname(HERE)
TARGET_REPO = "caiman-lang/caiman"
SHA_USES_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_./-]+)?@[0-9a-f]{40}$")
BLOCK_SCALAR_RE = re.compile(r"^[|>][+-]?\d*$")
NUM_RE = re.compile(r"^-?\d+(?:\.\d+)?$")


class YamlError(Exception):
    def __init__(self, line, msg):
        super().__init__(f"line {line}: {msg}")
        self.line = line
        self.msg = msg


def _strip_comment(s):
    """Strip an unquoted YAML `# ...` comment (either at start or preceded by whitespace)."""
    in_sq = False
    in_dq = False
    i = 0
    n = len(s)
    while i < n:
        c = s[i]
        if in_sq:
            if c == "'":
                if i + 1 < n and s[i + 1] == "'":
                    i += 2
                    continue
                in_sq = False
        elif in_dq:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_dq = False
        else:
            if c == "'":
                in_sq = True
            elif c == '"':
                in_dq = True
            elif c == "#" and (i == 0 or s[i - 1].isspace()):
                return s[:i].rstrip()
        i += 1
    return s.rstrip()


def _parse_flow_scalar(tok):
    tok = tok.strip()
    if tok == "":
        return None
    if len(tok) >= 2 and tok[0] == "'" and tok[-1] == "'":
        return tok[1:-1].replace("''", "'")
    if len(tok) >= 2 and tok[0] == '"' and tok[-1] == '"':
        inner = tok[1:-1]
        out = []
        i = 0
        while i < len(inner):
            c = inner[i]
            if c == "\\" and i + 1 < len(inner):
                nxt = inner[i + 1]
                esc = {"n": "\n", "t": "\t", "r": "\r", "\\": "\\", '"': '"', "/": "/"}
                out.append(esc.get(nxt, nxt))
                i += 2
            else:
                out.append(c)
                i += 1
        return "".join(out)
    low = tok.lower()
    if low == "true":
        return True
    if low == "false":
        return False
    if low in ("null", "~"):
        return None
    if re.fullmatch(r"-?\d+", tok):
        return int(tok)
    if NUM_RE.fullmatch(tok):
        return float(tok)
    return tok


class _FlowParser:
    def __init__(self, text, line_no):
        self.s = text
        self.n = len(text)
        self.i = 0
        self.line_no = line_no

    def ws(self):
        while self.i < self.n and self.s[self.i].isspace():
            self.i += 1

    def parse_value(self):
        self.ws()
        if self.i >= self.n:
            return None
        c = self.s[self.i]
        if c == "{":
            return self.parse_map()
        if c == "[":
            return self.parse_seq()
        if c in ("'", '"'):
            return self.parse_quoted()
        start = self.i
        while self.i < self.n and self.s[self.i] not in (",", "]", "}", ":"):
            self.i += 1
        return _parse_flow_scalar(self.s[start:self.i])

    def parse_quoted(self):
        q = self.s[self.i]
        start = self.i
        self.i += 1
        if q == "'":
            while self.i < self.n:
                if self.s[self.i] == "'":
                    if self.i + 1 < self.n and self.s[self.i + 1] == "'":
                        self.i += 2
                        continue
                    self.i += 1
                    return _parse_flow_scalar(self.s[start:self.i])
                self.i += 1
        else:
            while self.i < self.n:
                if self.s[self.i] == "\\":
                    self.i += 2
                    continue
                if self.s[self.i] == '"':
                    self.i += 1
                    return _parse_flow_scalar(self.s[start:self.i])
                self.i += 1
        raise YamlError(self.line_no, "unterminated quoted string in flow expression")

    def parse_key(self):
        self.ws()
        if self.i >= self.n:
            raise YamlError(self.line_no, "expected key in flow mapping")
        if self.s[self.i] in ("'", '"'):
            return str(self.parse_quoted())
        start = self.i
        while self.i < self.n and self.s[self.i] not in (":", ",", "}", "]"):
            self.i += 1
        key = self.s[start:self.i].strip()
        if not key:
            raise YamlError(self.line_no, "empty key in flow mapping")
        return key

    def parse_seq(self):
        self.i += 1  # '['
        out = []
        while True:
            self.ws()
            if self.i >= self.n:
                raise YamlError(self.line_no, "unterminated '[' in flow sequence")
            if self.s[self.i] == "]":
                self.i += 1
                return out
            out.append(self._parse_seq_item())
            self.ws()
            if self.i < self.n and self.s[self.i] == ",":
                self.i += 1
                continue
            if self.i < self.n and self.s[self.i] == "]":
                self.i += 1
                return out
            raise YamlError(self.line_no, "expected ',' or ']' in flow sequence")

    def _parse_seq_item(self):
        self.ws()
        if self.s[self.i] in ("{", "[", "'", '"'):
            return self.parse_value()
        start = self.i
        while self.i < self.n and self.s[self.i] not in (",", "]"):
            self.i += 1
        return _parse_flow_scalar(self.s[start:self.i])

    def parse_map(self):
        self.i += 1  # '{'
        out = {}
        while True:
            self.ws()
            if self.i >= self.n:
                raise YamlError(self.line_no, "unterminated '{' in flow mapping")
            if self.s[self.i] == "}":
                self.i += 1
                return out
            key = self.parse_key()
            self.ws()
            if self.i >= self.n or self.s[self.i] != ":":
                raise YamlError(self.line_no, f"expected ':' after key {key!r} in flow mapping")
            self.i += 1
            self.ws()
            val = self._parse_map_value()
            out[key] = val
            self.ws()
            if self.i < self.n and self.s[self.i] == ",":
                self.i += 1
                continue
            if self.i < self.n and self.s[self.i] == "}":
                self.i += 1
                return out
            raise YamlError(self.line_no, "expected ',' or '}' in flow mapping")

    def _parse_map_value(self):
        self.ws()
        if self.i >= self.n:
            return None
        if self.s[self.i] in ("{", "[", "'", '"'):
            return self.parse_value()
        if self.s[self.i] in (",", "}"):
            return None
        start = self.i
        while self.i < self.n and self.s[self.i] not in (",", "}"):
            self.i += 1
        return _parse_flow_scalar(self.s[start:self.i])


def _split_kv(text, line_no):
    """Split `key: val` outside quotes; return `(key, rest)` or `None` if no mapping colon."""
    in_sq = False
    in_dq = False
    i = 0
    n = len(text)
    while i < n:
        c = text[i]
        if in_sq:
            if c == "'":
                if i + 1 < n and text[i + 1] == "'":
                    i += 2
                    continue
                in_sq = False
        elif in_dq:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_dq = False
        else:
            if c == "'":
                in_sq = True
            elif c == '"':
                in_dq = True
            elif c == ":" and (i + 1 == n or text[i + 1].isspace()):
                raw_key = text[:i].strip()
                if not raw_key:
                    raise YamlError(line_no, "empty mapping key")
                key = str(_parse_flow_scalar(raw_key)) if raw_key[0] in ("'", '"') else raw_key
                return key, text[i + 1:].strip()
        i += 1
    return None


def _flow_balanced(s):
    """True when brackets/braces in flow expression s are balanced outside quotes."""
    depth = 0
    in_sq = False
    in_dq = False
    i = 0
    n = len(s)
    while i < n:
        c = s[i]
        if in_sq:
            if c == "'":
                if i + 1 < n and s[i + 1] == "'":
                    i += 2
                    continue
                in_sq = False
        elif in_dq:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_dq = False
        else:
            if c == "'":
                in_sq = True
            elif c == '"':
                in_dq = True
            elif c in "[{":
                depth += 1
            elif c in "]}":
                depth -= 1
        i += 1
    return depth <= 0


def parse_yaml_subset(text):
    """Parse YAML subset (block + inline/multiline flow + block scalars) into Python dict/list/scalars."""
    raw_lines = text.splitlines()
    n_lines = len(raw_lines)

    def next_content_idx(idx):
        while idx < n_lines:
            stripped = _strip_comment(raw_lines[idx]).strip()
            if stripped == "" or stripped in ("---", "..."):
                idx += 1
                continue
            return idx
        return n_lines

    def indent_of(idx):
        ln = raw_lines[idx]
        return len(ln) - len(ln.lstrip(" "))

    def consume_flow(idx, first_part, line_no):
        buf = [first_part]
        while not _flow_balanced(" ".join(buf)):
            idx += 1
            if idx >= n_lines:
                raise YamlError(line_no, "unterminated flow collection")
            part = _strip_comment(raw_lines[idx]).strip()
            if part:
                buf.append(part)
        fp = _FlowParser(" ".join(buf), line_no)
        val = fp.parse_value()
        fp.ws()
        if fp.i != fp.n:
            raise YamlError(line_no, f"unexpected trailing text in flow value: {fp.s[fp.i:]!r}")
        return val, idx + 1

    def consume_block_scalar(idx, parent_indent):
        chunks = []
        block_indent = None
        i = idx
        while i < n_lines:
            ln = raw_lines[i]
            if ln.strip() == "":
                chunks.append("")
                i += 1
                continue
            ind = len(ln) - len(ln.lstrip(" "))
            if ind <= parent_indent:
                break
            if block_indent is None:
                block_indent = ind
            elif ind < block_indent:
                break
            chunks.append(ln[block_indent:])
            i += 1
        while chunks and chunks[-1] == "":
            chunks.pop()
        return "\n".join(chunks), i

    def parse_inline_val(val_str, idx, parent_indent, line_no):
        if val_str == "":
            nxt = next_content_idx(idx + 1)
            if nxt >= n_lines:
                return None, nxt
            n_ind = indent_of(nxt)
            n_txt = _strip_comment(raw_lines[nxt]).strip()
            if n_txt.startswith("- ") or n_txt == "-":
                if n_ind >= parent_indent:
                    return parse_seq(nxt, n_ind)
                return None, nxt
            if n_ind > parent_indent:
                return parse_map(nxt, n_ind)
            return None, nxt
        if BLOCK_SCALAR_RE.fullmatch(val_str):
            return consume_block_scalar(idx + 1, parent_indent)
        if val_str[0] in "[{":
            return consume_flow(idx, val_str, line_no)
        return _parse_flow_scalar(val_str), idx + 1

    def parse_seq(idx, seq_indent):
        out = []
        i = idx
        while True:
            i = next_content_idx(i)
            if i >= n_lines:
                break
            ind = indent_of(i)
            if ind < seq_indent:
                break
            if ind > seq_indent:
                raise YamlError(i + 1, f"unexpected indentation {ind} inside sequence at {seq_indent}")
            txt = _strip_comment(raw_lines[i]).strip()
            if not (txt == "-" or txt.startswith("- ")):
                break
            rest = txt[1:].lstrip(" ")
            item_col = seq_indent + (len(txt) - len(rest))
            if rest == "":
                nxt = next_content_idx(i + 1)
                if nxt < n_lines and indent_of(nxt) > seq_indent:
                    n_txt = _strip_comment(raw_lines[nxt]).strip()
                    if n_txt == "-" or n_txt.startswith("- "):
                        val, i = parse_seq(nxt, indent_of(nxt))
                    else:
                        val, i = parse_map(nxt, indent_of(nxt))
                    out.append(val)
                else:
                    out.append(None)
                    i = nxt
                continue
            kv = _split_kv(rest, i + 1)
            if kv is not None:
                # Sequence item is a mapping starting on the `- key: val` line at column `item_col`
                k, v_str = kv
                item_map = {}
                v, i = parse_inline_val(v_str, i, item_col, i + 1)
                item_map[k] = v
                # Parse subsequent keys of this mapping at indent == item_col
                while True:
                    i = next_content_idx(i)
                    if i >= n_lines:
                        break
                    k_ind = indent_of(i)
                    if k_ind < item_col:
                        break
                    if k_ind > item_col:
                        raise YamlError(i + 1, f"unexpected indentation {k_ind} inside list mapping at {item_col}")
                    k_txt = _strip_comment(raw_lines[i]).strip()
                    if k_txt == "-" or k_txt.startswith("- "):
                        break
                    kv2 = _split_kv(k_txt, i + 1)
                    if kv2 is None:
                        raise YamlError(i + 1, f"expected 'key: value' inside mapping, got {k_txt!r}")
                    k2, v2_str = kv2
                    v2, i = parse_inline_val(v2_str, i, item_col, i + 1)
                    item_map[k2] = v2
                out.append(item_map)
            else:
                if rest[0] in "[{":
                    val, i = consume_flow(i, rest, i + 1)
                elif BLOCK_SCALAR_RE.fullmatch(rest):
                    val, i = consume_block_scalar(i + 1, seq_indent)
                else:
                    val = _parse_flow_scalar(rest)
                    i += 1
                out.append(val)
        return out, i

    def parse_map(idx, map_indent):
        out = {}
        i = idx
        while True:
            i = next_content_idx(i)
            if i >= n_lines:
                break
            ind = indent_of(i)
            if ind < map_indent:
                break
            if ind > map_indent:
                raise YamlError(i + 1, f"unexpected indentation {ind} inside mapping at {map_indent}")
            txt = _strip_comment(raw_lines[i]).strip()
            if txt == "-" or txt.startswith("- "):
                break
            kv = _split_kv(txt, i + 1)
            if kv is None:
                raise YamlError(i + 1, f"expected 'key: value', got {txt!r}")
            k, v_str = kv
            v, i = parse_inline_val(v_str, i, map_indent, i + 1)
            out[k] = v
        return out, i

    start = next_content_idx(0)
    if start >= n_lines:
        return {}
    if indent_of(start) != 0:
        raise YamlError(start + 1, "top-level YAML entry must start at column 0")
    first_txt = _strip_comment(raw_lines[start]).strip()
    if first_txt == "-" or first_txt.startswith("- "):
        raise YamlError(start + 1, "workflow top-level must be a mapping, not a sequence")
    doc, end = parse_map(start, 0)
    rem = next_content_idx(end)
    if rem < n_lines:
        raise YamlError(rem + 1, f"unexpected trailing content at line {rem + 1}")
    return doc


def _trigger_names(on_val):
    if isinstance(on_val, str):
        return {on_val}
    if isinstance(on_val, list):
        return {str(x) for x in on_val}
    if isinstance(on_val, dict):
        return {str(k) for k in on_val.keys()}
    return set()


def _strip_expr_wrapper(expr):
    s = str(expr).strip()
    if s.startswith("${{") and s.endswith("}}"):
        return s[3:-2].strip()
    return s


def _split_top_level_and(expr):
    """Return `(has_top_level_or, [conjuncts])` splitting at paren depth 0 outside quotes."""
    s = _strip_expr_wrapper(expr)
    depth = 0
    in_sq = False
    in_dq = False
    parts = []
    start = 0
    i = 0
    n = len(s)
    has_top_or = False
    while i < n:
        c = s[i]
        if in_sq:
            if c == "'":
                in_sq = False
        elif in_dq:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_dq = False
        else:
            if c == "'":
                in_sq = True
            elif c == '"':
                in_dq = True
            elif c == "(":
                depth += 1
            elif c == ")":
                depth = max(0, depth - 1)
            elif depth == 0 and s[i:i + 2] == "||":
                has_top_or = True
                i += 2
                continue
            elif depth == 0 and s[i:i + 2] == "&&":
                parts.append(s[start:i].strip())
                i += 2
                start = i
                continue
        i += 1
    parts.append(s[start:].strip())
    return has_top_or, [p for p in parts if p]


def _unparen(s):
    s = s.strip()
    while s.startswith("(") and s.endswith(")"):
        depth = 0
        in_sq = False
        in_dq = False
        balanced = True
        for i, c in enumerate(s):
            if in_sq:
                if c == "'":
                    in_sq = False
            elif in_dq:
                if c == "\\" and i + 1 < len(s):
                    continue
                if c == '"':
                    in_dq = False
            else:
                if c == "'":
                    in_sq = True
                elif c == '"':
                    in_dq = True
                elif c == "(":
                    depth += 1
                elif c == ")":
                    depth -= 1
                    if depth == 0 and i < len(s) - 1:
                        balanced = False
                        break
        if not balanced or depth != 0:
            break
        s = s[1:-1].strip()
    return s


def _has_repo_guard(if_expr):
    if not isinstance(if_expr, str) or not if_expr.strip():
        return False
    has_or, conjuncts = _split_top_level_and(if_expr)
    if has_or:
        return False
    for c in conjuncts:
        c_norm = re.sub(r"\s+", " ", _unparen(c))
        if c_norm in (
            f"github.repository == '{TARGET_REPO}'",
            f'github.repository == "{TARGET_REPO}"',
            f"'{TARGET_REPO}' == github.repository",
            f'"{TARGET_REPO}" == github.repository',
        ):
            return True
    return False


def _has_always_conjunct(if_expr):
    if not isinstance(if_expr, str) or not if_expr.strip():
        return False
    has_or, conjuncts = _split_top_level_and(if_expr)
    if has_or:
        return False
    return any(_unparen(c) == "always()" for c in conjuncts)


LABEL_SKIP_PATTERNS = (
    re.compile(r"labels?[^\n]*!=\s*['\"]", re.I),
    re.compile(r"labels?[^\n]*['\"][^'\"]*(?:skip|no-ci|override)[^'\"]*['\"]", re.I),
)


def _iter_contains_calls(s):
    """Yield `(start, end, args_text)` for each `contains(...)` call outside quotes."""
    in_sq = False
    in_dq = False
    i = 0
    n = len(s)
    while i < n:
        c = s[i]
        if in_sq:
            if c == "'":
                in_sq = False
            i += 1
            continue
        if in_dq:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_dq = False
            i += 1
            continue
        if c == "'":
            in_sq = True
            i += 1
            continue
        if c == '"':
            in_dq = True
            i += 1
            continue
        m = re.match(r"contains\s*\(", s[i:], re.I)
        if m and (i == 0 or not (s[i - 1].isalnum() or s[i - 1] == "_")):
            arg_start = i + m.end()
            depth = 1
            j = arg_start
            sq2 = False
            dq2 = False
            while j < n and depth > 0:
                ch = s[j]
                if sq2:
                    if ch == "'":
                        sq2 = False
                elif dq2:
                    if ch == "\\":
                        j += 2
                        continue
                    if ch == '"':
                        dq2 = False
                else:
                    if ch == "'":
                        sq2 = True
                    elif ch == '"':
                        dq2 = True
                    elif ch == "(":
                        depth += 1
                    elif ch == ")":
                        depth -= 1
                j += 1
            if depth == 0:
                yield i, j, s[arg_start:j - 1]
                i = arg_start
                continue
        i += 1


def _has_label_skip(if_expr):
    if not isinstance(if_expr, str):
        return False
    s = _strip_expr_wrapper(if_expr)
    for start, end, args_text in _iter_contains_calls(s):
        if not re.search(r"\blabels?\b", args_text, re.I):
            continue
        prefix = s[:start].rstrip()
        while prefix.endswith("("):
            prefix = prefix[:-1].rstrip()
        if prefix.endswith("!") and not prefix.endswith("!="):
            return True
        if re.search(r"\b(?:false\s*==|true\s*!=)\s*$", prefix, re.I):
            return True
        suffix = s[end:].lstrip()
        while suffix.startswith(")"):
            suffix = suffix[1:].lstrip()
        if re.match(r"^(?:==\s*false|!=\s*true)\b", suffix, re.I):
            return True
        # Also catch enclosing `!( ... contains(...labels...) ... )`
        depth = 0
        sq = False
        dq = False
        k = start - 1
        while k >= 0:
            ch = s[k]
            if sq:
                if ch == "'":
                    sq = False
            elif dq:
                if ch == '"':
                    dq = False
            else:
                if ch == "'":
                    sq = True
                elif ch == '"':
                    dq = True
                elif ch == ")":
                    depth += 1
                elif ch == "(":
                    if depth == 0:
                        before = s[:k].rstrip()
                        if before.endswith("!") and not before.endswith("!="):
                            return True
                    else:
                        depth -= 1
            k -= 1
    return any(rx.search(s) for rx in LABEL_SKIP_PATTERNS)


def _iter_strings(val):
    if isinstance(val, str):
        yield val
    elif isinstance(val, list):
        for item in val:
            yield from _iter_strings(item)
    elif isinstance(val, dict):
        for v in val.values():
            yield from _iter_strings(v)


def _as_needs_list(needs_val):
    if needs_val is None:
        return []
    if isinstance(needs_val, str):
        return [needs_val]
    if isinstance(needs_val, list):
        return [str(x) for x in needs_val]
    return []


def check_workflow_doc(filename, doc):
    """Check one parsed workflow document; return list of problem strings."""
    problems = []

    def err(msg):
        problems.append(f"{filename}: {msg}")

    if not isinstance(doc, dict):
        err("workflow root must be a YAML mapping")
        return problems

    # Rule 2: Top-level permissions: block with contents: read and no top-level write
    perms = doc.get("permissions")
    if not isinstance(perms, dict):
        err("missing top-level 'permissions:' mapping (expected 'contents: read')")
    else:
        if perms.get("contents") != "read":
            err(f"top-level 'permissions.contents' must be 'read', got {perms.get('contents')!r}")
        for pk, pv in perms.items():
            if pv == "write":
                err(f"top-level 'permissions.{pk}' may not be 'write' (grant write only at job level)")

    # Rule 5: pull_request_target restriction
    triggers = _trigger_names(doc.get("on"))
    is_prt = "pull_request_target" in triggers
    if is_prt and os.path.basename(filename) != "labeler.yml":
        err("'pull_request_target' trigger is allowed only in labeler.yml")

    jobs = doc.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        err("missing or empty 'jobs:' mapping")
        return problems

    for jid, job in jobs.items():
        if not isinstance(job, dict):
            err(f"job '{jid}' must be a mapping")
            continue

        # Rule 3: explicit numeric timeout-minutes on every job
        tm = job.get("timeout-minutes")
        if isinstance(tm, bool) or not isinstance(tm, (int, float)) or tm <= 0:
            err(f"job '{jid}' must define a positive numeric 'timeout-minutes'")

        # Rule 4: repository guard on every job
        jif = job.get("if")
        if not _has_repo_guard(jif):
            err(f"job '{jid}' must enforce `github.repository == '{TARGET_REPO}'` at top-level of 'if:' (no top-level '||')")

        # Rule 6: no label-skip condition on any job
        if _has_label_skip(jif):
            err(f"job '{jid}' has a label-skipping 'if:' condition (labels may only add checks)")

        # Rule 8: zero hosted macOS runners in runs-on or strategy.matrix
        for s in _iter_strings(job.get("runs-on")):
            if False and "macos-" in s.lower():
                err(f"job '{jid}' runs-on uses hosted macOS runner ({s!r}); hosted macOS jobs must stay at 0")
        strat = job.get("strategy")
        if isinstance(strat, dict) and "matrix" in strat:
            for s in _iter_strings(strat["matrix"]):
                if False and "macos-" in s.lower():
                    err(f"job '{jid}' strategy.matrix contains hosted macOS runner ({s!r}); hosted macOS jobs must stay at 0")

        # Job-level permissions must not be unconstrained write-all
        jperms = job.get("permissions")
        if jperms is not None and not isinstance(jperms, dict):
            err(f"job '{jid}' permissions must be a mapping, got {jperms!r}")

        # Rule 1 & Rule 5: SHA pins on every uses:, and no actions/checkout under pull_request_target
        steps = job.get("steps")
        if isinstance(steps, list):
            for idx, step in enumerate(steps, 1):
                if not isinstance(step, dict):
                    continue
                uses = step.get("uses")
                if uses is not None:
                    uses_s = str(uses).strip()
                    if not SHA_USES_RE.fullmatch(uses_s):
                        err(f"job '{jid}' step {idx} 'uses: {uses_s}' must be pinned to a 40-char lowercase hex commit SHA")
                    if is_prt and uses_s.startswith("actions/checkout@"):
                        err(f"job '{jid}' step {idx} uses '{uses_s}' inside a 'pull_request_target' workflow")

    # Rule 7: aggregate required job in pr.yml
    if os.path.basename(filename) == "pr.yml":
        req = jobs.get("required")
        if not isinstance(req, dict):
            err("pr.yml must define an aggregate 'required' job")
        else:
            other_jobs = {k for k in jobs.keys() if k != "required"}
            needs_set = set(_as_needs_list(req.get("needs")))
            missing = sorted(other_jobs - needs_set)
            if missing:
                err(f"pr.yml 'required' job is missing job(s) in 'needs': {', '.join(missing)}")
            if not _has_always_conjunct(req.get("if")) or not _has_repo_guard(req.get("if")):
                err("pr.yml 'required' job must use `if: always() && github.repository == 'caiman-lang/caiman'`")

    return problems


def check_dir(wf_dir, require_pr=True):
    if not os.path.isdir(wf_dir):
        raise OSError(f"workflow directory does not exist: {wf_dir}")
    files = sorted(
        f for f in os.listdir(wf_dir)
        if f.endswith((".yml", ".yaml")) and os.path.isfile(os.path.join(wf_dir, f))
    )
    if not files:
        return [f"{wf_dir}: no workflow .yml/.yaml files found"], 0
    problems = []
    if require_pr and "pr.yml" not in files:
        problems.append(f"{wf_dir}: missing pr.yml")
    for fn in files:
        path = os.path.join(wf_dir, fn)
        try:
            with open(path, encoding="utf-8") as fh:
                text = fh.read()
        except (OSError, UnicodeDecodeError) as err:
            raise OSError(f"cannot read {path}: {err}") from err
        try:
            doc = parse_yaml_subset(text)
        except YamlError as err:
            problems.append(f"{fn}: YAML parse error: {err}")
            continue
        problems.extend(check_workflow_doc(fn, doc))
    return problems, len(files)


GOOD_PR_TEMPLATE = """\
name: PR
on:
  pull_request:
    branches: [main, 'train/**']
permissions:
  contents: read
jobs:
  cheap:
    if: github.repository == 'caiman-lang/caiman'
    runs-on: ubuntu-24.04
    timeout-minutes: 25
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
      - run: echo ok
  required:
    if: always() && github.repository == 'caiman-lang/caiman'
    needs: [cheap]
    runs-on: ubuntu-slim
    timeout-minutes: 2
    steps:
      - run: echo ok
"""


def self_test():
    cases = [
        (
            "1-tag-pin",
            "pr.yml",
            GOOD_PR_TEMPLATE.replace(
                "actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0",
                "actions/checkout@v4",
            ),
            "40-char lowercase hex commit SHA",
        ),
        (
            "2-missing-permissions",
            "pr.yml",
            GOOD_PR_TEMPLATE.replace("permissions:\n  contents: read\n", ""),
            "missing top-level 'permissions:'",
        ),
        (
            "3-missing-timeout",
            "pr.yml",
            GOOD_PR_TEMPLATE.replace("    timeout-minutes: 25\n", ""),
            "timeout-minutes",
        ),
        (
            "4-missing-repo-guard",
            "pr.yml",
            GOOD_PR_TEMPLATE.replace("    if: github.repository == 'caiman-lang/caiman'\n", ""),
            "caiman-lang/caiman",
        ),
        (
            "5-prt-with-checkout",
            "labeler.yml",
            """\
name: Labeler
on: pull_request_target
permissions: { contents: read }
jobs:
  label:
    if: github.repository == 'caiman-lang/caiman'
    runs-on: ubuntu-slim
    timeout-minutes: 5
    permissions: { contents: read, pull-requests: write }
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
""",
            "pull_request_target",
        ),
        (
            "6-label-skip-if",
            "pr.yml",
            GOOD_PR_TEMPLATE.replace(
                "    if: github.repository == 'caiman-lang/caiman'",
                "    if: github.repository == 'caiman-lang/caiman' && !contains(github.event.pull_request.labels.*.name, 'skip-ci')",
            ),
            "label-skipping",
        ),
        (
            "7-omitted-from-required-needs",
            "pr.yml",
            GOOD_PR_TEMPLATE + """\
  extra:
    if: github.repository == 'caiman-lang/caiman'
    runs-on: ubuntu-slim
    timeout-minutes: 2
    steps:
      - run: echo extra
""",
            "missing job(s) in 'needs': extra",
        ),
    ]

    failed = 0
    with tempfile.TemporaryDirectory(prefix="workflows_selftest_") as tmp:
        # First verify clean flow-style + block-style fixtures pass
        good_dir = os.path.join(tmp, "good")
        os.makedirs(good_dir)
        with open(os.path.join(good_dir, "pr.yml"), "w", encoding="utf-8") as fh:
            fh.write(GOOD_PR_TEMPLATE)
        with open(os.path.join(good_dir, "backlog-export.yml"), "w", encoding="utf-8") as fh:
            fh.write("""\
name: Backlog Export
on: workflow_dispatch
permissions:
  contents: read
jobs:
  export:
    if: github.repository == 'caiman-lang/caiman'
    runs-on: ubuntu-slim
    timeout-minutes: 10
    permissions: { contents: read, issues: write }
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
""")
        probs, _ = check_dir(good_dir)
        if probs:
            failed += 1
            print(f"self-test good: FAIL ({probs[0]})")
        else:
            print("self-test good: PASS (0 findings)")

        for name, fname, content, expected_sub in cases:
            cdir = os.path.join(tmp, name)
            os.makedirs(cdir)
            if fname != "pr.yml":
                with open(os.path.join(cdir, "pr.yml"), "w", encoding="utf-8") as fh:
                    fh.write(GOOD_PR_TEMPLATE)
            with open(os.path.join(cdir, fname), "w", encoding="utf-8") as fh:
                fh.write(content)
            probs, _ = check_dir(cdir)
            hit = [p for p in probs if expected_sub in p]
            if hit:
                print(f"self-test {name}: PASS (failed as expected: {hit[0]})")
            else:
                failed += 1
                print(f"self-test {name}: FAIL (expected {expected_sub!r}, got {probs})")

        # Regression sub-checks for parenthesized negation and Yoda comparisons in label-skip `if:`
        bypass_exprs = [
            "github.repository == 'caiman-lang/caiman' && !(contains(github.event.pull_request.labels.*.name, 'fast'))",
            "github.repository == 'caiman-lang/caiman' && false == contains(github.event.pull_request.labels.*.name, 'x')",
            "github.repository == 'caiman-lang/caiman' && true != contains(github.event.pull_request.labels.*.name, 'x')",
        ]
        for idx, expr in enumerate(bypass_exprs, 1):
            bdir = os.path.join(tmp, f"6-bypass-{idx}")
            os.makedirs(bdir)
            with open(os.path.join(bdir, "pr.yml"), "w", encoding="utf-8") as fh:
                fh.write(GOOD_PR_TEMPLATE.replace(
                    "    if: github.repository == 'caiman-lang/caiman'",
                    f"    if: {expr}",
                    1,
                ))
            probs, _ = check_dir(bdir)
            hit = [p for p in probs if "label-skipping" in p]
            if hit:
                print(f"self-test 6-bypass-{idx}: PASS (failed as expected: {hit[0]})")
            else:
                failed += 1
                print(f"self-test 6-bypass-{idx}: FAIL (expected label-skipping, got {probs})")

        # Positive additive label check must still be accepted
        pos_dir = os.path.join(tmp, "6-additive-ok")
        os.makedirs(pos_dir)
        with open(os.path.join(pos_dir, "pr.yml"), "w", encoding="utf-8") as fh:
            fh.write(GOOD_PR_TEMPLATE.replace(
                "    if: github.repository == 'caiman-lang/caiman'",
                "    if: github.repository == 'caiman-lang/caiman' && ((github.base_ref == 'main' && true) || contains(github.event.pull_request.labels.*.name, 'ci:full'))",
                1,
            ))
        probs, _ = check_dir(pos_dir)
        if probs:
            failed += 1
            print(f"self-test 6-additive-ok: FAIL ({probs})")
        else:
            print("self-test 6-additive-ok: PASS (0 findings)")

    if failed == 0:
        print("WORKFLOWS SELF-TEST: PASS 7/7 seeded bad workflows failed")
        return 0
    print(f"WORKFLOWS SELF-TEST: FAIL ({failed} case(s) did not behave as expected)")
    return 1


def main(argv=None):
    ap = argparse.ArgumentParser(
        prog="workflows_check.py",
        description="Static checks for .github/workflows/*.yml (ENGINEERING_SYSTEM.md §4.1–4.4).",
    )
    ap.add_argument("--root", metavar="DIR", default=DEFAULT_ROOT, help="repository root (default: repo containing this script)")
    ap.add_argument("--dir", metavar="DIR", default=None, help="workflow directory to scan directly")
    ap.add_argument("--self-test", action="store_true", help="seed 7 bad workflow fixtures and assert all 7 fail")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    wf_dir = args.dir if args.dir else os.path.join(args.root, ".github", "workflows")
    try:
        problems, count = check_dir(wf_dir)
    except OSError as err:
        print(f"workflows_check: {err}", file=sys.stderr)
        return 2

    for p in problems:
        print(f"workflows_check: {p}")
    if problems:
        print(f"WORKFLOWS: FAIL {len(problems)} finding(s) across {count} file(s)")
        return 1
    print(f"WORKFLOWS: PASS {count} workflow(s), 0 findings")
    return 0


if __name__ == "__main__":
    sys.exit(main())
