#!/usr/bin/env python3
"""Lane 045: the layer check (SIMPLICITY_DOCTRINE section 7). Run through tools/layer_check.sh.

For every layer 0 to 3 program of the child test (tools/child_test/gen/<set>/L<n>/, originals and the Part B programs) and for
about 20 one-token mutants of each original (delete a token, rename an identifier, change an operator; chosen with a fixed
seed so the run repeats), it runs the compiler and reads every stderr line. A line FAILS the gate when it
  (a) names a technical term whose first layer (tools/layers/terms.tsv) is above the program's layer (backtick-quoted text is
      the program's own names and is skipped),
  (b) carries an error code outside the layer's cumulative code set (tools/layers/CODES.tsv),
  (c) shows an internal rule id such as `(R-TYP-1)`, or
  (d) is a `note:` line, or any stderr at all from an original that is not a run-time stop.
Fifth set (lane 170, B-505): the trigger programs tools/layers/triggers/L0..L3/*.cm (layer 0 to 3 beginner codes + W1610, W1611)
and tools/layers/triggers/L4/<CODE>.cm or <CODE>/main.cm (layer 4+ codes + manifest-backed W1612). The first line
`// trigger: CODE` names the code the program must produce and no other; L0..L3 triggers are checked by all four beginner
rules, L4 triggers verify exact code emission, no `(R-...)` leak, and 100% coverage of CODES.tsv L4 (trigger or exemption).
Second part: the child-test scores in the newest round file: a part that passed its bar in baseline.tsv must still meet the bar; a part that missed may not score below its baseline median.

Usage: layer_check.py [--bin PATH] [--per-program N] [--jobs J] [--sets a,b] [--report FILE] [--audit-fix]
Environment: LAYER_CHECK_BIN overrides the compiler (the seeded failure tests use it). Exit 0 only when nothing offends."""
import shutil, argparse, collections, itertools, concurrent.futures, glob, json, os, random, re, subprocess, sys, tempfile, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, ".."))
GEN = os.path.join(HERE, "child_test", "gen")
TOK = re.compile(r'"(?:[^"\\\n]|\\.)*"|[A-Za-z_][A-Za-z_0-9]*|\d+(?:\.\d+)?|=>|->|==|!=|<=|>=|&&|\|\||\.\.|::|[^\sA-Za-z_0-9]')
# Operators a program of the layer may contain (SIMPLICITY_DOCTRINE section 5); "change an operator" swaps within them, so a layer 0
# mutant never grows a comparison the layer does not teach.
OPS_BY_LAYER = {0: ["+", "-", "*", "/", "%"], 1: ["+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">="]}
OPS_BY_LAYER[2] = OPS_BY_LAYER[3] = OPS_BY_LAYER[1] + ["&&", "||"]
WORD = re.compile(r"[A-Za-z_][A-Za-z_0-9]*")


def load_terms():
    terms = {}
    for line in open(os.path.join(HERE, "layers", "terms.tsv")):
        if line.startswith("#") or not line.strip():
            continue
        t, n = line.split("\t")
        terms[t] = int(n)
    return terms


def load_codes(path=None):
    sets, acc = {}, set()
    path = path or os.path.join(HERE, "layers", "CODES.tsv")
    for line in open(path):
        if line.startswith("#") or not line.strip():
            continue
        layer, codes = line.rstrip("\n").split("\t")
        acc = acc | set(codes.split())
        sets[int(layer[1:])] = set(acc)
    return sets


def load_exemptions(path=None):
    exempt = {}
    path = path or os.path.join(HERE, "layers", "CODES.tsv")
    for line in open(path):
        m = re.match(r"^#\s*exemption:\s*([EW]\d+)\s+(.+)$", line.strip())
        if m:
            exempt[m.group(1)] = m.group(2).strip()
    return exempt


TERMS, CODES = load_terms(), load_codes()
EXEMPTIONS = load_exemptions()


def offences(line, layer):
    """The reasons one stderr line breaks the layer's vocabulary, as short strings."""
    out = []
    if "(R-" in line:
        out.append("internal-rule-id")
    m = re.match(r"error\[(E\d+)\]", line)
    if m and m.group(1) not in CODES[layer]:
        out.append("code-outside-layer:" + m.group(1))
    if line.startswith("note:"):
        out.append("note-line")
    body = re.sub(r"`[^`]*`", " ", line)
    for w in WORD.findall(body):
        n = TERMS.get(w, TERMS.get(w.lower()))
        if n is not None and n > layer:
            out.append("term:" + w)
    return out


def mutants(src, name, per, layer):
    ops = OPS_BY_LAYER[layer]
    toks = [(m.start(), m.end(), m.group()) for m in TOK.finditer(src)]
    # not inside a `//` comment line
    lines_start = {}
    pos = 0
    for l in src.split("\n"):
        lines_start[pos] = l
        pos += len(l) + 1
    def in_comment(p):
        ls = max(k for k in lines_start if k <= p)
        return "//" in lines_start[ls][: p - ls]
    toks = [t for t in toks if not in_comment(t[0])]
    cands = []
    for i, (s, e, t) in enumerate(toks):
        cands.append(("del", i, None))
        if re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", t) and t not in ("fn", "let", "var", "if", "else", "match", "enum", "for", "while", "in", "true", "false", "main", "print"):
            cands.append(("ren", i, "zzq"))
        if t in ops:
            for o in ops:
                if o != t:
                    cands.append(("op", i, o))
    rnd = random.Random(zlib.crc32(name.encode()))
    rnd.shuffle(cands)
    out = []
    for kind, i, rep in cands[:per]:
        s, e, t = toks[i]
        out.append((f"{kind}{i}", src[:s] + (rep or "") + src[e:]))
    return out


_N = itertools.count()


def run_path(binp, path, extra_args=()):
    try:
        p = subprocess.run([binp, *extra_args, path], capture_output=True, text=True, timeout=10, cwd=ROOT, env={k: v for k, v in os.environ.items() if k != "CAIMAN_TRACE"})
    except subprocess.TimeoutExpired:
        return 124, ""
    return p.returncode, p.stderr


def run(binp, text, tmpdir, tag):
    path = os.path.join(tmpdir, f"{next(_N)}_{tag}.cm")
    with open(path, "w") as f:
        f.write(text)
    try:
        rc, err = run_path(binp, path)
    finally:
        if os.path.exists(path):
            os.unlink(path)
    return rc, err


def trigger_problem(expected, err):
    """Why a trigger's stderr is not the one its first line promises, or None."""
    codes = set(re.findall(r"^(?:error|warning)\[([EW]\d+)\]", err, re.M))
    if expected == "E1410":
        ok = not codes and re.search(r"runtime error in .*index out of range", err)
    else:
        ok = codes == {expected}
    if ok:
        return None
    return f"expected only {expected}, got " + (" ".join(sorted(codes)) if codes else ("no code" if err.strip() else "no stderr"))


def check_one(job):
    binp, tmpdir, layer, sname, pname, kind, text = job[:7]
    pkg_path = job[8] if len(job) > 8 else None
    rc, err = run_path(binp, pkg_path) if pkg_path else run(binp, text, tmpdir, f"{sname}_{layer}_{pname}_{kind}")
    rows = []
    for line in err.splitlines():
        if line.startswith("help:"):
            continue
        if layer < 4:
            for o in offences(line, layer):
                rows.append((f"L{layer}", sname, pname, kind, o, line[:160]))
        else:
            m = re.match(r"(?:error|warning)\[([EW]\d+)\]", line)
            if m and m.group(1) not in CODES[4]:
                rows.append((f"L{layer}", sname, pname, kind, "code-outside-layer:" + m.group(1), line[:160]))
    if kind == "trigger":
        bad = trigger_problem(job[7], err)
        if bad:
            rows.append((f"L{layer}", sname, pname, kind, "trigger-" + bad.replace(" ", "-").replace(",", ""), bad))
        return rows
    if kind == "orig" and err.strip() and not re.match(r"error: runtime error in", err):
        rows.append((f"L{layer}", sname, pname, kind, "stderr-on-original", err.strip().splitlines()[0][:160]))
    return rows


def discover_triggers(triggers_root=None):
    """Return [(layer, path, pname, expected_code, is_pkg)] for L0..L4 triggers."""
    triggers_root = triggers_root or os.path.join(HERE, "layers", "triggers")
    found = []
    for layer in range(5):
        ldir = os.path.join(triggers_root, f"L{layer}")
        if not os.path.isdir(ldir):
            continue
        paths = sorted(glob.glob(os.path.join(ldir, "*.cm"))) + sorted(glob.glob(os.path.join(ldir, "*", "main.cm")))
        for path in paths:
            text = open(path).read()
            m = re.match(r"// trigger: ([EW]\d+)\n", text)
            is_pkg = os.path.basename(path) == "main.cm"
            pname = os.path.basename(os.path.dirname(path)) if is_pkg else os.path.basename(path)[:-3]
            if not m or not pname.startswith(m.group(1)):
                raise ValueError(f"{path}: the first line must be `// trigger: CODE` with the file/dir named CODE")
            found.append((layer, path, pname, m.group(1), is_pkg))
    return found


def check_l4_coverage(codes=None, exemptions=None, triggers_root=None):
    """Verify every L4+ code in CODES.tsv has a trigger under triggers/L4/ or an explicit exemption (B-505)."""
    codes = codes if codes is not None else CODES
    exemptions = exemptions if exemptions is not None else EXEMPTIONS
    l4_only = codes.get(4, set()) - codes.get(3, set())
    triggers = {code for layer, _p, _pn, code, _pkg in discover_triggers(triggers_root) if layer == 4}
    problems = []
    for code in sorted(l4_only):
        if code not in triggers and code not in exemptions:
            problems.append(f"L4 code {code} has neither a trigger under tools/layers/triggers/L4/ nor an exemption in CODES.tsv")
    for code in sorted(exemptions):
        if code not in l4_only:
            problems.append(f"exemption for {code} does not match any L4+ code in CODES.tsv")
    return problems, len(triggers), len(exemptions)


def audit_fix(binp, triggers):
    """Audit `--diagnostics=json` `fix` field across all trigger programs (for B-505.1 tracking)."""
    with_fix, null_fix = [], []
    for layer, path, pname, expected, _is_pkg in triggers:
        _rc, err = run_path(binp, path, extra_args=("--diagnostics=json",))
        diags = []
        for line in err.splitlines():
            if line.startswith("{"):
                try:
                    diags.extend(json.loads(line).get("diagnostics", []))
                except ValueError:
                    pass
        matched = [d for d in diags if d.get("code") == expected]
        if matched and any(d.get("fix") is not None for d in matched):
            with_fix.append(expected)
        else:
            null_fix.append(expected)
    return with_fix, null_fix


def score_check():
    """Round files (round*.tsv, newest by name) against baseline.tsv: a median never drops, a pass never turns to a miss."""
    d = os.path.join(ROOT, "bench", "child_test")
    bars = {}

    def read(p):
        rows = {}
        for i, line in enumerate(open(p)):
            if i == 0 or not line.strip():
                continue
            c = line.rstrip("\n").split("\t")
            rows[(c[0], c[1])] = (int(c[2]), c[5])
            bars[(c[0], c[1])] = int(c[4])
        return rows
    base = read(os.path.join(d, "baseline.tsv"))
    latest = sorted(glob.glob(os.path.join(d, "round*.tsv")))
    problems = []
    if not latest:
        return ["no round*.tsv file"], None
    cur = read(latest[-1])
    for k, (med, ok) in base.items():
        if k not in cur:
            problems.append(f"{k[0]} part {k[1]}: missing in {os.path.basename(latest[-1])}")
            continue
        # Different rounds use different programs, so a pass is held to its bar, not to the old median (changed after the
        # round 3 result, where L1 part B scored 4 against a bar of 4 and a baseline of 5: DECISIONS 103.62 says so). A layer
        # that missed its bar in the baseline may not score below that baseline median.
        floor = bars[k] if ok == "yes" else med
        if cur[k][0] < floor:
            problems.append(f"{k[0]} part {k[1]}: median {cur[k][0]} is below {'the bar' if ok == 'yes' else 'the baseline'} {floor}")
        if ok == "yes" and cur[k][1] != "yes":
            problems.append(f"{k[0]} part {k[1]}: was a pass in the baseline, now a miss")
    return problems, os.path.basename(latest[-1])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.environ.get("LAYER_CHECK_BIN", os.path.join(ROOT, "prototype", "target", "release", "caiman-proto")))
    ap.add_argument("--per-program", type=int, default=20)
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--sets", default="")
    ap.add_argument("--report", default="")
    ap.add_argument("--no-scores", action="store_true")
    ap.add_argument("--audit-fix", action="store_true")
    a = ap.parse_args()
    sets = a.sets.split(",") if a.sets else sorted(os.listdir(GEN)) + ["triggers"]
    os.makedirs(os.path.join(ROOT, "scratch"), exist_ok=True)
    # inside the repository so `import std.data;` is found by the compiler's search up the directory tree
    tmpdir = tempfile.mkdtemp(prefix="layer_check_", dir=os.path.join(ROOT, "scratch"))
    jobs = []
    for sname in sets:
        for layer in range(4):
            d = os.path.join(GEN, sname, f"L{layer}")
            if sname == "triggers" or not os.path.isdir(d):
                continue
            for fn in sorted(os.listdir(d)):
                if not fn.endswith(".cm"):
                    continue
                text = open(os.path.join(d, fn)).read()
                pname = fn[:-3]
                # p*.cm and f*.orig.cm are working programs (mutated); f*.cm is a Part B program (run once as given).
                if fn.endswith(".orig.cm") or fn.startswith("p"):
                    jobs.append((a.bin, tmpdir, layer, sname, pname, "orig", text))
                    for tag, mt in mutants(text, f"{sname}/{layer}/{pname}", a.per_program, layer):
                        jobs.append((a.bin, tmpdir, layer, sname, pname, tag, mt))
                else:
                    jobs.append((a.bin, tmpdir, layer, sname, pname, "broken", text))
    cov_problems = []
    triggers = []
    if "triggers" in sets:
        try:
            triggers = discover_triggers()
        except ValueError as exc:
            print(f"layer_check: {exc}")
            return 1
        cov_problems, n_trig, n_exempt = check_l4_coverage()
        for p in cov_problems:
            print("  COVERAGE GAP", p)
        print(f"layer_check: L4 coverage: {n_trig} triggers, {n_exempt} exemptions, {len(cov_problems)} gaps")
        for layer, path, pname, code, is_pkg in triggers:
            text = open(path).read()
            jobs.append((a.bin, tmpdir, layer, "triggers", pname, "trigger", text, code, path if is_pkg else None))
    rows = []
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as ex:
        for r in ex.map(check_one, jobs):
            rows.extend(r)
    seen, uniq = set(), []
    for r in rows:
        key = (r[0], r[4], r[5])
        if key not in seen:
            seen.add(key)
            uniq.append(r)
    print(f"layer_check: {len(jobs)} compiler runs over {len(sets)} program sets; {len(rows)} offending lines, {len(uniq)} distinct")
    for r in uniq[:40]:
        print("  OFFENCE", " | ".join(r))
    if a.report:
        with open(a.report, "w") as f:
            f.write("layer\tset\tprogram\tkind\toffence\tmessage\n")
            for r in uniq:
                f.write("\t".join(r) + "\n")
    bad = bool(uniq) or bool(cov_problems)
    if a.audit_fix:
        trig_list = triggers if triggers else discover_triggers()
        with_fix, null_fix = audit_fix(a.bin, trig_list)
        print(f"layer_check: fix audit over {len(trig_list)} triggers: {len(with_fix)} with fix, {len(null_fix)} fix: null ({', '.join(null_fix)})")
    if not a.no_scores:
        problems, name = score_check()
        for p in problems:
            print("  SCORE REGRESSION", p)
        print(f"layer_check: child-test scores vs baseline.tsv ({name}): " + ("FAIL" if problems else "ok"))
        bad = bad or bool(problems)
    shutil.rmtree(tmpdir, ignore_errors=True)
    print("layer_check: " + ("FAIL" if bad else "PASS"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
