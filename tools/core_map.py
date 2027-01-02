#!/usr/bin/env python3
"""Core map and feature-by-test matrix (DECISIONS 103.2, 103.3; docs/spec/CORE_MAP_SPEC.md). Standard library only.

  core_map.py                 scan, validate, write CORE_MAP.json and docs/generated/CORE_MAP.md; print a summary
  core_map.py --check         scan and validate only; exit 1 on a blocking problem (gate step and cheap step core_map). Also reports a recorded
                              line or file of CORE_MAP.json that no longer matches the source (lane 908, B-1414); writes nothing
  core_map.py --check-generated  generate into a temporary directory and exit 1 when CORE_MAP.json or docs/generated/CORE_MAP.md
                              differs from it; writes nothing in the repository (lane 908, B-1315; the same two steps run it after --check)
  core_map.py --suggest FILE  print the test ids that mention each public function of a std file
  core_map.py matrix          same as tools/matrix_gen.py: write docs/generated/MATRIX.md (rules, codes and core pieces by test kind)
  core_map.py baselines [--from bench/results/<commit>.json] [--write] [--accept-rebase] [--migrate-reasons] [--fill-none] [--reason ID=CODE ...]
                              the ONLY writer of bench/core_baselines.json (lane 049, DECISIONS 103.50): reads caiman-bench/1 results,
                              applies the ratchet (3 percent or 50 instructions), prints the plan; --write applies it. Exit 1 on a regression.
                              --accept-regress lets a row rise only if a DECISIONS.md line names its id and says "resealed".
                              A flagged row (non-linear, setup-dominated, wall-only, syscall-bound) with a sealed instr baseline passes only
                              if a DECISIONS.md line names its id and says "flagged" (B-780b, no option); otherwise exit 1 and print both
                              numbers. --accept-flagged is accepted and ignored. A flagged row with no baseline is still skipped.
                              A flagged number never rewrites a baseline.
                              --reason ID=CODE (repeatable; quote CODE when it has spaces) writes a reason code for a core piece with no
                              measured number, after the checks the code, the piece id and a covered-by target need; it never replaces a number.
Options: --root DIR (default: the repository), --strict-runtime (missing runtime entries are blocking)."""
import glob, hashlib, json, os, re, subprocess, sys

COSTS = {"O1", "Olog", "On", "syscall", "alloc"}
ALLOCS = {"no", "yes", "bounded"}
KEYS = ["id", "cost", "alloc", "syscalls", "hot", "tune"]  # `tests=` is derived since lane 040 (derive_tests)
ENTRY = re.compile(r"^\s*//\s*core:\s*(.*)$")
ATTR = re.compile(r"^\s*#\[core\((.*)\)\]\s*$")
CM_FN = re.compile(r"^(pub\s+)?fn\s+([A-Za-z_]\w*)")
C_FN = re.compile(r"^[A-Za-z_][\w \t\*]*?\b([A-Za-z_]\w*)\s*\([^;{]*\)?\s*\{?\s*$")
C_EXT = (".c", ".h")
RUNTIME_DIRS = ["runtime", "prototype/runtime"]
KINDS = ["unit", "diff", "asan", "leak", "mutation"]
# Lane 049 (DECISIONS 103.50): the ratchet, set before any result existed. A row regresses when instr rises by more than
# max(RATCHET_PCT percent, RATCHET_ABS instructions) against the committed baseline; an improvement past it rewrites the baseline.
RATCHET_PCT = 3.0
RATCHET_ABS = 50
# The five reasons a baseline may be `none` (BENCH_DESIGN 2.4).
REASON = re.compile(r"^(no-bench|syscall-bound|profile-only|covered-by:[A-Za-z0-9_.]+|not-benchable: \S.*)$")
LEGACY_REASONS = (("no callgrind kernel", "no-bench"), ("profile build only", "profile-only"), ("not-hot", "no-bench"))
REASON_ALIASES = {"not-hot": "no-bench"}  # lane 908, B-1205: the goals still say not-hot; the code is no-bench
BASELINES = "bench/core_baselines.json"
PROFILE_ONLY_FILES = ("runtime/rt_sample.h", "runtime/rt_prof.h")  # exist only in profile builds (lane 198, B-248)


def root_of(argv):
    if "--root" in argv:
        return os.path.abspath(argv[argv.index("--root") + 1])
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def parse_kv(text):
    """key=value tokens; `tune=` takes the rest of the line. Returns (dict, errors)."""
    out, errs = {}, []
    rest = text.strip()
    while rest:
        m = re.match(r"([a-z]+)=", rest)
        if not m:
            errs.append("cannot parse near `%s`" % rest[:30]); break
        k = m.group(1); rest = rest[m.end():]
        if k == "tune":
            out[k] = rest.strip(); break
        m2 = re.match(r"(\S*)\s*", rest)
        out[k] = m2.group(1); rest = rest[m2.end():]
    return out, errs


def scan_file(path, rel, c_like):
    """Entries in one source file: list of dicts with file, line, fn (None when no function follows)."""
    entries, pending = [], None
    fn_re = C_FN if c_like else CM_FN
    nested = (not c_like) and rel.startswith("std/") and rel.count("/") >= 2
    lines = open(path, encoding="utf-8", errors="replace").read().split("\n")
    fns = []
    for i, line in enumerate(lines, 1):
        m = ENTRY.match(line) or ATTR.match(line)
        if m:
            if pending:
                pending["errors"].append("two entries before one function")
            kv, errs = parse_kv(m.group(1))
            pending = {"file": rel, "line": i, "fields": kv, "errors": errs, "fn": None}
            entries.append(pending)
            continue
        fm = fn_re.match(re.sub(r"__attribute__\(\([^)]*\)\)", "", line) if c_like else line)  # `static inline __attribute__((cold)) void f(`
        if fm and not (c_like and line.lstrip().startswith(("return", "if", "while", "for", "else", "switch", "#"))):
            # A nested std package (std/<dir>/x.cm) marks its public functions with `pub`; a flat std file has no `pub` and every
            # top-level `fn` counts (train T32: std/tls is the first nested package with entries, lane 335 with lane 340 D7).
            name = fm.group(2) if not c_like else fm.group(1)
            if c_like or not nested or fm.group(1):
                fns.append((i, name))
            if pending:
                pending["fn"] = name; pending["fn_line"] = i; pending = None
    for e in entries:
        if e["fn"] is None:
            e["errors"].append("no function follows the entry")
    return entries, fns


def nested_std_files(root):
    """(listed, unlisted): the (path, rel) of the .cm files of nested std packages (std/<dir> with a caiman.toml) that carry at
    least one core entry, and the relative directories of those that carry none (lane 340, D7)."""
    listed, unlisted = [], []
    sd = os.path.join(root, "std")
    if not os.path.isdir(sd):
        return listed, unlisted
    for d in sorted(os.listdir(sd)):
        dd = os.path.join(sd, d)
        if not os.path.isfile(os.path.join(dd, "caiman.toml")):
            continue
        fs = [(os.path.join(dd, f), "std/%s/%s" % (d, f)) for f in sorted(os.listdir(dd)) if f.endswith(".cm")]
        if any(ENTRY.match(l) or ATTR.match(l) for path, _ in fs for l in open(path, encoding="utf-8", errors="replace").read().split("\n")):
            listed += fs
        elif fs:
            unlisted.append("std/" + d)
    return listed, unlisted


def layer_files(root, with_tests=False):
    files = []
    sd = os.path.join(root, "std")
    if os.path.isdir(sd):
        files += [(os.path.join(sd, f), "std/" + f, False, "std") for f in sorted(os.listdir(sd)) if f.endswith(".cm")]
        # Lane 340 (D7, B-979): the files of each nested std package (a std/<dir> with a caiman.toml) that has begun to carry
        # `// core:` entries are core pieces too, with the same ids (`std.<file stem>.<function>`), so the rule is checked for them.
        # A nested package with no entry at all is not listed yet (`nested_unlisted` reports it as a note), so adding a package
        # never turns the gate red by itself; a directory with no manifest is not a package.
        files += [(path, rel, False, "std") for path, rel in nested_std_files(root)[0]]
    for d in RUNTIME_DIRS:
        dd = os.path.join(root, d)
        if os.path.isdir(dd):
            for base, _, fs in sorted(os.walk(dd)):
                if {"portable", "macos"} & set(os.path.relpath(base, dd).split(os.sep)) and os.path.basename(dd) == "runtime":
                    continue  # runtime/os/portable and runtime/os/macos define the linux functions again under the same ids: variants, not more pieces
                if not with_tests and "tests" in os.path.relpath(base, dd).split(os.sep):
                    continue  # B-120: runtime/tests/ holds test code, not pieces (the call graph keeps it: tests reach pieces through its helpers)
                for f in sorted(fs):
                    if f.endswith(C_EXT):
                        p = os.path.join(base, f)
                        files.append((p, os.path.relpath(p, root), True, "runtime"))
    return files


# ---------- tests ----------

def std_tests(root):
    """id (e.g. std_data_01) -> {file, expect, calls: set of identifiers called}."""
    d = os.path.join(root, "prototype/tests/std")
    out = {}
    if not os.path.isdir(d):
        return out
    for f in sorted(os.listdir(d)):
        if not f.endswith(".cm"):
            continue
        text = open(os.path.join(d, f), encoding="utf-8").read()
        first = text.split("\n", 1)[0]
        m = re.match(r"// expect: (.*)", first)
        expect = m.group(1).strip() if m else "?"
        tid = re.match(r"([a-z][a-z0-9]*_[a-z]+_\d+)", f)
        if tid:
            out[tid.group(1)] = {"file": f, "expect": expect, "calls": set(re.findall(r"\b([A-Za-z_]\w*)\s*\(", text))}
    return out


def kinds_of(expect):
    k = set()
    if expect.split(" ")[0] in ("ok", "run", "compile", "c-only"):
        k.add("unit")
    if expect == "ok" or expect.startswith("run"):
        k.add("diff")
    if expect == "ok" or expect.startswith("run") or expect == "c-only ok":
        k |= {"asan", "leak"}
    return k


IDENT_CALL = re.compile(r"\b([A-Za-z_]\w*)\s*\(")


def call_graph(root):
    """name -> set of names it calls: std functions (bodies of std/*.cm) and runtime functions (bodies of the C files);
    a builtin `X` also reaches the runtime function `rt_X`. Text-level, so it over-approximates (a name in a comment counts)."""
    graph = {}
    for path, rel, c_like, layer in layer_files(root, True):
        _, fns = scan_file(path, rel, c_like)
        lines = open(path, encoding="utf-8", errors="replace").read().split("\n")
        for n, (ln, name) in enumerate(fns):
            end = fns[n + 1][0] - 1 if n + 1 < len(fns) else len(lines)
            body = "\n".join(l for l in lines[ln - 1:end] if not l.lstrip().startswith("//"))
            graph.setdefault(name, set()).update(IDENT_CALL.findall(body))
    for name in list(graph):
        if name.startswith("rt_"):
            graph.setdefault(name[3:], set()).add(name)
    return graph


def close(seed, graph):
    seen, todo = set(), list(seed)
    while todo:
        n = todo.pop()
        if n in seen:
            continue
        seen.add(n)
        todo.extend(graph.get(n, ()))
        if "rt_" + n in graph:
            todo.append("rt_" + n)
    return seen


def unit_spawns(root, key, u, cache):
    """True when the body of the test unit `key` (file:line) holds a `spawn <fn>(...)` expression, the `spawn` builtin.
    testlower::reached_of_test records the name of the spawned function and never the builtin (prototype/src/testlower.rs), so
    a unit that spawns shows no edge to what `spawn` lowers to: cgen emits a call of runtime.rt_sched.rt_spawn for it
    (prototype/src/cgen_mir.rs:7226, prototype/src/cgen.rs:13690). Read at token level, as prototype/src/parser.rs reads it
    (the word, a name, then `(`), so a comment or a string that holds the word is not an edge. `cache` maps a file to its
    tokens, so each file is tokenized once."""
    import matrix_gen as mg
    if u["kind"] != "test":
        return False
    if u["file"] not in cache:
        cache[u["file"]] = mg.cm_tokens(mg.read(root, u["file"]))
    body = mg.test_body(cache[u["file"]], int(key.split(":")[1]))
    return body is not None and any(body[k][:2] == ("id", "spawn") and body[k + 1][0] == "id" and body[k + 2][:2] == ("op", "(")
                                   for k in range(len(body) - 2))


def test_sources(root):
    """The tests whose reach counts: (id, direct names called or reached, kinds). Legacy std tests and corpus programs by static
    calls; runner units by their reach records (passing units only) plus the `spawn` builtin when the unit's body spawns;
    Rust test files by the identifiers they mention."""
    import matrix_gen as mg
    out = []
    for tid, t in std_tests(root).items():
        out.append((tid, t["calls"], kinds_of(t["expect"])))
    for group, d in (("diff_corpus", "prototype/tests/programs"), ("examples", "prototype/examples")):
        dd = os.path.join(root, d)
        if os.path.isdir(dd):
            for f in sorted(os.listdir(dd)):
                if f.endswith(".cm"):
                    text = open(os.path.join(dd, f), encoding="utf-8", errors="replace").read()
                    m = re.match(r"// expect: (.*)", text.split("\n", 1)[0])
                    out.append((group, set(IDENT_CALL.findall(text)), kinds_of(m.group(1).strip() if m else "?")))
    tokens = {}
    for key, u in sorted(mg.filling_units(root).items()):
        if u["kind"] == "compile_fail":
            continue
        stem = os.path.splitext(os.path.basename(u["file"]))[0]
        m = re.match(r"([a-z][a-z0-9]*_[a-z]+_\d+)", stem)
        seed = set(u["reached"])
        if unit_spawns(root, key, u, tokens):
            seed.add("spawn")  # the builtin; close() reaches rt_spawn through it, as it reaches rt_X from a builtin X
        out.append((m.group(1) if m else stem, seed, {"unit"} | ({"diff"} if len(u["engines"]) >= 2 else set())))
    rust = sorted(glob.glob(os.path.join(root, "prototype/tests/*.rs")) + glob.glob(os.path.join(root, "prototype/src/*_tests.rs")))
    for f in rust:
        text = open(f, encoding="utf-8", errors="replace").read()
        out.append(("rust:" + os.path.splitext(os.path.basename(f))[0], set(re.findall(r"\b([A-Za-z_]\w*)\b", text)), {"unit"}))
        # lane 145 (DECISIONS 117.145): a Rust test that compares the C build with a model table names the functions it checks
        # on a `// diff-model:` line; they get the diff kind, which no interpreter differential can give them (sockets).
        for names in re.findall(r"^\s*// diff-model: (.+)$", text, re.M):
            out.append(("rust:" + os.path.splitext(os.path.basename(f))[0], set(names.split()), {"unit", "diff"}))
    # C runtime unit tests (runtime/tests/test_*.c, run alone under ASan+UBSan by the gate): ids rt_<name>
    for f in sorted(glob.glob(os.path.join(root, "runtime/tests/test_*.c"))):
        text = open(f, encoding="utf-8", errors="replace").read()
        out.append(("rt_" + os.path.basename(f)[5:-2], set(IDENT_CALL.findall(text)), {"unit", "asan", "leak"}))
    return out


def derive_tests(root):
    """function name -> (sorted test ids that reach it, kinds those tests fill)."""
    graph = call_graph(root)
    reach = {}
    for tid, seed, kinds in test_sources(root):
        names = (seed & set(graph)) if tid.startswith("rust:") else close(seed, graph)
        for name in names:
            e = reach.setdefault(name, ({}, set()))
            e[0].setdefault(tid, True)
            e[1].update(kinds)
    return {n: (sorted(e[0]), e[1]) for n, e in reach.items()}


def seal(cid, b):
    """A short digest of the fields a baseline is read from: a hand-edited number no longer matches (the writer is the only one that seals)."""
    key = "|".join(str(x) for x in (cid, b.get("instr"), b.get("per"), b.get("commit"), b.get("metric_source"), b.get("host")))
    return hashlib.sha256(key.encode()).hexdigest()[:12]


def gcc_major(text):
    m = re.search(r"(\d+)\.\d+\.\d+", text or "")
    return m.group(1) if m else None


def _decided(root, cid, word):
    """True when a DECISIONS.md line names the id and contains the word (plain substring match, as before)."""
    try:
        return any(cid in l and word in l for l in open(os.path.join(root, "DECISIONS.md"), encoding="utf-8"))
    except OSError:
        return False


def accepted_by_decision(root, cid):
    """--accept-regress: a row may rise past the ratchet only when a DECISIONS.md line names it with 'resealed' (rule 103.32)."""
    return _decided(root, cid, "resealed")


def accepted_flagged(root, cid):
    """B-780b: a flagged row with a sealed baseline passes only when a DECISIONS.md line names it with 'flagged' (no option)."""
    return _decided(root, cid, "flagged")


def norm_instr(x):
    """An instruction count as the baseline stores it: an int when whole, else rounded to two places."""
    x = round(x, 2)
    return int(x) if x == int(x) else x


def baselines_main(root, argv):
    """The ratchet and the only writer of bench/core_baselines.json (see the module docstring)."""
    froms = [argv[i + 1] for i, a in enumerate(argv) if a == "--from" and i + 1 < len(argv)]
    path = os.path.join(root, BASELINES)
    base = json.load(open(path)) if os.path.isfile(path) else {}
    out = dict(base)
    notes, regress, improved, new, same, rebase, skipped = [], [], [], [], [], [], []
    flagged_sealed = []  # B-780: (id, old instr, new instr, flags, label) for a flagged row whose id already has a sealed instr
    if "--migrate-reasons" in argv:
        for cid, b in list(out.items()):
            if isinstance(b, dict) and "none" in b and not REASON.match(str(b["none"])):
                for frag, code in LEGACY_REASONS:
                    if str(b["none"]).startswith(frag):
                        out[cid] = {"none": code}
                        break
    scan_res = scan(root)
    if "--fill-none" in argv:  # lane 149: a piece with no entry gets `none` + no-bench (never a number)
        for p in scan_res["pieces"]:
            if p["id"] and p["id"] not in out:
                why = "profile-only" if p["file"] in PROFILE_ONLY_FILES else "no-bench"
                out[p["id"]] = {"none": why}
                print("filled: %s none %s" % (p["id"], why))
    by_fn = {}
    for p in scan_res["pieces"]:
        by_fn.setdefault(p["fn"], p)
    for f in froms:
        res = json.load(open(f if os.path.isabs(f) else os.path.join(root, f)))
        if res.get("schema") != "caiman-bench/1":
            print("%s: not a caiman-bench/1 file" % f)
            return 2
        for r in res["rows"]:
            fn = (r.get("reached") or [None])[0]
            piece = by_fn.get(fn)
            label = "%s (%s)" % (fn, r.get("unit"))
            prov = r.get("provenance") or {}
            pc = r.get("per_call") or {}
            if r.get("row") != 0:
                continue  # only the first row of a block is the baseline row
            if piece is None or not piece["id"]:
                skipped.append("%s: no core piece named %s" % (label, fn)); continue
            why, bad = None, []
            if r.get("verdict") != "pass":
                why = "row did not pass"
            elif "mode" in r and r.get("mode") != "closed":  # lane 050: a row without `mode` (older files) is closed
                why = "mode %s never updates a baseline (lane 050: rate and procs records are reports)" % r.get("mode")
            elif prov.get("build_profile") != "release":
                why = "build profile is %s, only release feeds a baseline (103.8)" % prov.get("build_profile")
            elif r.get("metric_source") not in ("counters", "callgrind"):
                why = "metric_source %s never updates a baseline" % r.get("metric_source")
            elif pc.get("instr") is None:
                why = "no instruction count"
            else:
                bad = [x for x in r.get("flags", []) if x in ("non-linear", "setup-dominated", "wall-only", "syscall-bound")]
                if bad:
                    why = "flagged " + ", ".join(bad)
            if bad:  # B-780: a flagged row next to a sealed baseline is a failure, not a silent skip (a row with no baseline still skips)
                old0 = out.get(piece["id"])
                if isinstance(old0, dict) and "instr" in old0:
                    flagged_sealed.append((piece["id"], old0["instr"], norm_instr(pc["instr"]), ", ".join(bad), label)); continue
            if why:
                skipped.append("%s: %s" % (label, why)); continue
            cid = piece["id"]
            instr = norm_instr(pc["instr"])
            entry = {"instr": instr, "per": r.get("name"), "date": prov.get("date"), "commit": prov.get("compiler_commit"), "host": prov.get("host"),
                     "gcc": prov.get("gcc"), "metric_source": r.get("metric_source"), "n": r.get("n"), "bench": r.get("unit")}
            if isinstance(r.get("program_c_hash"), str) and r["program_c_hash"]:
                entry["program_c_hash"] = r["program_c_hash"]
            if isinstance(r.get("runtime_c_hash"), str) and r["runtime_c_hash"]:
                entry["runtime_c_hash"] = r["runtime_c_hash"]
            entry["seal"] = seal(cid, entry)
            old = out.get(cid)
            if not isinstance(old, dict) or "instr" not in old:
                out[cid] = entry; new.append("%s: %s instr (%s)" % (cid, instr, r.get("unit"))); continue
            if gcc_major(old.get("gcc")) != gcc_major(entry["gcc"]) or old.get("metric_source") != entry["metric_source"]:
                if "--accept-rebase" in argv:
                    out[cid] = entry; rebase.append("%s: rebased %s -> %s" % (cid, old["instr"], instr))
                else:
                    rebase.append("%s: rebase-needed (gcc %s/%s, source %s/%s)" % (cid, gcc_major(old.get("gcc")), gcc_major(entry["gcc"]), old.get("metric_source"), entry["metric_source"]))
                continue
            slack = max(old["instr"] * RATCHET_PCT / 100.0, RATCHET_ABS)
            same_prog_diff_rt = (
                bool(old.get("program_c_hash"))
                and old.get("program_c_hash") == entry.get("program_c_hash")
                and old.get("runtime_c_hash") != entry.get("runtime_c_hash")
            )
            if same_prog_diff_rt and (instr > old["instr"] + slack or instr < old["instr"] - slack):
                same.append(cid)
            elif instr > old["instr"] + slack and "--accept-regress" in argv and accepted_by_decision(root, cid):
                out[cid] = entry; rebase.append("%s: regression accepted by a DECISIONS line: %s -> %s instr" % (cid, old["instr"], instr))
            elif instr > old["instr"] + slack:
                regress.append("%s: %s -> %s instr (+%.1f%%, allowed %s)" % (cid, old["instr"], instr, 100.0 * (instr - old["instr"]) / max(old["instr"], 1), round(slack, 1)))
            elif instr < old["instr"] - slack:
                out[cid] = entry; improved.append("%s: %s -> %s instr" % (cid, old["instr"], instr))
            else:
                same.append(cid)
    # B-780 / B-780b: a flagged row with a sealed baseline fails unless a DECISIONS line names it with 'flagged'. The baseline is
    # never rewritten from a flagged number (out keeps the sealed entry). A row whose gcc or metric source also differs is reported here first.
    flagged_fail = []
    for fid, old_i, new_i, flags, label in flagged_sealed:
        if accepted_flagged(root, fid):
            rebase.append("%s: flagged row accepted by a DECISIONS line (no baseline write): %s -> %s instr (%s)" % (fid, old_i, new_i, flags))
        else:
            flagged_fail.append("%s: flagged (%s), instr %s -> %s, baseline sealed" % (fid, flags, old_i, new_i))
    # lane 050 (B1): a reason code goes through the writer too; it is checked after the --from rows, and a refusal writes nothing
    ids = {p["id"] for p in scan_res["pieces"] if p["id"]}
    refused, done = [], []
    for arg in [argv[i + 1] if i + 1 < len(argv) else "" for i, a in enumerate(argv) if a == "--reason"]:
        cid, eq, code = arg.partition("=")  # split on the first `=`: a CODE may contain `=`
        code = REASON_ALIASES.get(code, code)
        target = code.split(":", 1)[1] if code.startswith("covered-by:") else None
        why = None
        if not eq:
            why = "expected ID=CODE"
        elif not REASON.match(code):
            why = '"%s" is not a reason code (no-bench, syscall-bound, profile-only, covered-by:<id>, not-benchable: <why>)' % code
        elif cid not in ids:
            why = "not the id of a core piece"
        elif target is not None and (target not in ids or target == cid):
            why = "covered-by needs the id of another core piece, not %s" % target
        elif isinstance(out.get(cid), dict) and "instr" in out[cid]:
            why = "it has a measured instr number, and a reason code never replaces a number"
        if why:
            refused.append("refused: %s: %s" % (cid or arg, why))
        else:
            out[cid] = {"none": code}
            done.append("%s none %s" % (cid, code))
    if refused:
        for x in refused:
            print(x)
        return 2
    for title, L in (("new", new), ("improved (baseline shrinks)", improved), ("REGRESSION", regress), ("FLAGGED-SEALED", flagged_fail),
                     ("rebase", rebase), ("skipped", skipped), ("reason", done)):
        for x in L:
            print("%s: %s" % (title, x))
    print("baselines: %d new, %d improved, %d regressed, %d flagged-sealed, %d unchanged, %d rebase, %d skipped"
          % (len(new), len(improved), len(regress), len(flagged_fail), len(same), len(rebase), len(skipped)))
    if regress:
        print("regression: nothing written; accepting one takes a DECISIONS line naming the row (103.32)")
    if flagged_fail:
        print("flagged: nothing written; accepting one takes a DECISIONS.md line naming the row and 'flagged' (no option)")
    if regress or flagged_fail:
        return 1
    if "--write" in argv or "--migrate-reasons" in argv or "--fill-none" in argv:
        if out != base:
            json.dump(out, open(path, "w"), indent=1, sort_keys=True)
            open(path, "a").write("\n")
            print("wrote %s" % BASELINES)
    return 0


def mutation_kills(root):
    p = os.path.join(root, "prototype/tests/std_mutations.json")
    if os.path.isfile(p):
        return json.load(open(p))
    return {}


# ---------- scan ----------

def scan(root, strict_runtime=False):
    problems, notes, pieces, missing = [], [], [], []
    tests = std_tests(root)
    baselines = {}
    bp = os.path.join(root, "bench/core_baselines.json")
    if os.path.isfile(bp):
        baselines = json.load(open(bp))
    kills = mutation_kills(root)
    seen = {}
    derived = derive_tests(root)
    for path, rel, c_like, layer in layer_files(root):
        entries, fns = scan_file(path, rel, c_like)
        area = os.path.splitext(os.path.basename(rel))[0]
        have = set()
        for e in entries:
            f = e["fields"]
            where = "%s:%d" % (rel, e["line"])
            for er in e["errors"]:
                problems.append("%s: %s" % (where, er))
            for k in ("id", "cost", "alloc", "syscalls", "hot"):
                if k not in f:
                    problems.append("%s: missing key `%s`" % (where, k))
            for k in f:
                if k not in KEYS:
                    problems.append("%s: unknown key `%s`" % (where, k))
            if f.get("cost") not in COSTS and "cost" in f:
                problems.append("%s: cost `%s` not in %s" % (where, f["cost"], sorted(COSTS)))
            if f.get("alloc") not in ALLOCS and "alloc" in f:
                problems.append("%s: alloc `%s` not in %s" % (where, f["alloc"], sorted(ALLOCS)))
            if "syscalls" in f and not re.fullmatch(r"\d+", f["syscalls"]):
                problems.append("%s: syscalls `%s` is not an integer" % (where, f["syscalls"]))
            cid = f.get("id", "")
            if cid:
                if cid in seen:
                    problems.append("%s: duplicate id %s (also %s)" % (where, cid, seen[cid]))
                seen[cid] = where
                if e["fn"] and cid.split(".")[-1] != e["fn"]:
                    problems.append("%s: id %s does not end in the function name %s" % (where, cid, e["fn"]))
                if not cid.startswith(layer + "." + area + "."):
                    problems.append("%s: id %s should start with %s.%s." % (where, cid, layer, area))
            hand = [t for t in f.get("tests", "").split(",") if t and t != "none"]
            if "tests" in f:
                problems.append("%s: `tests=` is derived from the test reach since lane 040; remove the hand field" % where)
            tids, tkinds = derived.get(e["fn"], ([], set()))
            if cid and cid not in baselines:
                problems.append("%s: no baseline for %s in bench/core_baselines.json" % (where, cid))
            elif cid:
                b = baselines[cid]
                if not (isinstance(b, dict) and (("instr" in b and b.get("commit")) or ("none" in b and str(b["none"]).strip()))):
                    problems.append("%s: baseline of %s needs instr+commit, or `none` with a reason" % (where, cid))
                elif "none" in b and not REASON.match(str(b["none"])):
                    problems.append("%s: baseline of %s is `none` without a reason code (no-bench, covered-by:<id>, syscall-bound, profile-only, not-benchable: <why>)" % (where, cid))
                elif "instr" in b and b.get("seal") != seal(cid, b):
                    problems.append("%s: baseline of %s was not written by `core_map.py baselines` (seal does not match; run it with --from <results>)" % (where, cid))
            have.add(e["fn"])
            kinds = set(tkinds)
            if kills.get(cid, {}).get("killed", 0) > 0:
                kinds.add("mutation")
            pieces.append({"id": cid, "layer": layer, "area": area, "fn": e["fn"], "file": rel, "line": e.get("fn_line", e["line"]),
                           "cost": f.get("cost"), "alloc": f.get("alloc"), "syscalls": int(f["syscalls"]) if str(f.get("syscalls", "")).isdigit() else None,
                           "hot": f.get("hot"), "tests": tids, "tests_hand": hand, "tune": f.get("tune", ""), "baseline": baselines.get(cid),
                           "test_kinds": sorted(kinds)})
        for line, name in fns:
            if name in have or name.startswith("_"):
                continue
            if layer == "runtime" and not c_like:
                continue
            if layer == "runtime" and not entries and False:
                continue
            missing.append({"layer": layer, "file": rel, "line": line, "fn": name})
    ids = {p["id"] for p in pieces}
    for cid, b in baselines.items():
        if isinstance(b, dict) and str(b.get("none", "")).startswith("covered-by:") and b["none"].split(":", 1)[1] not in ids:
            problems.append("bench/core_baselines.json: %s is covered-by %s, which is not a core piece" % (cid, b["none"].split(":", 1)[1]))
    for d in nested_std_files(root)[1]:
        notes.append("%s: nested std package has no `// core:` entry yet, so its functions are not listed in the core map (lane 340, B-979)" % d)
    for m in missing:
        msg = "%s:%d: public %s function `%s` has no core entry" % (m["file"], m["line"], m["layer"], m["fn"])
        (problems if (m["layer"] == "std" or strict_runtime) else notes).append(msg)
    # tests that call a piece but are not listed (informational)
    for p in pieces:
        if p["layer"] != "std" or not p["fn"]:
            continue
        extra = sorted(t for t, v in tests.items() if p["fn"] in v["calls"] and t not in p["tests"])
        p["unlisted_tests"] = len(extra)
    return {"pieces": pieces, "missing": missing, "problems": problems, "notes": notes, "n_tests": len(tests)}


def shared_names(pieces):
    """Plain function names carried by more than one piece, with the unambiguous ids (the id is the display form)."""
    by = {}
    for p in pieces:
        by.setdefault(p["fn"], []).append(p["id"])
    return sorted((fn, sorted(ids)) for fn, ids in by.items() if len(ids) > 1)


def write_outputs(root, res, out_dir=None):
    """Writes CORE_MAP.json and docs/generated/CORE_MAP.md under out_dir (default: root)."""
    out_dir = out_dir or root
    os.makedirs(os.path.join(out_dir, "docs", "generated"), exist_ok=True)
    pieces = sorted(res["pieces"], key=lambda p: (p["layer"], p["file"], p["line"]))
    json.dump({"spec": "docs/spec/CORE_MAP_SPEC.md", "pieces": pieces, "missing": res["missing"]}, open(os.path.join(out_dir, "CORE_MAP.json"), "w"), indent=1, sort_keys=True)
    open(os.path.join(out_dir, "CORE_MAP.json"), "a").write("\n")
    L = ["# CORE_MAP (generated by tools/core_map.py; do not edit)", "",
         "Status: current", "Area: core map", "Generated by: tools/core_map.py", "",
         "**Status:** generated. Spec: docs/spec/CORE_MAP_SPEC.md. Pieces: %d. Missing entries: %d." % (len(pieces), len(res["missing"])), "",
         "| id | cost | alloc | sys | hot | tests | kinds | baseline | tune |", "|---|---|---|---|---|---|---|---|---|"]
    for p in pieces:
        b = p["baseline"]
        bs = "-" if not b else (("%s instr" % b["instr"]) if "instr" in b else "none: " + str(b.get("none")))
        L.append("| %s | %s | %s | %s | %s | %d | %s | %s | %s |" % (p["id"], p["cost"], p["alloc"], p["syscalls"], p["hot"], len(p["tests"]),
                 ",".join(p["test_kinds"]), bs, p["tune"]))
    unl = [p for p in pieces if p.get("unlisted_tests")]
    L += ["", "## Std pieces whose tests are not in the derived `tests=` (B-519)", "",
          "%d of %d std pieces." % (len(unl), sum(p["layer"] == "std" for p in pieces))] + ["- `%s`: %d test(s)" % (p["id"], p["unlisted_tests"]) for p in unl]
    L += ["", "## Pieces sharing a plain function name (B-519)", ""] + ["- `%s`: %s" % (fn, ", ".join("`%s`" % i for i in ids)) for fn, ids in shared_names(pieces)]
    if res["missing"]:
        L += ["", "## Missing entries", ""] + ["- `%s:%d` %s (%s)" % (m["file"], m["line"], m["fn"], m["layer"]) for m in res["missing"]]
    open(os.path.join(out_dir, "docs", "generated", "CORE_MAP.md"), "w").write("\n".join(L) + "\n")


def moved_lines(root, res):
    """Lane 908 (B-1414): a piece whose id is in the recorded CORE_MAP.json at another file or line. A piece that is new or gone is
    not reported here (the generated-file comparison reports those); a missing CORE_MAP.json reports nothing."""
    path = os.path.join(root, "CORE_MAP.json")
    if not os.path.isfile(path):
        return []
    recorded = {p["id"]: p for p in json.load(open(path)).get("pieces", [])}
    out = []
    for p in res["pieces"]:
        r = recorded.get(p["id"])
        if r is not None and (r.get("line") != p["line"] or r.get("file") != p["file"]):
            out.append("CORE_MAP.json: %s recorded at %s:%s, now %s:%s: run python3 tools/core_map.py and commit"
                       % (p["id"], r.get("file"), r.get("line"), p["file"], p["line"]))
    return out


def generated_stale(root, res):
    """Lane 908 (B-1315): the files a fresh generation writes, compared with the committed ones; nothing in root is written."""
    import filecmp, tempfile
    with tempfile.TemporaryDirectory(prefix="core_map_") as tmp:
        write_outputs(root, res, tmp)
        rels = ["CORE_MAP.json", os.path.join("docs", "generated", "CORE_MAP.md")]
        return [r for r in rels if not os.path.isfile(os.path.join(root, r)) or not filecmp.cmp(os.path.join(tmp, r), os.path.join(root, r), shallow=False)]


def main(argv):
    root = root_of(argv)
    if "matrix" in argv:
        import matrix_gen
        return matrix_gen.main([a for a in argv if a != "matrix"])
    if "baselines" in argv:
        return baselines_main(root, [a for a in argv if a != "baselines"])
    if "--suggest" in argv:
        f = argv[argv.index("--suggest") + 1]
        tests = std_tests(root)
        _, fns = scan_file(os.path.join(root, f), f, False)
        for _, name in fns:
            if not name.startswith("_"):
                print(name, ",".join(sorted(t for t, v in tests.items() if name in v["calls"])))
        return 0
    res = scan(root, "--strict-runtime" in argv)
    if "--check-generated" in argv:
        stale = generated_stale(root, res)
        for r in stale:
            print("CORE_MAP.json/md is stale: %s differs from a fresh generation: run python3 tools/core_map.py and commit" % r)
        return 1 if stale else 0
    if "--check" not in argv:
        write_outputs(root, res)
    else:
        res["problems"] += moved_lines(root, res)
    kinds = {}
    print("core pieces: %d (std %d, runtime %d); missing entries: %d; parse/validation problems: %d" % (
        len(res["pieces"]), sum(p["layer"] == "std" for p in res["pieces"]), sum(p["layer"] == "runtime" for p in res["pieces"]),
        len(res["missing"]), len(res["problems"])))
    print("std pieces with tests missing from tests=: %d; plain names shared by several pieces: %d" % (
        sum(1 for p in res["pieces"] if p.get("unlisted_tests")), len(shared_names(res["pieces"]))))
    for n in res["notes"][:5]:
        print("note:", n)
    for p in res["problems"]:
        print("PROBLEM:", p)
    rc = 1 if res["problems"] else 0
    if "--check" in argv and os.path.isfile(os.path.join(root, "runtime", "rt.h")):
        # lane 237 (B-121, DECISIONS 114.149 K1): the runtime annotation check rides on this gate line; it reads, never writes.
        # A root without runtime/rt.h (a test fixture) has no runtime to check.
        import rt_core_annotate
        rc = max(rc, rt_core_annotate.main(["--check"], os.path.join(root, "runtime")))
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
