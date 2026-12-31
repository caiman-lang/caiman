#!/usr/bin/env python3
"""Writes the Caiman corpus test files of lane 309 from the final rows and the grep rows.

Usage: python3 make_cm.py --rows corpus_rows.tsv --grep grep_rows.tsv --versions versions.txt
       python3 make_cm.py --versions versions.txt --flag-rows FINAL.tsv --flag-grep GREP.tsv \\
           --differences flag_differences.tsv --diff-final DIFF_FINAL.tsv     (lane 422 flag files, see flags_main)
       python3 make_cm.py --versions versions.txt --stream corpus_rows.tsv     (lane 424 stream equality files, see stream_main)

Output (in the repository, paths relative to this file):
  prototype/tests/testing/std/regex_309_corpus_NN.cm  (at most 300 rows each; one test per 100 rows)
  prototype/tests/testing/std/regex_309_grep_NN.cm    (grep rows, chkg calls, at most 300 each)
  prototype/tests/regex/counts.txt
Each call line is  bad = bad + chk(ID, "pattern_hex", "text_hex", "EXPECT", PRE);  with a trailing ASCII-safe
comment. PRE is true for empty-loop rows (expect cut to "M s e") and for "E 1 -" rows (expect "E 1").
"""
import argparse
import glob
import os
import pathlib
import sys

DATE = "2026-10-30"
SEED = 309
DATE_422 = "2026-11-05"
DATE_423 = "2026-11-07"
DATE_424 = "2026-11-08"
SEED_424 = 424
STREAM_ROWS_PER_FILE = 300
STREAM_ROWS_PER_TEST = 5
ROWS_PER_FILE = 300
ROWS_PER_TEST = 100
HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[2]
STD = REPO / "prototype" / "tests" / "testing" / "std"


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


def ascii_render(b):
    if not b:
        return "(empty)"
    out = []
    for c in b:
        if c == 0x5C:  # keep the backslash visible as \x5c so the comment reads unambiguously
            out.append("\\x5c")
        elif 0x20 <= c <= 0x7E and c != 0x2F:
            out.append(chr(c))
        else:
            out.append("\\x%02x" % c)
    return "".join(out)


def final_expect(flags, exp):
    """Returns (expect, pre) for chk: the canonical answer of NOTES.txt, cut for empty-loop and E 1 rows."""
    if exp == "N":
        return "N", False
    if exp.startswith("M "):
        parts = exp.split()
        if "empty-loop" in flags.split(","):
            return " ".join(parts[:3]), True
        return exp, False
    if exp.startswith("E 1"):
        return "E 1", True
    if exp.startswith("E 2"):
        return exp, False
    if exp.startswith("X "):
        _, code, off = exp.split()
        return "E %s %s" % (code, off), False
    raise ValueError("unexpected expect: " + exp)


def read_rows(path):
    rows = []
    for ln in open(path, encoding="utf-8"):
        f = ln.rstrip("\n").split("\t")
        if len(f) != 5:
            raise ValueError("bad row in %s: %r" % (path, ln[:80]))
        rows.append(f)
    return rows


def call_line(rid, pat_b, txt_b, ex, pre):
    comment = "pat: %s  text: %s" % (ascii_render(pat_b), ascii_render(txt_b))
    args = '%s, "%s", "%s", "%s", %s' % (rid, pat_b.hex(), txt_b.hex(), ex, "true" if pre else "false")
    return "    bad = bad + chk(%s); // %s" % (args, comment)


def header_lines(kind, first, last, versions, total):
    lines = [
        "// regex_309_%s: lane 309 std/regex corpus, rows %d to %d of %d (hand rows first, then generated)."
        % (kind, first, last, total),
        "// Generated, do not edit by hand. Commands (run from the repository root; see prototype/tests/regex/NOTES.txt):",
        "//   gen_rows.py --seed %d --count 2200 (generated rows, ids from 1001)" % SEED,
        "//   gen_pcre2 (gcc -O2 -o scratch/regex309/gen_pcre2 prototype/tests/regex/gen_pcre2.c -lpcre2-8)"
        " on hand_rows.tsv and on the generated rows",
        "//   grep_rows.py (GNU grep, hand rows flagged grep), then make_cm.py; run_all.sh runs all of them.",
        "// Versions: %s; %s." % (versions[0], versions[1]),
        "// Seed %d; date %s. Expected answers are PCRE2's (refused features: the codes of lane 309 D3); the engine is not the oracle."
        % (SEED, DATE),
    ]
    return lines


def flags_main(args, versions):
    """Lane 422: writes prototype/tests/testing/std/regex_422_flags_NN.cm (300 rows per file, 100 per test) from the
    flag rows (hand rows first, then the generated ones; PCRE2 answers), then in the last file one test for the
    known differences (the engine's answer pinned, the PCRE2 answer of flag_differences.tsv recomputed and compared
    here) and one test for the GNU grep rows. Appends the lane 422 lines to counts.txt."""
    rows = read_rows(args.flag_rows)
    ids = {}
    for f in rows:
        if f[0] in ids:
            raise ValueError("duplicate row id %s" % f[0])
        ids[f[0]] = f
    diffs = [ln.rstrip("\n").split("\t") for ln in open(args.differences, encoding="utf-8") if ln.strip()]
    final = {f[0]: f for f in read_rows(args.diff_final)}
    reasons = ("non-ascii-case-partner", "u212a", "u017f")
    bad = 0
    for d in diffs:
        if len(d) != 6 or d[1] not in reasons:
            raise ValueError("bad differences row %r" % (d[:2],))
        if final[d[0]][4] != d[4]:
            print("DIFFERENCES FILE STALE: row %s records %r, PCRE2 answers %r" % (d[0], d[4], final[d[0]][4]))
            bad += 1
        if d[4] == d[5]:
            print("NOT A DIFFERENCE: row %s engine answer equals PCRE2 answer %r" % (d[0], d[4]))
            bad += 1
    if len(diffs) > 60:
        print("FAIL: %d difference rows, the limit is 60" % len(diffs))
        bad += 1
    if bad:
        return 1
    print("differences file: %d rows, every recorded PCRE2 answer equals the recomputed one" % len(diffs))
    for old in glob.glob(str(STD / "regex_422_flags_*.cm")):
        os.remove(old)
    calls = []
    for f in rows:
        rid, flags, pat_s, txt_s, exp = f
        ex, pre = final_expect(flags, exp)
        calls.append((rid, pdec(pat_s), pdec(txt_s), ex, pre))
    helpers = open(HERE / "cm_helpers.txt", encoding="utf-8").read().rstrip("\n")
    imports = ["import std.data;", "import std.regex;", "import std.text;", "import std.io;"]
    gl = []
    for ln in open(args.flag_grep, encoding="utf-8"):
        f = ln.rstrip("\n").split("\t")
        src = ids[f[0]]
        gl.append((f[0], pdec(src[2]), pdec(src[3]), int(f[1]), int(f[2]), src[1]))
    nfile = 0
    for start in range(0, len(calls), ROWS_PER_FILE):
        nfile += 1
        chunk = calls[start:start + ROWS_PER_FILE]
        last = start + ROWS_PER_FILE >= len(calls)
        out = [
            "// regex_422_flags_%02d: lane 422 std/regex inline flag rows (?i) (?m), rows %d to %d of %d (hand rows first, then generated)."
            % (nfile, start + 1, start + len(chunk), len(calls)),
            "// Generated, do not edit by hand. Commands (run from the repository root; see prototype/tests/regex/NOTES.txt):",
            "//   gen_rows.py --flags --seed 422 --count 600 (generated rows, ids from 6001); flag_rows.tsv (hand rows, ids from 5001)",
            "//   gen_pcre2 on both, grep_rows.py on the hand rows flagged grep-i or grep-m, then make_cm.py; run_all.sh runs all of them.",
            "// Versions: %s; %s." % (versions[0], versions[1]),
            "// Seed 422; date %s. Expected answers are PCRE2's; the rows PCRE2 and the engine answer differently are in flag_differences.tsv." % DATE_422,
            "",
        ] + imports + ["", helpers]
        for k in range(0, len(chunk), ROWS_PER_TEST):
            part = chunk[k:k + ROWS_PER_TEST]
            out.append("")
            out.append('test "flags %02d part %d" {' % (nfile, k // ROWS_PER_TEST + 1))
            out.append("    var bad = 0;")
            for rid, pb, tb, ex, pre in part:
                out.append(call_line(rid, pb, tb, ex, pre))
            out.append("    check bad == 0;")
            out.append("}")
        if last:
            out.append("")
            out.append('test "flags known differences: the engine answer is pinned (ASCII fold only, DECISIONS 117.422 D2)" {')
            out.append("    var bad = 0;")
            for d in diffs:
                pb, tb = pdec(d[2]), pdec(d[3])
                ex, pre = final_expect("hand", d[5])
                out.append("    " + call_line(d[0], pb, tb, ex, pre).strip() + "")
            out.append("    check bad == 0;")
            out.append("}")
            out.append("")
            out.append('test "flags GNU grep rows (grep-i and grep-m): the start, and the end where it is not -1" {')
            out.append("    var bad = 0;")
            for rid, pb, tb, ws, we, fl in gl:
                comment = "%s pat: %s  text: %s" % ("grep-i" if "grep-i" in fl else "grep-m", ascii_render(pb), ascii_render(tb))
                out.append('    bad = bad + chkg(%s, "%s", "%s", %d, %d); // %s' % (rid, pb.hex(), tb.hex(), ws, we, comment))
            out.append("    check bad == 0;")
            out.append("}")
        (STD / ("regex_422_flags_%02d.cm" % nfile)).write_text("\n".join(out) + "\n", encoding="utf-8")
    n_hand = sum(1 for f in rows if "hand" in f[1].split(","))
    n_gen = sum(1 for f in rows if "gen" in f[1].split(","))
    n_m = sum(1 for c in calls if c[3].startswith("M "))
    n_n = sum(1 for c in calls if c[3] == "N")
    n_e = sum(1 for c in calls if c[3].startswith("E "))
    n_end = sum(1 for g in gl if g[4] >= 0)
    lines = [
        "lane 422 regex flag rows counts (seed 422, %s)" % DATE_422,
        "flag rows: %d (hand %d, generated %d); answers M %d, N %d, E %d" % (len(calls), n_hand, n_gen, n_m, n_n, n_e),
        "differences (flag_differences.tsv): %d" % len(diffs),
        "flag grep rows: %d (grep-i %d, grep-m %d), end compared %d" % (
            len(gl), sum(1 for g in gl if "grep-i" in g[5]), sum(1 for g in gl if "grep-m" in g[5]), n_end),
        "flag files: %d" % nfile,
    ]
    cpath = HERE / "counts.txt"
    keep = []
    for ln in cpath.read_text(encoding="utf-8").splitlines():
        if ln.startswith("lane 422 regex flag rows counts"):
            break
        keep.append(ln)
    cpath.write_text("\n".join(keep + lines) + "\n", encoding="utf-8")
    print("\n".join(lines))
    return 0


def quant_main(args, versions):
    """Lane 423: writes prototype/tests/testing/std/regex_423_quant_letters_NN.cm (300 rows per file, 100 per test) from
    the stacked-quantifier and flag-letter rows after gen_pcre2 (stack_rows.tsv, letter_rows.tsv), and appends the
    lane 423 lines to counts.txt."""
    rows = []
    for path in args.quant_rows:
        rows += read_rows(path)
    ids = set()
    for f in rows:
        if f[0] in ids:
            raise ValueError("duplicate row id %s" % f[0])
        ids.add(f[0])
    for old in glob.glob(str(STD / "regex_423_quant_letters_*.cm")):
        os.remove(old)
    calls = []
    for f in rows:
        rid, flags, pat_s, txt_s, exp = f
        ex, pre = final_expect(flags, exp)
        calls.append((rid, pdec(pat_s), pdec(txt_s), ex, pre))
    helpers = open(HERE / "cm_helpers.txt", encoding="utf-8").read().rstrip("\n")
    imports = ["import std.data;", "import std.regex;", "import std.text;", "import std.io;"]
    nfile = 0
    for start in range(0, len(calls), ROWS_PER_FILE):
        nfile += 1
        chunk = calls[start:start + ROWS_PER_FILE]
        out = [
            "// regex_423_quant_letters_%02d: lane 423 std/regex stacked quantifiers and flag letters, rows %d to %d of %d (stack rows first, then letter rows)."
            % (nfile, start + 1, start + len(chunk), len(calls)),
            "// Generated, do not edit by hand. Commands (run from the repository root; see prototype/tests/regex/NOTES.txt):",
            "//   gen_rows.py --quant-letters (stack_rows.tsv ids from 8001, letter_rows.tsv ids from 8401), gen_pcre2 on both, then make_cm.py --quant-rows; run_all.sh runs all of them.",
            "// Versions: %s; %s." % (versions[0], versions[1]),
            "// Date %s. Expected answers are PCRE2's: E 1 where PCRE2 refuses the pattern (B-1103), E 2 where it accepts a construct the engine does not support." % DATE_423,
            "",
        ] + imports + ["", helpers]
        for k in range(0, len(chunk), ROWS_PER_TEST):
            part = chunk[k:k + ROWS_PER_TEST]
            out.append("")
            out.append('test "quant letters %02d part %d" {' % (nfile, k // ROWS_PER_TEST + 1))
            out.append("    var bad = 0;")
            for rid, pb, tb, ex, pre in part:
                out.append(call_line(rid, pb, tb, ex, pre))
            out.append("    check bad == 0;")
            out.append("}")
        (STD / ("regex_423_quant_letters_%02d.cm" % nfile)).write_text("\n".join(out) + "\n", encoding="utf-8")
    n_stack = sum(1 for f in rows if "quant" in f[1].split(","))
    n_letter = sum(1 for f in rows if "letter" in f[1].split(","))
    n_e1 = sum(1 for c in calls if c[3] == "E 1")
    n_e2 = sum(1 for c in calls if c[3].startswith("E 2"))
    n_p = len(calls) - n_e1 - n_e2
    lines = [
        "lane 423 regex stack and letter rows counts (%s)" % DATE_423,
        "stack rows: %d, letter rows: %d; answers E 1 %d, E 2 %d, engine-checked (lazy and (?i) (?m) rows) %d" % (n_stack, n_letter, n_e1, n_e2, n_p),
        "quant letters files: %d" % nfile,
    ]
    cpath = HERE / "counts.txt"
    keep = []
    for ln in cpath.read_text(encoding="utf-8").splitlines():
        if ln.startswith("lane 423 regex stack and letter rows counts"):
            break
        keep.append(ln)
    cpath.write_text("\n".join(keep + lines) + "\n", encoding="utf-8")
    print("\n".join(lines))
    return 0


def differences_main(args, versions):
    """Lane 423 (B-1102): writes prototype/tests/testing/std/regex_423_differences.cm from known_differences.tsv: one test per
    family that pins the engine's answer of every row (a change of the engine moves the row). The PCRE2 answers are not asserted
    here: check_differences.py recomputes them. Appends the lane 423 differences line to counts.txt."""
    rows = [ln.rstrip("\n").split("\t") for ln in open(args.known_differences, encoding="utf-8") if ln.strip()]
    for r in rows:
        if len(r) != 6 or r[1] not in ("empty-loop", "invalid-utf"):
            raise ValueError("bad known_differences row %r" % (r[:2],))
        if r[4] == r[5]:
            raise ValueError("row %s: PCRE2 and engine answers are equal" % r[0])
    helpers = open(HERE / "cm_helpers.txt", encoding="utf-8").read().rstrip("\n")
    out = [
        "// regex_423_differences: lane 423 (B-1102) the %d rows where PCRE2 10.49 and the engine answer differently on purpose" % len(rows),
        "// (prototype/tests/regex/known_differences.tsv, DECISIONS 117.423 D1). Each test pins the ENGINE's answer: when the engine changes,",
        "// the row must move. The recorded PCRE2 answers are recomputed by prototype/tests/regex/check_differences.py.",
        "// Generated, do not edit by hand: python3 prototype/tests/regex/make_cm.py --versions V --known-differences known_differences.tsv.",
        "// Versions: %s; %s." % (versions[0], versions[1]),
        "",
        "import std.data;", "import std.regex;", "import std.text;", "import std.io;", "", helpers,
    ]
    titles = {"empty-loop": "empty-loop family: a Pike VM visits each instruction once per position (D1 a)",
              "invalid-utf": "invalid-UTF family: PCRE2 start-of-match quirks around an ill-formed byte (D1 b)"}
    for fam in ("empty-loop", "invalid-utf"):
        out.append("")
        out.append('test "known differences, %s" {' % titles[fam])
        out.append("    var bad = 0;")
        for r in rows:
            if r[1] != fam:
                continue
            ex, pre = final_expect("hand", r[5])
            pb, tb = pdec(r[2]), pdec(r[3])
            out.append(call_line(r[0], pb, tb, ex, pre) + "  [PCRE2: %s]" % r[4])
        out.append("    check bad == 0;")
        out.append("}")
    (STD / "regex_423_differences.cm").write_text("\n".join(out) + "\n", encoding="utf-8")
    line = "known differences (known_differences.tsv): %d rows (empty-loop %d, invalid-utf %d)" % (
        len(rows), sum(1 for r in rows if r[1] == "empty-loop"), sum(1 for r in rows if r[1] == "invalid-utf"))
    cpath = HERE / "counts.txt"
    text = cpath.read_text(encoding="utf-8").splitlines()
    text = [ln for ln in text if not ln.startswith("known differences (known_differences.tsv)")]
    cpath.write_text("\n".join(text + [line]) + "\n", encoding="utf-8")
    print(line)
    return 0


def misuse_main(args, versions):
    """Lane 423 (B-1159): rewrites the part of regex_423_misuse.cm between GENERATED-BEGIN and GENERATED-END: the compiling
    patterns of the lane 309 corpus (rows whose PCRE2 answer is N or M), 100 per function as comma separated hex strings,
    and the test that checks rx_valid and rx_scratch_new for the program of each one. Appends the count to counts.txt."""
    rows = read_rows(args.misuse)
    pats = [pdec(f[2]) for f in rows if f[4] == "N" or f[4].startswith("M ")]
    path = STD / "regex_423_misuse.cm"
    text = path.read_text(encoding="utf-8")
    a = text.index("// GENERATED-BEGIN")
    b = text.index("// GENERATED-END")
    out = ["// GENERATED-BEGIN (make_cm.py --misuse rewrites everything up to GENERATED-END): the %d compiling patterns of corpus_rows.tsv," % len(pats),
           "// PCRE2 %s; the hex of the pattern bytes, 100 per function." % versions[0].replace("PCRE2 ", "")]
    nfn = 0
    for start in range(0, len(pats), 100):
        nfn += 1
        out.append("fn corpus_%02d(): Str {" % nfn)
        out.append('    "%s"' % ",".join(p.hex() for p in pats[start:start + 100]))
        out.append("}")
        out.append("")
    out.append("""// Counters: 0 patterns, 1 programs that rx_valid accepts, 2 scratches that are not empty, 3 bad.
fn corpus_check(s: Str, c: var Bytes) {
    let b = bytes_from_str(s);
    let n = bytes_len(b);
    var start = 0;
    var i = 0;
    while i <= n {
        if i == n || bytes_get(b, i) == 44 {
            var h = bytes_with_cap(i - start + 1);
            bytes_push_copy(h, b, start, i - start);
            let pb = tx_hex_decode(h);
            let prog = rx_compile(pb);
            bump(c, 0);
            if bytes_len(prog) == 0 {
                bump(c, 3);
            } else {
                if rx_valid(prog) {
                    bump(c, 1);
                } else {
                    bump(c, 3);
                }
                if bytes_len(rx_scratch_new(prog)) > 0 {
                    bump(c, 2);
                } else {
                    bump(c, 3);
                }
            }
            start = i + 1;
        }
        i = i + 1;
    }
}

fn corpus_new(): Bytes {
    var c = vi_new(4);
    vi_push(c, 0);
    vi_push(c, 0);
    vi_push(c, 0);
    vi_push(c, 0);
    c
}

fn corpus_ok(c: borrow Bytes, n: Int): Bool {
    print("corpus programs: patterns " + int_str(vi_get(c, 0)) + ", rx_valid true " + int_str(vi_get(c, 1)) + ", scratch made " + int_str(vi_get(c, 2)) + ", bad " + int_str(vi_get(c, 3)));
    vi_get(c, 0) == n && vi_get(c, 1) == n && vi_get(c, 2) == n && vi_get(c, 3) == 0
}
""")
    per = 4  # functions per unit (400 patterns, under the runner's 30 s in the interpreter)
    units = []
    for k in range(0, nfn, per):
        fns = list(range(k + 1, min(k + per, nfn) + 1))
        n = sum(len(pats[(f - 1) * 100:f * 100]) for f in fns)
        units.append(n)
        out.append('test "rx_valid is true and rx_scratch_new is not empty for the programs of the compiling corpus patterns, part %d of %d (%d patterns)" {' % (k // per + 1, (nfn + per - 1) // per, n))
        out.append("    var c = corpus_new();")
        for f in fns:
            out.append("    corpus_check(corpus_%02d(), c);" % f)
        out.append("    check corpus_ok(c, %d);" % n)
        out.append("}")
        out.append("")
    out.append('test "the corpus parts together hold %d patterns (at least 2,600)" {' % len(pats))
    out.append("    check %s == %d;" % (" + ".join(str(n) for n in units), len(pats)))
    out.append("    check %d >= 2600;" % len(pats))
    out.append('    check rx_valid(rx_compile(bytes_from_str("a")));')
    out.append("}\n")
    path.write_text(text[:a] + "\n".join(out) + text[b:], encoding="utf-8")
    line = "misuse test (regex_423_misuse.cm): %d compiling corpus patterns checked for rx_valid" % len(pats)
    cpath = HERE / "counts.txt"
    lines = [ln for ln in cpath.read_text(encoding="utf-8").splitlines() if not ln.startswith("misuse test (regex_423_misuse.cm)")]
    cpath.write_text("\n".join(lines + [line]) + "\n", encoding="utf-8")
    print(line)
    return 0


STREAM_HELPERS = """// ---- helpers (identical in every file; the API is rx_stream_new and rx_stream_feed of std/regex.cm, lane 424) ----
fn hx(h: Str): Bytes {
    tx_hex_decode(bytes_from_str(h))
}

// The bytes a..b of t as a chunk of its own.
fn piece(t: borrow Bytes, a: Int, b: Int): Bytes {
    var w = bytes_with_cap(b - a + 1);
    bytes_push_copy(w, t, a, b - a);
    w
}

fn feed(prog: borrow Bytes, st: var Bytes, t: borrow Bytes, a: Int, b: Int, last: Bool): Int {
    let ch = piece(t, a, b);
    rx_stream_feed(prog, st, ch, last)
}

// True when the stream state holds the match rx_find found on the whole text (s is its start, -1 for none; sc holds the result)
// and answered 1, or both found none and the stream answered -1.
fn same(prog: borrow Bytes, sc: borrow Bytes, st: borrow Bytes, s: Int, r: Int): Bool {
    if s < 0 {
        return r == -1;
    }
    if r != 1 || rx_group_start(st, 0) != s || rx_end(st) != rx_end(sc) {
        return false;
    }
    let ng = rx_groups(prog);
    var g = 1;
    while g <= ng {
        if rx_group_start(st, g) != rx_group_start(sc, g) || rx_group_end(st, g) != rx_group_end(sc, g) {
            return false;
        }
        g = g + 1;
    }
    true
}

fn bump(c: var Bytes, k: Int) {
    let v = vi_get(c, k) + 1;
    vi_set(c, k, v);
}

// Counters: 0 rows, 1 runs, 2 differences. No Str is built on a passing run (a Str is never freed in C, B-700). mid_ok: every answer before the last feed was 0 or 1.
fn done(id: Int, what: Str, ca: Int, cb: Int, prog: borrow Bytes, sc: borrow Bytes, st: borrow Bytes, s: Int, mid_ok: Bool, r: Int, c: var Bytes) {
    bump(c, 1);
    if !mid_ok || !same(prog, sc, st, s, r) {
        bump(c, 2);
        print("DIFF row " + int_str(id) + " " + what + " " + int_str(ca) + " " + int_str(cb) + ": answer " + int_str(r) + ", whole-text start " + int_str(s));
    }
}

fn run_two(id: Int, prog: borrow Bytes, sc: borrow Bytes, t: borrow Bytes, s: Int, c: var Bytes) {
    let n = bytes_len(t);
    var a = 0;
    while a <= n {
        var st = rx_stream_new(prog);
        let r1 = feed(prog, st, t, 0, a, false);
        let r2 = feed(prog, st, t, a, n, true);
        done(id, "two chunks, cut", a, 0, prog, sc, st, s, r1 == 0 || r1 == 1, r2, c);
        a = a + 1;
    }
}

// B-1724: checks that a matching row decides 1 on one-byte chunks no later than rx_find's stop position plus 2 bytes.
fn same_suf(prog: borrow Bytes, sc0: borrow Bytes, t: borrow Bytes, k: Int, s0: Int, st0: Int, w: Int): Bool {
    var tx = bytes_with_cap(k + 4);
    bytes_push_copy(tx, t, 0, k);
    bytes_push_be(tx, 4, w);
    var sc = rx_scratch_new(prog);
    rx_find(prog, sc, tx, 0) == s0 && rx_steps(sc) == st0 && same(prog, sc0, sc, s0, 1)
}

fn stopped_at(prog: borrow Bytes, sc0: borrow Bytes, t: borrow Bytes, k: Int, s0: Int, st0: Int): Bool {
    same_suf(prog, sc0, t, k, s0, st0, 0)
        && same_suf(prog, sc0, t, k, s0, st0, 168430090)
        && same_suf(prog, sc0, t, k, s0, st0, 538976288)
        && same_suf(prog, sc0, t, k, s0, st0, 4294967295)
}

fn early_ok(prog: borrow Bytes, sc0: borrow Bytes, t: borrow Bytes, s0: Int, kdec: Int): Bool {
    let n = bytes_len(t);
    if s0 < 0 || n == 0 {
        return true;
    }
    let e0 = rx_end(sc0);
    if kdec <= n && kdec <= e0 + 3 {
        return true;
    }
    let st0 = rx_steps(sc0);
    if kdec <= n {
        return !stopped_at(prog, sc0, t, kdec - 3, s0, st0);
    }
    if n - 2 >= e0 + 1 {
        return !stopped_at(prog, sc0, t, n - 2, s0, st0);
    }
    true
}

fn run_bytes(id: Int, prog: borrow Bytes, sc: borrow Bytes, t: borrow Bytes, s: Int, c: var Bytes) {
    let n = bytes_len(t);
    var st = rx_stream_new(prog);
    var ok = true;
    var r = 0;
    var kdec = n + 1;
    if n == 0 {
        r = feed(prog, st, t, 0, 0, true);
    } else {
        var i = 0;
        while i < n {
            r = feed(prog, st, t, i, i + 1, i == n - 1);
            if i < n - 1 {
                if r != 0 && r != 1 {
                    ok = false;
                }
                if r == 1 && kdec > n {
                    kdec = i + 1;
                }
            }
            i = i + 1;
        }
    }
    if !early_ok(prog, sc, t, s, if kdec <= n - 1 { kdec } else { n }) {
        ok = false;
    }
    done(id, "one-byte chunks", 0, 0, prog, sc, st, s, ok, r, c);
}

fn rnd(x: Int): Int {
    (x * 1103515245 + 12345) % 2147483648
}

// Three cuts into three chunks, from the fixed generator (seed 424 plus the row id).
fn run_three(id: Int, prog: borrow Bytes, sc: borrow Bytes, t: borrow Bytes, s: Int, c: var Bytes) {
    let n = bytes_len(t);
    var seed = 424 + id;
    var k = 0;
    while k < 3 {
        seed = rnd(seed);
        let x = (seed / 65536) % (n + 1);
        seed = rnd(seed);
        let y = (seed / 65536) % (n + 1);
        let a = if x < y { x } else { y };
        let b = if x < y { y } else { x };
        var st = rx_stream_new(prog);
        let r1 = feed(prog, st, t, 0, a, false);
        let r2 = feed(prog, st, t, a, b, false);
        let r3 = feed(prog, st, t, b, n, true);
        done(id, "three chunks, cuts", a, b, prog, sc, st, s,
            (r1 == 0 || r1 == 1) && (r2 == 0 || r2 == 1), r3, c);
        k = k + 1;
    }
}

// The whole text with last false, then an empty chunk with last true.
fn run_empty_last(id: Int, prog: borrow Bytes, sc: borrow Bytes, t: borrow Bytes, s: Int, c: var Bytes) {
    let n = bytes_len(t);
    var st = rx_stream_new(prog);
    let r1 = feed(prog, st, t, 0, n, false);
    let r2 = feed(prog, st, t, n, n, true);
    let mid = (r1 == 0 || r1 == 1) && (r1 == 1 || early_ok(prog, sc, t, s, n + 1));
    done(id, "whole text, then an empty last chunk", 0, 0, prog, sc, st, s, mid, r2, c);
}

fn eq(c: var Bytes, id: Int, ph: Str, th: Str) {
    let prog = rx_compile(hx(ph));
    let t = hx(th);
    if bytes_len(prog) == 0 {
        bump(c, 2);
        print("DIFF row " + int_str(id) + ": the pattern does not compile");
    } else {
        var sc = rx_scratch_new(prog);
        let s = rx_find(prog, sc, t, 0);
        bump(c, 0);
        run_two(id, prog, sc, t, s, c);
        run_bytes(id, prog, sc, t, s, c);
        run_three(id, prog, sc, t, s, c);
        run_empty_last(id, prog, sc, t, s, c);
    }
}

fn counts(): Bytes {
    var c = vi_new(3);
    vi_push(c, 0);
    vi_push(c, 0);
    vi_push(c, 0);
    c
}

fn report(name: Str, c: borrow Bytes) {
    print("regex_424_stream " + name + ": rows " + int_str(vi_get(c, 0)) + ", runs " + int_str(vi_get(c, 1)) + ", differences " + int_str(vi_get(c, 2)));
}"""


def stream_main(args, versions):
    """Lane 424 (B-1100): writes prototype/tests/testing/std/regex_424_stream_NN.cm from corpus_rows.tsv: every row whose
    pattern compiles (PCRE2 answer N or M), 300 rows per file and STREAM_ROWS_PER_TEST rows per test unit. Each row runs
    the cuts of the goal (two chunks at every offset, one-byte chunks, three cuts from the seed-424 generator, the text
    then an empty last chunk) and compares every run with rx_find on the whole text. Appends the count to counts.txt."""
    rows = [f for f in read_rows(args.stream) if f[4] == "N" or f[4].startswith("M ")]
    for old in glob.glob(str(STD / "regex_424_stream_*.cm")):
        os.remove(old)
    imports = ["import std.data;", "import std.regex;", "import std.text;", "import std.io;"]
    nfile = 0
    for start in range(0, len(rows), STREAM_ROWS_PER_FILE):
        nfile += 1
        chunk = rows[start:start + STREAM_ROWS_PER_FILE]
        out = [
            "// regex_424_stream_%02d: lane 424 std/regex stream equality, corpus rows %d to %d of %d that compile." % (
                nfile, start + 1, start + len(chunk), len(rows)),
            "// Generated, do not edit by hand (python3 prototype/tests/regex/make_cm.py --versions VERSIONS --stream prototype/tests/regex/corpus_rows.tsv;",
            "// run_all.sh step 9). For each row: rx_find on the whole text is the reference; rx_stream_new and rx_stream_feed run",
            "// every two-chunk cut (the empty first and the empty last chunk included), the one-byte chunks, three cuts into three",
            "// chunks from the generator (seed %d plus the row id), and the text with last false then an empty chunk with last true;" % SEED_424,
            "// each run must give the same start, end and groups. Date %s. %s." % (DATE_424, versions[0]),
            "",
        ]
        out.extend(imports)
        out.append("")
        out.append(STREAM_HELPERS)
        for k in range(0, len(chunk), STREAM_ROWS_PER_TEST):
            part = chunk[k:k + STREAM_ROWS_PER_TEST]
            name = "%02d part %d" % (nfile, k // STREAM_ROWS_PER_TEST + 1)
            out.append("")
            out.append('test "stream equality %s" {' % name)
            out.append("    var c = counts();")
            for f in part:
                pb, tb = pdec(f[2]), pdec(f[3])
                comment = "pat: %s  text: %s" % (ascii_render(pb), ascii_render(tb))
                out.append('    eq(c, %s, "%s", "%s"); // %s' % (f[0], pb.hex(), tb.hex(), comment))
            out.append('    report("%s", c);' % name)
            out.append("    check vi_get(c, 2) == 0;")
            out.append("    check vi_get(c, 0) == %d;" % len(part))
            out.append("    check vi_get(c, 1) == %d;" % sum(len(pdec(f[3])) + 6 for f in part))
            out.append("}")
        (STD / ("regex_424_stream_%02d.cm" % nfile)).write_text("\n".join(out) + "\n", encoding="utf-8")
    runs = sum(len(pdec(f[3])) + 6 for f in rows)
    line = "stream equality (regex_424_stream_NN.cm): %d compiling corpus rows in %d files, %d stream runs (a row of n bytes: n + 1 two-chunk cuts, the one-byte chunks, 3 cuts into 3 chunks, the text then an empty last chunk)" % (
        len(rows), nfile, runs)
    cpath = HERE / "counts.txt"
    lines = [ln for ln in cpath.read_text(encoding="utf-8").splitlines() if not ln.startswith("stream equality (regex_424_stream_NN.cm)")]
    cpath.write_text("\n".join(lines + [line]) + "\n", encoding="utf-8")
    print(line)
    return 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--rows", help="corpus_rows.tsv: hand rows then generated rows, PCRE2 answers")
    ap.add_argument("--grep", help="grep_rows.tsv")
    ap.add_argument("--versions", required=True, help="versions.txt: PCRE2 line, GNU grep line")
    ap.add_argument("--flag-rows", help="lane 422: the flag rows with the PCRE2 answers (hand rows then generated rows)")
    ap.add_argument("--flag-grep", help="lane 422: the grep rows of the flag rows")
    ap.add_argument("--differences", help="lane 422: flag_differences.tsv")
    ap.add_argument("--diff-final", help="lane 422: the differences rows after gen_pcre2")
    ap.add_argument("--quant-rows", nargs="+", help="lane 423: stack_rows and letter_rows after gen_pcre2, in that order")
    ap.add_argument("--known-differences", help="lane 423: known_differences.tsv")
    ap.add_argument("--misuse", help="lane 423: corpus_rows.tsv, for the generated part of regex_423_misuse.cm")
    ap.add_argument("--stream", help="lane 424: corpus_rows.tsv, for the stream equality files regex_424_stream_NN.cm")
    args = ap.parse_args(argv)
    if args.stream:
        vs = [ln.strip() for ln in open(args.versions, encoding="utf-8") if ln.strip()][:2]
        return stream_main(args, vs)
    if args.misuse:
        vs = [ln.strip() for ln in open(args.versions, encoding="utf-8") if ln.strip()][:2]
        return misuse_main(args, vs)
    if args.known_differences:
        vs = [ln.strip() for ln in open(args.versions, encoding="utf-8") if ln.strip()][:2]
        return differences_main(args, vs)
    if args.quant_rows:
        vs = [ln.strip() for ln in open(args.versions, encoding="utf-8") if ln.strip()][:2]
        return quant_main(args, vs)
    if args.flag_rows:
        if not (args.flag_grep and args.differences and args.diff_final):
            ap.error("--flag-rows needs --flag-grep, --differences and --diff-final")
        vs = [ln.strip() for ln in open(args.versions, encoding="utf-8") if ln.strip()][:2]
        return flags_main(args, vs)
    if not (args.rows and args.grep):
        ap.error("--rows and --grep are required")

    versions = [ln.strip() for ln in open(args.versions, encoding="utf-8") if ln.strip()][:2]
    rows = read_rows(args.rows)
    ids = {}
    for f in rows:
        if f[0] in ids:
            raise ValueError("duplicate row id %s" % f[0])
        ids[f[0]] = f
    hand = [f for f in rows if "hand" in f[1].split(",")]
    gen = [f for f in rows if "gen" in f[1].split(",")]
    if len(hand) + len(gen) != len(rows):
        raise ValueError("a row is neither hand nor gen")

    # corpus files
    for old in glob.glob(str(STD / "regex_309_corpus_*.cm")) + glob.glob(str(STD / "regex_309_grep_*.cm")):
        os.remove(old)
    calls = []
    for f in rows:
        rid, flags, pat_s, txt_s, exp = f
        ex, pre = final_expect(flags, exp)
        calls.append((rid, pdec(pat_s), pdec(txt_s), ex, pre))
    helpers = open(HERE / "cm_helpers.txt", encoding="utf-8").read().rstrip("\n")
    imports = ["import std.data;", "import std.regex;", "import std.text;", "import std.io;"]

    nfile = 0
    for start in range(0, len(calls), ROWS_PER_FILE):
        nfile += 1
        chunk = calls[start:start + ROWS_PER_FILE]
        out = header_lines("corpus_%02d" % nfile, start + 1, start + len(chunk), versions, len(calls))
        out.append("")
        out.extend(imports)
        out.append("")
        out.append(helpers)
        for k in range(0, len(chunk), ROWS_PER_TEST):
            part = chunk[k:k + ROWS_PER_TEST]
            out.append("")
            out.append('test "corpus %02d part %d" {' % (nfile, k // ROWS_PER_TEST + 1))
            out.append("    var bad = 0;")
            for rid, pb, tb, ex, pre in part:
                out.append(call_line(rid, pb, tb, ex, pre))
            out.append("    check bad == 0;")
            out.append("}")
        (STD / ("regex_309_corpus_%02d.cm" % nfile)).write_text("\n".join(out) + "\n", encoding="utf-8")

    # grep files
    gl = []
    for ln in open(args.grep, encoding="utf-8"):
        f = ln.rstrip("\n").split("\t")
        if len(f) != 3:
            raise ValueError("bad grep row")
        src = ids[f[0]]
        gl.append((f[0], pdec(src[2]), pdec(src[3]), int(f[1]), int(f[2])))
    ngrep = 0
    for start in range(0, len(gl), ROWS_PER_FILE):
        ngrep += 1
        chunk = gl[start:start + ROWS_PER_FILE]
        out = header_lines("grep_%02d" % ngrep, start + 1, start + len(chunk), versions, len(gl))
        out[0] = "// regex_309_grep_%02d: lane 309 GNU grep cross-check rows %d to %d of %d (chkg: start, and end where it is not -1)." % (
            ngrep, start + 1, start + len(chunk), len(gl))
        out.append("")
        out.extend(imports)
        out.append("")
        out.append(helpers)
        for k in range(0, len(chunk), ROWS_PER_TEST):
            part = chunk[k:k + ROWS_PER_TEST]
            out.append("")
            out.append('test "grep %02d part %d" {' % (ngrep, k // ROWS_PER_TEST + 1))
            out.append("    var bad = 0;")
            for rid, pb, tb, ws, we in part:
                comment = "pat: %s  text: %s" % (ascii_render(pb), ascii_render(tb))
                out.append('    bad = bad + chkg(%s, "%s", "%s", %d, %d); // %s' % (
                    rid, pb.hex(), tb.hex(), ws, we, comment))
            out.append("    check bad == 0;")
            out.append("}")
        (STD / ("regex_309_grep_%02d.cm" % ngrep)).write_text("\n".join(out) + "\n", encoding="utf-8")

    # counts
    total = len(calls)
    n_hand = len(hand)
    n_gen = len(gen)
    n_el = sum(1 for c in calls if "empty-loop" in ids[c[0]][1].split(","))
    by_code = {}
    x_rows = {}
    for rid, pb, tb, ex, pre in calls:
        f = ids[rid]
        if f[4].startswith("X "):
            code = f[4].split()[1]
            x_rows[code] = x_rows.get(code, 0) + 1
            continue
        if ex.startswith("E "):
            code = ex.split()[1]
            by_code[code] = by_code.get(code, 0) + 1
    n_m = sum(1 for c in calls if c[3].startswith("M "))
    n_n = sum(1 for c in calls if c[3] == "N")
    n_grep = len(gl)
    n_end = sum(1 for g in gl if g[4] >= 0)
    lines = [
        "lane 309 regex corpus counts (seed %d, %s)" % (SEED, DATE),
        "versions: %s; %s" % (versions[0], versions[1]),
        "total rows: %d" % total,
        "hand rows: %d" % n_hand,
        "generated rows: %d" % n_gen,
        "empty-loop rows: %d (%.1f%% of all rows)" % (n_el, 100.0 * n_el / total),
        "answers: M %d, N %d, E %d (by code: %s), X (PCRE2 not consulted) %d (by code: %s)" % (
            n_m, n_n, sum(by_code.values()),
            ", ".join("%s: %d" % (k, by_code[k]) for k in sorted(by_code)),
            sum(x_rows.values()),
            ", ".join("%s: %d" % (k, x_rows[k]) for k in sorted(x_rows))),
        "grep rows (GNU grep set): %d" % n_grep,
        "grep rows with end compared: %d" % n_end,
        "corpus files: %d; grep files: %d" % (nfile, ngrep),
    ]
    (HERE / "counts.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
