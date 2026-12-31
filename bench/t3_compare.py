#!/usr/bin/env python3
"""Lane 024 T3 (docs/spec/PROFILING.md section 6): the CPU profile and callgrind agree on Produce.

  t3_compare.py PROFILE.json CALLGRIND.json [CALLGRIND.json ...]

PROFILE.json is a resolved `prof.py` CPU profile. The CALLGRIND files are `callgrind_run.py` outputs of the same build
(self cost per request); the callgrind share of a function is the median over the files of its self share.

Literal rule (the threshold): profile share = leaf samples / all CPU samples; callgrind share = self / total self.
Top 10 of each list; common = in both lists; overlap >= 7 and every common share within 5 pp.

User-space variant (not the threshold, reported as one): CPU samples whose leaf is a syscall wrapper are removed and the
shares are taken over the rest.

Label mapping (callgrind -> profile): `F_step`, `F_new`, `F_drop` and bare `F` map to `broker.F`, `broker.F:new`,
`broker.F:drop`, `broker.F` when the profile has that name; `send`, `write`, `malloc` map to their `__libc_` names; other
labels keep their name. Stdlib only."""
import json, statistics, sys

WRAPPERS = {"__libc_send", "__libc_write", "__libc_read", "read", "__libc_poll", "poll", "epoll_wait", "close",
            "__libc_recv", "recv", "send", "write"}
ALIAS = {"send": "__libc_send", "write": "__libc_write", "malloc": "__libc_malloc"}


def map_label(label, pnames):
    if label in pnames:
        return label
    for suf, rep in (("_step", ""), ("_new", ":new"), ("_drop", ":drop")):
        if label.endswith(suf) and ("broker." + label[:-len(suf)] + rep) in pnames:
            return "broker." + label[:-len(suf)] + rep
    if ("broker." + label) in pnames:
        return "broker." + label
    if label in ALIAS and ALIAS[label] in pnames:
        return ALIAS[label]
    return label


def top10(shares):
    return sorted(shares.items(), key=lambda kv: (-kv[1], kv[0]))[:10]


def compare(title, pshare, cshare, out):
    pt, ct = top10(pshare), top10(cshare)
    pnames, cnames = {n for n, _ in pt}, {n for n, _ in ct}
    common = [n for n, _ in pt if n in cnames]
    print("== " + title, file=out)
    print("  profile top10: " + str([(n, round(100 * s, 1)) for n, s in pt]), file=out)
    print("  callgrind top10: " + str([(n, round(100 * s, 1)) for n, s in ct]), file=out)
    print("  overlap %d of 10: %s" % (len(common), common), file=out)
    diffs = {n: round(100 * (pshare.get(n, 0) - cshare.get(n, 0)), 1) for n in common}
    print("  share diff pp (profile - callgrind): %s" % diffs, file=out)
    mx = max((abs(v) for v in diffs.values()), default=0)
    print("  max |diff| on common: %.1f" % mx, file=out)
    ok = len(common) >= 7 and mx <= 5
    print("  verdict: %s" % ("PASS" if ok else "FAIL"), file=out)
    return len(common), mx, ok


def main(argv):
    prof = json.load(open(argv[0]))
    pnames_by_id = {f["id"]: f["name"] for f in prof["functions"]}
    pnames = set(pnames_by_id.values())
    total = 0
    leaves = {}
    wrapper_leaves = 0
    for s in prof["cpu"]:
        n = s["n"]
        total += n
        leaf = pnames_by_id[s["s"][-1]]
        leaves[leaf] = leaves.get(leaf, 0) + n
        if leaf in WRAPPERS:
            wrapper_leaves += n
    user_total = total - wrapper_leaves
    pshare = {k: v / total for k, v in leaves.items()}
    pshare_user = {k: v / user_total for k, v in leaves.items() if k not in WRAPPERS}

    per_file = []
    for path in argv[1:]:
        d = json.load(open(path))
        rows = {}
        for label, cost in d["rows"].items():
            m = map_label(label, pnames)
            rows[m] = rows.get(m, 0) + cost
        per_file.append((rows, d["total_self"]))
    labels = set()
    for rows, _ in per_file:
        labels |= set(rows)
    cshare = {}
    unmapped = set()
    for lab in labels:
        cshare[lab] = statistics.median(rows.get(lab, 0) / tot for rows, tot in per_file)
    for path in argv[1:]:
        for label in json.load(open(path))["rows"]:
            if map_label(label, pnames) == label and label not in pnames:
                unmapped.add(label)

    out = sys.stdout
    print("cpu samples %d; syscall-wrapper leaves %d (%.1f%%) %s" % (
        total, wrapper_leaves, 100 * wrapper_leaves / total,
        {k: v for k, v in sorted(leaves.items(), key=lambda kv: -kv[1]) if k in WRAPPERS}), file=out)
    print("callgrind files: %d (per-request self; median of shares)" % len(per_file), file=out)
    compare("literal (spec): all CPU samples vs callgrind self", pshare, cshare, out)
    compare("user space only (variant, not the threshold): wrapper leaves removed from the profile", pshare_user,
            cshare, out)
    print("callgrind labels not in the profile after mapping: %s" % sorted(unmapped), file=out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
