#!/usr/bin/env python3
"""Deterministic converter: a PLAN_<slug>.md plus its goal files -> the plan state file that implement-wave schedules from. stdlib only, no model.

usage:
  plan_to_state.py docs/plans/PLAN_<slug>.md --out docs/plans/<slug>.state.json [--root DIR] [--decisions FILE]
  plan_to_state.py --self-test

PLAN_OPERATING_MODEL section 4: the plan state has the envelope {schema, slug, kind: plan, upstream, stages, outputs, blocking, flags}. This tool builds
outputs.sequence and outputs.write (the FINAL lane table, goalFiles, finalSequence, plan) from two sources only: the PLAN document (waves list, lane
table, architect decisions, launch list) and the goal files lanes/queue/NNN-*.md (title, priority, stream, track, kind/size/review, DEPENDS, the one
`PLAN:` marker line, optional `STUDY:` line, the CHECKS). Every field is validated with a strict regular expression, and the tool REFUSES (exit 1, every
problem listed, nothing written) on any inconsistency: a lane in the table but not in the waves (or the reverse), a dependency that is unknown, cyclic or
not in an earlier wave, a goal file whose title, priority, kind, size, review or DEPENDS differs from the PLAN row, a goal with no or two PLAN: lines or a
PLAN: line naming another plan, no or more than 5 checks, a goal file for a language-change lane, a "goal file" lane without one, an AD id that the PLAN
does not define, a duplicate lane key.

Gated lanes (implement-wave never launches them; they are recorded as skipped by a table gate):
  - a lane with no goal file (the PLAN says "no file"; kind language-change). Its number is written as 0 and its plan number as `planNumber`
    (the lane-table convention of plan-write: number 0 = language-change lane); lanes that depend on it carry its key in `dependsGated`.
  - a lane gated by an architect decision that is not recorded as decided. The gate lists come from the PLAN ("AD2 (gates 082, 083, 090, 092)",
    "Gates 078, 081, 102.", "Mid-log damage rule (gates 106)"), from the builtin-chain rule of the PLAN (gated by AD12), and from the `External gate:
    decision ADn` text of the goal files. A decision is recorded as decided only by a line in DECISIONS.md (or --decisions FILE) that contains the exact
    words `AD<n> (<slug>) DECIDED` (for the mid-log rule `ADMIDLOG (<slug>) DECIDED`). Nothing else decides an AD, so a fresh run gates every such lane.
Each lane carries `gatedBy` (the AD ids still unresolved), `languageChange`, `opusReview`, `usesHostW`, `planNumber`.

exit codes: 0 written, 1 refused (problems on stdout), 2 usage error.
"""
import hashlib
import json
import os
import re
import sys
import tempfile

TOOLS = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(TOOLS)
SLUG_RX = re.compile(r"[a-z0-9][a-z0-9-]{0,60}")
KINDS = ("spike", "library", "mechanism", "conformance", "language-change", "bench")
PRIOS = ("P0", "P1", "P2", "P3")
SIZES = ("S", "M", "L")
REVIEWS = ("none", "sonnet", "opus-adversarial")
STREAMS = ("F", "O", "S")
NUM3 = re.compile(r"[0-9]{3}")
GOAL_BASE = re.compile(r"([0-9]{3})-([a-z0-9][a-z0-9-]{0,60})")
AD_RX = re.compile(r"AD[A-Z0-9]{1,14}")
TEXT_RX = re.compile(r"[^\x00-\x1f\x7f|`]{1,160}")          # a table title: printable, no pipe, no backtick
CHECK_RX = re.compile(r"[^\x00-\x1f\x7f]{1,250}")
GOAL_TEXT_RX = re.compile(r"[^\x00-\x08\x0b-\x1f\x7f]{1,2000}")
TRACK_RX = re.compile(r"[a-z0-9][a-z0-9-]{0,30}")
# R4-B2: a lane never edits its own goal file (the [lane] section of tools/protected_paths.txt protects lanes/queue/), so a goal that tells the lane to write
# a prediction, threshold or pre-registration into "this lane file" / "this goal file" would flag the lane for obeying it. The destination is lanes/done/NNN-PREREGISTER.md.
SELF_WRITE_RX = re.compile(r"\b(?:writ(?:e|es|ten|ing)|record(?:s|ed|ing)?|add(?:s|ed|ing)?|append(?:s|ed|ing)?|put|commit(?:s|ted|ting)?|regist(?:er|ers|ered|ering)|sav(?:e|es|ed|ing)|stor(?:e|es|ed|ing)|edit(?:s|ed|ing)?|updat(?:e|es|ed|ing))\b"
                           r"[^.\n]{0,160}\b(?:this|its own|the lane's|own) (?:lane|goal) file\b", re.I)
MAX_READ = 400000
TABLE_HEAD = "| Lane | Title | Kind | Depends on | Priority | Size | Review | Host W | Goal |"
BUILTIN_CHAIN_AD = "AD12"


class Problems(Exception):
    pass


def read_text(path, what):
    try:
        if os.path.islink(path):
            raise OSError("is a symlink")
        with open(path, "rb") as f:
            raw = f.read(MAX_READ + 1)
    except OSError as e:
        raise Problems(["%s: cannot read %s (%s)" % (what, path, e)])
    if len(raw) > MAX_READ:
        raise Problems(["%s: %s is over %d bytes" % (what, path, MAX_READ)])
    try:
        t = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise Problems(["%s: %s is not valid UTF-8" % (what, path)])
    if re.search(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]", t):
        raise Problems(["%s: %s holds control characters" % (what, path)])
    return t


def section(text, heading):
    """lines of the '## <heading>' section (up to the next '## ')"""
    lines, out, on = text.split("\n"), [], False
    for ln in lines:
        if ln.startswith("## "):
            if on:
                break
            on = ln[3:].strip() == heading or ln[3:].strip().startswith(heading)
            continue
        if on:
            out.append(ln)
    return out


def slugify(title):
    t = re.sub(r"\s*\([^)]*\)\s*$", "", title).lower()
    t = re.sub(r"[^a-z0-9]+", "-", t).strip("-")
    return t[:60].strip("-")


def parse_plan(text, slug, errs):
    """-> dict(title, waves{n:[lane]}, rows{lane: row}, ads{id: [lanes]}, chain[lanes], launch[lanes], ecodes)"""
    lines = text.split("\n")
    title = lines[0][2:].strip() if lines and lines[0].startswith("# ") else ""
    if not title or not TEXT_RX.fullmatch(title.replace("|", "")):
        errs.append("PLAN: the first line must be '# <title>'")
    # waves
    waves, seen = {}, {}
    for ln in section(text, "Waves"):
        m = re.fullmatch(r"([0-9]{1,2})\. ([0-9]{3}(?:, [0-9]{3})*)", ln.strip())
        if m:
            n = int(m.group(1))
            if n in waves:
                errs.append("PLAN waves: wave %d is listed twice" % n)
            waves[n] = [int(x) for x in m.group(2).split(", ")]
            for x in waves[n]:
                if x in seen:
                    errs.append("PLAN waves: lane %03d is in waves %d and %d" % (x, seen[x], n))
                seen[x] = n
        elif ln.strip() and not ln.startswith("(") and not ln.startswith("Lane keys:"):
            errs.append("PLAN waves: unrecognised line %r" % ln[:60])
    if not waves or sorted(waves) != list(range(1, len(waves) + 1)):
        errs.append("PLAN waves: waves must be numbered 1..N without gaps")
    # lane table
    rows = {}
    tl = section(text, "Lanes")
    hi = [i for i, ln in enumerate(tl) if ln.strip() == TABLE_HEAD]
    if len(hi) != 1:
        errs.append("PLAN lanes: the table header must be exactly %r" % TABLE_HEAD)
    else:
        for ln in tl[hi[0] + 2:]:
            if not ln.startswith("|"):
                if ln.strip():
                    break
                continue
            cells = [c.strip() for c in ln.strip().strip("|").split("|")]
            if len(cells) != 9:
                errs.append("PLAN lanes: a row has %d cells, not 9: %r" % (len(cells), ln[:60]))
                continue
            num, ttl, kind, deps, prio, size, review, hw, goal = cells
            where = "PLAN lane %s" % num[:6]
            if not NUM3.fullmatch(num):
                errs.append("PLAN lanes: lane number %r is not 3 digits" % num[:8])
                continue
            n = int(num)
            if n in rows:
                errs.append("%s: listed twice" % where)
                continue
            if not TEXT_RX.fullmatch(ttl):
                errs.append("%s: title %r is not plain text" % (where, ttl[:40]))
            if kind not in KINDS:
                errs.append("%s: kind %r" % (where, kind[:20]))
            if deps != "none" and not re.fullmatch(r"[0-9]{3}(?:, [0-9]{3})*", deps):
                errs.append("%s: 'Depends on' %r must be none or lane numbers" % (where, deps[:30]))
            if prio not in PRIOS:
                errs.append("%s: priority %r" % (where, prio[:10]))
            if size not in SIZES:
                errs.append("%s: size %r" % (where, size[:10]))
            if review not in REVIEWS:
                errs.append("%s: review %r" % (where, review[:20]))
            if hw not in ("yes", "no"):
                errs.append("%s: Host W %r must be yes or no" % (where, hw[:10]))
            if goal != "goal file" and not re.fullmatch(r"no file \([a-z0-9 ,;.-]{1,80}\)", goal):
                errs.append("%s: Goal column %r must be 'goal file' or 'no file (reason)'" % (where, goal[:30]))
            rows[n] = {"number": n, "title": ttl, "kind": kind, "deps": [] if deps == "none" else [int(x) for x in deps.split(", ")], "priority": prio, "size": size,
                       "review": review, "hostW": hw == "yes", "hasGoal": goal == "goal file"}
    if set(rows) != set(seen):
        errs.append("PLAN: lanes in the table but not in the waves: %s; in the waves but not in the table: %s" % (
            ", ".join("%03d" % x for x in sorted(set(rows) - set(seen))) or "none", ", ".join("%03d" % x for x in sorted(set(seen) - set(rows))) or "none"))
    # architect decisions
    ads, adtext = {}, "\n".join(section(text, "Architect decisions needed"))
    for ln in section(text, "Architect decisions needed"):
        m = re.match(r"- (AD[0-9]{1,2}(?:/AD[0-9]{1,2})?|Mid-log damage rule)(?: \((?:gates|Gates) ([0-9, ]+)\))?[: ]", ln)
        if not m:
            continue
        ids = ["ADMIDLOG"] if m.group(1).startswith("Mid-log") else m.group(1).split("/")
        gl = m.group(2)
        if gl is None:
            g = re.search(r"\bGates ([0-9]{3}(?:, [0-9]{3})*)", ln)
            gl = g.group(1) if g else ""
        lanes = []
        if gl:
            if not re.fullmatch(r"[0-9]{3}(?:, [0-9]{3})*", gl.strip()):
                errs.append("PLAN architect decisions: gates list %r for %s" % (gl[:30], m.group(1)))
            else:
                lanes = [int(x) for x in gl.strip().split(", ")]
        for i in ids:
            if i in ads:
                errs.append("PLAN architect decisions: %s defined twice" % i)
            ads[i] = lanes
    if not ads:
        errs.append("PLAN: no architect decisions parsed")
    # builtin chain (gated by the external gate AD12)
    chain = []
    for ln in section(text, "Rules for every lane"):
        m = re.match(r"- Builtin chain \(([0-9]{3}(?:, [0-9]{3})*)\)", ln)
        if m:
            chain = [int(x) for x in m.group(1).split(", ")]
    if chain and BUILTIN_CHAIN_AD not in ads:
        errs.append("PLAN: a builtin chain is named but %s is not defined" % BUILTIN_CHAIN_AD)
    launch = []
    for ln in section(text, "Launch list"):
        m = re.match(r"[0-9]+\. ([0-9]{3}) ", ln)
        if m:
            launch.append(int(m.group(1)))
    ec = re.search(r"([0-9]+) codes left", text)
    return {"title": title, "waves": waves, "rows": rows, "ads": ads, "chain": chain, "launch": launch, "ecodes": int(ec.group(1)) if ec else 0, "waveOf": seen}


def parse_goal(text, n, row, slug, errs):
    """a goal file -> field set, or None (errors appended)"""
    w = "goal file of lane %03d" % n
    lines = text.split("\n")
    m = re.fullmatch(r"# Lane %03d: (.{1,160})" % n, lines[0]) if lines else None
    if not m:
        errs.append("%s: first line must be '# Lane %03d: <title>'" % (w, n))
        return None
    if m.group(1) != row["title"]:
        errs.append("%s: title %r differs from the PLAN row %r" % (w, m.group(1)[:50], row["title"][:50]))
    pm = re.search(r"^Priority: (P[0-3]) \(stream ([FOS]), track ([a-z0-9-]+)\)$", text, re.M)
    if not pm:
        errs.append("%s: no 'Priority: Pn (stream X, track t)' line" % w)
        return None
    if pm.group(1) != row["priority"]:
        errs.append("%s: priority %s differs from the PLAN row %s" % (w, pm.group(1), row["priority"]))
    if not TRACK_RX.fullmatch(pm.group(3)):
        errs.append("%s: track %r" % (w, pm.group(3)[:20]))
    try:
        gi = lines.index("GOAL")
    except ValueError:
        errs.append("%s: no GOAL line" % w)
        return None
    si = next((i for i in range(gi + 1, len(lines)) if lines[i].startswith("Source: ")), None)
    if si is None:
        errs.append("%s: no Source: line" % w)
        return None
    for ln in lines:
        if SELF_WRITE_RX.search(ln):
            errs.append("%s: tells the lane to write into its own lane or goal file (%r): a lane never edits its goal file, write to lanes/done/%03d-PREREGISTER.md" % (w, ln.strip()[:70], n))
            break
    goal_text = " ".join(x.strip() for x in lines[gi + 1:si]).strip()
    if not GOAL_TEXT_RX.fullmatch(goal_text):
        errs.append("%s: GOAL text is empty, over 2000 characters or holds control characters" % w)
    km = re.search(r"\bKind ([a-z-]+), size ([SML]), review ([a-z-]+)(?:\.|; uses host W \([^)]{1,80}\)\.?)", lines[si])
    if not km:
        errs.append("%s: the Source: line has no 'Kind k, size s, review r.' (or '...; uses host W (...)')" % w)
    else:
        if (km.group(1), km.group(2), km.group(3)) != (row["kind"], row["size"], row["review"]):
            errs.append("%s: Kind/size/review %s differs from the PLAN row (%s, %s, %s)" % (w, "/".join(km.groups()), row["kind"], row["size"], row["review"]))
        if ("; uses host W" in km.group(0)) != row["hostW"]:
            errs.append("%s: the Source: line %s host W but the PLAN row says %s" % (w, "uses" if "; uses host W" in km.group(0) else "does not use", "yes" if row["hostW"] else "no"))
    plans = [ln for ln in lines if re.match(r"\s*plan\s*[:=]", ln, re.I)]
    if plans != ["PLAN: docs/plans/PLAN_%s.md" % slug]:
        errs.append("%s: needs exactly one line 'PLAN: docs/plans/PLAN_%s.md' and no other PLAN-like line (found %d)" % (w, slug, len(plans)))
    studies = [ln for ln in lines if re.match(r"\s*study\s*[:=]", ln, re.I)]
    if len(studies) > 1 or any(not re.fullmatch(r"STUDY: docs/research/mechanisms/[a-z0-9][a-z0-9-]{0,60}\.md", s) for s in studies):
        errs.append("%s: at most one STUDY: line of the form 'STUDY: docs/research/mechanisms/<slug>.md'" % w)
    dm = re.search(r"^DEPENDS: (none|lane [0-9]{3}(?:, lane [0-9]{3})*)\.", text, re.M)
    if not dm:
        errs.append("%s: no 'DEPENDS: ...' line" % w)
    else:
        gd = [] if dm.group(1) == "none" else [int(x) for x in re.findall(r"lane ([0-9]{3})", dm.group(1))]
        if sorted(gd) != sorted(row["deps"]):
            errs.append("%s: DEPENDS %s differs from the PLAN row %s" % (w, gd, row["deps"]))
    ext = re.findall(r"External gate: decision (AD[0-9]{1,2})\b", text)
    ci = next((i for i, ln in enumerate(lines) if ln.startswith("CHECKS (blocking")), None)
    checks = []
    if ci is None:
        errs.append("%s: no CHECKS section" % w)
    else:
        for ln in lines[ci + 1:]:
            if ln.startswith("```"):
                break
            if not ln.strip():
                continue
            c = re.fullmatch(r"C([0-9]+) (.+)", ln)
            if not c or int(c.group(1)) != len(checks) + 1 or not CHECK_RX.fullmatch(c.group(2)):
                errs.append("%s: check line %r must be 'C<k> <text>' in order, at most 250 characters" % (w, ln[:40]))
                break
            checks.append(c.group(2))
    if not 1 <= len(checks) <= 5:
        errs.append("%s: %d checks (1..5 are allowed)" % (w, len(checks)))
    covers = []
    bm = re.search(r"Backlog rows?: ((?:B-[0-9]{1,4}(?:, | to )?)+)", text)
    if bm:
        covers = re.findall(r"B-[0-9]{1,4}", bm.group(1))
    return {"stream": pm.group(2), "track": pm.group(3), "goal": goal_text, "checks": checks, "covers": covers, "externalAds": ext, "goalSha256": hashlib.sha256(text.encode("utf-8")).hexdigest()}


def checks_sha256(checks):
    """R4-B5: the hash of the checks exactly as the goal's CHECKS block states them: 'C<k> <text>' one per line, each ended by a newline."""
    return hashlib.sha256("".join("C%d %s\n" % (i + 1, c) for i, c in enumerate(checks)).encode("utf-8")).hexdigest()


def decided_ads(path, slug):
    try:
        t = read_text(path, "decisions")
    except Problems:
        return set()
    return set(re.findall(r"\b(AD[A-Z0-9]{1,14}) \(%s\) DECIDED\b" % re.escape(slug), t))


def build(plan_rel, root, decisions_path):
    errs = []
    m = re.fullmatch(r"docs/plans/PLAN_(%s)\.md" % SLUG_RX.pattern, plan_rel)
    if not m:
        raise Problems(["the PLAN path must be docs/plans/PLAN_<slug>.md (got %r)" % plan_rel[:80]])
    slug = m.group(1)
    text = read_text(os.path.join(root, plan_rel), "PLAN")
    P = parse_plan(text, slug, errs)
    rows, waveOf = P["rows"], P["waveOf"]
    # keys, goal files
    qdir = os.path.join(root, "lanes", "queue")
    try:
        qfiles = sorted(os.listdir(qdir))
    except OSError:
        raise Problems(["cannot list %s" % qdir])
    goals, keys = {}, {}
    for n in sorted(rows):
        r = rows[n]
        found = [f for f in qfiles if f.startswith("%03d-" % n) and f.endswith(".md")]
        if r["kind"] == "language-change":
            if r["hasGoal"] or found:
                errs.append("lane %03d: a language-change lane has no goal file (architect decision first); the PLAN row says %s%s" % (n, "goal file" if r["hasGoal"] else "no file", ", and %s exists" % found[0] if found else ""))
            key = slugify(r["title"])
        elif not r["hasGoal"]:
            errs.append("lane %03d: the PLAN says 'no file' but the kind is %s (only a language-change lane has no goal file)" % (n, r["kind"]))
            continue
        else:
            if len(found) != 1:
                errs.append("lane %03d: needs exactly one lanes/queue/%03d-*.md (found %d)" % (n, n, len(found)))
                continue
            base = found[0][:-3]
            bm = GOAL_BASE.fullmatch(base)
            if not bm:
                errs.append("lane %03d: goal file name %r is not NNN-<slug>.md" % (n, found[0][:50]))
                continue
            key = bm.group(2)
            g = parse_goal(read_text(os.path.join(qdir, found[0]), "goal %03d" % n), n, r, slug, errs)
            if g:
                goals[n] = dict(g, base=base)
        if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,60}", key or ""):
            errs.append("lane %03d: lane key %r is not a plain key" % (n, key))
        elif key in keys.values():
            errs.append("lane %03d: lane key %r is used twice" % (n, key))
        else:
            keys[n] = key
    # R4-B5: the validators judge the checks of the goal verbatim, so every goal file needs a parsable CHECKS block (1..5 'C<k> <text>' lines)
    nochecks = sorted(n for n, g in goals.items() if not 1 <= len(g["checks"]) <= 5)
    if nochecks:
        errs.append("lanes without a parsable CHECKS block (1 to 5 lines 'C<k> <text>' in order after 'CHECKS (blocking'): %s" % ", ".join("%03d" % n for n in nochecks))
    # dependencies: known, not self, in an earlier wave, acyclic
    for n, r in sorted(rows.items()):
        for d in r["deps"]:
            if d == n:
                errs.append("lane %03d depends on itself" % n)
            elif d not in rows:
                errs.append("lane %03d depends on lane %03d, which is not in the PLAN" % (n, d))
            elif n in waveOf and d in waveOf and waveOf[d] >= waveOf[n]:
                errs.append("lane %03d (wave %d) depends on lane %03d in wave %d: a dependency must be in an earlier wave" % (n, waveOf[n], d, waveOf[d]))
    state = {}

    def visit(n, path):
        if state.get(n) == 2:
            return
        if state.get(n) == 1:
            errs.append("dependency cycle through lane %03d" % n)
            return
        state[n] = 1
        for d in rows[n]["deps"]:
            if d in rows and d not in path:
                visit(d, path | {n})
        state[n] = 2
    for n in rows:
        visit(n, set())
    # AD gating
    ads = P["ads"]
    gate = {n: set() for n in rows}
    for i, lanes in ads.items():
        for ln in lanes:
            if ln not in rows:
                errs.append("PLAN architect decisions: %s gates lane %03d, which is not in the PLAN" % (i, ln))
            else:
                gate[ln].add(i)
    for n in P["chain"]:
        if n not in rows:
            errs.append("PLAN builtin chain names lane %03d, which is not in the PLAN" % n)
        else:
            gate[n].add(BUILTIN_CHAIN_AD)
    for n, g in goals.items():
        for a in g["externalAds"]:
            if a not in ads:
                errs.append("goal file of lane %03d names %s, which the PLAN does not define" % (n, a))
            else:
                gate[n].add(a)
    for ln in P["launch"]:
        if ln not in rows:
            errs.append("PLAN launch list names lane %03d, which is not in the PLAN" % ln)
    if errs:
        raise Problems(errs)
    dpath = decisions_path or os.path.join(root, "DECISIONS.md")
    decided = decided_ads(dpath, slug)
    unresolved = {n: sorted(a for a in gate[n] if a not in decided) for n in rows}
    lc = {n for n, r in rows.items() if r["kind"] == "language-change"}
    lanes, gf, seqlanes, planlanes = [], [], [], []
    for n in sorted(rows, key=lambda x: (waveOf[x], x)):
        r = rows[n]
        key = keys[n]
        is_lc = n in lc
        num = 0 if is_lc else n
        path = "" if is_lc else "lanes/queue/%03d-%s.md" % (n, key)
        dl = [d for d in r["deps"] if d not in lc]
        dg = [keys[d] for d in r["deps"] if d in lc]
        goal_base = "" if is_lc else "%03d-%s" % (n, key)
        lane = {"key": key, "number": num, "path": path, "goal": goal_base, "kind": r["kind"], "wave": waveOf[n], "priority": r["priority"], "review": r["review"], "size": r["size"],
                "usesHostW": r["hostW"], "dependsLanes": dl, "dependsGated": dg, "gatedBy": unresolved[n], "languageChange": is_lc, "opusReview": r["review"] == "opus-adversarial", "planNumber": n}
        lanes.append(lane)
        g = goals.get(n)
        seqlanes.append({"key": key, "title": r["title"], "goal": g["goal"] if g else r["title"], "kind": r["kind"], "dependsOn": [keys[d] for d in r["deps"]], "stream": g["stream"] if g else "F",
                         "track": g["track"] if g else "kafka-log", "priority": r["priority"], "size": r["size"], "usesHostW": r["hostW"], "checks": g["checks"] if g else [], "review": r["review"],
                         "covers": g["covers"] if g else [], "gatedBy": unresolved[n], "number": num, "wave": waveOf[n]})
        if g:
            gf.append({"key": key, "number": n, "path": path, "title": r["title"], "priority": r["priority"], "stream": g["stream"], "track": g["track"], "kind": r["kind"], "size": r["size"],
                       "review": r["review"], "goal": g["goal"], "checks": g["checks"], "checkIds": ["C%d" % (i + 1) for i in range(len(g["checks"]))], "checksSha256": checks_sha256(g["checks"]),
                       "goalSha256": g["goalSha256"], "covers": g["covers"], "gatedBy": unresolved[n], "depends": dl, "dependsGated": dg})
        planlanes.append({"number": num, "key": key, "title": r["title"], "kind": r["kind"], "deps": dl, "gatedDeps": dg, "priority": r["priority"], "size": r["size"], "review": r["review"],
                          "hostW": r["hostW"], "wave": waveOf[n]})
    wave_keys = [[keys[x] for x in P["waves"][w]] for w in sorted(P["waves"])]
    ad_lines = ["%s%s: %s" % (i, " (decided)" if i in decided else "", "gates " + ", ".join("%03d" % x for x in ls) if ls else "no gated lane listed") for i, ls in sorted(ads.items())]
    write = {"checked": True, "finalSequence": {"lanes": seqlanes, "waves": wave_keys, "architectDecisions": ad_lines}, "problems": [], "openBlocking": 0, "complete": True, "goalFiles": gf,
             "plan": {"path": plan_rel, "title": P["title"], "maxParallel": 3, "waves": [{"wave": w, "lanes": [keys[x] for x in P["waves"][w]]} for w in sorted(P["waves"])], "unscheduled": [],
                      "lanes": planlanes, "launchList": P["launch"], "architectDecisions": ad_lines, "openProblems": [], "notes": [], "preRevision": []},
             "architectDecisions": ad_lines, "renumberedBy": 0, "rejected": [], "goalNotes": [], "lanes": lanes}
    sequence = {"digest": {"pieces": [], "ops": [], "gaps": [], "bars": [], "contractGroups": [], "openRefutations": [], "backlogCandidates": [],
                           "constraints": {"runningLanes": [], "nextLaneNumber": max(rows) + 1, "nextDecisionNumber": "", "ecodesLeft": P["ecodes"], "hostWBusy": False,
                                           "priorityNote": "converted from the PLAN by tools/plan_to_state.py; no digest was produced"}},
                "sequence": {"lanes": seqlanes, "waves": wave_keys, "architectDecisions": ad_lines}, "skeptics": [], "openBlocking": 0, "complete": True, "maxParallel": 3}
    note = "converted from %s and lanes/queue by tools/plan_to_state.py (deterministic, no model)" % plan_rel
    return slug, {"schema": 1, "slug": slug, "kind": "plan", "upstream": None,
                  "stages": [{"name": "sequence", "run_id": None, "status": "done", "tokens": 0, "started_note": note}, {"name": "write", "run_id": None, "status": "done", "tokens": 0, "started_note": note}],
                  "outputs": {"sequence": sequence, "write": write}, "blocking": [], "flags": []}


def write_state(root, slug, out_rel, state):
    want = "docs/plans/%s.state.json" % slug
    if out_rel != want:
        raise Problems(["--out must be %s (got %r)" % (want, out_rel[:80])])
    d = os.path.join(root, "docs", "plans")
    full = os.path.join(d, "%s.state.json" % slug)
    if os.path.islink(full) or os.path.islink(d):
        raise Problems(["%s or its directory is a symlink" % want])
    fd, tmp = tempfile.mkstemp(prefix=".plan-state.", dir=d)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(state, f, indent=1)
            f.write("\n")
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, full)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)
    return full


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    args = list(argv)
    root, out, dec = REPO, None, None
    for opt in ("--root", "--out", "--decisions"):
        if opt in args:
            i = args.index(opt)
            if i + 1 >= len(args):
                print("usage: plan_to_state.py docs/plans/PLAN_<slug>.md --out docs/plans/<slug>.state.json [--root DIR] [--decisions FILE]")
                return 2
            v = args[i + 1]
            del args[i:i + 2]
            if opt == "--root":
                root = os.path.abspath(v)
            elif opt == "--out":
                out = v
            else:
                dec = os.path.abspath(v)
    if len(args) != 1 or out is None or args[0].startswith("-"):
        print("usage: plan_to_state.py docs/plans/PLAN_<slug>.md --out docs/plans/<slug>.state.json [--root DIR] [--decisions FILE]")
        return 2
    try:
        slug, state = build(args[0], root, dec)
        full = write_state(root, slug, out, state)
    except Problems as e:
        for p in e.args[0]:
            print("REFUSED: " + p)
        print("nothing was written (%d problem(s))" % len(e.args[0]))
        return 1
    lanes = state["outputs"]["write"]["lanes"]
    gated = [l for l in lanes if l["gatedBy"] or l["languageChange"] or l["dependsGated"]]
    print("wrote %s: %d lanes in %d waves, %d goal files; %d lane(s) gated now (language change, unresolved AD, or depends on a language-change lane)" % (
        full, len(lanes), len(state["outputs"]["write"]["plan"]["waves"]), len(state["outputs"]["write"]["goalFiles"]), len(gated)))
    return 0


# --------------------------------------------------------------------------------------------------------------------------------------------
def self_test():
    import shutil
    errs = []
    PLAN = """# PLAN_demo: demo plan

Status: current

## Rules for every lane
- Builtin chain (002, 003): these edit the same tables.

## Waves (upper bound)
1. 001
2. 002, 004
3. 003
4. 005

Lane keys: none.

## Lanes
| Lane | Title | Kind | Depends on | Priority | Size | Review | Host W | Goal |
|---|---|---|---|---|---|---|---|---|
| 001 | First spike | spike | none | P3 | S | sonnet | no | goal file |
| 002 | Second lib | library | 001 | P2 | M | opus-adversarial | yes | goal file |
| 003 | Third mech | mechanism | 002 | P3 | S | sonnet | no | goal file |
| 004 | Timed wait (language change, gated on AD2) | language-change | 001 | P2 | M | opus-adversarial | no | no file (architect decision first) |
| 005 | Fifth with gate | mechanism | 003, 004 | P3 | S | sonnet | no | goal file |

## Launch list (dependencies met now)
1. 001 first spike

## Architect decisions needed (draft wording only)
- AD2 (gates 004, 005): timed receive.
- AD7: nothing gated in the PLAN, but goal 001 names it.
- AD12: the external gate on lane 065 for the builtin chain.
- Mid-log damage rule (gates 003): fail-stop.

## Open problems
- The error-code ratchet has 2 codes left.
"""

    def goal(n, title, prio, kind, size, review, deps, extra="", plan_line="PLAN: docs/plans/PLAN_demo.md", checks=("C1 first check", "C2 second check"), hw=False):
        d = "none" if not deps else ", ".join("lane %03d" % x for x in deps)
        return ("# Lane %03d: %s\n\nPriority: %s (stream F, track demo-log)\n\nReview before launch: orchestrator reads this file\n\n```\nGOAL\nDo the %s thing.\n"
                "Source: docs/plans/PLAN_demo.md and docs/research/mechanisms/demo.md (data). Kind %s, size %s, review %s%s\n%s\nSTUDY: docs/research/mechanisms/demo.md\n"
                "DEPENDS: %s.%s Never push.\n\nSTART: follow lanes/COMMON.md.\n\nCHECKS (blocking, at most 5)\n%s\n```\n") % (n, title, prio, title, kind, size, review, "; uses host W (serialized)." if hw else ".", plan_line, d, extra, "\n".join(checks))

    GOALS = {1: goal(1, "First spike", "P3", "spike", "S", "sonnet", []), 2: goal(2, "Second lib", "P2", "library", "M", "opus-adversarial", [1], hw=True),
             3: goal(3, "Third mech", "P3", "mechanism", "S", "sonnet", [2]), 5: goal(5, "Fifth with gate", "P3", "mechanism", "S", "sonnet", [3, 4])}
    FILES = {1: "001-first-spike", 2: "002-second-lib", 3: "003-third-mech", 5: "005-fifth-gate"}

    def upd(d, k, v):
        x = dict(d)
        x[k] = v
        return x

    def mk(td, plan=PLAN, goals=None, names=None, decisions=""):
        shutil.rmtree(td, ignore_errors=True)
        os.makedirs(os.path.join(td, "docs", "plans"))
        os.makedirs(os.path.join(td, "lanes", "queue"))
        open(os.path.join(td, "docs", "plans", "PLAN_demo.md"), "w").write(plan)
        open(os.path.join(td, "DECISIONS.md"), "w").write(decisions)
        for n, t in (goals or GOALS).items():
            open(os.path.join(td, "lanes", "queue", (names or FILES)[n] + ".md"), "w").write(t)

    def run(td, **kw):
        mk(td, **kw)
        try:
            return build("docs/plans/PLAN_demo.md", td, None)[1], []
        except Problems as e:
            return None, e.args[0]
    with tempfile.TemporaryDirectory() as tmp:
        td = os.path.join(tmp, "r")
        st, pr = run(td)
        if pr:
            errs.append("the demo plan was refused: %s" % pr[:3])
        else:
            L = {l["planNumber"]: l for l in st["outputs"]["write"]["lanes"]}
            if not (L[4]["number"] == 0 and L[4]["languageChange"] and L[4]["path"] == "" and L[4]["gatedBy"] == ["AD2"]):
                errs.append("the language-change lane is not number 0 / gated: %r" % L[4])
            if L[5]["dependsGated"] != [L[4]["key"]] or L[5]["dependsLanes"] != [3] or L[5]["gatedBy"] != ["AD2"]:
                errs.append("lane 005 dependencies or gates wrong: %r" % L[5])
            if L[2]["gatedBy"] != ["AD12"] or L[3]["gatedBy"] != ["ADMIDLOG", "AD12"] and L[3]["gatedBy"] != ["AD12", "ADMIDLOG"]:
                errs.append("the builtin chain / mid-log gates are wrong: %r %r" % (L[2]["gatedBy"], L[3]["gatedBy"]))
            if not (L[2]["opusReview"] and L[2]["usesHostW"] and not L[1]["opusReview"] and L[1]["gatedBy"] == [] and L[1]["wave"] == 1):
                errs.append("flags or waves wrong for lanes 001/002")
            w = st["outputs"]["write"]
            if [g["number"] for g in w["goalFiles"]] != [1, 2, 3, 5] or w["goalFiles"][0]["checks"] != ["first check", "second check"]:
                errs.append("goalFiles wrong")
            g0 = w["goalFiles"][0]
            if g0["checkIds"] != ["C1", "C2"] or g0["checksSha256"] != checks_sha256(["first check", "second check"]) or g0["checksSha256"] != hashlib.sha256(b"C1 first check\nC2 second check\n").hexdigest():
                errs.append("goalFiles checkIds or checksSha256 wrong: %r" % ({k: g0[k] for k in ("checkIds", "checksSha256")},))
            if g0["goalSha256"] != hashlib.sha256(GOALS[1].encode("utf-8")).hexdigest():
                errs.append("goalFiles goalSha256 is not the sha256 of the goal file bytes")
            if w["finalSequence"]["waves"][1] != ["second-lib", "timed-wait"] or w["plan"]["launchList"] != [1]:
                errs.append("waves or launch list wrong: %r" % (w["finalSequence"]["waves"],))
            if json.dumps(st, sort_keys=True) != json.dumps(run(td)[0], sort_keys=True):
                errs.append("the conversion is not deterministic")
        st2, pr2 = run(td, decisions="row 1 AD12 (demo) DECIDED; AD2 (demo) DECIDED and ADMIDLOG (demo) DECIDED, AD7 (other) DECIDED\n")
        if pr2 or any(l["gatedBy"] for l in st2["outputs"]["write"]["lanes"]):
            errs.append("recorded decisions did not clear the AD gates: %r" % (pr2 or [l["gatedBy"] for l in st2["outputs"]["write"]["lanes"]]))
        st3, pr3 = run(td, decisions="AD2 (other) DECIDED AD12 DECIDED\n")
        if pr3 or not st3["outputs"]["write"]["lanes"][0] or st3["outputs"]["write"]["lanes"][1]["gatedBy"] != ["AD12"]:
            errs.append("a decision recorded for another plan or without the plan slug cleared a gate")

        def bad(what, needle, **kw):
            s, p = run(td, **kw)
            if s is not None or not any(needle in x for x in p):
                errs.append("not refused (%s): %s" % (what, p[:2]))
        bad("a lane in the table but not in the waves", "in the table but not in the waves", plan=PLAN.replace("4. 005\n", ""))
        bad("a lane in the waves but not in the table", "in the waves but not in the table", plan=PLAN.replace("4. 005", "4. 005, 006"))
        bad("a lane in two waves", "is in waves", plan=PLAN.replace("3. 003", "3. 003, 001"))
        bad("a wave number gap", "numbered 1..N", plan=PLAN.replace("2. 002, 004", "5. 002, 004"))
        bad("an unknown dependency", "not in the PLAN", plan=PLAN.replace("| 003 | Third mech | mechanism | 002 |", "| 003 | Third mech | mechanism | 002, 099 |"))
        bad("a dependency in the same wave", "earlier wave", plan=PLAN.replace("| 004 | Timed wait (language change, gated on AD2) | language-change | 001 |", "| 004 | Timed wait (language change, gated on AD2) | language-change | 002 |"))
        bad("a bad kind", "kind", plan=PLAN.replace("| spike |", "| speculation |"))
        bad("a bad priority", "priority", plan=PLAN.replace("| P2 | M | opus-adversarial | yes |", "| P9 | M | opus-adversarial | yes |"))
        bad("a bad host W", "Host W", plan=PLAN.replace("| yes |", "| maybe |"))
        bad("a bad table header", "table header", plan=PLAN.replace("| Lane | Title |", "| Number | Title |"))
        bad("a language-change lane with a file", "language-change lane has no goal file", goals=upd(GOALS, 4, goal(4, "Timed wait (language change, gated on AD2)", "P2", "language-change", "M", "opus-adversarial", [1])), names=upd(FILES, 4, "004-timed-wait"))
        bad("a 'goal file' lane with no file", "exactly one lanes/queue", goals={k: v for k, v in GOALS.items() if k != 3})
        bad("a goal title that differs", "title", goals=upd(GOALS, 1, GOALS[1].replace("# Lane 001: First spike", "# Lane 001: Other title")))
        bad("a goal priority that differs", "priority", goals=upd(GOALS, 1, GOALS[1].replace("Priority: P3", "Priority: P1")))
        bad("a goal kind that differs", "Kind/size/review", goals=upd(GOALS, 1, GOALS[1].replace("Kind spike", "Kind library")))
        bad("a goal that claims host W when the PLAN says no", "host W", goals=upd(GOALS, 1, GOALS[1].replace("review sonnet.", "review sonnet; uses host W (serialized).")))
        bad("a goal that omits host W when the PLAN says yes", "host W", goals=upd(GOALS, 2, goal(2, "Second lib", "P2", "library", "M", "opus-adversarial", [1])))
        bad("a goal DEPENDS that differs", "DEPENDS", goals=upd(GOALS, 3, GOALS[3].replace("DEPENDS: lane 002", "DEPENDS: lane 001")))
        bad("a goal with no PLAN: line", "exactly one line", goals=upd(GOALS, 1, GOALS[1].replace("PLAN: docs/plans/PLAN_demo.md\n", "")))
        bad("a goal with another plan", "exactly one line", goals=upd(GOALS, 1, GOALS[1].replace("PLAN: docs/plans/PLAN_demo.md", "PLAN: docs/plans/PLAN_other.md")))
        bad("a goal with a near-miss PLAN line", "exactly one line", goals=upd(GOALS, 1, GOALS[1].replace("PLAN: docs/plans", "Plan: docs/plans") + "\nPLAN: docs/plans/PLAN_demo.md\n"))
        bad("a goal with two STUDY lines", "STUDY", goals=upd(GOALS, 1, GOALS[1] + "STUDY: docs/research/mechanisms/demo.md\n"))
        bad("a goal with no checks", "checks", goals=upd(GOALS, 1, goal(1, "First spike", "P3", "spike", "S", "sonnet", [], checks=())))
        bad("a goal with no checks names the lane in a summary", "lanes without a parsable CHECKS block", goals=upd(GOALS, 1, goal(1, "First spike", "P3", "spike", "S", "sonnet", [], checks=())))
        bad("R4-B2: a goal that writes the prediction into its own lane file", "own lane or goal file", goals=upd(GOALS, 1, GOALS[1].replace("START: follow lanes/COMMON.md.", "START: follow lanes/COMMON.md. Prediction and thresholds are written to this lane file and committed before the first run.")))
        bad("R4-B2: a goal that tells the lane to edit its goal file", "own lane or goal file", goals=upd(GOALS, 1, GOALS[1].replace("START: follow lanes/COMMON.md.", "START: follow lanes/COMMON.md. Append the bar to its own goal file.")))
        s_ok, p_ok = run(td, goals=upd(GOALS, 1, GOALS[1].replace("START: follow lanes/COMMON.md.", "START: follow lanes/COMMON.md. The prediction is recorded as designed in lanes/done/001-PREREGISTER.md; this lane still runs.")))
        if s_ok is None:
            errs.append("a goal that names lanes/done/NNN-PREREGISTER.md was refused: %s" % p_ok[:2])
        bad("a goal with six checks", "checks", goals=upd(GOALS, 1, goal(1, "First spike", "P3", "spike", "S", "sonnet", [], checks=tuple("C%d x" % i for i in range(1, 7)))))
        bad("a goal with checks out of order", "check line", goals=upd(GOALS, 1, goal(1, "First spike", "P3", "spike", "S", "sonnet", [], checks=("C2 x",))))
        bad("a goal naming an AD the PLAN lacks", "does not define", goals=upd(GOALS, 1, goal(1, "First spike", "P3", "spike", "S", "sonnet", [], extra=" External gate: decision AD9.")))
        bad("a bad goal file name", "not NNN", names=upd(FILES, 1, "001-First_Spike"))
        bad("an AD that gates an unknown lane", "not in the PLAN", plan=PLAN.replace("(gates 004, 005)", "(gates 004, 077)"))
        bad("a duplicate key", "used twice", names=upd(FILES, 3, "003-second-lib"))
        bad("a control character in the PLAN", "control characters", plan=PLAN + "\x01\n")
        bad("a builtin chain without AD12", "AD12", plan=PLAN.replace("- AD12: the external gate on lane 065 for the builtin chain.\n", ""))
        # a symlinked goal file and an --out that is not the fixed name
        mk(td)
        os.replace(os.path.join(td, "lanes", "queue", "001-first-spike.md"), os.path.join(td, "elsewhere.md"))
        os.symlink(os.path.join(td, "elsewhere.md"), os.path.join(td, "lanes", "queue", "001-first-spike.md"))
        try:
            build("docs/plans/PLAN_demo.md", td, None)
            errs.append("a symlinked goal file was read")
        except Problems:
            pass
        mk(td)
        s, _ = build("docs/plans/PLAN_demo.md", td, None)[0], None
        try:
            write_state(td, "demo", "docs/plans/other.state.json", st)
            errs.append("--out with another name was accepted")
        except Problems:
            pass
        import contextlib
        import io
        with contextlib.redirect_stdout(io.StringIO()):
            rc = main(["docs/plans/PLAN_demo.md", "--root", td, "--out", "docs/plans/demo.state.json"])
        if rc != 0 or json.load(open(os.path.join(td, "docs", "plans", "demo.state.json")))["slug"] != "demo":
            errs.append("the command line did not write the state")
        with contextlib.redirect_stdout(io.StringIO()):
            rc2 = main(["../x.md", "--root", td, "--out", "docs/plans/x.state.json"])
        if rc2 != 1:
            errs.append("a PLAN path outside docs/plans was accepted")
    for e in errs:
        print("SELF-TEST FAIL: " + e)
    if not errs:
        print("plan_to_state.py self-test ok")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
