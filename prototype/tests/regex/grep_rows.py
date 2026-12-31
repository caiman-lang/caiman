#!/usr/bin/env python3
"""GNU grep cross-check for the lane 309 hand rows (run after gen_pcre2).

Usage: python3 grep_rows.py --rows hand_final.tsv --out grep_rows.tsv --report report.txt

For every row flagged grep whose PCRE2 answer is a match (not empty) or no match, runs
  LC_ALL=C.UTF-8 /usr/bin/grep -E -o -b -m1 -e PATTERN
with the text on stdin (no shell) and takes the first output line OFFSET:MATCH as start = OFFSET and
end = OFFSET + len(MATCH bytes); no output means no match.
  - a row whose PCRE2 match is empty is dropped (grep -o never prints empty matches);
  - a row whose grep start differs from PCRE2's start is left out of the grep set, with its reason;
  - the end is compared only when the pattern has no alternation and no lazy quantifier (ge); when the
    grep end then differs from PCRE2's end, the end is written -1 (not compared) and listed in the report;
  - grep_rows.tsv: id, start (-1 for no match), end (-1 when not compared).
The script exits 1 when fewer than 300 rows remain (--min-remain N changes that).
Lane 422: a row flagged grep-i has its leading (?i) removed from the pattern and grep runs with -i (ASCII rows only);
a row flagged grep-m has its leading (?m) removed and its text may hold line feeds (grep is line-oriented, so ^ and $
are the multi-line anchors there; -m1 stops after the first matching line, -b gives the byte offset of the match).
The same compare rules apply: the start is compared, the end only without alternation or lazy quantifiers.
"""
import argparse
import os
import subprocess
import sys

GREP = "/usr/bin/grep"
MIN_REMAIN = 300


def pdec(s):
    out = bytearray()
    i = 0
    hexd = "0123456789abcdefABCDEF"
    while i < len(s):
        if s[i] == "%" and i + 2 < len(s) and s[i + 1] in hexd and s[i + 2] in hexd:
            out.append(int(s[i + 1:i + 3], 16))
            i += 3
        else:
            out += s[i].encode("utf-8")
            i += 1
    return bytes(out)


def end_comparable(pat: bytes) -> bool:
    """False when the pattern has an alternation or a lazy quantifier outside a class (leftmost-first and
    leftmost-longest may then end differently)."""
    in_class = False
    i = 0
    while i < len(pat):
        c = pat[i:i + 1]
        if c == b"\\":
            i += 2
            continue
        if in_class:
            if c == b"]":
                in_class = False
        elif c == b"[":
            in_class = True
        elif c == b"|":
            return False
        elif c in (b"*", b"+", b"?", b"}") and pat[i + 1:i + 2] == b"?":
            return False
        i += 1
    return True


def run_grep(pat: bytes, text: bytes, icase: bool = False):
    env = dict(os.environ, LC_ALL="C.UTF-8")
    p = subprocess.run([GREP, "-E", "-o", "-b", "-m1"] + (["-i"] if icase else []) + ["-e", pat], input=text, env=env,
                       capture_output=True)
    if p.returncode not in (0, 1):
        raise RuntimeError("grep failed (%d): %r" % (p.returncode, p.stderr[:200]))
    first = p.stdout.split(b"\n", 1)[0]
    if not first:
        return None
    off, _, match = first.partition(b":")
    return int(off), len(match)


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--rows", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--report", required=True)
    ap.add_argument("--min-remain", type=int, default=MIN_REMAIN)
    args = ap.parse_args(argv)

    version = subprocess.run([GREP, "--version"], capture_output=True, text=True).stdout.split("\n")[0]
    lines = []
    cands = empty = not_mn = start_diff = 0
    kept = []  # (id, start, end)
    end_diff = []
    start_list = []
    for ln in open(args.rows, encoding="utf-8"):
        f = ln.rstrip("\n").split("\t")
        if len(f) != 5:
            continue
        fl = f[1].split(",")
        icase = "grep-i" in fl
        multi = "grep-m" in fl
        if "grep" not in fl and not icase and not multi:
            continue
        cands += 1
        rid, pat_s, txt_s, exp = f[0], f[2], f[3], f[4]
        pat, txt = pdec(pat_s), pdec(txt_s)
        if icase or multi:
            lead = b"(?i)" if icase else b"(?m)"
            if not pat.startswith(lead):
                raise ValueError("row %s: grep-i/grep-m needs the leading %s" % (rid, lead.decode()))
            pat = pat[len(lead):]
        if exp == "N":
            ps = pe = -1
        elif exp.startswith("M "):
            _, ps_s, pe_s = exp.split()[:3]
            ps, pe = int(ps_s), int(pe_s)
            if ps == pe:
                empty += 1
                lines.append("dropped  id %s: PCRE2 match is empty (grep -o prints none)" % rid)
                continue
        else:
            not_mn += 1
            lines.append("dropped  id %s: expect %s is not a PCRE2 answer" % (rid, exp))
            continue
        if (b"\n" in txt and not multi) or b"\x00" in txt:
            lines.append("dropped  id %s: text has a newline or NUL" % rid)
            continue
        try:
            txt.decode("utf-8")
        except UnicodeDecodeError:
            lines.append("dropped  id %s: text is not well-formed UTF-8" % rid)
            continue
        g = run_grep(pat, txt, icase)
        gs = g[0] if g else -1
        if gs != ps:
            start_diff += 1
            start_list.append((rid, pat_s, txt_s, ps, gs))
            continue
        if ps == -1:
            kept.append((rid, -1, -1))
            continue
        if end_comparable(pat):
            ge_end = gs + g[1]
            if ge_end == pe:
                kept.append((rid, ps, pe))
            else:
                end_diff.append((rid, pat_s, txt_s, pe, ge_end))
                kept.append((rid, ps, -1))
        else:
            kept.append((rid, ps, -1))

    with open(args.out, "w", encoding="utf-8", newline="\n") as f:
        for rid, s, e in kept:
            f.write("%s\t%d\t%d\n" % (rid, s, e))
    matches = sum(1 for r in kept if r[1] >= 0)
    ends = sum(1 for r in kept if r[2] >= 0)
    rep = []
    rep.append("grep cross-check (%s)" % version)
    rep.append("grep-flagged hand rows: %d" % cands)
    rep.append("dropped, PCRE2 match empty: %d" % empty)
    rep.append("dropped, expect not M or N: %d" % not_mn)
    rep.append("left out, grep start differs from PCRE2 start: %d" % start_diff)
    rep.append("remaining in grep set: %d (matches %d, no-match %d)" % (len(kept), matches, len(kept) - matches))
    rep.append("end compared on: %d rows; end differs and not compared: %d" % (ends, len(end_diff)))
    rep.append("")
    rep.append("START DIFFERENCES (id, PCRE2 start, grep start, pattern, text):")
    for rid, pat_s, txt_s, ps, gs in start_list:
        rep.append("  %s\t%d\t%d\t%s\t%s" % (rid, ps, gs, pat_s, txt_s))
    rep.append("END DIFFERENCES (ge rows, grep end not compared):")
    for rid, pat_s, txt_s, pe, ge in end_diff:
        rep.append("  %s\t%d\t%d\t%s\t%s" % (rid, pe, ge, pat_s, txt_s))
    rep.append("OTHER DROPS:")
    rep.extend("  " + x for x in lines)
    with open(args.report, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(rep) + "\n")
    print("\n".join(rep[:7]))
    if len(kept) < args.min_remain:
        print("FAIL: fewer than %d grep rows remain" % args.min_remain, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
