#!/usr/bin/env python3
"""Merges JSON summaries from tools/fuzz/run.py (fuzz, valgrind-corpus, parser-fuzz) into markdown tables.

    python3 tools/fuzz/report.py scratch/longrun/A.json scratch/longrun/B.json ...
"""
import json
import os
import sys


def _distinct_failures(bugs, limit=10):
    seen = {}
    for b in bugs:
        seed, cls, detail = b[0], b[1], b[2]
        sig = (cls, " ".join(str(detail).split()[:6]))
        if sig not in seen:
            seen[sig] = [seed, cls, detail, 1]
        else:
            seen[sig][3] += 1
        if len(seen) >= limit:
            break
    return list(seen.values())


def _format_fuzz_runs(paths, runs):
    out = []
    total = sum(r["programs"] for r in runs)
    secs = sum(r["seconds"] for r in runs)
    classes, completion, feats, mutants, rejects = {}, {}, {}, {}, {}
    bugs = []
    modes = sorted({r.get("mode", "default") for r in runs})
    sched_multi = sum(r.get("sched_programs_with_2plus_traces", 0) for r in runs)
    incomplete = any(r.get("incomplete") for r in runs)
    for r in runs:
        for k, v in r["classes"].items():
            classes[k] = classes.get(k, 0) + v
        for k, v in r.get("completion", {}).items():
            completion[k] = completion.get(k, 0) + v
        for k, v in r.get("features", {}).items():
            feats[k] = feats.get(k, 0) + v
        for k, v in r.get("mutants", {}).items():
            mutants[k] = mutants.get(k, 0) + v
        for k, v in r.get("reject_messages", {}).items():
            rejects[k] = rejects.get(k, 0) + v
        bugs += r.get("bugs", [])
    out.append("Runs: %s; commit %s; %s" % (", ".join(os.path.basename(p) for p in paths), ",".join(sorted({r.get("commit", "?") for r in runs})), runs[0].get("gcc", "?")))
    out.append("Engines: %s; modes: %s" % (runs[0].get("engines", "?"), ",".join(modes)))
    if sched_multi or "sched" in modes:
        out.append("sched_programs_with_2plus_traces: %d" % sched_multi)
    if any(r.get("load_start") or r.get("load_end") for r in runs):
        loads = ["%s->%s" % (r.get("load_start"), r.get("load_end")) for r in runs if r.get("load_start") or r.get("load_end")]
        out.append("Load average: %s" % "; ".join(loads))
    if incomplete:
        reasons = sorted({str(r.get("stopped_early_reason") or "budget") for r in runs if r.get("incomplete")})
        out.append("Status: incomplete (%s)" % ",".join(reasons))
    out.append("\nPrograms: %d in %.1f s of wall clock\n" % (total, secs))
    out.append("| class | programs |\n|---|---|")
    for k in sorted(classes):
        out.append("| %s | %d |" % (k, classes[k]))
    if completion:
        out.append("\n| outcome of the accepted programs | programs |\n|---|---|")
        for k, v in sorted(completion.items(), key=lambda kv: -kv[1]):
            out.append("| %s | %d |" % (k, v))
    if rejects:
        out.append("\n| front-end rejection | programs |\n|---|---|")
        for k, v in sorted(rejects.items(), key=lambda kv: -kv[1]):
            out.append("| %s | %d |" % (k, v))
    if feats:
        out.append("\n| feature | programs using it | share |\n|---|---|---|")
        n = max(1, sum(v for k, v in classes.items() if k not in ("mutant-rejected", "mutant-masked")))
        for k, v in sorted(feats.items()):
            out.append("| %s | %d | %.1f%% |" % (k, v, 100.0 * v / n))
    if mutants:
        out.append("\n| mutant : outcome : code | programs |\n|---|---|")
        for k, v in sorted(mutants.items()):
            out.append("| %s | %d |" % (k, v))
    if bugs:
        distinct = _distinct_failures(bugs, limit=10)
        out.append("\nDistinct failures (capped at 10):")
        for seed, cls, detail, count in distinct:
            out.append("- seed %s (%s, %dx): %s" % (seed, cls, count, str(detail)[:160]))
    return "\n".join(out)


def _format_valgrind(paths, vruns):
    out = ["## Valgrind corpus (`-DRT_NO_FRAME_POOL`)"]
    for p, r in zip(paths, vruns):
        out.append("Run: %s; valgrind: %s; flags: `%s`; counts: %s" % (
            os.path.basename(p), r.get("valgrind", "?"), r.get("flags", "?"), json.dumps(r.get("counts", {}), sort_keys=True)))
        bad = [(name, val) for name, val in sorted(r.get("programs", {}).items()) if val[0] not in ("clean", "unsupported", "rejected")]
        if bad:
            out.append("\n| program | class | detail |\n|---|---|---|")
            for name, (cls, detail) in bad[:20]:
                out.append("| %s | %s | %s |" % (name, cls, str(detail).splitlines()[0][:120]))
    return "\n".join(out)


def _format_parsers(paths, pruns):
    out = ["## Parser mutation fuzz"]
    for p, r in zip(paths, pruns):
        out.append("Run: %s; seed: %s; inputs: %d; findings: %d" % (
            os.path.basename(p), r.get("seed", "?"), sum(v.get("inputs", 0) for v in r.get("parsers", {}).values()), r.get("total_findings", 0)))
        out.append("\n| parser | inputs | crashes | hangs | runtime failures |\n|---|---|---|---|---|")
        for pname, st in sorted(r.get("parsers", {}).items()):
            out.append("| %s | %d | %d | %d | %d |" % (
                pname, st.get("inputs", 0), st.get("crashes", 0), st.get("hangs", 0), st.get("runtime_failures", 0)))
        if r.get("findings"):
            out.append("\nReduced findings:")
            for f in r["findings"][:10]:
                out.append("- %s (%s): raw=%sB reduced=%sB (%s)" % (
                    f.get("class"), f.get("detail", "")[:80], f.get("raw_bytes"), f.get("reduced_bytes"), f.get("reduced") or f.get("raw")))
    return "\n".join(out)


def format_markdown(paths):
    loaded = []
    for p in paths:
        with open(p) as fh:
            loaded.append((p, json.load(fh)))
    fuzz_pairs = [(p, r) for p, r in loaded if r.get("kind") not in ("valgrind-corpus", "parser-fuzz")]
    vg_pairs = [(p, r) for p, r in loaded if r.get("kind") == "valgrind-corpus"]
    pr_pairs = [(p, r) for p, r in loaded if r.get("kind") == "parser-fuzz"]
    sections = []
    if fuzz_pairs:
        sections.append(_format_fuzz_runs([p for p, _ in fuzz_pairs], [r for _, r in fuzz_pairs]))
    if vg_pairs:
        sections.append(_format_valgrind([p for p, _ in vg_pairs], [r for _, r in vg_pairs]))
    if pr_pairs:
        sections.append(_format_parsers([p for p, _ in pr_pairs], [r for _, r in pr_pairs]))
    return "\n\n".join(sections)


def main(paths):
    print(format_markdown(paths))


if __name__ == "__main__":
    main(sys.argv[1:])
