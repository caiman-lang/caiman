#!/usr/bin/env python3
"""Lane 297 T2c: sampler-off cost of the hooks and of the frame pointers (docs/spec/PROFILING.md section 12, P1, P2, P5).
  t2c_overhead.py [--out scratch/l297/t2c] [--compiler prototype/target/release/caiman-proto] [--broker broker/broker.cm]
  t2c_overhead.py --smoke [--out ...]      (SMOKE_ROUNDS rounds per mode at SMOKE_N requests; no statistic is computed)
  t2c_overhead.py --replay FILE            (recomputes every value from the stored counts, checks them, prints the table)
Three broker builds from one compiler, all dynamically linked: R (--emit-c, tools/cflags.py flags), P0 (--emit-c
--profile with P0_FLAGS: the hooks without frame pointers) and P (the same with FP_FLAGS: frame pointers). A round runs
R, P0 and P once each, in the order ORDERS[k % 6]; t2b.one() gives the instructions:u of the broker, divided by the
client's completed count. Per round h = P0/R - 1, f = P/P0 - 1, t = P/R - 1 (percent). Per mode and figure: the median of
the ROUNDS values and the interval from the LO_RANK-th to the HI_RANK-th sorted value. Bar: median of h below BAR_H_PCT
and interval width at most MAX_WIDTH_PP. The live set prints progress only; figures are printed after the whole set has
run. A set refuses to start before its first build when CAIMAN_CFLAGS is set, when --out is not under scratch/, when --out
already holds an earlier set, or when the git tree is dirty (not with --smoke)."""
import argparse, datetime, hashlib, json, os, statistics, subprocess, sys, types

HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
SCRATCH = os.path.join(REPO, "scratch")
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # the one definition of the default C flags (tools/cflags.py)
import t2b_overhead as t2b  # loadgen, lg_args, one: reused by import, unchanged (PROFILING.md 11.2)

ROUNDS, N = 24, 20000
MODES = ("produce", "fetch")
BUILDS = ("R", "P0", "P")
ORDERS = (("R", "P0", "P"), ("R", "P", "P0"), ("P0", "R", "P"), ("P0", "P", "R"), ("P", "R", "P0"), ("P", "P0", "R"))
LO_RANK, HI_RANK = 7, 18  # 1-based order statistics of the 24 sorted values (coverage 97.7 percent)
BAR_H_PCT = 1.0  # bar: the median of h is strictly below +1.0 percent
MAX_WIDTH_PP = 2.0  # an h interval wider than 2.0 pp is too noisy: the bar is not met
SMOKE_ROUNDS, SMOKE_N = 1, 2000
FP_FLAGS = ["-g", "-fno-omit-frame-pointer", "-Wno-unused-function", "-Wno-unused-variable"]  # P
P0_FLAGS = ["-g", "-Wno-unused-function", "-Wno-unused-variable"]  # P0
SCHEMA = "caiman-t2c/1"
METHOD = "docs/spec/PROFILING.md section 12, P2 (T2c)"
RUN_VARIABLES = {"CAIMAN_TRACE": "off", "CAIMAN_PROF": "unset", "CAIMAN_STATS": "unset"}


# ---- paths, files and commands ------------------------------------------------------------------------------------------
def ab(p):
    return os.path.abspath(os.path.join(REPO, p))


def rel(p):
    return os.path.relpath(os.path.abspath(p), REPO)


def now():
    return datetime.datetime.now().isoformat(timespec="seconds")


def sha256_file(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def write_json(path, obj):
    with open(path, "w") as f:
        json.dump(obj, f, indent=1)
        f.write("\n")


def run_out(cmd):
    """Stdout (stripped) of a command run as an argument list (no shell); stderr when stdout is empty."""
    r = subprocess.run(cmd, capture_output=True, text=True, cwd=REPO, timeout=60)
    return r.stdout.strip() or r.stderr.strip()


def first_line(cmd):
    out = run_out(cmd)
    return out.splitlines()[0] if out else "?"


def read_text(path):
    try:
        with open(path) as f:
            return f.read().strip()
    except OSError:
        return "?"


def host_name():
    model = "?"
    for line in run_out(["lscpu"]).splitlines():
        if line.startswith("Model name:"):
            model = line.split(":", 1)[1].strip()
            break
    return os.uname().nodename + " " + model


def dirty_lines():
    """git status --porcelain of the repository (empty when the tree is clean)."""
    r = subprocess.run(["git", "status", "--porcelain"], capture_output=True, text=True, cwd=REPO, timeout=120)
    if r.returncode:
        raise SystemExit("git status failed: " + r.stderr.strip())
    return r.stdout.splitlines()


def commit_sha():
    r = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True, cwd=REPO, timeout=60)
    if r.returncode:
        raise SystemExit("git rev-parse failed: " + r.stderr.strip())
    return r.stdout.strip()


# ---- provenance (PROFILING.md 12 P1; DECISIONS 73.1) -----------------------------------------------------------------------
def snapshot(when):
    """The load, time and gates keys of the provenance at "start" or "end". pgrep runs as an argument list, no shell."""
    gates = {}
    for pat in ("tools/gate.sh", "mir_diff"):
        r = subprocess.run(["pgrep", "-af", pat], capture_output=True, text=True, timeout=60)
        gates[pat] = [line.replace(REPO + os.sep, "") for line in r.stdout.splitlines()]
    return {"load_" + when: list(os.getloadavg()), "time_" + when: now(), "gates_" + when: gates}


def provenance(broker, compiler):
    """The static facts of a set and the start snapshot. Paths are repository-relative. Called before the first build."""
    porc = dirty_lines()
    prov = {"commit": commit_sha(), "dirty": bool(porc), "porcelain": porc,
            "broker": rel(broker), "broker_cm_sha256": sha256_file(broker),
            "compiler": rel(compiler), "compiler_sha256": sha256_file(compiler),
            "cflags": cflags.default_cflags(), "CAIMAN_CFLAGS": os.environ.get("CAIMAN_CFLAGS", "unset"),
            "gcc": first_line(["gcc", "--version"]), "perf": run_out(["perf", "--version"]),
            "glibc": first_line(["ldd", "--version"]), "kernel": os.uname().release,
            "perf_event_paranoid": read_text("/proc/sys/kernel/perf_event_paranoid"), "host": host_name()}
    prov.update(snapshot("start"))
    return prov


def loadgen_info(lg):
    return {"path": rel(lg[0]), "origin": lg[1], "sha256": sha256_file(lg[0])}


def refusals(out, smoke, earlier, dirty):
    """The refusal rules of both run modes, checked before any build. earlier: output names already in out; dirty: the
    git status lines. Returns the reasons (an empty list lets the set start)."""
    why = []
    if os.environ.get("CAIMAN_CFLAGS"):
        why.append("CAIMAN_CFLAGS is set (%r); P1 requires it unset" % os.environ["CAIMAN_CFLAGS"])
    if not os.path.realpath(out).startswith(os.path.realpath(SCRATCH) + os.sep):
        why.append("--out %s is not under %s" % (out, rel(SCRATCH) + "/"))
    if earlier:
        why.append("--out already holds output of an earlier set: %s" % ", ".join(earlier))
    if dirty and not smoke:
        why.append("the git tree is dirty (P1 needs a clean tree): %s" % "; ".join(dirty[:5]))
    return why


# ---- builds (P1) -----------------------------------------------------------------------------------------------------------
def build(out, comp, broker):
    """rel.c and prof.c from the compiler, then R, P0 and P linked dynamically into out/build. Any failure exits before the
    first run. Returns ({build: executable}, provenance of the builds)."""
    bdir = os.path.join(out, "build")
    os.makedirs(bdir, exist_ok=True)
    c = {"rel": os.path.join(bdir, "rel.c"), "prof": os.path.join(bdir, "prof.c")}
    emits = (("rel", [comp, "--emit-c", broker, "-o", c["rel"]]),
             ("prof", [comp, "--emit-c", "--profile", broker, "-o", c["prof"]]))
    for tag, cmd in emits:
        e = subprocess.run(cmd, capture_output=True, text=True, timeout=1800)
        if e.returncode:
            raise SystemExit("emit failed (%s): %s" % (tag, e.stderr.strip()[-500:]))
    base = cflags.split()
    spec = {"R": ("rel", base), "P0": ("prof", base + P0_FLAGS), "P": ("prof", base + FP_FLAGS)}
    exe, builds = {}, {}
    for b in BUILDS:
        src, flags = spec[b]
        binary = os.path.join(bdir, b)
        g = subprocess.run(["gcc"] + flags + ["-o", binary, c[src], "-lm"], capture_output=True, text=True, timeout=1800)
        if g.returncode:
            raise SystemExit("gcc failed (%s): %s" % (b, g.stderr.strip()[-500:]))
        exe[b] = binary
        builds[b] = {"c": os.path.basename(c[src]), "c_sha256": sha256_file(c[src]), "flags": flags,
                     "binary_sha256": sha256_file(binary)}
    return exe, builds


# ---- one run (P2 stop rule for the broker) ----------------------------------------------------------------------------
class _RecPopen(subprocess.Popen):
    """subprocess.Popen that appends each instance it makes to _RecPopen.made (read by one_checked)."""
    made = []

    def __init__(self, *args, **kw):
        super().__init__(*args, **kw)
        _RecPopen.made.append(self)


def one_checked(exe, mode, n, lg, scratch):
    """t2b.one() plus the P2 stop rule for the broker: perf stat exits with the broker's status (128 + signal when a
    signal ended it), and the broker exits 0 after SIGTERM, so any other status is a harness failure. t2b.one() stays
    unchanged: the Popen objects it makes are recorded through a shim of its subprocess module for this one call."""
    _RecPopen.made = []
    ns = {k: v for k, v in vars(subprocess).items() if not k.startswith("_")}
    ns["Popen"] = _RecPopen
    real = t2b.subprocess
    t2b.subprocess = types.SimpleNamespace(**ns)
    try:
        ins, ok = t2b.one(exe, mode, n, lg, scratch)  # looked up on the module at call time
    finally:
        t2b.subprocess = real
    code = _RecPopen.made[0].returncode if _RecPopen.made else None  # the first Popen is the perf stat process
    if code != 0:
        raise RuntimeError("the broker under perf stat exited %r: a run whose broker fails stops the set (P2)" % (code,))
    return ins, ok


# ---- pure functions (the test calls them) ----------------------------------------------------------------------------------
def order_of(k):
    return ORDERS[k % 6]


def constants_block():
    return {"rounds": ROUNDS, "n": N, "orders": [list(o) for o in ORDERS], "interval_ranks": [LO_RANK, HI_RANK],
            "bar_h_pct": BAR_H_PCT, "max_width_pp": MAX_WIDTH_PP,
            "loadgen_args": {m: t2b.lg_args(m, N) for m in MODES}}


def figures(row):
    per = {b: row[b]["instructions"] / row[b]["ok"] for b in BUILDS}
    return {"per_req": per, "h_pct": (per["P0"] / per["R"] - 1) * 100, "f_pct": (per["P"] / per["P0"] - 1) * 100,
            "t_pct": (per["P"] / per["R"] - 1) * 100}


def summary(values):
    if len(values) != ROUNDS:
        raise ValueError("a summary needs %d values, got %d" % (ROUNDS, len(values)))
    s = sorted(values)
    return {"median": statistics.median(s), "lo": s[LO_RANK - 1], "hi": s[HI_RANK - 1],
            "width_pp": s[HI_RANK - 1] - s[LO_RANK - 1]}


def verdict(h):
    too_noisy = h["width_pp"] > MAX_WIDTH_PP
    below = h["median"] < BAR_H_PCT
    return {"median_below_bar": below, "too_noisy": too_noisy, "met": below and not too_noisy}


def compute(res):
    """Fills, from the raw counts only (instructions and ok): every round's per_req, h_pct, f_pct and t_pct; each mode's
    h, f and t summaries and verdict; and res["c2_met"]."""
    for mode in MODES:
        rounds = res["modes"][mode]["rounds"]
        for row in rounds:
            fig = figures(row)
            for b in BUILDS:
                row[b]["per_req"] = fig["per_req"][b]
            row["h_pct"], row["f_pct"], row["t_pct"] = fig["h_pct"], fig["f_pct"], fig["t_pct"]
        m = res["modes"][mode]
        for name in ("h", "f", "t"):
            m[name] = summary([row[name + "_pct"] for row in rounds])
        m["verdict"] = verdict(m["h"])
    res["c2_met"] = all(res["modes"][mode]["verdict"]["met"] for mode in MODES)


# ---- the text table (after the set, and by --replay) -----------------------------------------------------------------------
def render(res):
    p = res.get("provenance") or {}
    bl = p.get("builds") or {}

    def sha(name, key):
        return str((bl.get(name) or {}).get(key, "?"))[:12]

    def loads(key):
        v = p.get(key)
        return " ".join("%.2f" % x for x in v) if isinstance(v, list) else str(v)

    def gates(key):
        g = p.get(key)
        if not isinstance(g, dict):
            return str(g)
        return "; ".join("%s: %s" % (pat, " | ".join(lines) or "none") for pat, lines in sorted(g.items()))

    loadgen = p.get("loadgen") or {}
    lines = ["T2c (PROFILING.md section 12, P2): instructions:u per request, sampler off (CAIMAN_PROF and CAIMAN_STATS unset)",
             "commit %s, %s tree" % (p.get("commit", "?"), "dirty" if p.get("dirty") else "clean"),
             "dates: start %s, end %s" % (p.get("time_start", "?"), p.get("time_end", "?")),
             "sha256 (12 digits): broker.cm %s, rel.c %s, prof.c %s, R %s, P0 %s, P %s" % (
                 str(p.get("broker_cm_sha256", "?"))[:12], sha("R", "c_sha256"), sha("P", "c_sha256"),
                 sha("R", "binary_sha256"), sha("P0", "binary_sha256"), sha("P", "binary_sha256"))]
    lines += ["flags %s: %s" % (b, " ".join((bl.get(b) or {}).get("flags", []))) for b in BUILDS]
    lines += ["gcc: %s" % p.get("gcc", "?"), "perf: %s" % p.get("perf", "?"), "glibc: %s" % p.get("glibc", "?"),
              "host: %s" % p.get("host", "?"), "loadgen: %s (%s)" % (loadgen.get("path", "?"), loadgen.get("origin", "?")),
              "load (1, 5, 15 min) at start: %s; at end: %s" % (loads("load_start"), loads("load_end")),
              "gates at start: %s" % gates("gates_start"), "gates at end: %s" % gates("gates_end")]
    for mode in MODES:
        m = res["modes"][mode]
        rounds = m["rounds"]
        lines += ["", "%s (n=%d, %d rounds)" % (mode, N, len(rounds)),
                  "%5s %-8s %15s %15s %15s %10s %10s %10s" % ("round", "order", "R i/req", "P0 i/req", "P i/req",
                                                     "h %", "f %", "t %")]
        for row in rounds:
            lines.append("%5d %-8s %15.1f %15.1f %15.1f %+10.3f %+10.3f %+10.3f" % (
                row["round"], ",".join(row["order"]), row["R"]["per_req"], row["P0"]["per_req"], row["P"]["per_req"],
                row["h_pct"], row["f_pct"], row["t_pct"]))
        for fig, label in (("h", "h (hooks)"), ("f", "f (frame pointers)"), ("t", "t (total)")):
            s = m[fig]
            lines.append("  %s: median %+.3f %%, interval [%+.3f, %+.3f], width %.3f pp" % (
                label, s["median"], s["lo"], s["hi"], s["width_pp"]))
        v = m["verdict"]
        lines.append("  h verdict: median below %+.1f: %s; width <= %.1f pp: %s; bar %s" % (
            BAR_H_PCT, "yes" if v["median_below_bar"] else "no", MAX_WIDTH_PP, "no" if v["too_noisy"] else "yes",
            "MET" if v["met"] else "NOT MET"))
    lines.append("C2: MET" if res.get("c2_met") else "C2: NOT MET")
    return "\n".join(lines)


def compare_values(stored, fresh):
    """Every recomputed value against the stored one (exact equality). Returns (values compared, mismatch messages)."""
    count, bad = 0, []

    def check(label, s, f):
        nonlocal count
        count += 1
        if s != f:
            bad.append("%s: stored %r, recomputed %r" % (label, s, f))

    for mode in MODES:
        sm, fm = stored["modes"][mode], fresh["modes"][mode]
        for sr, fr in zip(sm["rounds"], fm["rounds"]):
            for b in BUILDS:
                check("%s round %s %s per_req" % (mode, sr["round"], b), sr[b]["per_req"], fr[b]["per_req"])
            for fig in ("h", "f", "t"):
                check("%s round %s %s_pct" % (mode, sr["round"], fig), sr[fig + "_pct"], fr[fig + "_pct"])
        for fig in ("h", "f", "t"):
            for key in ("median", "lo", "hi", "width_pp"):
                check("%s %s %s" % (mode, fig, key), sm[fig][key], fm[fig][key])
        for key in ("median_below_bar", "too_noisy", "met"):
            check("%s verdict %s" % (mode, key), sm["verdict"][key], fm["verdict"][key])
    check("c2_met", stored["c2_met"], fresh["c2_met"])
    return count, bad


def replay(path, check_script=True):
    """Recomputes every value of a stored set from its raw counts and compares them exactly with the stored ones. Also checks
    the schema, smoke false, the constants, the modes, the rounds and their orders, the counts, and the provenance (a commit,
    a clean tree and, with check_script, the committed copy of this script equal to this file). Returns (ok, text)."""
    with open(path) as f:
        stored = json.load(f)
    prov = stored.get("provenance") or {}
    stored_modes = stored.get("modes") or {}
    fails, ok_rounds, mism = [], {}, []
    if stored.get("schema") != SCHEMA:
        fails.append("schema is %r, expected %r" % (stored.get("schema"), SCHEMA))
    if stored.get("smoke") is not False:
        fails.append("smoke is not false: a smoke file is not a set")
    if stored.get("constants") != constants_block():
        fails.append("constants differ from the module constants")
    if list(stored_modes) != list(MODES):
        fails.append("modes are %s, expected %s" % (list(stored_modes), list(MODES)))
    for mode in MODES:
        rounds = (stored_modes.get(mode) or {}).get("rounds") or []
        if len(rounds) != ROUNDS:
            fails.append("%s has %d rounds, expected %d" % (mode, len(rounds), ROUNDS))
        ok_rounds[mode] = 0
        for k, row in enumerate(rounds):
            if row.get("round") != k:
                fails.append("%s row %d is round %r" % (mode, k, row.get("round")))
            if row.get("order") != list(order_of(k)):
                fails.append("%s round %d: order %r, expected %r" % (mode, k, row.get("order"), list(order_of(k))))
            elif row.get("round") == k:
                ok_rounds[mode] += 1
            for b in BUILDS:
                c = row.get(b) or {}
                counts_ok = type(c.get("instructions")) is int and type(c.get("ok")) is int
                if not (counts_ok and c["instructions"] > 0 and c["ok"] > 0):
                    fails.append("%s round %d build %s: instructions and ok must be positive integers" % (mode, k, b))
    commit = prov.get("commit")
    if not isinstance(commit, str) or not commit:
        fails.append("the provenance has no commit")
    if prov.get("dirty") is not False:
        fails.append("the tree was not clean at the set (dirty: %r)" % (prov.get("dirty"),))
    script_note = "not checked"
    if check_script:
        r = subprocess.run(["git", "show", "%s:bench/t2c_overhead.py" % commit], capture_output=True, cwd=REPO, timeout=120)
        with open(__file__, "rb") as f:
            same = r.returncode == 0 and r.stdout == f.read()
        script_note = "yes" if same else "no"
        if not same:
            fails.append("bench/t2c_overhead.py at %s does not equal this file" % commit)
    lines, fresh, n_values = [], None, 0
    try:
        fresh = {"schema": SCHEMA, "smoke": False, "constants": constants_block(), "provenance": prov, "modes": {}}
        for mode in MODES:
            rows = [{"round": r["round"], "order": r["order"],
                     **{b: {"instructions": r[b]["instructions"], "ok": r[b]["ok"]} for b in BUILDS}}
                    for r in stored_modes[mode]["rounds"]]
            fresh["modes"][mode] = {"rounds": rows}
        compute(fresh)
        n_values, mism = compare_values(stored, fresh)
        fails.extend(mism)
    except Exception as e:  # a malformed or incomplete set cannot be recomputed
        fails.append("cannot recompute or compare: %s: %s" % (type(e).__name__, e))
        fresh = None
    if fresh is not None:
        lines.append(render(fresh))
        lines.append("replay: %d values recomputed from the stored instruction and request counts: %s" % (
            n_values, "all equal to the stored ones" if not mism else "%d differ from the stored ones" % len(mism)))
    lines.append("rounds: " + ", ".join("%s %d of %d in the P2 orders" % (m, ok_rounds[m], ROUNDS) for m in MODES))
    lines.append("commit %s, clean tree: %s; bench/t2c_overhead.py at %s equals this file: %s" % (
        commit, "yes" if prov.get("dirty") is False else "no", commit, script_note))
    lines += ["FAIL: " + f for f in fails]
    lines.append("replay: OK" if not fails else "replay: FAILED (%d problems)" % len(fails))
    return not fails, "\n".join(lines)


# ---- the set ---------------------------------------------------------------------------------------------------------------
def run_set(out, comp, broker, smoke):
    """The set (or the smoke): provenance start, the builds, the loads in P2 order with the P5 stop rule, provenance end,
    then the outputs. A harness failure writes the rows so far with no statistic, and exits 2."""
    rounds, n = (SMOKE_ROUNDS, SMOKE_N) if smoke else (ROUNDS, N)
    prov = provenance(broker, comp)  # the start snapshot, before the first build
    exe, prov["builds"] = build(out, comp, broker)
    lg = t2b.loadgen()
    prov["loadgen"] = loadgen_info(lg)
    modes = {mode: {"rounds": []} for mode in MODES}
    runs_path = os.path.join(out, "t2c_runs.jsonl")
    cur = {"mode": MODES[0], "round": 0, "build": "-"}
    try:
        with open(runs_path, "w") as runs_f:
            for mode in MODES:
                for k in range(rounds):
                    order = order_of(k)
                    row = {"round": k, "order": list(order)}
                    for b in order:
                        cur.update(mode=mode, round=k, build=b)
                        ins, ok = one_checked(exe[b], mode, n, lg[0], SCRATCH)
                        if ok <= 0:
                            raise RuntimeError("ok count %s: no request completed (%s, round %d, build %s)" % (ok, mode, k, b))
                        row[b] = {"instructions": ins, "ok": ok}
                        runs_f.write(json.dumps({"mode": mode, "round": k, "build": b, "instructions": ins, "ok": ok,
                                                 "time": now()}) + "\n")
                        runs_f.flush()
                    modes[mode]["rounds"].append(row)
                    print("%s round %d/%d order %s done" % (mode, k, rounds, ",".join(order)), flush=True)
    except Exception as e:  # any exception during the runs is a harness failure (P5)
        stop = {"stopped": True, "mode": cur["mode"], "round": cur["round"], "build": cur["build"], "error": str(e),
                "time": now()}
        with open(runs_path, "a") as f:
            f.write(json.dumps(stop) + "\n")
        prov.update(snapshot("end"))
        write_json(os.path.join(out, "t2c_stopped.json"),
                   {"schema": SCHEMA, "method": METHOD, "smoke": smoke, "rounds": rounds, "n": n,
                    "run_variables": RUN_VARIABLES, "stopped": stop, "provenance": prov, "modes": modes})
        print("STOPPED: harness failure: %s" % e, flush=True)
        raise SystemExit(2)
    prov.update(snapshot("end"))  # provenance end, after the last run
    if smoke:
        smoke_obj = {"schema": SCHEMA, "method": METHOD, "smoke": True, "rounds": rounds, "n": n, "provenance": prov,
                     "modes": modes}
        write_json(os.path.join(out, "t2c_smoke.json"), smoke_obj)
        print("smoke: %d runs completed, every ok count > 0" % (rounds * len(MODES) * len(BUILDS)))
        return
    res = {"schema": SCHEMA, "method": METHOD, "smoke": False, "constants": constants_block(), "run_variables": RUN_VARIABLES,
           "provenance": prov, "modes": modes}
    compute(res)
    write_json(os.path.join(out, "t2c.json"), res)
    table = render(res)
    with open(os.path.join(out, "t2c_table.txt"), "w") as f:
        f.write(table + "\n")
    print(table)


def main():
    ap = argparse.ArgumentParser(description="T2c: sampler-off instructions:u per request, R vs P0 vs P (PROFILING.md 12 P2).")
    ap.add_argument("--out", default="scratch/l297/t2c")
    ap.add_argument("--compiler", default="prototype/target/release/caiman-proto")
    ap.add_argument("--broker", default="broker/broker.cm")
    ap.add_argument("--smoke", action="store_true")
    ap.add_argument("--replay", default="", metavar="FILE")
    a = ap.parse_args()
    if a.replay:
        ok, text = replay(ab(a.replay))
        print(text)
        raise SystemExit(0 if ok else 1)
    for var in ("CAIMAN_STATS", "CAIMAN_PROF"):  # P2: unset for the broker runs (t2b.one() does not remove CAIMAN_STATS)
        os.environ.pop(var, None)
    out, comp, broker = ab(a.out), ab(a.compiler), ab(a.broker)
    if not os.path.exists(comp):
        raise SystemExit("compiler not built: %s (run cargo build --release in prototype/)" % a.compiler)
    if not os.path.exists(broker):
        raise SystemExit("broker not found: %s" % a.broker)
    earlier = [f for f in ("t2c.json", "t2c_runs.jsonl") if os.path.exists(os.path.join(out, f))]
    why = refusals(out, a.smoke, earlier, dirty_lines())
    if why:
        raise SystemExit("refused, nothing was built: " + "; ".join(why))
    os.makedirs(SCRATCH, exist_ok=True)
    os.makedirs(out, exist_ok=True)
    run_set(out, comp, broker, a.smoke)


if __name__ == "__main__":
    main()
