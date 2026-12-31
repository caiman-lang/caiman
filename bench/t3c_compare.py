#!/usr/bin/env python3
"""Lane 297 T3c: sampler vs perf on Produce with one name table and the wrapper filter on both sides (PROFILING.md section 12,
P3 and P5). Standard library only.
  t3c_compare.py run --out scratch/l297/t3c [--compiler ...] [--broker broker/broker.cm] [--smoke]
  t3c_compare.py compare DIR [--json OUT]
`run` builds the static profile binary (--emit-c --profile, the tools/cflags.py flags, STATIC_FLAGS) and writes its nm
table to DIR/nm.txt. Each run starts it with CAIMAN_PROF=cpu at HZ, attaches `perf record -e task-clock:u -F 1000`
PERF_ATTACH_WAIT_S after READY, and drives Produce chunks of CHUNK requests (segment file truncated between chunks) until
the broker's user CPU reaches UTIME_TARGET_S. Each run is read back and validated (P5) before the next one starts; an
invalid run is replaced at most MAX_REPLACEMENTS times. `compare` reads only the files of DIR. Both sides name every sample
by its leaf address through the one table; the 11.1 wrappers and [unknown] leave both sides; (a) compares the top TOP_N
medians, (b) the sampler's wrapper share with the system-time share. `run` prints progress and validity counts only:
statistics are printed after the set, by compare.
Ruling, fixed before the first set: P5's 'an invalid run is replaced once by a new run ... at most two per set' is read as:
every invalid run, a replacement run included, is replaced by the next run while the set has made fewer than
MAX_REPLACEMENTS replacements; a set therefore has at most RUNS + MAX_REPLACEMENTS runs."""
import argparse, gzip, glob, hashlib, json, os, re, shutil, signal, subprocess, sys, tempfile, time
from collections import Counter

HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # the default C flags (tools/cflags.py)
import t2b_overhead as t2b  # loadgen, lg_args, wait_ready: reused by import, unchanged
import t2c_overhead as t2c  # provenance, snapshot, refusals, ab, loadgen_info, write_json: the T2c helpers, shared
import t3b_compare as t3b  # Symbols rules, sampler_counts, is_wrapper, top_by_median, parse_summary: reused, unchanged
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)

RUNS, MAX_REPLACEMENTS, MIN_RESOLVED = 5, 2, 1000  # P3: 5 valid runs; P5: 2 replacements; 1000 resolved samples a side
HZ, PERF_EVENT, PERF_FREQ = 100, "task-clock:u", 1000
PERF_ATTACH_WAIT_S, READY_TIMEOUT_S = 1.0, 60
CHUNK, UTIME_TARGET_S, SMOKE_UTIME_S = 100000, 20.0, 2.0
TOP_N, MIN_COMMON, MAX_GAP_PP = 10, 7, 5.0
STATIC_FLAGS = ["-g", "-fno-omit-frame-pointer", "-Wno-unused-function", "-Wno-unused-variable", "-static"]
UNKNOWN = "[unknown]"
SCHEMA = "caiman-t3c/1"
METHOD = "docs/spec/PROFILING.md section 12, P3 (T3c)"
RUN_VARIABLES = {"CAIMAN_TRACE": "off", "CAIMAN_PROF": "cpu", "CAIMAN_PROF_HZ": str(HZ), "CAIMAN_PROF_OUT": "per run",
                 "CAIMAN_STATS": "unset"}
assert TOP_N == t3b.TOP_N  # top_by_median ranks t3b.TOP_N names


class NmTable(t3b.Symbols):
    """t3b.Symbols over the committed `nm -n -S --defined-only` text (nm is never run). The parse loop is the one of
    t3b.Symbols.__init__, line for line; only the source of `out` differs."""

    def __init__(self, text):
        out = text
        rows, self.anchor = [], None
        for line in out.splitlines():
            p = line.split()
            if len(p) == 4:
                addr, size, typ, name = int(p[0], 16), int(p[1], 16), p[2], p[3]
            elif len(p) == 3:
                addr, size, typ, name = int(p[0], 16), 0, p[1], p[2]
            else:
                continue
            if name == "rt_prof_anchor":
                self.anchor = addr
            if typ in "tTwWiI":
                rows.append((addr, 0 if typ.isupper() else 1, size, name))
        rows.sort(key=lambda r: (r[0], r[1]))  # global names first at equal addresses; nm order otherwise
        self.addrs, self.sizes, self.names, seen = [], [], [], set()
        for addr, _, size, name in rows:
            if addr not in seen:
                seen.add(addr); self.addrs.append(addr); self.sizes.append(size); self.names.append(name)
        self.size0 = {n for n, s in zip(self.names, self.sizes) if s == 0}  # kept names with no extent (nm size 0)


# ---- pure functions (the test calls them) ----------------------------------------------------------------------------------
def bias(raw, table):
    """The PIE bias t3b.sampler_counts applies: the profile's anchor minus the table's anchor; 0 when either is missing."""
    if table.anchor is not None and raw.get("binary", {}).get("anchor"):
        return int(raw["binary"]["anchor"], 16) - table.anchor
    return 0


def perf_counts(ip_text, table, b):
    """Leaf names of the `perf script -F ip` lines (hex ips), named through the same table as the sampler's leaves."""
    counts, total = Counter(), 0
    for line in ip_text.splitlines():
        if not line.strip():
            continue
        ip = int(line.strip(), 16)
        name = table.name(ip - b) if ip else None
        counts[name or UNKNOWN] += 1
        total += 1
    return counts, total


def split(counts):
    """(resolved non-wrapper counts, wrapper samples, unknown samples), with the 11.1 rule of t3b.is_wrapper."""
    resolved = {k: v for k, v in counts.items() if k != UNKNOWN and not t3b.is_wrapper(k)}
    wrapper_n = sum(v for k, v in counts.items() if t3b.is_wrapper(k))
    return resolved, wrapper_n, counts.get(UNKNOWN, 0)


def shares_pct(resolved):
    total = sum(resolved.values())
    return {k: 100.0 * v / total for k, v in resolved.items()} if total else {}


def validity(sampler_resolved_n, perf_resolved_n, dropped, chunk_errors):
    """P5: valid when each side has at least MIN_RESOLVED resolved non-wrapper samples, nothing was dropped, and at least one
    load chunk ran with 0 errors in every chunk. Returns (valid, reasons)."""
    why = []
    if sampler_resolved_n < MIN_RESOLVED:
        why.append("sampler resolved non-wrapper samples %d < %d" % (sampler_resolved_n, MIN_RESOLVED))
    if perf_resolved_n < MIN_RESOLVED:
        why.append("perf resolved non-wrapper samples %d < %d" % (perf_resolved_n, MIN_RESOLVED))
    if dropped != 0:
        why.append("dropped samples %d (need 0)" % dropped)
    if not chunk_errors:
        why.append("no load chunk ran")
    elif any(e != 0 for e in chunk_errors):
        why.append("chunk errors %s (need 0 in every chunk)" % list(chunk_errors))
    return not why, why


class RunPlan:
    """The P5 replacement rule. A valid run counts. An invalid run is replaced by the next run, at most MAX_REPLACEMENTS times.
    The set is done at RUNS valid runs, or when an invalid run finds no replacement left (the set is then INVALID).
    Ruling, fixed before the first set: P5's 'an invalid run is replaced once by a new run ... at most two per set' is read
    as: every invalid run, a replacement run included, is replaced by the next run while the set has made fewer than
    MAX_REPLACEMENTS replacements; a set therefore has at most RUNS + MAX_REPLACEMENTS runs."""

    def __init__(self):
        self.valid_runs, self.invalid_runs = [], []
        self.replacements = 0
        self.done, self.set_valid = False, False

    def record(self, run, valid, reasons=()):
        if self.done:
            raise RuntimeError("record() after the set is done")
        if valid:
            self.valid_runs.append(run)
            text = "run %d: valid (%d of %d valid)" % (run, len(self.valid_runs), RUNS)
            if len(self.valid_runs) == RUNS:
                self.done, self.set_valid = True, True
                text += ": the set is complete"
            return text
        self.invalid_runs.append(run)
        why = "; ".join(reasons)
        if self.replacements < MAX_REPLACEMENTS:
            self.replacements += 1
            return ("run %d: INVALID (%s): replaced by the next run, replacement %d of %d, decided before any comparison"
                    % (run, why, self.replacements, MAX_REPLACEMENTS))
        self.done, self.set_valid = True, False
        return "run %d: INVALID (%s): no replacement left: the set is INVALID and P3 is not met" % (run, why)


def load_member(d, name, parse):
    """A run file, plain or gzip (compare accepts either; both present is an error)."""
    plain, gz = os.path.join(d, name), os.path.join(d, name + ".gz")
    if os.path.exists(plain) and os.path.exists(gz):
        raise ValueError("both %s and %s.gz exist" % (name, name))
    if os.path.exists(gz):
        with gzip.open(gz, "rt") as f:
            return parse(f.read())
    with open(plain) as f:  # FileNotFoundError when neither exists
        return parse(f.read())


def read_run(d, i, table):
    """One run read back from its files, as compare reads it: validity from the data, never from the run itself."""
    raw = load_member(d, "run%d.prof.raw.json" % i, json.loads)
    with open(os.path.join(d, "run%d.meta.json" % i)) as f:
        meta = json.load(f)
    b = bias(raw, table)
    scount, stotal = t3b.sampler_counts(raw, table)
    pcount, ptotal = perf_counts(load_member(d, "run%d.perf.ip" % i, str), table, b)
    sres, swrap, sunk = split(scount)
    pres, pwrap, punk = split(pcount)
    sz0 = {k: v for k, v in sorted(scount.items()) if k in table.size0}  # all samples, before any filter
    pz0 = {k: v for k, v in sorted(pcount.items()) if k in table.size0}
    chunk_errors = [c["errors"] for c in meta["chunks"]]
    s_n, p_n = sum(sres.values()), sum(pres.values())
    valid, reasons = validity(s_n, p_n, raw["run"]["dropped"], chunk_errors)
    return {"run": i, "valid": valid, "invalid_reasons": reasons, "dropped": raw["run"]["dropped"],
            "cpu_entries": len(raw["cpu"]), "sampler_total": stotal, "sampler_unknown": sunk, "sampler_wrapper": swrap,
            "sampler_resolved_nonwrapper": s_n, "perf_total": ptotal, "perf_unknown": punk, "perf_wrapper": pwrap,
            "perf_resolved_nonwrapper": p_n, "chunk_errors": chunk_errors, "requests": meta["requests"],
            "rusage_user_s": meta["rusage_user_s"], "rusage_sys_s": meta["rusage_sys_s"],
            "sampler_pct": shares_pct(sres), "perf_pct": shares_pct(pres), "sampler_size0": sz0, "perf_size0": pz0}


def constants_block():
    return {"RUNS": RUNS, "MAX_REPLACEMENTS": MAX_REPLACEMENTS, "MIN_RESOLVED": MIN_RESOLVED, "HZ": HZ,
            "PERF_EVENT": PERF_EVENT, "PERF_FREQ": PERF_FREQ, "PERF_ATTACH_WAIT_S": PERF_ATTACH_WAIT_S,
            "READY_TIMEOUT_S": READY_TIMEOUT_S, "CHUNK": CHUNK, "UTIME_TARGET_S": UTIME_TARGET_S,
            "SMOKE_UTIME_S": SMOKE_UTIME_S, "TOP_N": TOP_N, "MIN_COMMON": MIN_COMMON, "MAX_GAP_PP": MAX_GAP_PP,
            "STATIC_FLAGS": STATIC_FLAGS, "UNKNOWN": UNKNOWN,
            "wrapper_rule": "PROFILING.md 11.1 (bench/t3b_compare.py is_wrapper)"}


def compare(d):
    """The P3 result of a set directory. It reads DIR only: it never runs nm, perf or git and never reads the binary or
    perf.data. The result holds no absolute path, no time and no command-line argument: the same files give the same bytes."""
    d = os.path.abspath(d)
    if not os.path.exists(os.path.join(d, "nm.txt")):
        raise SystemExit("no nm.txt in %s: not a T3c set" % d)
    with open(os.path.join(d, "nm.txt"), "rb") as f:
        nm_bytes = f.read()
    with open(os.path.join(d, "provenance.json")) as f:
        prov = json.load(f)
    if (prov.get("build") or {}).get("nm_sha256") != hashlib.sha256(nm_bytes).hexdigest():
        raise SystemExit("nm.txt does not match the nm_sha256 of the measured binary's table in provenance.json")
    table = NmTable(nm_bytes.decode())
    found = []
    for name in os.listdir(d):
        m = re.fullmatch(r"run(\d+)\.meta\.json", name)
        if m:
            found.append((int(m.group(1)), name))
    if not found:
        raise SystemExit("no run<i>.meta.json in %s" % d)
    metas = []
    for i, name in sorted(found):
        with open(os.path.join(d, name)) as f:
            meta = json.load(f)
        if meta.get("smoke") is True or meta.get("stopped") is True:
            raise SystemExit("run %d is a smoke or a stopped run: smoke or stopped runs are never compared" % i)
        metas.append((i, meta))
    pairs = []  # (run read back, plan line logged in its meta)
    for i, meta in metas:
        try:
            r = read_run(d, i, table)
        except (OSError, ValueError, KeyError, TypeError) as e:
            raise SystemExit("run %d: cannot read its files: %s" % (i, e))
        if meta.get("valid") != r["valid"] or meta.get("invalid_reasons") != r["invalid_reasons"]:
            raise SystemExit("run %d: the logged validity does not match the data (log: %r, data: %r, %s)"
                             % (i, meta.get("valid"), r["valid"], "; ".join(r["invalid_reasons"]) or "no reason"))
        pairs.append((r, meta.get("plan_line")))
    plan = RunPlan()
    for r, logged in pairs:
        if plan.done:
            raise SystemExit("run %d comes after the plan ended: the set is not as logged" % r["run"])
        line = plan.record(r["run"], r["valid"], r["invalid_reasons"])
        if line != logged:
            raise SystemExit("run %d: the logged plan line %r does not match the replayed %r" % (r["run"], logged, line))
    if not plan.done:
        raise SystemExit("the logged runs do not end the plan: the set is incomplete")
    runs = [r for r, _ in pairs]
    for r in runs:  # (b) fields, for every run (the verdict uses the valid runs only)
        r["wrapper_share_pct"] = 100.0 * r["sampler_wrapper"] / r["sampler_total"] if r["sampler_total"] else 0.0
        tot = r["rusage_user_s"] + r["rusage_sys_s"]
        r["sys_share_pct"] = 100.0 * r["rusage_sys_s"] / tot if tot else 0.0
        r["gap_b_pp"] = abs(r["wrapper_share_pct"] - r["sys_share_pct"])
    notes = []
    if plan.set_valid:
        valid = [r for r in runs if r["valid"]]
        smed, stop = t3b.top_by_median(valid, "sampler_pct")
        pmed, ptop = t3b.top_by_median(valid, "perf_pct")
        perf_names = {n for n, _ in ptop}
        common = [n for n, _ in stop if n in perf_names]
        rows = [{"symbol": n, "sampler_median_pct": smed[n], "perf_median_pct": pmed[n], "gap_pp": smed[n] - pmed[n],
                 "sampler_run_pct": [r["sampler_pct"].get(n, 0.0) for r in valid],
                 "perf_run_pct": [r["perf_pct"].get(n, 0.0) for r in valid]} for n in common]
        max_gap = max((abs(x["gap_pp"]) for x in rows), default=0.0)
        pass_a = len(common) >= MIN_COMMON and max_gap <= MAX_GAP_PP
        gaps = [r["gap_b_pp"] for r in valid]
        pass_b = all(g <= MAX_GAP_PP for g in gaps)
        a_res = {"top_sampler": [[n, m] for n, m in stop], "top_perf": [[n, m] for n, m in ptop], "common": common,
                 "rows": rows, "max_abs_gap_pp": max_gap, "pass": pass_a}
        b_res = {"gaps_pp": gaps, "pass": pass_b}
        for n in sorted(smed):  # notes, not results
            if smed[n] >= 1.0 and pmed.get(n, 0.0) < smed[n] / 10:
                notes.append("%s: sampler median %.2f %%, perf median %.2f %%: perf below a tenth of the sampler's"
                             % (n, smed[n], pmed.get(n, 0.0)))
        overall = "MET" if pass_a and pass_b else "NOT MET"
    else:
        a_res = {"computed": False, "pass": False, "reason": "P3 not met: the set is INVALID"}
        b_res = {"computed": False, "pass": False, "reason": "P3 not met: the set is INVALID"}
        overall = "INVALID"
    return {"schema": SCHEMA, "method": METHOD, "constants": constants_block(), "provenance": prov, "runs": runs,
            "valid_runs": plan.valid_runs, "replacements": plan.replacements, "a": a_res, "b": b_res, "notes": notes,
            "overall": overall}


def render(res):
    """The text of a compare result: the per-run table, the top lists, the (a) rows, the (a) and (b) lines, the notes."""
    p = res["provenance"]
    lines = ["T3c (PROFILING.md section 12, P3 and P5): sampler vs perf task-clock:u on Produce, one name table",
             "commit %s (%s tree), started %s" % (p.get("commit", "?"), "dirty" if p.get("dirty") else "clean",
                                                   p.get("time_start", "?")),
             "", "%3s %-8s %9s %8s %8s %9s | %9s %8s %8s %9s | %7s %9s %8s %8s %7s %7s %7s" % (
                 "run", "valid", "smp total", "smp unk", "smp wrap", "smp res", "perf tot", "perf unk", "perf wrap",
                 "perf res", "dropped", "requests", "user s", "sys s", "wrap %", "sys %", "gap pp")]
    for r in res["runs"]:
        lines.append("%3d %-8s %9d %8d %8d %9d | %9d %8d %8d %9d | %7d %9d %8.2f %8.2f %7.2f %7.2f %7.2f" % (
            r["run"], "valid" if r["valid"] else "INVALID", r["sampler_total"], r["sampler_unknown"], r["sampler_wrapper"],
            r["sampler_resolved_nonwrapper"], r["perf_total"], r["perf_unknown"], r["perf_wrapper"],
            r["perf_resolved_nonwrapper"], r["dropped"], r["requests"], r["rusage_user_s"], r["rusage_sys_s"],
            r["wrapper_share_pct"], r["sys_share_pct"], r["gap_b_pp"]))
        if not r["valid"]:
            lines.append("    run %d INVALID: %s" % (r["run"], "; ".join(r["invalid_reasons"])))
    lines.append("valid runs: %s; replacements: %d" % (res["valid_runs"], res["replacements"]))
    named = [r for r in res["runs"] if r["sampler_size0"] or r["perf_size0"]]
    if named:
        lines += ["run %d: samples named by a size-0 nm entry (no extent): sampler %s; perf %s"
                  % (r["run"], r["sampler_size0"], r["perf_size0"]) for r in named]
    else:
        lines.append("samples named by a size-0 nm entry: none")
    a, b = res["a"], res["b"]
    if res["overall"] != "INVALID":
        lines += ["", "(a) top %d by median self share; wrapper leaves removed on both sides, [unknown] not ranked" % TOP_N,
                  "sampler top %d: %s" % (TOP_N, [n for n, _ in a["top_sampler"]]),
                  "perf top %d: %s" % (TOP_N, [n for n, _ in a["top_perf"]]),
                  "%-32s %10s %10s %10s  %s" % ("symbol", "sampler %", "perf %", "gap pp", "per-run shares (sampler | perf)")]
        for x in a["rows"]:
            lines.append("%-32s %10.2f %10.2f %+10.2f  [%s] | [%s]" % (
                x["symbol"], x["sampler_median_pct"], x["perf_median_pct"], x["gap_pp"],
                ", ".join("%.2f" % v for v in x["sampler_run_pct"]), ", ".join("%.2f" % v for v in x["perf_run_pct"])))
        lines.append("(a) common %d of %d (need >= %d), max |gap| %.2f pp (need <= %.1f): %s" % (
            len(a["common"]), TOP_N, MIN_COMMON, a["max_abs_gap_pp"], MAX_GAP_PP, "PASS" if a["pass"] else "MISS"))
        lines.append("(b) per valid run |wrapper share - sys share|: [%s] pp (need every run <= %.1f): %s" % (
            ", ".join("%.2f" % g for g in b["gaps_pp"]), MAX_GAP_PP, "PASS" if b["pass"] else "MISS"))
    else:
        lines += ["(a) not computed: P3 not met (the set is INVALID)", "(b) not computed: P3 not met (the set is INVALID)"]
    lines.append("notes: none" if not res["notes"] else "notes:")
    lines += ["  " + n for n in res["notes"]]
    lines.append("overall: %s" % res["overall"])
    return "\n".join(lines)


# ---- the run mode ----------------------------------------------------------------------------------------------------------
def utime_s(pid, tck):
    """User CPU seconds of a process: utime, field 14 of /proc/PID/stat (parsed after the last ")" as t3b.cpu_seconds does)."""
    with open("/proc/%d/stat" % pid) as f:
        return int(f.read().rsplit(")", 1)[1].split()[11]) / tck


def wait4_timeout(pid, seconds):
    """os.wait4 with a one-shot alarm: a broker that does not exit after SIGTERM is a harness failure, not a hang."""
    def on_alarm(signum, frame):
        raise TimeoutError("pid %d did not exit within %d s after SIGTERM" % (pid, seconds))
    old = signal.signal(signal.SIGALRM, on_alarm)
    signal.alarm(seconds)
    try:
        return os.wait4(pid, 0)
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, old)


def write_text(path, text):
    with open(path, "w") as f:
        f.write(text)


def build_static(out, comp, broker):
    """prof.c and the static profile binary in out, and nm.txt of the binary (committed with the runs). Any failure raises."""
    prof_c, binary = os.path.join(out, "prof.c"), os.path.join(out, "broker_prof_static")
    e = subprocess.run([comp, "--emit-c", "--profile", broker, "-o", prof_c], capture_output=True, text=True, timeout=1800)
    if e.returncode:
        raise RuntimeError("emit failed: %s" % e.stderr.strip()[-500:])
    flags = cflags.split() + STATIC_FLAGS
    g = subprocess.run(["gcc"] + flags + ["-o", binary, prof_c, "-lm"], capture_output=True, text=True, timeout=1800)
    if g.returncode:
        raise RuntimeError("gcc failed: %s" % g.stderr.strip()[-500:])
    nm = subprocess.run(["nm", "-n", "-S", "--defined-only", binary], capture_output=True, text=True, timeout=300)
    if nm.returncode:
        raise RuntimeError("nm failed: %s" % nm.stderr.strip()[-300:])
    nm_path = os.path.join(out, "nm.txt")
    write_text(nm_path, nm.stdout)
    return binary, nm.stdout, {"prof_c_sha256": t2c.sha256_file(prof_c), "binary_sha256": t2c.sha256_file(binary),
                               "nm_sha256": t2c.sha256_file(nm_path), "flags": flags}


def run_one(i, target_s, st, binary, out, lg, tck, smoke):
    """One run, as t3b.run_one with the T3c variables. st collects the facts of the run, also when it fails. Writes and
    returns the meta (DIR/run<i>.meta.json, without the validity keys, which the caller adds after reading the run back)."""
    d = tempfile.mkdtemp(prefix="t3c_run%d_" % i, dir=t2c.SCRATCH)
    seg = os.path.join(d, "seg")
    raw_path = os.path.join(out, "run%d.prof.raw.json" % i)
    data = os.path.join(out, "run%d.perf.data" % i)
    port = 20000 + (os.getpid() * 13 + int(time.time() * 1000) + i) % 12000  # below the ephemeral range (lane 198b)
    env = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_PROF="cpu", CAIMAN_PROF_HZ=str(HZ), CAIMAN_PROF_OUT=raw_path)
    env.pop("CAIMAN_STATS", None)
    st.update(run=i, smoke=smoke, port=port, chunk=CHUNK, chunks=[], started=t2c.now(), load_before=list(os.getloadavg()))
    prof = perf = None
    try:
        with open(os.path.join(out, "run%d.broker.err" % i), "w") as err:
            prof = subprocess.Popen(broker_argv(binary, seg, port), stdout=subprocess.PIPE, stderr=err, env=env)
        t2b.wait_ready(prof, READY_TIMEOUT_S)
        with open(os.path.join(out, "run%d.perf.err" % i), "w") as perr:
            perf = subprocess.Popen(["perf", "record", "-e", PERF_EVENT, "-F", str(PERF_FREQ), "-p", str(prof.pid),
                                     "-o", data], stdout=subprocess.DEVNULL, stderr=perr)
        time.sleep(PERF_ATTACH_WAIT_S)  # the one fixed wait: perf is attached before the load starts (as t3b)
        ended_by = "target"
        while utime_s(prof.pid, tck) < target_s:
            if prof.poll() is not None:
                raise RuntimeError("broker exited during the load (exit %s)" % prof.returncode)
            r = subprocess.run([lg, "--port", str(port)] + t2b.lg_args("produce", CHUNK), capture_output=True, text=True,
                               timeout=1800)
            ok, errors = t3b.parse_summary(r.stdout)
            errs = 1 if errors is None else errors  # a chunk without an error count counts 1
            if r.returncode != 0 and errs == 0:
                errs = 1  # a non-zero exit is an error even without a count
            st["chunks"].append({"ok": ok, "errors": errs, "rc": r.returncode})
            if r.returncode != 0 or ok is None or errors != 0:
                ended_by = "chunk error"  # the run is INVALID through its chunk errors (P5)
                break
            if os.path.exists(seg):
                os.truncate(seg, 0)  # bounded disk use; out of band, no load is running
        if prof.poll() is not None:
            raise RuntimeError("broker exited during the load (exit %s)" % prof.returncode)
        utime_at_stop = utime_s(prof.pid, tck)
        prof.send_signal(signal.SIGTERM)
        _, status, ru = wait4_timeout(prof.pid, 120)
        prof.returncode = os.waitstatus_to_exitcode(status)
        stopped = t2c.now()
        try:
            perf.wait(timeout=120)  # perf ends when its target exits
        except subprocess.TimeoutExpired:
            perf.send_signal(signal.SIGINT)
            perf.wait(timeout=60)
        if prof.returncode != 0:  # the broker exits 0 after SIGTERM (P2, P5): any other status is a harness failure
            raise RuntimeError("broker exited %d after SIGTERM (harness failure)" % prof.returncode)
        rep = subprocess.run(["perf", "report", "-i", data, "--stdio", "--sort", "sym", "--no-children", "-F", "overhead,sym"],
                             capture_output=True, text=True, timeout=600)
        if rep.returncode:
            raise RuntimeError("perf report failed: %s" % rep.stderr.strip()[-300:])
        write_text(os.path.join(out, "run%d.perf.txt" % i), rep.stdout)
        scr = subprocess.run(["perf", "script", "-i", data, "-F", "ip"], capture_output=True, text=True, timeout=600)
        if scr.returncode:
            raise RuntimeError("perf script failed: %s" % scr.stderr.strip()[-300:])
        write_text(os.path.join(out, "run%d.perf.ip" % i), scr.stdout)
        if not os.path.exists(raw_path):
            raise RuntimeError("no raw profile after the broker's exit: %s" % raw_path)
        meta = {"run": i, "smoke": smoke, "port": port, "chunk": CHUNK, "chunks": st["chunks"],
                "requests": sum(c["ok"] or 0 for c in st["chunks"]), "utime_target_s": target_s,
                "utime_at_stop_s": utime_at_stop, "rusage_user_s": ru.ru_utime, "rusage_sys_s": ru.ru_stime,
                "broker_exit": prof.returncode, "perf_exit": perf.returncode, "load_before": st["load_before"],
                "load_after": list(os.getloadavg()), "started": st["started"], "stopped": stopped, "ended_by": ended_by}
        t2c.write_json(os.path.join(out, "run%d.meta.json" % i), meta)
        return meta
    finally:
        for p in (prof, perf):  # kill first: a broker that does not die must never keep perf alive
            if p is not None and p.poll() is None:  # failure path: nothing may be left running
                p.kill()
        for p in (prof, perf):
            if p is not None:
                try:
                    p.wait(timeout=60)
                except subprocess.TimeoutExpired:  # bounded, so that the error of the set is not hidden
                    pass
        shutil.rmtree(d, ignore_errors=True)


def write_provenance(out, prov):
    with open(os.path.join(out, "provenance.json"), "w") as f:
        json.dump(prov, f, indent=1, sort_keys=True)
        f.write("\n")
    with open(os.path.join(out, "PROVENANCE.txt"), "w") as f:
        for k in sorted(prov):
            v = prov[k]
            f.write("%s: %s\n" % (k, v if isinstance(v, str) else json.dumps(v, sort_keys=True)))


def cmd_run(a):
    for var in ("CAIMAN_STATS", "CAIMAN_PROF"):  # run_one sets CAIMAN_PROF=cpu for its broker only
        os.environ.pop(var, None)
    out, comp, broker = t2c.ab(a.out), t2c.ab(a.compiler), t2c.ab(a.broker)
    if not os.path.exists(comp):
        raise SystemExit("compiler not built: %s" % a.compiler)
    if not os.path.exists(broker):
        raise SystemExit("broker not found: %s" % a.broker)
    earlier = [os.path.basename(p) for p in sorted(glob.glob(os.path.join(out, "run*.meta.json")))]
    if os.path.exists(os.path.join(out, "nm.txt")):
        earlier.append("nm.txt")
    why = t2c.refusals(out, a.smoke, earlier, t2c.dirty_lines())
    if why:
        raise SystemExit("refused, nothing was built: " + "; ".join(why))
    lg_pair = t2b.loadgen()
    require_loadgen(lg_pair[0])
    prov = t2c.provenance(broker, comp)  # the start snapshot, before the first build
    prov["run_variables"] = RUN_VARIABLES
    os.makedirs(t2c.SCRATCH, exist_ok=True)
    os.makedirs(out, exist_ok=True)
    log_path = os.path.join(out, "run_log.txt")

    def log(line):
        print(line, flush=True)
        with open(log_path, "a") as f:
            f.write(line + "\n")

    def finish():  # provenance end, then the provenance files
        prov.update(t2c.snapshot("end"))
        write_provenance(out, prov)

    try:
        binary, nm_text, prov["build"] = build_static(out, comp, broker)
    except Exception as e:
        log("build: STOPPED (harness failure): %s" % e)
        finish()
        raise SystemExit(2)
    tck = os.sysconf("SC_CLK_TCK")
    prov["loadgen"] = t2c.loadgen_info(lg_pair)
    table, plan, i = NmTable(nm_text), RunPlan(), 0
    while True:
        i += 1
        st = {}
        meta_path = os.path.join(out, "run%d.meta.json" % i)
        try:
            meta = run_one(i, SMOKE_UTIME_S if a.smoke else UTIME_TARGET_S, st, binary, out, lg_pair[0], tck, a.smoke)
            r = read_run(out, i, table)
        except Exception as e:  # a harness failure (P5): the run's meta says so, then the set stops
            t2c.write_json(meta_path, dict(st, run=i, smoke=a.smoke, stopped=True, error=str(e)))
            log("run %d: STOPPED (harness failure): %s" % (i, e))
            finish()
            raise SystemExit(2)
        chunks = meta["chunks"]
        log("run %d: requests %d in %d chunks, utime %.2f s, sampler resolved non-wrapper %d, perf resolved non-wrapper %d, "
            "dropped %d, chunk errors %d: %s" % (i, meta["requests"], len(chunks), meta["utime_at_stop_s"],
                                                 r["sampler_resolved_nonwrapper"], r["perf_resolved_nonwrapper"], r["dropped"],
                                                 sum(c["errors"] for c in chunks), "valid" if r["valid"] else "INVALID"))
        plan_line = None
        if a.smoke:
            log("cpu table entries %d of 4096" % r["cpu_entries"])
        else:
            plan_line = plan.record(i, r["valid"], r["invalid_reasons"])
            log(plan_line)
        meta.update(valid=r["valid"], invalid_reasons=r["invalid_reasons"],
                    sampler_resolved_nonwrapper=r["sampler_resolved_nonwrapper"],
                    perf_resolved_nonwrapper=r["perf_resolved_nonwrapper"], dropped=r["dropped"],
                    cpu_entries=r["cpu_entries"], plan_line=plan_line)
        t2c.write_json(meta_path, meta)
        if a.smoke or plan.done:
            break
    finish()
    if a.smoke:
        log("smoke run complete: 1 run, not a set (compare never reads smoke runs)")
        return
    log("set complete: %d runs, %d valid, %d replacements; run `t3c_compare.py compare %s`"
        % (i, len(plan.valid_runs), plan.replacements, a.out))
    if not plan.set_valid:
        log("the set is INVALID: P3 is not met")


def cmd_compare(a):
    res = compare(a.dir)
    print(render(res))
    if a.json:
        out = os.path.abspath(a.json)
        with open(out, "w") as f:
            f.write(json.dumps(res, indent=1, sort_keys=True) + "\n")
        print("wrote", out)


def main():
    ap = argparse.ArgumentParser(description="T3c: sampler vs perf on Produce with one name table (PROFILING.md 12 P3, P5).")
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--out", required=True)
    r.add_argument("--compiler", default="prototype/target/release/caiman-proto")
    r.add_argument("--broker", default="broker/broker.cm")
    r.add_argument("--smoke", action="store_true")
    c = sub.add_parser("compare")
    c.add_argument("dir")
    c.add_argument("--json", default="")
    a = ap.parse_args()
    (cmd_run if a.cmd == "run" else cmd_compare)(a)


if __name__ == "__main__":
    main()
