#!/usr/bin/env python3
"""Lane 453 check C2 (B-838): the per-message cost of the closed-loop fan-in at k senders, base compiler against lane compiler (stdlib only).

  fanin_paired_453.py BASE_PROTO NEW_PROTO [--rounds 5] [--ks 1,2,4,8] [--n 250000] [--out docs/measurements/RESULTS_L453.md]
                      [--base-label TEXT] [--new-label TEXT] [--json OUT.json]

Builds bench/algos/tierD/fanin.cm (K senders of N messages each into one capacity-1 channel, main sums them) for each k with each
compiler (default C flags, tools/cflags.py: "C via gcc -O2"), runs every build under `perf stat -e instructions:u` in paired
interleaved rounds (the order of the two compilers alternating from round to round), checks the checksum of every run against
(K N)(K N + 1) / 2 and against the other compiler's, and prints user instructions per message. The table, the C2 thresholds
(fixed in the goal before any result: new k = 8 at most 1.25 times new k = 1 and at most 0.65 times base k = 8; new k = 1 within
+3 percent of base k = 1) and the provenance (DECISIONS 73.1) go to the --out file. Modelled on bench/algos/run_suite.py (build,
perf, checksum) and bench/kernels/paired_209.py (paired rounds, provenance). Label: green scheduler, user instructions only,
not a speed claim."""
import argparse, datetime, hashlib, json, os, re, statistics, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # noqa: E402

SRC = os.path.join(HERE, "tierD", "fanin.cm")
CHK = re.compile(r"chk 1 (\d{20})")
LABEL = "green scheduler, user instructions only, not a speed claim"
LOAD_START = os.getloadavg()


def sh(cmd, env=None):
    r = subprocess.run(cmd, capture_output=True, text=True, env=env)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-2000:]))
    return r


def build(proto, side, k, n, outdir):
    """The binary of fanin.cm with K = k and N = n, emitted by `proto`."""
    d = os.path.join(outdir, side)
    os.makedirs(d, exist_ok=True)
    text = open(SRC).read()
    for name, v in (("K", k), ("N", n)):
        text, c = re.subn(r"^static %s: Int = \d+;" % name, "static %s: Int = %d;" % (name, v), text, flags=re.M)
        if c != 1:
            sys.exit("fanin.cm has no `static %s: Int = <number>;` line" % name)
    cm = os.path.join(d, "fanin%d.cm" % k)
    open(cm, "w").write(text)
    cfile = os.path.join(d, "fanin%d.c" % k)
    exe = os.path.join(d, "fanin%d" % k)
    sh([proto, "--emit-c", cm, "-o", cfile])
    sh(["gcc"] + cflags.split() + ["-o", exe, cfile, "-lm"])
    return exe


def run_once(exe):
    """(instructions:u, checksum) of one run; the run must exit 0."""
    env = dict(os.environ, LC_ALL="C", CAIMAN_TRACE="off")
    for v in ("CAIMAN_STATS", "CAIMAN_STATS_JSON", "CAIMAN_PROF", "CAIMAN_SEED"):
        env.pop(v, None)
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "--", exe], capture_output=True, text=True, env=env)
    if r.returncode != 0:
        sys.exit("run failed (%d): %s\n%s" % (r.returncode, exe, r.stderr[-800:]))
    ins = None
    for line in r.stderr.splitlines():
        f = line.split(",")
        if len(f) > 3 and "instructions" in f[2] and f[0].isdigit():
            ins = int(f[0])
    m = CHK.findall(r.stdout)
    if ins is None or not m:
        sys.exit("no instruction count or checksum from %s: %s %s" % (exe, r.stdout[-200:], r.stderr[-300:]))
    return ins, int(m[0])


def sha(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()[:12]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("base")
    ap.add_argument("new")
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--ks", default="1,2,4,8")
    ap.add_argument("--n", type=int, default=250000)
    ap.add_argument("--out", default=os.path.join(REPO, "docs", "measurements", "RESULTS_L453.md"))
    ap.add_argument("--json", default=None)
    ap.add_argument("--base-label", default="")
    ap.add_argument("--new-label", default="")
    a = ap.parse_args()
    ks = [int(x) for x in a.ks.split(",")]
    work = os.path.join(REPO, "scratch", "fanin_453")
    os.makedirs(work, exist_ok=True)
    bins = {side: {k: build(p, side, k, a.n, work) for k in ks} for side, p in (("base", a.base), ("new", a.new))}
    raw = {k: {"base": [], "new": []} for k in ks}
    for rnd in range(a.rounds):
        for k in ks:
            want = (k * a.n) * (k * a.n + 1) // 2
            for side in (("base", "new") if rnd % 2 == 0 else ("new", "base")):
                ins, chk = run_once(bins[side][k])
                if chk != want:
                    sys.exit("checksum mismatch: %s k=%d got %d want %d" % (side, k, chk, want))
                raw[k][side].append(ins)
                print("round %d k=%d %-4s %d instructions:u  %.1f per message  chk ok" % (rnd, k, side, ins, ins / (k * a.n)), flush=True)
    per = {k: {s: statistics.median(raw[k][s]) / (k * a.n) for s in ("base", "new")} for k in ks}
    spread = {k: {s: 100.0 * (max(raw[k][s]) - min(raw[k][s])) / statistics.median(raw[k][s]) for s in ("base", "new")} for k in ks}
    verdicts = []
    if 1 in ks and 8 in ks:
        r1 = per[8]["new"] / per[1]["new"]
        r2 = per[8]["new"] / per[8]["base"]
        verdicts.append(("new k = 8 at most 1.25 times new k = 1", r1, r1 <= 1.25))
        verdicts.append(("new k = 8 at most 0.65 times base k = 8", r2, r2 <= 0.65))
    if 1 in ks:
        r3 = per[1]["new"] / per[1]["base"]
        verdicts.append(("new k = 1 within +3 percent of base k = 1 (ratio at most 1.03)", r3, r3 <= 1.03))
    g = lambda *x: subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
    host = os.uname().nodename + ", " + subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip()
    prov = {
        "label": LABEL, "flags": cflags.label(), "gcc": sh(["gcc", "-dumpfullversion"]).stdout.strip(), "host": host,
        "loadavg_start": LOAD_START, "loadavg_end": os.getloadavg(), "date": datetime.datetime.now().isoformat(timespec="minutes"),
        "repo_head": g("rev-parse", "--short", "HEAD"), "base_proto_sha256": sha(a.base), "new_proto_sha256": sha(a.new),
        "base_label": a.base_label, "new_label": a.new_label, "rounds": a.rounds, "messages_per_sender": a.n, "source": "bench/algos/tierD/fanin.cm",
    }
    lines = ["## Fan-in, instructions per message (lane 453, B-838)", "",
             "Label: %s. %s; gcc %s; host %s." % (LABEL, cflags.label(), prov["gcc"], host), "",
             "Compilers: base %s (binary sha256 %s), new %s (binary sha256 %s); repository HEAD at the run %s. %d paired interleaved rounds, the order of the two compilers alternating; fanin.cm with a capacity-1 channel, k senders of %d messages each; every run printed the checksum (K N)(K N + 1) / 2. Load average at start %s, at end %s. Run on %s."
             % (a.base_label or "(unlabelled)", prov["base_proto_sha256"], a.new_label or "(unlabelled)", prov["new_proto_sha256"], prov["repo_head"],
                a.rounds, a.n, " ".join("%.2f" % x for x in LOAD_START), " ".join("%.2f" % x for x in prov["loadavg_end"]), prov["date"]), "",
             "| k senders | base instr/msg | new instr/msg | new / base | base spread % | new spread % |", "|---|---|---|---|---|---|"]
    for k in ks:
        lines.append("| %d | %.1f | %.1f | %.3f | %.3f | %.3f |" % (k, per[k]["base"], per[k]["new"], per[k]["new"] / per[k]["base"], spread[k]["base"], spread[k]["new"]))
    lines += ["", "Medians of the rounds; spread = (max - min) / median of the run instruction counts.", "", "C2 thresholds (fixed in the goal before any result):", ""]
    for text, val, ok in verdicts:
        lines.append("- %s: %.3f, %s" % (text, val, "met" if ok else "NOT met"))
    lines.append("")
    text = "\n".join(lines)
    print(text)
    if a.out != "-":
        open(a.out, "w" if not os.path.exists(a.out) else "a").write(text + "\n")
    if a.json:
        json.dump({"provenance": prov, "raw": {str(k): v for k, v in raw.items()}, "per_message": {str(k): v for k, v in per.items()}}, open(a.json, "w"), indent=1)


if __name__ == "__main__":
    main()
