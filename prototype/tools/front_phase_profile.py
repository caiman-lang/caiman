#!/usr/bin/env python3
"""Front-end phase profile (lane 432, DECISIONS 117.432): callgrind per phase, the D1 tables and the verdict.

Status: current
Area: tooling
Covers: B-1041, B-1042

  front_phase_profile.py run   --bin BIN --dir DIR [--only a.cm,b.cm]
      callgrind (under systemd-run, 6 GB, no swap) of `BIN --emit-mono-stats FILE` for every
      chain_N.cm / hand_K.cm / base_K.cm in DIR; writes DIR/cg_<name>.out
  front_phase_profile.py table --dir DIR [--perf BIN FILE]
      reads DIR/cg_*.out with `callgrind_annotate --inclusive=yes` and prints the D1 tables
      (markdown): the chain table, the trait table, the suspect list. With --perf it also runs
      `perf stat -e instructions:u` on `BIN --emit-mono-stats FILE` and prints both totals.
  front_phase_profile.py lines --dir DIR --name chain_2000 --func caiman_proto::tailcall::group
      prints the source-line view (`callgrind_annotate --auto=yes`) for the files of the function

Bars (fixed in the lane file before the first number): a phase is linear when count(N=2000)/count(N=250)
<= 10.0; a suspect when the ratio is above 10.0 and its share of the total at N=2000 is >= 2.0 percent;
`rest` must be <= 10 percent of the total at N=2000; a phase under 1 M at N=2000 is below the noise floor and is
not ranked; the trait series is linear when per-copy(K=800)/per-copy(K=100) <= 1.5.
"""
import argparse
import glob
import os
import re
import subprocess
import sys

PHASES = [
    "loader::load_world",
    "resolve::resolve_world",
    "pkg::analyze_resolved",
    "patlower::run",
    "types::normalise_modes",
    "each::check",
    "mono::lower_registries",
    "mono::insert_coercions",
    "checker::check",
    "types::check_infer",
    "patlower::unmark",
    "mono::monomorphize",
    "lower::lower_is",
    "tailcall::warnings",
]
# `types::check_infer` is a thin wrapper of `types::check_infer_facts`, which holds the work and is what both calls
# in front_end_typed reach; the larger of the two entries (inclusive) is the phase's count.
ALIASES = {
    "types::check_infer": ["types::check_infer_facts", "types::check_infer"],
    # `checker::check` is a one-line delegate to `checker::check_with` (the optimizer inlines it); the inclusive
    # count of `check_with` is the count of `check` plus one call.
    "checker::check": ["checker::check_with", "checker::check"],
}
RATIO_BAR = 10.0
SHARE_BAR = 2.0
REST_BAR = 10.0
NOISE_FLOOR = 1_000_000
TRAIT_BAR = 1.5
CHAIN_NS = [250, 500, 1000, 2000]
TRAIT_KS = [100, 200, 400, 800]

LINE = re.compile(r"^\s*([\d,]+) \(\s*[\d.]+%\)\s+(.*)$")


def run_cg(binary, dirpath, only):
    files = sorted(glob.glob(os.path.join(dirpath, "chain_*.cm")) + glob.glob(os.path.join(dirpath, "hand_*.cm")) + glob.glob(os.path.join(dirpath, "base_*.cm")))
    for f in files:
        name = os.path.basename(f)
        if only and name not in only:
            continue
        out = os.path.join(dirpath, "cg_" + name[:-3] + ".out")
        cmd = ["systemd-run", "--user", "--scope", "-q", "-p", "MemoryMax=6G", "-p", "MemorySwapMax=0",
               "valgrind", "--tool=callgrind", "--callgrind-out-file=" + out, binary, "--emit-mono-stats", f]
        r = subprocess.run(cmd, capture_output=True, text=True)
        print(name, "exit", r.returncode, flush=True)
        if r.returncode != 0:
            sys.stderr.write(r.stderr[-2000:])


def annotate(path):
    r = subprocess.run(["callgrind_annotate", "--inclusive=yes", "--threshold=100", path], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit("callgrind_annotate failed: " + r.stderr[-500:])
    total = None
    funcs = []
    for ln in r.stdout.splitlines():
        m = LINE.match(ln)
        if not m:
            continue
        n = int(m.group(1).replace(",", ""))
        rest = m.group(2)
        if rest.startswith("PROGRAM TOTALS"):
            total = n
        else:
            funcs.append((n, rest))
    return total, funcs


def phase_count(funcs, phase):
    """Inclusive Ir of the function (max over the entries that name it exactly; recursion entries 'N are skipped)."""
    best = None
    for name in ALIASES.get(phase, [phase]):
        pat = re.compile(r"caiman_proto::" + re.escape(name) + r"(?: \[|$)")
        part = [n for n, rest in funcs if pat.search(rest)]
        if part:
            best = max(best or 0, max(part))
    return best


def fmt(n):
    return "-" if n is None else f"{n/1e6:,.1f} M"


def table(dirpath, perf):
    data = {}
    for p in sorted(glob.glob(os.path.join(dirpath, "cg_*.out"))):
        data[os.path.basename(p)[3:-4]] = annotate(p)
    out = []
    # chain table
    cols = [f"chain_{n}" for n in CHAIN_NS]
    if all(c in data for c in cols):
        out.append("### Chain series (declared, caller first), inclusive Ir per phase\n")
        out.append("| phase | " + " | ".join(f"N={n}" for n in CHAIN_NS) + " | ratio 2000/250 | share at 2000 | verdict |")
        out.append("|---|" + "---|" * (len(CHAIN_NS) + 3))
        suspects = []
        sums = {c: 0 for c in cols}
        tot2000 = data["chain_2000"][0]
        rows = []
        for ph in PHASES:
            cnt = [phase_count(data[c][1], ph) for c in cols]
            for c, v in zip(cols, cnt):
                sums[c] += v or 0
            c250, c2000 = cnt[0], cnt[-1]
            if c2000 is None or c250 is None:
                verdict, ratio, share = "no row (inlined?)", None, None
            else:
                ratio = c2000 / c250 if c250 else float("inf")
                share = 100.0 * c2000 / tot2000
                if c2000 < NOISE_FLOOR:
                    verdict = "below noise floor"
                elif ratio > RATIO_BAR and share >= SHARE_BAR:
                    verdict = "SUSPECT"
                    suspects.append((ph, ratio, share))
                elif ratio > RATIO_BAR:
                    verdict = "super-linear, under share bar"
                else:
                    verdict = "linear"
            rows.append((ph, cnt, ratio, share, verdict))
        for ph, cnt, ratio, share, verdict in rows:
            rs = "-" if ratio is None else f"{ratio:.2f}"
            ss = "-" if share is None else f"{share:.1f} %"
            out.append(f"| `{ph}` | " + " | ".join(fmt(v) for v in cnt) + f" | {rs} | {ss} | {verdict} |")
        rest = [data[c][0] - sums[c] for c in cols]
        rratio = rest[-1] / rest[0] if rest[0] > 0 else float("inf")
        rshare = 100.0 * rest[-1] / tot2000
        out.append("| `rest` | " + " | ".join(fmt(v) for v in rest) + f" | {rratio:.2f} | {rshare:.1f} % | {'accepted' if rshare <= REST_BAR else 'NOT ACCEPTED (rest > 10 %)'} |")
        out.append("| **total (callgrind)** | " + " | ".join(fmt(data[c][0]) for c in cols) + f" | {data['chain_2000'][0]/data['chain_250'][0]:.2f} | 100 % | |")
        out.append("")
        out.append("Sum of phases + rest equals the callgrind total at every depth by construction (rest = total - sum).")
        out.append("")
        out.append("Suspects by the D1 rule: " + (", ".join(f"`{p}` (ratio {r:.2f}, share {s:.1f} %)" for p, r, s in suspects) if suspects else "none"))
        out.append("")
    # trait table
    hc = [f"hand_{k}" for k in TRAIT_KS]
    bc = [f"base_{k}" for k in TRAIT_KS]
    if all(c in data for c in hc):
        out.append("### Trait series (hand-written copies), whole front end, callgrind Ir\n")
        out.append("| K | hand | base | per copy (hand - base)/K | `checker::check` | check share of total |")
        out.append("|---|---|---|---|---|---|")
        per = []
        for k, h, b in zip(TRAIT_KS, hc, bc):
            ht = data[h][0]
            bt = data[b][0] if b in data else None
            pc = (ht - bt) / k if bt is not None else None
            per.append(pc)
            chk = phase_count(data[h][1], "checker::check")
            out.append(f"| {k} | {fmt(ht)} | {fmt(bt)} | {'-' if pc is None else f'{pc/1e6:.3f} M'} | {fmt(chk)} | {'-' if chk is None else f'{100.0*chk/ht:.1f} %'} |")
        if per[0] and per[-1]:
            r = per[-1] / per[0]
            out.append("")
            out.append(f"Per-copy ratio K=800 / K=100: {r:.2f} -> {'linear' if r <= TRAIT_BAR else 'NOT linear'} (bar {TRAIT_BAR}).")
            out.append("")
    print("\n".join(out))
    if perf:
        b, f = perf
        r = subprocess.run(["perf", "stat", "-e", "instructions:u", "-x", ",", b, "--emit-mono-stats", f], capture_output=True, text=True)
        line = [l for l in r.stderr.splitlines() if "instructions" in l]
        print("perf stat:", line[0] if line else r.stderr[-300:])
        if line:
            pn = int(line[0].split(",")[0])
            name = os.path.basename(f)[:-3]
            cg = data[name][0]
            print(f"callgrind total {cg:,}  perf instructions:u {pn:,}  difference {100.0*(pn-cg)/cg:+.2f} %")


def lines(dirpath, name, func):
    path = os.path.join(dirpath, "cg_" + name + ".out")
    r = subprocess.run(["callgrind_annotate", "--auto=yes", "--inclusive=no", "--threshold=90", path], capture_output=True, text=True)
    print(r.stdout)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("run")
    a.add_argument("--bin", required=True)
    a.add_argument("--dir", required=True)
    a.add_argument("--only", default="")
    t = sub.add_parser("table")
    t.add_argument("--dir", required=True)
    t.add_argument("--perf", nargs=2, metavar=("BIN", "FILE"))
    l = sub.add_parser("lines")
    l.add_argument("--dir", required=True)
    l.add_argument("--name", required=True)
    l.add_argument("--func", default="")
    args = ap.parse_args()
    if args.cmd == "run":
        run_cg(args.bin, args.dir, set(x for x in args.only.split(",") if x))
    elif args.cmd == "table":
        table(args.dir, args.perf)
    else:
        lines(args.dir, args.name, args.func)


if __name__ == "__main__":
    main()
