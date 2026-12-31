#!/usr/bin/env python3
"""Coverage matrix generated from the universe and the test results (lane 040; DECISIONS 103.22 and 103.31;
docs/design/TESTING_DESIGN.md section 3). Standard library only.

  matrix_gen.py                     write docs/generated/MATRIX.md from the universe, the test index and the sources
  matrix_gen.py --check             gate: print the report, exit 1 on a blocking item (new id without a unit test, ratchet up)
  matrix_gen.py --refresh-index [--paths A:B | PATH ...]  run the runner (caiman-proto test) and rewrite prototype/tests/test_index.jsonl
                                      (when --paths or PATH args are given, refresh only those rows and preserve all others)
  matrix_gen.py --runner-shards     print RUNNER_SHARDS, the number of shards each runner gate step family is split into (lane 462)
  matrix_gen.py --run-units K/N     run shard K of N of the runner units (the gate steps test_runner_units_KofN): passes the
                              runner's output through and exits with its exit code
  matrix_gen.py --refresh-index-shard K/N   run shard K of N with --json into scratch/gate/test_index.raw.KofN.jsonl (a stale file
                              is deleted first; kept only when the runner exits 0 or 1 and the file is non-empty JSON lines)
  matrix_gen.py --merge-index N     merge the N raw shard files into prototype/tests/test_index.jsonl, byte for byte what the one
                              process --refresh-index writes; fails on a missing file, a (unit, engine) pair in two files, an empty union
  matrix_gen.py --check-shards N    runner --list unsharded and per shard: every unit in exactly one shard, else exit 1
  matrix_gen.py --update-baseline   rewrite tools/matrix_baseline.json (refused when it would raise the empty-cell count)
  matrix_gen.py --check-baseline    read-only: check tools/matrix_baseline.json staleness (new/removed ids, lowerable cells)
                                      against the current universe and test index without running the runner; exit 1 when stale

Close-out procedure (B-1324): after independent validation passes (`allMet: true`), update the lane handoff's
`Key result:` line from `BUILT, NOT VALIDATED` to the validated outcome, refresh any changed test files with
`python3 tools/matrix_gen.py --refresh-index --paths <files>`, and run `python3 tools/matrix_gen.py --update-baseline`
(when `--check-baseline` reports stale universe/core pieces) followed by `python3 tools/matrix_gen.py` and `--check`.
  matrix_gen.py --select KIND VALUE read-only (lane 144 R1): the runner units (file:line, every verdict) of one matrix row;
                              KIND piece|rule|code; `caiman-proto test --piece/--rule/--code` runs them. Unknown VALUE: exit 2
  matrix_gen.py --values KIND      the valid ids of a kind (piece ids, rule ids, codes)
  matrix_gen.py --changed-units [--since COMMIT]   read-only: `unit file:line` for the units of the core pieces and rules that a
                              change touches, `file PATH` for a changed file with a hunk that maps to no piece or rule
Options: --root DIR, --bin PATH (runner binary for --refresh-index and the shard options), --paths A:B (replaces RUNNER_PATHS, globs
relative to the root; for tests).

Rows: language rules (docs/spec/CORE_CALCULUS.md), error codes (docs/spec/ERROR_CODES.md) and core pieces (std and runtime
functions with a `// core:` entry). The universe never comes from test names: an untested rule is a row of empty cells.
Cells are filled by passing tests only. Blocking: a rule, code or core piece that is not in the baseline and has no unit
test; a cell that is empty now and was filled in the baseline (the ratchet). Everything else is reported, always next to
the mutation kill rate (a gate green because every cell says `none` is hollow, 103.22)."""
import collections, functools, glob, json, os, re, subprocess, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import matrix_universe as mu  # noqa: E402

RULE_KINDS = ["unit", "compile_fail", "diff", "asan", "leak", "mutation"]
CORE_KINDS = ["unit", "diff", "asan", "leak", "mutation"]
INDEX = "prototype/tests/test_index.jsonl"
BASELINE = "tools/matrix_baseline.json"
RULE_MUTATIONS = "prototype/tests/rule_mutations.json"
STD_MUTATIONS = "prototype/tests/std_mutations.json"
# rule-family spelling differences between Rust test names and CORE_CALCULUS ids
FAMILY = {"slice": "SLC", "bytes": "BYT", "growbytes": "BYT", "var_param": "VAR", "arena_budget": "REG",
          "reassign": "LOP", "reassign_ok": "LOP", "growbytes_ok": "BYT"}
# test paths the runner is asked to run (tests/testing/demo holds files that fail on purpose)
RUNNER_PATHS = ["prototype/tests/testing/*.cm", "prototype/tests/testing/rules", "prototype/tests/testing/std",
                "prototype/tests/testing/compile", "prototype/tests/testing/backfill"]
# the gate runs the runner units and the index refresh as this many steps each, one `--shard K/N` of the same set (lane 462, B-1310)
RUNNER_SHARDS = 4
RUNNER_TIMEOUT_MS = "3600000"
RAW_DIR = "scratch/gate"
NAME_RULE = re.compile(r"^([a-z]+)_(\d+)[a-z]?_(?:ok|fail|run|lint)(?:_|$)")
CODE = re.compile(r"\bE\d{4}\b")
ASSERT_LINE = re.compile(r"rejects|reject|expect_err|error\[|contains|assert|wanted|want_code|\bcode\b")


def read(root, rel):
    p = os.path.join(root, rel)
    return open(p, encoding="utf-8", errors="replace").read() if os.path.isfile(p) else ""


def rule_of_name(stem, universe):
    """`mat_5_ok_...` -> R-MAT-5 when that rule exists; also an explicit `R-MAT-5` token."""
    out = set(r for r in re.findall(r"R-[A-Z]+-\d+", stem) if r in universe)
    m = NAME_RULE.match(stem)
    if m:
        rid = "R-%s-%s" % (FAMILY.get(m.group(1), m.group(1).upper()), m.group(2))
        if rid in universe:
            out.add(rid)
    return out


# ---------- the test index (runner results, reduced to what the matrix reads) ----------

def load_index(root):
    """Passing/failing unit lines of the last full runner run: list of dicts (schema caiman-test/1 reduced)."""
    out = []
    for line in read(root, INDEX).split("\n"):
        if line.strip():
            out.append(json.loads(line))
    return out


def reduce_record(r):
    return {"unit": r["unit"], "file": r["file"], "line": r["line"], "name": r["name"], "kind": r["kind"], "engine": r["engine"],
            "verdict": r["verdict"], "agree": r.get("agree"), "reached": sorted(r.get("reached") or []), "codes": sorted(r.get("codes") or [])}


def runner_bin(root, binp=None):
    if binp:  # an explicit binary is the one asked for: no fallback to another profile
        if not os.path.isfile(binp):
            raise SystemExit("no runner binary at %s" % binp)
        return binp
    binp = os.path.join(root, "prototype/target/release/caiman-proto")
    if not os.path.isfile(binp):
        binp = os.path.join(root, "prototype/target/debug/caiman-proto")
    if not os.path.isfile(binp):
        raise SystemExit("no runner binary: cargo build --release in prototype/ (or pass --bin)")
    return binp


def runner_paths(root, globs=None):
    """The runner's path arguments, expanded and sorted per glob, relative to the root (absolute outside it)."""
    out = []
    for g in globs or RUNNER_PATHS:
        for p in sorted(glob.glob(os.path.join(root, g))):
            rel = os.path.relpath(p, root)
            out.append(p if rel.startswith("..") else rel)
    return out


def write_index(root, raw_records):
    """Reduce, sort by (unit, engine) and write the index: the one writer of --refresh-index and --merge-index."""
    recs = [reduce_record(r) for r in raw_records]
    recs.sort(key=lambda r: (r["unit"], r["engine"]))
    with open(os.path.join(root, INDEX), "w", encoding="utf-8") as f:
        for r in recs:
            f.write(json.dumps(r, sort_keys=True) + "\n")
    return len(recs)


def _norm_rel(root, p):
    abs_p = os.path.abspath(p if os.path.isabs(p) else os.path.join(root, p))
    return os.path.relpath(abs_p, os.path.abspath(root)).replace("\\", "/").rstrip("/") or "."


def _matches_subset(file_rel, target_files, target_dirs):
    norm = file_rel.replace("\\", "/").lstrip("./")
    if norm in target_files:
        return True
    for d in target_dirs:
        if d == "." or norm == d or norm.startswith(d + "/"):
            return True
    return False


def refresh_index(root, binp=None, globs=None):
    binp = runner_bin(root, binp)
    paths = runner_paths(root, globs)
    target_files, target_dirs = set(), set()
    if globs is not None:
        for p in paths:
            rel = _norm_rel(root, p)
            if os.path.isdir(os.path.join(root, rel)):
                target_dirs.add(rel)
            else:
                target_files.add(rel)
        for g in globs:
            if not any(ch in g for ch in "*?[]"):
                rel = _norm_rel(root, g)
                if os.path.isdir(os.path.join(root, rel)):
                    target_dirs.add(rel)
                else:
                    target_files.add(rel)
        if not paths:
            existing = load_index(root)
            kept = [r for r in existing if not _matches_subset(r["file"], target_files, target_dirs)]
            if len(kept) == len(existing):
                raise SystemExit("refresh-index: no matching paths for %s" % ", ".join(globs))
            return write_index(root, kept)
    scratch = os.path.join(root, "scratch")
    tmp = os.path.join(scratch, "test_index.raw.%d.jsonl" % os.getpid()) if os.path.isdir(scratch) else "/tmp/caiman_test_index.raw.%d.jsonl" % os.getpid()
    if os.path.exists(tmp):
        os.remove(tmp)
    try:
        # the runner exits 1 when a unit fails; the index records the verdicts either way. The index records verdicts, not
        # speed: a 1 h unit limit (the gate's step limit) keeps a slow debug unit under load from turning into a timeout (B-756).
        p = subprocess.run([binp, "test"] + paths + ["--json", "--out", tmp, "--timeout-ms", RUNNER_TIMEOUT_MS], cwd=root,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if p.returncode not in (0, 1):
            raise SystemExit("refresh-index: runner exited %d" % p.returncode)
        if not os.path.isfile(tmp):
            raise SystemExit("refresh-index: runner wrote no output file")
        try:
            with open(tmp, encoding="utf-8") as fh:
                new_recs = [json.loads(l) for l in fh if l.strip()]
        except ValueError as e:
            raise SystemExit("refresh-index: invalid JSON from runner: %s" % e)
    finally:
        if os.path.exists(tmp):
            os.remove(tmp)
    if globs is None:
        return write_index(root, new_recs)
    new_files = {r["file"] for r in new_recs}
    kept = [r for r in load_index(root) if not _matches_subset(r["file"], target_files, target_dirs) and r["file"] not in new_files]
    return write_index(root, kept + new_recs)


# ---------- the runner in shards (lane 462, B-1310) ----------

def parse_shard(text):
    try:
        k, n = (int(x) for x in text.split("/"))
    except ValueError:
        raise SystemExit("shard expects K/N, got `%s`" % text)
    if not 1 <= k <= n:
        raise SystemExit("shard K/N needs 1 <= K <= N, got `%s`" % text)
    return k, n


def raw_shard_path(root, k, n):
    return os.path.join(root, RAW_DIR, "test_index.raw.%dof%d.jsonl" % (k, n))


def run_units(root, binp, shard, globs=None):
    """The gate step test_runner_units_KofN: the runner on every unit path, shard K of N; its exit code is the step's."""
    k, n = parse_shard(shard)
    p = subprocess.run([runner_bin(root, binp), "test"] + runner_paths(root, globs) + ["--shard", "%d/%d" % (k, n), "--timeout-ms", RUNNER_TIMEOUT_MS], cwd=root)
    return p.returncode if p.returncode >= 0 else 128 - p.returncode


def refresh_index_shard(root, binp, shard, globs=None):
    """The gate step matrix_index_KofN: the raw runner records of shard K, kept only when the run is trustworthy."""
    k, n = parse_shard(shard)
    final = raw_shard_path(root, k, n)
    tmp = final + ".tmp"
    os.makedirs(os.path.dirname(final), exist_ok=True)
    for f in (final, tmp):  # a stale file must never stand in for this run
        if os.path.exists(f):
            os.remove(f)
    # exit 1 = a unit failed: the index records verdicts and the diff check judges a changed one; any other code is a broken run
    p = subprocess.run([runner_bin(root, binp), "test"] + runner_paths(root, globs) + ["--shard", "%d/%d" % (k, n), "--json", "--out", os.path.relpath(tmp, root),
                        "--timeout-ms", RUNNER_TIMEOUT_MS], cwd=root)
    if p.returncode not in (0, 1):
        print("matrix_index_%dof%d: runner exit %d" % (k, n, p.returncode), file=sys.stderr)
        return remove_quietly(tmp)
    lines = []
    if os.path.isfile(tmp):
        for i, l in enumerate(open(tmp, encoding="utf-8"), 1):
            if not l.strip():
                continue
            try:
                json.loads(l)
            except ValueError:
                print("matrix_index_%dof%d: line %d is not JSON" % (k, n, i), file=sys.stderr)
                return remove_quietly(tmp)
            lines.append(l)
    if not lines:
        print("matrix_index_%dof%d: the raw file is empty or missing" % (k, n), file=sys.stderr)
        return remove_quietly(tmp)
    os.replace(tmp, final)
    print("index shard %d/%d: %d records" % (k, n, len(lines)))
    return 0


def remove_quietly(path):
    if os.path.exists(path):
        os.remove(path)
    return 1


def merge_index(root, n):
    """Read the N raw shard files and write the index exactly as the one process run does."""
    raws, seen, problems = [], {}, []
    for k in range(1, n + 1):
        path = raw_shard_path(root, k, n)
        if not os.path.isfile(path):
            problems.append("missing shard file %s" % os.path.relpath(path, root))
            continue
        for l in open(path, encoding="utf-8"):
            if not l.strip():
                continue
            r = json.loads(l)
            pair = (r["unit"], r["engine"])
            if pair in seen and seen[pair] != k:
                problems.append("%s %s is in two shard files (%dof%d and %dof%d)" % (pair[0], pair[1], seen[pair], n, k, n))
            seen.setdefault(pair, k)
            raws.append(r)
    if not problems and not raws:
        problems.append("the merged index is empty")
    if problems:
        for p in problems[:20]:
            print("--merge-index %d: %s" % (n, p), file=sys.stderr)
        return 1
    print("index: %d records from %d shard files" % (write_index(root, raws), n))
    return 0


def list_units(root, binp, paths, shard=None):
    """The (kind, key) lines of `runner test PATHS --list [--shard K/N]`: the unindented ones (the indented ones are `expect` rows)."""
    cmd = [binp, "test"] + paths + (["--shard", shard] if shard else []) + ["--list"]
    p = subprocess.run(cmd, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if p.returncode != 0:
        raise SystemExit("`%s` exited %d:\n%s" % (" ".join(cmd[:3] + ["..."] + cmd[-3:]), p.returncode, p.stderr[-2000:]))
    out = []
    for l in p.stdout.split("\n"):
        if l and not l[0].isspace():
            f = l.split("  ", 2)
            out.append((f[0], f[1] if len(f) > 1 else ""))
    return out


def check_shards(root, binp, n, globs=None):
    """Gate step runner_shards_cover: each unit of the unsharded list is in exactly one of the N shard lists."""
    binp = runner_bin(root, binp)
    paths = runner_paths(root, globs)
    full = collections.Counter(list_units(root, binp, paths))
    total = collections.Counter()
    for k in range(1, n + 1):
        part = list_units(root, binp, paths, "%d/%d" % (k, n))
        total.update(part)
        print("shard %d/%d: %d units (%.1f percent)" % (k, n, len(part), 100.0 * len(part) / max(1, sum(full.values()))))
    missing, extra = full - total, total - full
    u = sum(full.values())
    for kind_key in sorted(missing):
        print("missing from every shard: %s %s" % kind_key, file=sys.stderr)
    for kind_key in sorted(extra):
        print("in two shards (or not in the unsharded list): %s %s" % kind_key, file=sys.stderr)
    print("shards cover: %d units, %d shards, %d missing, %d duplicated" % (u, n, sum(missing.values()), sum(extra.values())))
    return 1 if (missing or extra or not u) else 0


def passing_units(index):
    """unit key -> {"kind", "file", "name", "engines": {engine: verdict}, "reached", "codes"} for units with no failing line."""
    units = {}
    for r in index:
        u = units.setdefault(r["unit"], {"kind": r["kind"], "file": r["file"], "name": r["name"], "engines": {}, "reached": set(), "codes": set(), "agree": True})
        u["engines"][r["engine"]] = r["verdict"]
        if r.get("agree") is False:
            u["agree"] = False
        u["reached"] |= set(r["reached"])
        u["codes"] |= set(r["codes"])
    # a unit whose engines disagree is a failure (the `diff` verdict), whatever each engine said alone
    return {k: u for k, u in units.items() if u["engines"] and u["agree"] and all(v == "pass" for v in u["engines"].values())}


# ---------- hollow units (lane 147, B-429) ----------
# A hollow test proves nothing (no check over a non-constant expression, no resource assertion), so it fills no cell. The
# tokens mirror prototype/src/lexer.rs. Unknown input is never hollow: a unit whose test item cannot be found counts as tested.

CM_ATOM = re.compile(r"(?P<id>[A-Za-z_][A-Za-z0-9_]*)|(?P<num>[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)")
CM_OPS2 = ("==", "=>", "!=", "<=", "<<", ">=", ">>", "&&", "||", "..", "::")
CM_ESCAPES = {"n": "\n", "t": "\t", "r": "\r", '"': '"', "\\": "\\"}
CHECK_AFTER = ("{", ";", "}", "=>", ",")
RESOURCE = re.compile(r"(?:allocs|bytes|peak)<=\+?[0-9]+|live==0")  # the limit words of prototype/src/testrun.rs parse_limit


def cm_number(s):
    """An int, or a float when the literal has a fraction or an exponent (Python refuses ints over 4300 digits: a float)."""
    return float(s) if re.search(r"[.eE]", s) or len(s) > 4000 else int(s)


def cm_tokens(text):
    """(kind, value, line) of the tokens of a .cm file as prototype/src/lexer.rs reads them: kinds id, num, str, op. Comments are
    skipped, escapes are decoded (an unknown escape keeps its character) and an unterminated string ends the list."""
    out, i, line, n = [], 0, 1, len(text)
    while i < n:
        c, m = text[i], CM_ATOM.match(text, i)
        if c == "\n":
            line += 1
            i += 1
        elif c.isspace():
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif c == '"':
            start, buf, i = line, [], i + 1
            while i < n and text[i] != '"':
                if text[i] == "\\" and i + 1 < n:
                    buf.append(CM_ESCAPES.get(text[i + 1], text[i + 1]))
                    line += text[i + 1] == "\n"
                    i += 2
                else:
                    buf.append(text[i])
                    line += text[i] == "\n"
                    i += 1
            if i >= n:
                return out
            out.append(("str", "".join(buf), start))
            i += 1
        elif m:
            out.append(("id", m.group(), line) if m.lastgroup == "id" else ("num", cm_number(m.group()), line))
            i = m.end()
        else:
            op = text[i:i + 2] if text[i:i + 2] in CM_OPS2 else c
            out.append(("op", op, line))
            i += len(op)
    return out


def test_body(tokens, line):
    """The tokens between the braces of the `test "name" { ... }` item whose `test` is on `line`; None when there is no such item
    or its braces do not balance."""
    for k in range(len(tokens) - 2):
        if tokens[k][:2] == ("id", "test") and tokens[k][2] == line and tokens[k + 1][0] == "str" and tokens[k + 2][:2] == ("op", "{"):
            depth = 0
            for j in range(k + 2, len(tokens)):
                if tokens[j][:2] == ("op", "{"):
                    depth += 1
                elif tokens[j][:2] == ("op", "}"):
                    depth -= 1
                    if depth == 0:
                        return tokens[k + 3:j]
            return None
    return None


def check_exprs(body):
    """Expression token lists of the `check` statements of a test body, also those nested in if, match arms and loops. A check
    starts the body or follows `{ ; } => ,`; its expression stops before a `;` or `,` at depth 0, or before a closing bracket
    that has no opening one."""
    out = []
    for k, (kind, val, _) in enumerate(body):
        if kind == "id" and val == "check" and (k == 0 or (body[k - 1][0] == "op" and body[k - 1][1] in CHECK_AFTER)):
            expr, depth = [], 0
            for t in body[k + 1:]:
                if t[0] == "op" and t[1] in (";", ",") and depth == 0:
                    break
                if t[0] == "op" and t[1] in ("(", "[", "{"):
                    depth += 1
                elif t[0] == "op" and t[1] in (")", "]", "}"):
                    if depth == 0:
                        break
                    depth -= 1
                expr.append(t)
            out.append(expr)
    return out


def need_bool(v):
    if not isinstance(v, bool):
        raise ValueError("not a bool")
    return v


def int_div(a, b):
    """Caiman's `/` on two ints: truncation toward zero (-7 / 2 is -3), with integer arithmetic so large ints stay exact."""
    q = abs(a) // abs(b)
    return q if (a < 0) == (b < 0) else -q


def int_rem(a, b):
    """Caiman's `%` on two ints: a - b * (a / b), so the sign follows the dividend (-7 % 2 is -1). Other operands are not constant."""
    if type(a) is not int or type(b) is not int:
        raise ValueError("% needs two ints")
    return a - b * int_div(a, b)


# operators of a constant expression, with Python semantics except int / and % (truncated toward zero, as Caiman does)
CONST_OR = {"||": lambda a, b: need_bool(a) or need_bool(b)}
CONST_AND = {"&&": lambda a, b: need_bool(a) and need_bool(b)}
CONST_CMP = {"==": lambda a, b: a == b, "!=": lambda a, b: a != b, "<": lambda a, b: a < b, "<=": lambda a, b: a <= b,
             ">": lambda a, b: a > b, ">=": lambda a, b: a >= b}
CONST_ADD = {"+": lambda a, b: a + b, "-": lambda a, b: a - b}
CONST_MUL = {"*": lambda a, b: a * b, "%": int_rem,
             "/": lambda a, b: int_div(a, b) if type(a) is int and type(b) is int else a / b}


def const_value(expr):
    """(True, value) when expr is literals and operators only (never eval; Python semantics, except that int / and % truncate as
    in Caiman); (False, None) for any other identifier or token, a parse error, or a failed operation (division by zero, a type error)."""
    toks, pos = list(expr), [0]

    def take(ops):
        if pos[0] < len(toks) and toks[pos[0]][0] == "op" and toks[pos[0]][1] in ops:
            pos[0] += 1
            return toks[pos[0] - 1][1]
        return None

    def primary():
        if pos[0] >= len(toks):
            raise ValueError("end of expression")
        kind, val = toks[pos[0]][0], toks[pos[0]][1]
        pos[0] += 1
        if kind in ("num", "str"):
            return val
        if kind == "id" and val in ("true", "false"):
            return val == "true"
        if kind == "op" and val == "(":
            v = orexpr()
            if take((")",)) is None:
                raise ValueError("missing )")
            return v
        raise ValueError("not a constant")

    def unary():
        op = take(("!", "-"))
        if op is None:
            return primary()
        v = unary()
        return -v if op == "-" else not need_bool(v)

    def binary(sub, table):  # left-associative level
        v = sub()
        op = take(table)
        while op is not None:
            v = table[op](v, sub())
            op = take(table)
        return v

    def mul():
        return binary(unary, CONST_MUL)

    def add():
        return binary(mul, CONST_ADD)

    def cmp():  # at most one comparison: `1 < 2 < 3` does not parse
        v = add()
        op = take(CONST_CMP)
        if op is None:
            return v
        v = CONST_CMP[op](v, add())
        if take(CONST_CMP) is not None:
            raise ValueError("chained comparison")
        return v

    def andexpr():
        return binary(cmp, CONST_AND)

    def orexpr():
        return binary(andexpr, CONST_OR)

    try:
        v = orexpr()
        if pos[0] != len(toks):
            raise ValueError("trailing tokens")
    except (ArithmeticError, TypeError, ValueError, RuntimeError, MemoryError):
        return False, None
    return True, v


def trivial_check(expr):
    """True when a check expression is a constant that holds (`check true;`, `check 1 == 1;`)."""
    ok, v = const_value(expr)
    return ok and v is True


def strip_outer_parens(toks):
    """Strip redundant outer `(...)` pairs when the leading `(` matches the trailing `)`."""
    toks = list(toks)
    while len(toks) >= 2 and toks[0][:2] == ("op", "(") and toks[-1][:2] == ("op", ")"):
        depth, matched_end = 0, False
        for idx, t in enumerate(toks):
            if t[:2] == ("op", "("):
                depth += 1
            elif t[:2] == ("op", ")"):
                depth -= 1
                if depth == 0:
                    matched_end = (idx == len(toks) - 1)
                    break
        if not matched_end:
            break
        toks = toks[1:-1]
    return toks


def split_top_level(toks, ops):
    """Split `toks` at depth 0 (`()[]{}`) on any operator in `ops` -> (parts, matched_ops)."""
    parts, found, cur, depth = [], [], [], 0
    for t in toks:
        if t[0] == "op" and t[1] in ("(", "[", "{"):
            depth += 1
        elif t[0] == "op" and t[1] in (")", "]", "}"):
            depth = max(0, depth - 1)
        elif depth == 0 and t[0] == "op" and t[1] in ops:
            parts.append(cur)
            found.append(t[1])
            cur = []
            continue
        cur.append(t)
    parts.append(cur)
    return parts, found


def resolve_alias(toks, aliases):
    """Resolve single-identifier `let` alias chains (up to 8 hops, cycle-safe) and strip outer parens."""
    cur, seen = strip_outer_parens(toks), set()
    for _ in range(8):
        if len(cur) == 1 and cur[0][0] == "id" and cur[0][1] in aliases and cur[0][1] not in seen:
            name = cur[0][1]
            seen.add(name)
            cur = strip_outer_parens(aliases[name])
        else:
            break
    return cur


def tautological_check(expr, aliases=None):
    """True for constant truths, reflexive comparisons (`==`, `<=`, `>=`, never `!=`), constant short-circuit `||`,
    conjunctions of tautologies, and single-assignment `let` alias tautologies (PV-3B, B-2290)."""
    aliases = aliases or {}
    expr = strip_outer_parens(expr)
    if not expr:
        return False
    if trivial_check(expr):
        return True
    parts, ops = split_top_level(expr, ("||",))
    if ops and all(parts):
        return any(tautological_check(p, aliases) for p in parts)
    parts, ops = split_top_level(expr, ("&&",))
    if ops and all(parts):
        return all(tautological_check(p, aliases) for p in parts)
    parts, ops = split_top_level(expr, ("==", "!=", "<", "<=", ">", ">="))
    if len(ops) == 1 and ops[0] in ("==", "<=", ">=") and len(parts) == 2 and parts[0] and parts[1]:
        lhs = [(k, v) for k, v, _ in resolve_alias(parts[0], aliases)]
        rhs = [(k, v) for k, v, _ in resolve_alias(parts[1], aliases)]
        return lhs == rhs
    return False


def _matching_brace(toks, open_idx):
    depth = 0
    for j in range(open_idx, len(toks)):
        if toks[j][:2] == ("op", "{"):
            depth += 1
        elif toks[j][:2] == ("op", "}"):
            depth -= 1
            if depth == 0:
                return j
    return None


def _find_top_brace(toks, start):
    """Index of the first `{` at paren/bracket depth 0 starting from `start`, or None."""
    depth = 0
    for j in range(start, len(toks)):
        t = toks[j]
        if t[0] == "op" and t[1] in ("(", "["):
            depth += 1
        elif t[0] == "op" and t[1] in (")", "]"):
            depth = max(0, depth - 1)
        elif t[:2] == ("op", "{") and depth == 0:
            return j
    return None


def _stmt_end(toks, start):
    """Index of the `;` ending a statement at depth 0, or len(toks)."""
    depth = 0
    for j in range(start, len(toks)):
        t = toks[j]
        if t[0] == "op" and t[1] in ("(", "[", "{"):
            depth += 1
        elif t[0] == "op" and t[1] in (")", "]", "}"):
            depth = max(0, depth - 1)
        elif t[:2] == ("op", ";") and depth == 0:
            return j
    return len(toks)


def _invalidate_alias(name, aliases):
    aliases.pop(name, None)
    dead = [k for k, v in aliases.items() if any(t[0] == "id" and t[1] == name for t in v)]
    for k in dead:
        aliases.pop(k, None)


def _parse_if_chain(toks, start):
    """Parse `if <cond> { ... } [else if <cond> { ... }]* [else { ... }]` -> ([(cond_or_None, block_toks)], next_idx) or None."""
    branches = []
    i, n = start, len(toks)
    while i < n and toks[i][:2] == ("id", "if"):
        b_open = _find_top_brace(toks, i + 1)
        if b_open is None:
            return None
        b_close = _matching_brace(toks, b_open)
        if b_close is None:
            return None
        branches.append((toks[i + 1:b_open], toks[b_open + 1:b_close]))
        i = b_close + 1
        if i < n and toks[i][:2] == ("id", "else"):
            if i + 1 < n and toks[i + 1][:2] == ("id", "if"):
                i += 1
                continue
            if i + 1 < n and toks[i + 1][:2] == ("op", "{"):
                e_close = _matching_brace(toks, i + 1)
                if e_close is None:
                    return None
                branches.append((None, toks[i + 2:e_close]))
                i = e_close + 1
            break
        break
    return branches, i


def _block_mutations(toks):
    """Identifiers declared with `var` or assigned with `id = ...` inside `toks`."""
    muts = set()
    for k in range(len(toks) - 1):
        if toks[k][:2] == ("id", "var") and toks[k + 1][0] == "id":
            muts.add(toks[k + 1][1])
        elif toks[k][0] == "id" and toks[k + 1][:2] == ("op", "=") and (k == 0 or toks[k - 1][:2] in (("op", ";"), ("op", "{"), ("op", "}")) or toks[k - 1][0] == "op" and toks[k - 1][1] in CHECK_AFTER):
            muts.add(toks[k][1])
    return muts


def _walk_match(toks, aliases, mut_vars, out):
    """Walk `match <expr> { pat => body, ... }` arms."""
    i, n = 0, len(toks)
    while i < n:
        if toks[i][:2] == ("op", "=>"):
            j = i + 1
            if j < n and toks[j][:2] == ("op", "{"):
                close = _matching_brace(toks, j)
                if close is None:
                    break
                _walk_block(toks[j + 1:close], dict(aliases), set(mut_vars), out)
                i = close + 1
                continue
            depth = 0
            k = j
            while k < n:
                t = toks[k]
                if t[0] == "op" and t[1] in ("(", "[", "{"):
                    depth += 1
                elif t[0] == "op" and t[1] in (")", "]", "}"):
                    depth = max(0, depth - 1)
                elif depth == 0 and t[0] == "op" and t[1] in (",", ";"):
                    k += 1
                    break
                k += 1
            _walk_block(toks[j:k], dict(aliases), set(mut_vars), out)
            i = k
            continue
        i += 1


def _walk_block(toks, aliases, mut_vars, out):
    """Collect reachable `(check_expr, aliases_snapshot)` pairs in `toks`, skipping dead literal branches."""
    i, n = 0, len(toks)
    while i < n:
        if toks[i][0] == "op" and toks[i][1] in (";", ","):
            i += 1
            continue
        if toks[i][:2] == ("id", "if"):
            parsed = _parse_if_chain(toks, i)
            if parsed is not None:
                branches, nxt = parsed
                all_muts = set()
                for cond, blk in branches:
                    if cond is None:
                        _walk_block(blk, dict(aliases), set(mut_vars), out)
                        all_muts |= _block_mutations(blk)
                        break
                    ok, val = const_value(cond)
                    if ok and val is False:
                        continue
                    _walk_block(blk, dict(aliases), set(mut_vars), out)
                    all_muts |= _block_mutations(blk)
                    if ok and val is True:
                        break
                for m in all_muts:
                    mut_vars.add(m)
                    _invalidate_alias(m, aliases)
                i = nxt
                continue
        if toks[i][:2] in (("id", "while"), ("id", "for"), ("id", "loop")):
            kw = toks[i][1]
            b_open = (i + 1) if (kw == "loop" and i + 1 < n and toks[i + 1][:2] == ("op", "{")) else _find_top_brace(toks, i + 1)
            if b_open is not None:
                b_close = _matching_brace(toks, b_open)
                if b_close is not None:
                    cond = toks[i + 1:b_open]
                    blk = toks[b_open + 1:b_close]
                    ok, val = const_value(cond) if kw == "while" else (False, None)
                    if not (ok and val is False):
                        for m in _block_mutations(blk):
                            mut_vars.add(m)
                            _invalidate_alias(m, aliases)
                        _walk_block(blk, dict(aliases), set(mut_vars), out)
                    i = b_close + 1
                    continue
        if toks[i][:2] == ("id", "match"):
            b_open = _find_top_brace(toks, i + 1)
            if b_open is not None:
                b_close = _matching_brace(toks, b_open)
                if b_close is not None:
                    blk = toks[b_open + 1:b_close]
                    _walk_match(blk, aliases, mut_vars, out)
                    for m in _block_mutations(blk):
                        mut_vars.add(m)
                        _invalidate_alias(m, aliases)
                    i = b_close + 1
                    continue
        if toks[i][:2] == ("op", "{"):
            b_close = _matching_brace(toks, i)
            if b_close is not None:
                blk = toks[i + 1:b_close]
                _walk_block(blk, dict(aliases), set(mut_vars), out)
                for m in _block_mutations(blk):
                    mut_vars.add(m)
                    _invalidate_alias(m, aliases)
                i = b_close + 1
                continue
        b_open = None
        pdepth = 0
        for j in range(i, n):
            t = toks[j]
            if t[0] == "op" and t[1] in ("(", "["):
                pdepth += 1
            elif t[0] == "op" and t[1] in (")", "]"):
                pdepth = max(0, pdepth - 1)
            elif pdepth == 0 and t[:2] == ("op", ";"):
                break
            elif pdepth == 0 and t[:2] == ("op", "{"):
                b_open = j
                break
        if b_open is not None and toks[i][:2] not in (("id", "let"), ("id", "var"), ("id", "check")):
            b_close = _matching_brace(toks, b_open)
            if b_close is not None and (b_close + 1 >= n or toks[b_close + 1][:2] != ("op", ";")):
                blk = toks[b_open + 1:b_close]
                _walk_block(blk, dict(aliases), set(mut_vars), out)
                for m in _block_mutations(blk):
                    mut_vars.add(m)
                    _invalidate_alias(m, aliases)
                i = b_close + 1
                continue
        if toks[i][:2] == ("id", "check"):
            expr, depth = [], 0
            j = i + 1
            while j < n:
                t = toks[j]
                if t[0] == "op" and t[1] in (";", ",") and depth == 0:
                    j += 1
                    break
                if t[0] == "op" and t[1] in ("(", "[", "{"):
                    depth += 1
                elif t[0] == "op" and t[1] in (")", "]", "}"):
                    if depth == 0:
                        break
                    depth -= 1
                expr.append(t)
                j += 1
            out.append((expr, dict(aliases)))
            i = j
            continue
        end = _stmt_end(toks, i)
        stmt = toks[i:end]
        if stmt and stmt[0][:2] == ("id", "let") and len(stmt) >= 4 and stmt[1][0] == "id":
            name = stmt[1][1]
            eq_idx = None
            depth = 0
            for idx in range(2, len(stmt)):
                t = stmt[idx]
                if t[0] == "op" and t[1] in ("(", "[", "{"):
                    depth += 1
                elif t[0] == "op" and t[1] in (")", "]", "}"):
                    depth = max(0, depth - 1)
                elif t[:2] == ("op", "=") and depth == 0:
                    eq_idx = idx
                    break
            if eq_idx is not None and (eq_idx == 2 or stmt[2][:2] == ("op", ":")):
                rhs = strip_outer_parens(stmt[eq_idx + 1:])
                _invalidate_alias(name, aliases)
                if rhs and not any(t[0] == "id" and t[1] == name for t in rhs):
                    aliases[name] = rhs
        elif stmt and stmt[0][:2] == ("id", "var") and len(stmt) >= 2 and stmt[1][0] == "id":
            name = stmt[1][1]
            mut_vars.add(name)
            _invalidate_alias(name, aliases)
        else:
            if len(stmt) >= 2 and stmt[0][0] == "id" and stmt[1][:2] == ("op", "="):
                name = stmt[0][1]
                mut_vars.add(name)
                _invalidate_alias(name, aliases)
            for t in stmt:
                if t[0] == "id" and t[1] in mut_vars:
                    _invalidate_alias(t[1], aliases)
        i = end + 1 if end < n else n


def reachable_checks(body):
    """List of `(check_expr_tokens, aliases)` reachable in `body` (skips dead literal branches)."""
    out = []
    _walk_block(body, {}, set(), out)
    return out


def resource_word(tok):
    """True for a word the runner reads as a limit (prototype/src/testrun.rs parse_limit): RESOURCE, with a u64 number."""
    digits = tok.partition("<=")[2].lstrip("+").lstrip("0") or "0"
    return RESOURCE.fullmatch(tok) is not None and len(digits) <= 20 and int(digits) < 2 ** 64


def resource_assertion(lines, line):
    """True when a `//` comment directly above the test item (1-based `line`) has a limit word after `expect:`, read as
    prototype/src/testrun.rs item_header reads it: the comment text starts with `expect:`; words split on spaces and commas."""
    i = min(line, len(lines)) - 2
    while i >= 0 and lines[i].lstrip().startswith("//"):
        body = lines[i].lstrip().lstrip("/").strip()
        if body.startswith("expect:") and any(resource_word(w) for w in re.split(r"[\s,]+", body[len("expect:"):])):
            return True
        i -= 1
    return False


def hollow_unit(root, key, u, cache):
    """True for a test unit whose reachable checks are all constant/tautological (or absent) and that has no resource assertion.
    `key` is file:line (or file:line:index); `cache` maps a file to (its lines, its tokens), so each file is read and tokenized once."""
    if u["kind"] != "test":
        return False
    if u["file"] not in cache:
        text = read(root, u["file"])
        cache[u["file"]] = (text.split("\n"), cm_tokens(text))
    lines, tokens = cache[u["file"]]
    line = int(key.split(":")[1])
    body = test_body(tokens, line)
    if body is None or resource_assertion(lines, line):
        return False
    return all(tautological_check(e, aliases) for e, aliases in reachable_checks(body))


def hollow_units(root, units):
    """Sorted keys of the passing units that are hollow (they fill no cell)."""
    cache = {}
    return sorted(k for k, u in units.items() if hollow_unit(root, k, u, cache))


def filling_units(root, units=None):
    """`units` (default: every passing unit of the index) without the hollow ones: the units that fill cells."""
    units = passing_units(load_index(root)) if units is None else units
    hs = set(hollow_units(root, units))
    return {k: u for k, u in units.items() if k not in hs}


# ---------- rule and code evidence ----------

def rust_code_assertions(root):
    """Codes asserted by Rust tests: an `E0000` literal on a line that asserts something (unverified beyond the line shape)."""
    codes = set()
    files = glob.glob(os.path.join(root, "prototype/src/*_tests.rs")) + glob.glob(os.path.join(root, "prototype/tests/*.rs"))
    for f in files:
        lint = os.path.basename(f) == "lint_size_tests.rs"
        for line in open(f, encoding="utf-8", errors="replace"):
            if ASSERT_LINE.search(line) and '"' in line:
                codes |= set(CODE.findall(line))
            if lint and ('"E"' in line or "for c in [" in line):
                codes |= {"E" + d for d in re.findall(r'"(16\d\d)"', line)}  # the lint tests write codes as digits: fires(&a, "E", "1602")
    return codes


def cm_code_assertions(root):
    """Codes asserted by legacy .cm programs: `// expect: compile E…` headers and caret lines."""
    codes = set()
    for d in ("prototype/tests", "prototype/examples"):
        for f in glob.glob(os.path.join(root, d, "**", "*.cm"), recursive=True):
            if os.sep + "testing" + os.sep in f:
                continue  # runner files come through the index (passing units only)
            for line in open(f, encoding="utf-8", errors="replace"):
                m = re.match(r"\s*//\s*expect:\s*compile\s+(E\d{4})", line)
                if m:
                    codes.add(m.group(1))
                codes |= set(re.findall(r"//\s*\^\s*(E\d{4})", line))
    return codes


def rule_header_tags(root, rel):
    """`// rule: R-MAT-5, R-MAT-6` comment lines of a .cm file (attribution by hand, checked against the universe)."""
    out = set()
    for line in read(root, rel).split("\n"):
        m = re.match(r"\s*//\s*rule:\s*(.*)$", line)
        if m:
            out |= set(re.findall(r"R-[A-Z]+-\d+", m.group(1)))
    return out


def rust_rule_tests(root, universe):
    """rule id -> {"ok": n, "fail": n} from test function names `<family>_<n>_<ok|fail>_...` of prototype/src/*_tests.rs."""
    out = {}
    for f in sorted(glob.glob(os.path.join(root, "prototype/src/*_tests.rs"))):
        for m in re.finditer(r"^fn ([a-z]+)_(\d+)_([a-z]+)", open(f, encoding="utf-8", errors="replace").read(), re.M):
            rid = "R-%s-%s" % (FAMILY.get(m.group(1), m.group(1).upper()), m.group(2))
            if rid in universe:
                d = out.setdefault(rid, {"ok": 0, "fail": 0})
                d["fail" if m.group(3) == "fail" else "ok"] += 1
    return out


_SUFFIX = re.compile(r"^(R-[A-Z]+-\d+)[a-z]$")


def fold_id(k):
    """A letter-suffixed mutation case id (R-SLC-1a) folds into its base rule (R-SLC-1); any other id is returned as is."""
    m = _SUFFIX.match(k)
    return m.group(1) if m else k


def rule_mutation_kills(root, universe):
    """rule id -> (killed, total) from prototype/tests/rule_mutations.json (written by mutation_tests.rs).
    Suffixed case ids fold into the base rule by summing killed and total (B-179)."""
    p = os.path.join(root, RULE_MUTATIONS)
    out = {}
    if os.path.isfile(p):
        for k, v in json.load(open(p)).items():
            b = fold_id(k)
            if b in universe:
                kk, tt = out.get(b, (0, 0))
                out[b] = (kk + v[0], tt + v[1])
        return out
    for m in re.finditer(r'rule: "(R-[A-Z]+-\d+)[a-z]?"', read(root, "prototype/src/mutation_tests.rs")):
        b = m.group(1)
        if b in universe:
            kk, tt = out.get(b, (0, 0))
            out[b] = (kk + 1, tt + 1)
    return out


def program_attributions(root, universe):
    """repo-relative program path -> (rule ids, "tag" or "name") of the differential corpus (prototype/tests/programs and
    prototype/examples). A `// rule:` tag naming a rule of the universe attributes a program; without one, its file name
    `<family>_<n>_ok|run` does (unverified beyond the name). Only programs attributed to a rule are listed."""
    out = {}
    for d in ("prototype/tests/programs", "prototype/examples"):
        for f in sorted(glob.glob(os.path.join(root, d, "*.cm"))):
            rel = d + "/" + os.path.basename(f)
            tagged = rule_header_tags(root, rel) & universe
            m = re.match(r"([a-z_]+?)_(\d+)[a-z]?_(ok|run)", os.path.basename(f))
            rid = "R-%s-%s" % (FAMILY.get(m.group(1), m.group(1).upper()), m.group(2)) if m else None
            if tagged:
                out[rel] = (tagged, "tag")
            elif rid in universe:
                out[rel] = ({rid}, "name")
    return out


def program_diffs(root, universe):
    """rule id -> "tag" when a tagged program names it, else "name": the rules of the differential corpus (diff, asan, leak)."""
    out = {}
    for rids, how in program_attributions(root, universe).values():
        for rid in rids:
            if out.get(rid) != "tag":
                out[rid] = how
    return out


def corpus_counts(root, universe):
    """(rules, rules by a tag, rules by file name only, programs by a tag) of the differential corpus."""
    diffs = program_diffs(root, universe)
    tags = sum(1 for how in diffs.values() if how == "tag")
    progs = sum(1 for _, how in program_attributions(root, universe).values() if how == "tag")
    return len(diffs), tags, len(diffs) - tags, progs


def emitted_codes(root):
    """Codes that the Rust sources (not the test files) can emit: an `E0000` literal outside *_tests.rs. Lane 239: lint_size.rs
    writes its codes as digit strings (`=> "1601"`), so its `=> "16dd"` arms count too, as `E16dd`."""
    codes = set()
    for f in glob.glob(os.path.join(root, "prototype/src/*.rs")):
        if f.endswith("_tests.rs"):
            continue
        text = open(f, encoding="utf-8", errors="replace").read()
        codes |= set(CODE.findall(text))
        if os.path.basename(f) == "lint_size.rs":  # lane 239: digit-string codes, `=> "1601"`
            codes |= {"E" + d for d in re.findall(r'=> "(16\d\d)"', text)}
    return codes


def evaluate_rules(root, uni, units):
    """rule id -> set of filled kinds; code -> sources that assert it."""
    rules = set(uni["rules"])
    codes = uni["codes"]
    cells = {r: set() for r in rules}
    asserted = {c: set() for c in codes}
    # Rust unit tests by name
    for rid, d in rust_rule_tests(root, rules).items():
        cells[rid].add("unit")
        if d["fail"]:
            cells[rid].add("compile_fail")
    # codes asserted by Rust tests and by legacy programs
    for c in rust_code_assertions(root) & set(codes):
        asserted[c].add("rust")
    for c in cm_code_assertions(root) & set(codes):
        asserted[c].add("cm")
    # runner units (passing only)
    for key, u in units.items():
        names = rule_of_name(os.path.splitext(os.path.basename(u["file"]))[0], rules) | rule_of_name(u["name"], rules) | (rule_header_tags(root, u["file"]) & rules)
        both = len(u["engines"]) >= 2
        for rid in names:
            cells[rid].add("unit")
            if u["kind"] == "compile_fail":
                cells[rid].add("compile_fail")
            elif both:
                cells[rid].add("diff")
        if u["kind"] == "compile_fail":
            for c in u["codes"]:
                if c in asserted:
                    asserted[c].add("runner")
    # a code asserted anywhere fills unit and compile_fail of the rules it enforces
    for c, srcs in asserted.items():
        if srcs:
            for rid in codes[c]:
                if rid in cells:
                    cells[rid] |= {"unit", "compile_fail"}
    for rid in program_diffs(root, rules):
        cells[rid] |= {"diff", "asan", "leak"}
    for rid, (k, t) in rule_mutation_kills(root, rules).items():
        if k > 0:
            cells[rid].add("mutation")
    return cells, asserted


# ---------- core pieces ----------

def evaluate_core(root, units):
    import core_map as cm
    res = cm.scan(root)
    return [{"id": p["id"], "kinds": set(p["test_kinds"])} for p in res["pieces"]], res


# ---------- matrix ----------

def evaluate(root):
    uni = mu.load(root)
    units = passing_units(load_index(root))
    hollow = hollow_units(root, units)
    hs = set(hollow)
    rcells, asserted = evaluate_rules(root, uni, {k: u for k, u in units.items() if k not in hs})
    pieces, _ = evaluate_core(root, units)
    return {"universe": uni, "units": units, "hollow": hollow, "emitted": emitted_codes(root), "rules": rcells, "codes": asserted, "core": {p["id"]: p["kinds"] for p in pieces}}


def empties(ev):
    """The set of empty cells as strings `section|id|kind`."""
    out = set()
    for rid, ks in ev["rules"].items():
        out |= {"rule|%s|%s" % (rid, k) for k in RULE_KINDS if k not in ks}
    for c, srcs in ev["codes"].items():
        if not srcs:
            out.add("code|%s|asserted" % c)
    for pid, ks in ev["core"].items():
        out |= {"core|%s|%s" % (pid, k) for k in CORE_KINDS if k not in ks}
    return out


def universe_ids(ev):
    return {"rule": sorted(ev["rules"]), "code": sorted(ev["codes"]), "core": sorted(ev["core"])}


def unit_empty(ev):
    """Rows whose unit cell is empty: rules, codes (not asserted), core pieces."""
    return {"rule": sorted(r for r, ks in ev["rules"].items() if "unit" not in ks),
            "code": sorted(c for c, s in ev["codes"].items() if not s),
            "core": sorted(p for p, ks in ev["core"].items() if "unit" not in ks)}


def load_baseline(root):
    p = os.path.join(root, BASELINE)
    return json.load(open(p)) if os.path.isfile(p) else None


def baseline_status(root, ev=None):
    """Compare tools/matrix_baseline.json against evaluate(root) without running any runner pass (B-1324)."""
    ev = ev or evaluate(root)
    base = load_baseline(root)
    cur = empties(ev)
    ids = universe_ids(ev)
    if base is None:
        return {"missing": True, "stale": True, "new_ids": ids, "removed_ids": {"rule": [], "code": [], "core": []},
                "newly_filled": [], "regressed": []}
    new_ids = {}
    removed_ids = {}
    for sec in ("rule", "code", "core"):
        known = set(base["universe"][sec])
        cur_s = set(ids[sec])
        new_ids[sec] = sorted(cur_s - known)
        removed_ids[sec] = sorted(known - cur_s)
    prev = set(base["empty"])
    cur_in_base = {c for c in cur if c.split("|")[1] in set(base["universe"][c.split("|")[0]])}
    newly_filled = sorted(c for c in prev if c not in cur and c.split("|")[1] in set(ids[c.split("|")[0]]))
    regressed = sorted(c for c in cur_in_base if c not in prev)
    stale = bool(any(new_ids.values()) or any(removed_ids.values()) or newly_filled or regressed)
    return {"missing": False, "stale": stale, "new_ids": new_ids, "removed_ids": removed_ids,
            "newly_filled": newly_filled, "regressed": regressed}


def gate(root, ev=None):
    """(blocking list, report lines). Blocking: new id without a unit test; a cell empty now that was filled in the baseline."""
    ev = ev or evaluate(root)
    base = load_baseline(root)
    cur = empties(ev)
    blocking = []
    ue = unit_empty(ev)
    if base is None:
        blocking.append("no %s: run matrix_gen.py --update-baseline and commit it" % BASELINE)
        return blocking, report(ev, None)
    ids = universe_ids(ev)
    for section in ("rule", "code", "core"):
        known = set(base["universe"][section])
        for i in ids[section]:
            if i not in known and i in ue[section]:
                what = {"rule": "rule id", "code": "error code", "core": "public function"}[section]
                blocking.append("new %s %s has no unit test (delta rule: add a passing test that fills its unit cell)" % (what, i))
    prev = set(base["empty"])
    for cell in sorted(cur):
        sec, i, kind = cell.split("|")
        if i in set(base["universe"][sec]) and cell not in prev:
            blocking.append("ratchet: %s was filled in the baseline and is empty now (a test was deleted or stopped passing)" % cell)
    return blocking, report(ev, base)


def kill_rates(root):
    """(rule killed, rule total, std killed, std total) for the report."""
    rk = rule_mutation_kills(root, set(mu.load(root)["rules"]))
    rows = [(k, t) for k, t in rk.values()]
    sp = os.path.join(root, STD_MUTATIONS)
    std = json.load(open(sp)) if os.path.isfile(sp) else {}
    sk = sum(v.get("killed", 0) for v in std.values())
    st = sum(v.get("mutants", 0) for v in std.values())
    return sum(k for k, _ in rows), sum(t for _, t in rows), sk, st


def fam_counts(ev):
    fams = {}
    for rid, ks in ev["rules"].items():
        f = mu.family(rid)
        e = sum(1 for k in RULE_KINDS if k not in ks)
        d = fams.setdefault(f, [0, 0, 0])
        d[0] += 1; d[1] += e; d[2] += 1 if "unit" not in ks else 0
    return fams


def report(ev, base, root=None):
    cur = empties(ev)
    by = {}
    for c in cur:
        sec, _, kind = c.split("|")
        by[(sec, kind)] = by.get((sec, kind), 0) + 1
    lines = ["empty cells: %d (rules %d, codes %d, core %d)" % (
        len(cur), sum(v for (s, _), v in by.items() if s == "rule"), by.get(("code", "asserted"), 0), sum(v for (s, _), v in by.items() if s == "core"))]
    if base is not None:
        lines.append("baseline: %d" % len(base["empty"]))
    lines.append("codes asserted: %d of %d" % (sum(1 for s in ev["codes"].values() if s), len(ev["codes"])))
    return lines


def render(root, ev):
    uni = ev["universe"]
    cur = empties(ev)
    rk, rt, sk, st = kill_rates(root)
    nrule = len(ev["rules"]) * len(RULE_KINDS)
    ncore = len(ev["core"]) * len(CORE_KINDS)
    ncode = len(ev["codes"])
    e = {s: sum(1 for c in cur if c.startswith(s + "|")) for s in ("rule", "code", "core")}
    nr, nt, nn, npr = corpus_counts(root, set(uni["rules"]))
    out = ["# MATRIX (generated by tools/matrix_gen.py; do not edit)", "",
           "Status: current", "Area: core map", "Generated by: tools/matrix_gen.py", "",
           "**Cells:** rules %d, empty %d; codes %d, unasserted %d; core %d, empty %d; total empty %d of %d." % (
               nrule, e["rule"], ncode, e["code"], ncore, e["core"], len(cur), nrule + ncode + ncore),
           "", "**Mutation kill rate (always read the counts next to it):** rule mutants %d of %d killed (%.1f%%); std mutants %d of %d killed (%.1f%%); "
           "hollow units: %d." % (rk, rt, 100.0 * rk / rt if rt else 0.0, sk, st, 100.0 * sk / st if st else 0.0, len(ev["hollow"]))]
    if ev["hollow"]:
        out.append("Hollow units (a test with no check over a non-constant expression and no resource assertion; they fill no cell): "
                   + ", ".join("`%s`" % k for k in ev["hollow"]))
    out += ["",
           "Universe: %d rule ids (docs/spec/CORE_CALCULUS.md), %d error codes (docs/spec/ERROR_CODES.md), %d core pieces (`// core:` entries)." % (
               len(uni["rules"]), len(uni["codes"]), len(ev["core"])),
           "Differential corpus (diff, asan, leak): %d rules, %d by a `// rule:` tag, %d by file name only (%d cells attributed by name only, "
           "unverified beyond the name); %d programs tagged." % (nr, nt, nn, 3 * nn, npr),
           "Cells are filled by passing tests only (a hollow unit fills no cell): the runner index (`prototype/tests/test_index.jsonl`), Rust test names and code",
           "literals, and the legacy differential corpus (matched by a `// rule:` tag first and by program file name second, unverified beyond the name).",
           "`unit` = any passing positive or negative test of the row; `compile_fail` = a passing negative test (a `compile_fail` file with the rule's code,",
           "or a Rust `_fail_` test, or a code assertion); `diff` = both engines agree on a passing unit; `asan` and `leak` fill with the corpus run (same harness).",
           "`.` is an empty cell.",
           "Gate (tools/matrix_gen.py --check): BLOCKING = a new rule, code or public function without a unit test; a cell that was filled in",
           "`tools/matrix_baseline.json` and is empty now (ratchet). REPORTING = the counts here and the hollow units (never blocking). Weak spots of this",
           "matrix: docs/TESTING_RUNNER.md section 7.", ""]
    fams = fam_counts(ev)
    out += ["## Rule families (rules, empty cells, rules with no unit test)", "", "| family | rules | empty | no unit |", "|---|---|---|---|"]
    for f in sorted(fams, key=lambda f: (-fams[f][1], f)):
        out.append("| %s | %d | %d | %d |" % (f, fams[f][0], fams[f][1], fams[f][2]))
    kills = rule_mutation_kills(root, set(ev["rules"]))
    out += ["", "## Language rules (%d)" % len(ev["rules"]), "", "| rule | " + " | ".join(RULE_KINDS) + " | empty | killed/mutants |", "|---|" + "---|" * (len(RULE_KINDS) + 2)]
    for r in sorted(ev["rules"]):
        ks = ev["rules"][r]
        kt = "%d/%d" % kills[r] if r in kills else "-"
        out.append("| %s | %s | %d | %s |" % (r, " | ".join("x" if k in ks else "." for k in RULE_KINDS), sum(1 for k in RULE_KINDS if k not in ks), kt))
    nospec = sorted(c for c in ev["codes"] if c not in ev["emitted"])
    out += ["", "## Error codes (%d; asserted by a passing test: %d; named in the table but never emitted by the prototype: %d)" % (ncode, ncode - e["code"], len(nospec)),
            "", "A code the prototype never emits cannot get a test; those rows stay empty (and count) until the feature exists: " + (", ".join(nospec) or "none") + ".", "", "| code | rules | asserted by | emitted by the prototype |", "|---|---|---|---|"]
    for c in sorted(ev["codes"]):
        out.append("| %s | %s | %s | %s |" % (c, ", ".join(uni["codes"][c]) or "-", ", ".join(sorted(ev["codes"][c])) or ".", "yes" if c in ev["emitted"] else "no"))
    out += ["", "## Core pieces (%d)" % len(ev["core"]), "", "| id | " + " | ".join(CORE_KINDS) + " | empty |", "|---|" + "---|" * (len(CORE_KINDS) + 1)]
    for p in sorted(ev["core"]):
        ks = ev["core"][p]
        out.append("| %s | %s | %d |" % (p, " | ".join("x" if k in ks else "." for k in CORE_KINDS), sum(1 for k in CORE_KINDS if k not in ks)))
    return "\n".join(out) + "\n"


def update_baseline(root, ev, force=None):
    base = load_baseline(root)
    cur = empties(ev)
    if base is not None and not force:
        raised = [c for c in cur if c.split("|")[1] in set(base["universe"][c.split("|")[0]]) and c not in set(base["empty"])]
        if raised:
            raise SystemExit("refused: %d cells are empty now that were filled in the baseline (first: %s); fix the tests, or pass --force-raise REASON" % (len(raised), raised[0]))
    data = {"version": 1, "note": "ratchet baseline of tools/matrix_gen.py (lane 040); lower it, never raise it by hand",
            "universe": universe_ids(ev), "empty": sorted(cur)}
    if force:
        data["raised_because"] = force
    with open(os.path.join(root, BASELINE), "w") as f:
        json.dump(data, f, indent=0, sort_keys=True)
        f.write("\n")


def root_of(argv):
    if "--root" in argv:
        return os.path.abspath(argv[argv.index("--root") + 1])
    return mu.root_default()


# ---------- runner selectors (lane 144 R1): the units of one matrix row, for `caiman-proto test --piece/--rule/--code` ----------
# Read-only: no evaluate() of the matrix. A piece is reached by its function name (the index `reached` field holds
# function names); a piece value may be the piece id (std.data.tx_parse_int) or that function name (tx_parse_int).

SELECT_KINDS = ("piece", "rule", "code")
HUNK = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
CALCULUS = "docs/spec/CORE_CALCULUS.md"
LONG_LIST = 40  # more valid values than this: an unknown value lists the 20 closest instead
CLOSEST = 20


def levenshtein(a, b):
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


@functools.lru_cache(maxsize=None)
def piece_table(root):
    """(piece id, function name or None) of every core piece (the matrix rows of kind core)."""
    import core_map as cm
    return tuple((p["id"], p["fn"]) for p in cm.scan(root)["pieces"])


def piece_fns(root, value):
    """Function names a `--piece` value reaches by, or None when the value is no core piece id or function name."""
    table = piece_table(root)
    by_id = [f for i, f in table if i == value]
    if by_id:
        return {f for f in by_id if f}
    if value in {f for _, f in table if f}:
        return {value}
    return None


def piece_values(root):
    """Ids of the core pieces (the valid values of `--values piece`)."""
    return sorted({i for i, _ in piece_table(root)})


def valid_values(root, kind):
    if kind == "rule":
        return sorted(mu.load(root)["rules"])
    if kind == "code":
        return sorted(mu.load(root)["codes"])
    return piece_values(root)


def unknown_message(root, kind, value):
    valid = valid_values(root, kind)
    if kind == "piece" and len(valid) > LONG_LIST:
        # ids and function names are both accepted, so both are candidates
        cands = sorted({i for i, _ in piece_table(root)} | {f for _, f in piece_table(root) if f})
        close = sorted(cands, key=lambda t: (not (t.startswith(value) or t.endswith(value)), levenshtein(value, t), t))[:CLOSEST]
        return "unknown %s `%s`; valid values: the %d closest: %s (%d %s values in total; python3 tools/matrix_gen.py --values %s lists the ids)" % (
            kind, value, CLOSEST, ", ".join(close), len(valid), kind, kind)
    return "unknown %s `%s`; valid values: %s" % (kind, value, ", ".join(valid))


def index_units(root):
    """unit key -> {file, name, reached, codes} from every record of the index (every verdict; selection is about reaching)."""
    units = {}
    for r in load_index(root):
        u = units.setdefault(r["unit"], {"file": r["file"], "name": r["name"], "reached": set(), "codes": set()})
        u["reached"] |= set(r["reached"])
        u["codes"] |= set(r["codes"])
    return units


def unit_rules(root, file, name, rules, tags):
    """The rule ids a runner unit is attributed to: the same attribution as evaluate_rules (file stem, unit name, `// rule:` tags)."""
    if file not in tags:
        tags[file] = rule_header_tags(root, file) & rules
    stem = os.path.splitext(os.path.basename(file))[0]
    return rule_of_name(stem, rules) | rule_of_name(name, rules) | tags[file]


def select_units(root, kind, value):
    """Sorted unit keys (file:line) of one matrix row. Raises ValueError with the message for an unknown kind or value."""
    if kind not in SELECT_KINDS:
        raise ValueError("unknown kind `%s`; kinds: %s" % (kind, ", ".join(SELECT_KINDS)))
    units = index_units(root)
    if kind == "piece":
        fns = piece_fns(root, value)
        if fns is None:
            raise ValueError(unknown_message(root, kind, value))
        return sorted(k for k, u in units.items() if u["reached"] & fns)
    if kind == "code":
        if value not in mu.load(root)["codes"]:
            raise ValueError(unknown_message(root, kind, value))
        return sorted(k for k, u in units.items() if value in u["codes"])
    rules = set(mu.load(root)["rules"])
    if value not in rules:
        raise ValueError(unknown_message(root, kind, value))
    tags = {}
    return sorted(k for k, u in units.items() if value in unit_rules(root, u["file"], u["name"], rules, tags))


def git_text(root, args):
    p = subprocess.run(["git"] + args, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if p.returncode:
        raise RuntimeError("git %s failed: %s" % (" ".join(args), p.stderr.strip()))
    return p.stdout


def diff_hunks(root, base):
    """path -> [(lo, hi, body)] from `git diff -U0 base`: new-file lines lo..hi (a pure deletion is the point after lo),
    body = the added and removed lines of the hunk."""
    out, cur, hunk, in_hunk = {}, None, None, False
    for line in git_text(root, ["diff", "-U0", "--no-color", "--no-ext-diff", base, "--"]).split("\n"):
        if line.startswith("diff --git "):
            cur, in_hunk = None, False
        elif not in_hunk and line.startswith("+++ "):
            p = line[4:]
            cur = p[2:] if p.startswith("b/") else None
            if cur is not None:
                out.setdefault(cur, [])
        elif line.startswith("@@") and cur is not None:
            m = HUNK.match(line)
            c = int(m.group(1))
            d = int(m.group(2)) if m.group(2) is not None else 1
            lo, hi = (c, c) if d == 0 else (c, c + d - 1)
            hunk = (max(lo, 1), max(hi, 1), [])
            out[cur].append(hunk)
            in_hunk = True
        elif in_hunk and cur is not None and line[:1] in ("+", "-"):
            hunk[2].append(line[1:])
    return out


def file_pieces(root, rel):
    """(function name, first line, last line) of every core piece of a file: from its entry to the line before the next function."""
    import core_map as cm
    for path, r, c_like, _ in cm.layer_files(root):
        if r == rel:
            entries, fns = cm.scan_file(path, rel, c_like)
            nlines = len(read(root, rel).split("\n"))
            out = []
            for e in entries:
                if e["fn"] and e.get("fn_line"):
                    nxt = min([l for l, _ in fns if l > e["fn_line"]], default=nlines + 1)
                    out.append((e["fn"], e["line"], nxt - 1))
            return out
    return []


def changed_units(root, base="HEAD"):
    """Lines `unit <key>` (units of the core pieces and rules that a change touches) and `file <path>` (a changed file with a
    hunk that maps to no piece or rule, or a file that maps to none at all: it keeps whole-file reach)."""
    if base.startswith("-"):
        raise RuntimeError("--since expects a commit, got `%s`" % base)
    rules = set(mu.load(root)["rules"])
    tracked = [l for l in git_text(root, ["diff", "--name-only", base, "--"]).split("\n") if l]
    untracked = [l for l in git_text(root, ["ls-files", "--others", "--exclude-standard"]).split("\n") if l]
    hunks = diff_hunks(root, base)
    hit_fns, hit_rules, files = set(), set(), set()
    for rel in sorted(set(tracked) | set(untracked)):
        path = os.path.join(root, rel)
        if not os.path.isfile(path):
            files.add(rel)  # deleted: nothing to map
            continue
        if rel in untracked and rel not in hunks:
            body = read(root, rel).split("\n")
            hs = [(1, max(len(body), 1), body)]  # a new file: every line is changed
        else:
            hs = hunks.get(rel, [])
        if not hs:
            files.add(rel)  # a change with no text hunk (mode, binary): whole-file reach
            continue
        pieces = [] if rel == CALCULUS else file_pieces(root, rel)
        unmapped = False
        for lo, hi, body in hs:
            if rel == CALCULUS:
                ids = set(re.findall(r"R-[A-Z]+-\d+", "\n".join(body))) & rules
                if ids:
                    hit_rules |= ids
                else:
                    unmapped = True
                continue
            hit = {fn for fn, a, b in pieces if a <= hi and lo <= b}
            if hit:
                hit_fns |= hit
            else:
                unmapped = True
        if unmapped:
            files.add(rel)
    units = set()
    if hit_fns or hit_rules:
        tags = {}
        for k, u in index_units(root).items():
            if u["reached"] & hit_fns or (hit_rules and unit_rules(root, u["file"], u["name"], rules, tags) & hit_rules):
                units.add(k)
    return ["unit %s" % k for k in sorted(units)] + ["file %s" % f for f in sorted(files)]


def opt(argv, name, default=None):
    if name in argv:
        i = argv.index(name)
        if i + 1 >= len(argv):
            raise SystemExit("%s needs a value" % name)
        return argv[i + 1]
    return default


_OPTS_1 = {"--root", "--bin", "--paths", "--values", "--since", "--run-units", "--refresh-index-shard", "--merge-index", "--check-shards", "--force-raise"}
_OPTS_2 = {"--select"}


def positional_args(argv):
    out, i, n = [], 0, len(argv)
    while i < n:
        a = argv[i]
        if a in _OPTS_2:
            i += 3
        elif a in _OPTS_1:
            i += 2
        elif a.startswith("-"):
            i += 1
        else:
            out.append(a)
            i += 1
    return out


def main(argv):
    root = root_of(argv)
    if "--select" in argv:
        i = argv.index("--select")
        if i + 2 >= len(argv):
            print("usage: matrix_gen.py --select piece|rule|code VALUE", file=sys.stderr)
            return 2
        try:
            keys = select_units(root, argv[i + 1], argv[i + 2])
        except ValueError as e:
            print(e, file=sys.stderr)
            return 2
        for k in keys:
            print(k)
        return 0
    if "--values" in argv:
        kind = opt(argv, "--values")
        if kind not in SELECT_KINDS:
            print("unknown kind `%s`; kinds: %s" % (kind, ", ".join(SELECT_KINDS)), file=sys.stderr)
            return 2
        for v in valid_values(root, kind):
            print(v)
        return 0
    if "--changed-units" in argv:
        try:
            lines = changed_units(root, opt(argv, "--since", "HEAD"))
        except (RuntimeError, SystemExit) as e:
            print(e, file=sys.stderr)
            return 2
        for l in lines:
            print(l)
        return 0
    b = opt(argv, "--bin")
    raw_paths = opt(argv, "--paths")
    globs = [x for p in raw_paths.split(os.pathsep) for x in p.split(",") if x] if raw_paths else None
    if "--runner-shards" in argv:
        print(RUNNER_SHARDS)
        return 0
    if "--run-units" in argv:
        return run_units(root, b, opt(argv, "--run-units"), globs)
    if "--refresh-index-shard" in argv:
        return refresh_index_shard(root, b, opt(argv, "--refresh-index-shard"), globs)
    if "--merge-index" in argv:
        return merge_index(root, int(opt(argv, "--merge-index")))
    if "--check-shards" in argv:
        return check_shards(root, b, int(opt(argv, "--check-shards")), globs)
    if "--refresh-index" in argv:
        pos = positional_args(argv)
        subset = ((globs or []) + pos) or None
        print("index: %d records" % refresh_index(root, b, subset))
        return 0
    ev = evaluate(root)
    if "--update-baseline" in argv:
        force = argv[argv.index("--force-raise") + 1] if "--force-raise" in argv else None
        update_baseline(root, ev, force)
        print("baseline written: %d empty cells" % len(empties(ev)))
        return 0
    if "--check-baseline" in argv:
        st = baseline_status(root, ev)
        if st["missing"]:
            print("baseline: missing (%s); run python3 tools/matrix_gen.py --update-baseline" % BASELINE)
            return 1
        n_new = sum(len(v) for v in st["new_ids"].values())
        n_rem = sum(len(v) for v in st["removed_ids"].values())
        if not st["stale"]:
            print("baseline: current")
            return 0
        print("baseline: stale (new_ids=%d, removed_ids=%d, newly_filled=%d, regressed=%d); run python3 tools/matrix_gen.py --update-baseline" % (
            n_new, n_rem, len(st["newly_filled"]), len(st["regressed"])))
        return 1
    if "--check" in argv:
        blocking, rep = gate(root, ev)
        rk, rt, sk, st = kill_rates(root)
        nr, nt, nn, npr = corpus_counts(root, set(ev["universe"]["rules"]))
        for l in rep:
            print(l)
        print("mutation kill rate: rule mutants %d of %d, std mutants %d of %d; hollow units: %d" % (rk, rt, sk, st, len(ev["hollow"])))
        for k in ev["hollow"]:
            print("hollow unit: %s" % k)
        print("differential corpus: %d rules, %d by tag, %d by name only (%d cells by name only), %d programs tagged" % (nr, nt, nn, 3 * nn, npr))
        for b in blocking:
            print("BLOCKING:", b)
        out = render(root, ev)
        if out != read(root, "docs/generated/MATRIX.md"):
            print("BLOCKING: docs/generated/MATRIX.md is stale: run python3 tools/matrix_gen.py and commit")
            return 1
        return 1 if blocking else 0
    out = render(root, ev)
    open(os.path.join(root, "docs/generated/MATRIX.md"), "w").write(out)
    print(out.split("\n")[6])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
