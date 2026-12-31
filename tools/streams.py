#!/usr/bin/env python3
"""Backlog streams: pick the next stream and block of lanes for a session, and render the stream views.

Source of truth:
  lanes/streams/streams.json  the streams, their blocks of 4 to 6 lanes, the lanes' backlog ids, the gates (committed)
  BACKLOG.md                  the state of every row; a lane is done when all its rows are done, rejected or parked
  ~/.cache/caiman/streams/claims.json   which session holds which stream on this machine (local, flock)

Nothing here polls, sleeps or launches. Stdlib only.

Usage:
  python3 tools/streams.py status                      every stream: gate, lanes done/total, next block, claim
  python3 tools/streams.py next [--claim] [--session NAME]
                                                       choose the best free stream, print its next block, a branch name and the
                                                       prompt to paste into a new agent pane (dmux makes the worktree and branch)
  python3 tools/streams.py show KEY                    print the next block of stream KEY (the brief a session works from)
  python3 tools/streams.py claim KEY [--session NAME]  take stream KEY's next block; prints its branch and prompt
  python3 tools/streams.py release KEY                 drop the claim on KEY
  python3 tools/streams.py gate NAME met|unmet         set a gate (after-V1, after-P3, ...) in streams.json
  python3 tools/streams.py render [--check]            write (or check) lanes/streams/STREAMS.md and lanes/streams/<KEY>.md
  python3 tools/streams.py validate                    every lane id is a backlog row; no id in two lanes; no excluded id in a lane
Options before the subcommand: --repo DIR, --claims FILE (tests).
"""
import argparse
import fcntl
import fnmatch
import json
import os
import re
import subprocess
import sys
import tempfile
import datetime

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_CLAIMS = os.environ.get("STREAMS_CLAIMS", os.path.expanduser("~/.cache/caiman/streams/claims.json"))
TERMINAL = ("done", "rejected", "parked")
PRI_W = {"P0": 400, "P1": 300, "P2": 200, "P3": 100}


# ---------- loading ----------

WORLD = {"source": "working tree", "branches": set(), "merged": set(), "prs": {}, "gh": False}


def git(repo, *args, timeout=60):
    r = subprocess.run(["git", "-C", repo] + list(args), capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError(r.stderr.strip() or "git failed")
    return r.stdout


def read_text(repo, rel):
    """origin/main's copy when WORLD['source'] is origin/main, else the working tree's."""
    if WORLD["source"] == "origin/main":
        return git(repo, "show", "origin/main:" + rel)
    with open(os.path.join(repo, rel)) as f:
        return f.read()


def load_world(repo):
    """Fetch origin; read the stream branches (local and remote, merged or not) and the open stream PRs."""
    try:
        git(repo, "fetch", "-q", "origin", timeout=180)
        git(repo, "rev-parse", "--verify", "-q", "origin/main")
        WORLD["source"] = "origin/main"
    except (OSError, subprocess.SubprocessError, RuntimeError) as e:
        print(f"# warning: could not fetch origin ({e}); reading this working tree, which may be stale", file=sys.stderr)
        return
    try:
        out = git(repo, "for-each-ref", "--format=%(refname)", "refs/heads/stream/", "refs/remotes/origin/stream/")
        for ref in out.split():
            name = ref.split("refs/heads/", 1)[-1].split("refs/remotes/origin/", 1)[-1]
            WORLD["branches"].add(name)
        out = git(repo, "branch", "-a", "--merged", "origin/main", "--format=%(refname)")
        for ref in out.split():
            if "/stream/" in ref:
                WORLD["merged"].add(ref.split("refs/heads/", 1)[-1].split("refs/remotes/origin/", 1)[-1])
    except (OSError, subprocess.SubprocessError, RuntimeError):
        pass
    try:
        r = subprocess.run(["gh", "pr", "list", "--state", "open", "--limit", "300", "--json", "number,headRefName,mergeable"],
                           capture_output=True, text=True, timeout=60, cwd=repo)
        if r.returncode == 0:
            WORLD["gh"] = True
            for pr in json.loads(r.stdout or "[]"):
                if pr["headRefName"].startswith("stream/"):
                    WORLD["prs"][pr["headRefName"]] = pr
    except (OSError, subprocess.SubprocessError, ValueError):
        pass


def load_streams(repo):
    try:
        return json.loads(read_text(repo, "lanes/streams/streams.json"))
    except RuntimeError:
        print("# warning: origin/main has no lanes/streams/streams.json yet; using this working tree's copy", file=sys.stderr)
        with open(os.path.join(repo, "lanes/streams/streams.json")) as f:
            return json.load(f)


def save_streams(repo, data):
    path = os.path.join(repo, "lanes/streams/streams.json")
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path))
    with os.fdopen(fd, "w") as f:
        json.dump(data, f, indent=1, ensure_ascii=False)
        f.write("\n")
    os.replace(tmp, path)


def load_backlog(repo):
    rows = {}
    if True:
        for line in read_text(repo, "BACKLOG.md").splitlines():
            if not re.match(r"^\| *B-\d+", line):
                continue
            c = [x.strip() for x in line.strip().strip("|").split("|")]
            if len(c) < 8:
                continue
            rows[c[0]] = {"item": c[1], "sev": c[3], "state": c[4], "pri": c[7]}
    return rows


def row_kind(state):
    s = state.lower()
    for t in TERMINAL:
        if s.startswith(t):
            return t
    m = re.match(r"scheduled in lane (\d+)", s)
    if m:
        return "scheduled"
    return "open"


def lane_status(lane, rows):
    kinds = [row_kind(rows[i]["state"]) if i in rows else "missing" for i in lane["ids"]]
    if kinds and all(k in TERMINAL for k in kinds):
        return "done"
    lanes = sorted({m.group(1) for i in lane["ids"] if i in rows
                    for m in [re.match(r"scheduled in lane (\d+)", rows[i]["state"].lower())] if m})
    if lanes:
        return "in lane " + ",".join(lanes)
    return "open"


def gate_met(data, gate):
    g = data.get("gates", {}).get(gate or "now")
    return True if gate in (None, "", "now") else bool(g and g.get("met"))


def iter_lanes(stream):
    for b in stream["blocks"]:
        for ln in b["lanes"]:
            yield b, ln


def next_block(stream, rows):
    for b in stream["blocks"]:
        pending = [ln for ln in b["lanes"] if lane_status(ln, rows) != "done"]
        if pending:
            return b, pending
    return None, []


# ---------- claims (local to this machine) ----------

def with_claims(path, fn):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path + ".lock", "w") as lk:
        fcntl.flock(lk, fcntl.LOCK_EX)
        try:
            with open(path) as f:
                claims = json.load(f)
        except (FileNotFoundError, json.JSONDecodeError):
            claims = {"claims": {}, "history": []}
        out = fn(claims)
        fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path))
        with os.fdopen(fd, "w") as f:
            json.dump(claims, f, indent=1)
        os.replace(tmp, path)
        return out


def read_claims(path):
    try:
        with open(path) as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return {"claims": {}, "history": []}


# ---------- scoring ----------

HOT_PREFIXES = ("prototype/src/", "prototype/build.rs", "runtime/", "std/", "tools/", "bench/", "kafka-subset/src/", "broker/")
COLD_SUFFIXES = (".md", ".txt", ".json", ".jsonl", ".tsv")


def hot_files(lanes):
    """Source files a block's lanes change. Tests, docs and data files merge in a train and do not block parallel work."""
    out = set()
    for ln in lanes:
        for f in ln.get("files", []):
            f = f.split(" ")[0].strip("`")
            if f.startswith(HOT_PREFIXES) and not f.endswith(COLD_SUFFIXES):
                out.add(f)
    return sorted(out)


def overlaps(globs_a, globs_b):
    def norm(g):
        return g.rstrip("*").rstrip("/")
    for a in globs_a:
        for b in globs_b:
            na, nb = norm(a), norm(b)
            if not na or not nb:
                continue
            if na.startswith(nb) or nb.startswith(na) or fnmatch.fnmatch(na, b) or fnmatch.fnmatch(nb, a):
                return True
    return False


def recent_files(repo, n=60):
    try:
        ref = "origin/main" if WORLD["source"] == "origin/main" else "HEAD"
        out = subprocess.run(["git", "-C", repo, "log", "--first-parent", "-n", str(n), "--name-only", "--format=", ref],
                             capture_output=True, text=True, timeout=60).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return [l for l in out.splitlines() if l.strip()]


def score(stream, rows, data, session_last, recent):
    b, pending = next_block(stream, rows)
    if not b:
        return None
    reasons = []
    best = max((PRI_W.get(ln.get("pri", "P3"), 100) for ln in pending), default=100)
    s = best
    reasons.append(f"best priority in next block {min((ln.get('pri','P3') for ln in pending))} (+{best})")
    high = sum(1 for ln in pending for i in ln["ids"] if i in rows and rows[i]["sev"].startswith("high"))
    if high:
        s += 50
        reasons.append(f"{high} high-severity row(s) (+50)")
    done = sum(1 for _, ln in iter_lanes(stream) if lane_status(ln, rows) == "done")
    if done:
        s += 60
        reasons.append(f"stream already started, {done} lane(s) done (+60)")
    if session_last and session_last == stream["key"]:
        s += 80
        reasons.append("this session's last stream (+80)")
    if recent:
        hits = sum(1 for f in recent if any(fnmatch.fnmatch(f, g) or f.startswith(g.rstrip("*").rstrip("/")) for g in stream.get("files", [])))
        bonus = min(60, hits * 3)
        if bonus:
            s += bonus
            reasons.append(f"{hits} recent main file change(s) in its area (+{bonus})")
    return s, reasons, b, pending


# ---------- output ----------

def brief(stream, b, pending, rows):
    out = [f"STREAM {stream['key']}: {stream['name']}",
           f"Area: {stream['area']}",
           f"Owns: {', '.join(stream.get('files', []))}",
           f"Block {b['n']}: {b.get('theme','')}", ""]
    for ln in pending:
        st = lane_status(ln, rows)
        out.append(f"- [{ln['key']}] {ln['title']}  ({ln.get('pri','P3')}, size {ln.get('size','M')}, {st})")
        for i in ln["ids"]:
            r = rows.get(i)
            txt = (r["item"][:140] + ("..." if len(r["item"]) > 140 else "")) if r else "(not in BACKLOG.md)"
            out.append(f"    {i}: {txt}")
        if ln.get("files"):
            out.append(f"    files: {', '.join(ln['files'])}")
        if ln.get("depends") and ln["depends"] != ["none"]:
            out.append(f"    after: {'; '.join(ln['depends'])}")
        for c in ln.get("checks", [])[:5]:
            out.append(f"    check: {c}")
    out += ["", "One agent pane works this block on one branch; with --claim, BRANCH and PROMPT below are its branch and its /goal",
            "(lanes/streams/README.md)."]
    return "\n".join(out)


def render(repo, data, rows):
    files = {}
    lines = ["# Backlog streams (generated)", "",
             "Status: current", "Area: project management", "Covers: lanes/streams/streams.json, BACKLOG.md, tools/streams.py", "",
             "Generated by `python3 tools/streams.py render` from `lanes/streams/streams.json` and the row states in `BACKLOG.md`. Do not edit by hand. How to use it: `lanes/streams/README.md`.", "",
             "| Stream | Name | Gate | Lanes done | Next block |", "|---|---|---|---|---|"]
    for s in data["streams"]:
        lanes = [ln for _, ln in iter_lanes(s)]
        done = sum(1 for ln in lanes if lane_status(ln, rows) == "done")
        b, _ = next_block(s, rows)
        gate = s.get("gate", "now") + ("" if gate_met(data, s.get("gate")) else " (not met)")
        lines.append(f"| [{s['key']}]({s['key']}.md) | {s['name']} | {gate} | {done} of {len(lanes)} | {('block ' + str(b['n']) + ': ' + b.get('theme','')) if b else 'done'} |")
        sl = [f"# Stream {s['key']}: {s['name']} (generated)", "",
              "Status: current", "Area: project management", "Covers: lanes/streams/streams.json, BACKLOG.md", "",
              f"Area: {s['area']}", "", f"Owns: {', '.join('`'+g+'`' for g in s.get('files', []))}", "",
              f"Gate: {s.get('gate','now')}. Order: {s.get('why_order','')}", ""]
        for blk in s["blocks"]:
            sl += [f"## Block {blk['n']}: {blk.get('theme','')}", "", "| Lane | Title | Rows | Pri | Size | State |", "|---|---|---|---|---|---|"]
            for ln in blk["lanes"]:
                sl.append(f"| {ln['key']} | {ln['title']} | {', '.join(ln['ids'])} | {ln.get('pri','P3')} | {ln.get('size','M')} | {lane_status(ln, rows)} |")
            sl.append("")
        files[f"lanes/streams/{s['key']}.md"] = "\n".join(sl)
    ex = data.get("excluded", [])
    lines += ["", f"## Rows not in any stream ({len(ex)})", "",
              "| Row | Why | Note | State now |", "|---|---|---|---|"]
    for e in ex:
        r = rows.get(e["id"])
        lines.append(f"| {e['id']} | {e['why']} | {e.get('note','').replace('|','/')} | {row_kind(r['state']) if r else 'missing'} |")
    files["lanes/streams/STREAMS.md"] = "\n".join(lines) + "\n"
    return {k: v if v.endswith("\n") else v + "\n" for k, v in files.items()}


# ---------- commands ----------

def cmd_status(a, data, rows):
    claims = active_claims(data, rows, read_claims(a.claims)["claims"])
    groups = {"review": [], "working": [], "free": [], "gated": [], "done": []}
    tot_l = tot_d = 0
    for s in data["streams"]:
        lanes = [ln for _, ln in iter_lanes(s)]
        done = sum(1 for ln in lanes if lane_status(ln, rows) == "done")
        tot_l += len(lanes); tot_d += done
        b, pending = next_block(s, rows)
        if not b:
            groups["done"].append((s, None, f"{done}/{len(lanes)} lanes"))
            continue
        st, why = block_state(s, b, claims)
        if st == "free" and not gate_met(data, s.get("gate")):
            st, why = "gated", f"waits for {s.get('gate')}"
        groups[st].append((s, b, f"block {b['n']}/{len(s['blocks'])}, {done}/{len(lanes)} lanes done{', ' + why if why else ''}"))
    print(f"# Source: {WORLD['source']}{'' if WORLD['gh'] else ' (no gh: open PRs not read)'}. Lanes done {tot_d} of {tot_l}.")
    titles = {"review": "IN REVIEW (PR open, waiting for your merge)", "working": "BEING WORKED (branch or claim, no PR yet)",
              "free": "READY (next block free; `next --claim` hands these out)", "gated": "WAITING FOR A GATE", "done": "DONE"}
    for k in ("review", "working", "free", "gated", "done"):
        print(f"\n{titles[k]}: {len(groups[k])}")
        for s, b, info in groups[k]:
            print(f"  {s['key']:4} {s['name'][:44]:44} {info}")
    return 0


def slug(text, n=36):
    t = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    return t[:n].rstrip("-") or "block"


def branch_base(stream, b):
    return f"stream/{stream['key'].lower()}-b{b['n']}-{slug(b.get('theme') or stream['name'])}"


def branch_name(stream, b):
    """The block's branch. When an earlier branch of the block is merged with rows left open, a new run gets -r2, -r3."""
    base = branch_base(stream, b)
    name, k = base, 1
    while name in WORLD["merged"] and name not in WORLD["prs"]:
        k += 1
        name = f"{base}-r{k}"
    return name


def block_state(stream, b, claims):
    """review (open PR), working (branch or claim), or free."""
    name = branch_name(stream, b)
    pr = WORLD["prs"].get(name)
    if pr:
        return "review", f"PR #{pr['number']} {pr.get('mergeable', '?')}"
    if name in WORLD["branches"]:
        return "working", f"branch {name}"
    c = claims.get(stream["key"])
    if c:
        return "working", f"claimed by {c.get('session')}"
    return "free", ""


RESERVED = set(range(800, 883))   # V and P items 800-849, L 850-861, E 870-879, X 880-882 (EXECUTION_ROADMAP 3.1)


def used_lane_numbers(repo, claims):
    used = set(RESERVED)
    for d in ("lanes/queue", "lanes/done"):
        try:
            for f in os.listdir(os.path.join(repo, d)):
                m = re.match(r"(\d{3})", f)
                if m:
                    used.add(int(m.group(1)))
        except FileNotFoundError:
            pass
    try:
        out = subprocess.run(["git", "-C", repo, "branch", "-a"], capture_output=True, text=True, timeout=60).stdout
        used |= {int(x) for x in re.findall(r"lanes?/(?:queue/)?(\d{3})", out)}
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        with open(os.path.join(repo, "BACKLOG.md")) as f:
            used |= {int(x) for x in re.findall(r"lane (\d{3})", f.read())}
    except FileNotFoundError:
        pass
    used |= set(claims.get("reserved", []))
    return used


def allocate(repo, claims, count):
    """Lowest free three-digit lane numbers, 883 to 999 first, then the free gaps below 800."""
    used = used_lane_numbers(repo, claims)
    order = list(range(883, 1000)) + list(range(1, 800))
    got = [n for n in order if n not in used][:count]
    if len(got) < count:
        raise SystemExit("no free three-digit lane numbers left")
    return got


def handout(stream, b, numbers=None):
    br = branch_name(stream, b)
    lanes = [ln for ln in b["lanes"]]
    if numbers:
        plan = "; ".join(f"{ln['key']} = lane {numbers[ln['key']]:03d}" for ln in lanes if ln["key"] in numbers)
    else:
        plan = "; ".join(ln["key"] for ln in lanes) + " (lane numbers are given at claim)"
    prompt = (
        f"/goal Backlog stream {stream['key']} ({stream['name']}), block {b['n']} ({b.get('theme', '')}), on this branch {br}. "
        f"Lanes, in order: {plan}. "
        f"START: read lanes/streams/README.md and lanes/COMMON.md, then run `python3 tools/streams.py show {stream['key']}` for each lane's rows, files and checks. "
        "METHOD: run the block as a multi-step Workflow (the owner opts in here) or with subagents, one lane at a time. Model tiers: Haiku builds and makes the first fix; "
        "Sonnet plans, validates and makes the second fix; Opus at high effort only for a soundness, codegen, checker or memory review and as the one last-resort validation. "
        "Delegate broad reads to parallel subagents and keep the main context small. "
        "EACH LANE: write lanes/queue/<n>-<slug>.md from lanes/TEMPLATE.md with `Stream lane: <key>` under the title and the printed checks (at most 5 blocking); "
        "set its rows to `scheduled in lane <n>` in BACKLOG.md; build it on this branch with fail-first pins; get a Sonnet validator result (allMet); "
        "mark its rows done in BACKLOG.md; write lanes/done/<n>-HANDOFF.md; run `python3 tools/streams.py render`, `python3 tools/backlog.py report` and `python3 tools/board.py --write`; "
        "commit by explicit paths with conventional messages and the session's trailers. "
        "FINISH: `git fetch origin` and `git merge origin/main` (never rebase, never force), resolve conflicts, regenerate the derived files again, "
        "run `bash tools/cheap_steps.sh` until it prints CHEAP: PASS, push only this branch, and open a PR to main with `gh pr create` "
        "(body: lanes, rows closed, validator results, findings, gate evidence). Confirm `gh pr view --json mergeable` reports MERGEABLE; "
        "if main moves, merge it again and repeat. Never merge the PR and never push main (DECISIONS 118.65 ruling 5). "
        "DONE WHEN: the PR is open and MERGEABLE, its head prints CHEAP: PASS, and every lane of the block has a validator result. "
        "A lane that stops under a STOP clause of its goal, or after the Haiku fix and the Sonnet fix both fail, is an accepted end: "
        "its handoff says why, its rows stay open with a note, and the goal continues with the next lane."
    )
    return br, prompt


def active_claims(data, rows, claims):
    out = {}
    for k, v in claims.items():
        s = next((x for x in data["streams"] if x["key"] == k), None)
        if not s:
            continue
        b, _ = next_block(s, rows)
        if b and (v.get("block") is None or v.get("block") == b["n"]):
            out[k] = v
    return out


def cmd_next(a, data, rows):
    cl = read_claims(a.claims)
    claims = active_claims(data, rows, cl["claims"])
    last = None
    if a.session:
        for h in reversed(cl.get("history", [])):
            if h.get("session") == a.session:
                last = h.get("stream")
                break
        held = [k for k, v in claims.items() if v.get("session") == a.session]
        if held:
            s = next(x for x in data["streams"] if x["key"] == held[0])
            b, pending = next_block(s, rows)
            print(f"# {a.session} already holds {s['key']} block {b['n']}; continuing it.\n")
            print(brief(s, b, pending, rows))
            br, prompt = handout(s, dict(b, lanes=pending), claims[s["key"]].get("numbers"))
            print(f"\nBRANCH: {br}\nPROMPT (paste as the pane's first message):\n{prompt}")
            return 0
    other_files = []
    for k, v in claims.items():
        if a.session and v.get("session") == a.session:
            continue
        for s in data["streams"]:
            if s["key"] == k:
                _, pend = next_block(s, rows)
                other_files += hot_files(pend)
    for s in data["streams"]:
        if s["key"] in claims:
            continue
        b0, pend = next_block(s, rows)
        if b0 and block_state(s, b0, {})[0] != "free":
            other_files += hot_files(pend)
    recent = recent_files(a.repo)
    cands = []
    skipped = []
    busy = []
    for s in data["streams"]:
        if s["key"] in claims:
            continue
        b0, _ = next_block(s, rows)
        if b0 and block_state(s, b0, {})[0] != "free":
            busy.append(f"{s['key']} ({block_state(s, b0, {})[1]})")
            continue
        if not gate_met(data, s.get("gate")):
            continue
        _, pend = next_block(s, rows)
        if other_files and overlaps(hot_files(pend), other_files):
            skipped.append(s["key"])
            continue
        r = score(s, rows, data, last, recent)
        if r:
            cands.append((r[0], s, r))
    if not cands:
        print("No stream is free: every stream is done, claimed, gated or its next block overlaps a claimed stream's block.")
        return 1
    if busy:
        print("# In progress elsewhere: " + ", ".join(busy))
    if skipped:
        print("# Skipped (their next block changes source files another claimed block changes): " + ", ".join(skipped))
    cands.sort(key=lambda x: (-x[0], x[1]["key"]))
    sc, s, (_, reasons, b, pending) = cands[0]
    print(f"# Chosen: {s['key']} (score {sc}): " + "; ".join(reasons))
    for alt in cands[1:4]:
        print(f"#   then: {alt[1]['key']} {alt[1]['name']} (score {alt[0]})")
    print()
    print(brief(s, b, pending, rows))
    numbers = None
    if a.claim:
        numbers = do_claim(a.claims, s["key"], a.session or branch_name(s, b), b["n"], branch_name(s, b), a.repo, [ln["key"] for ln in pending])
    br, prompt = handout(s, dict(b, lanes=pending), numbers)
    print(f"\nBRANCH: {br}\nPROMPT (paste as the pane's first message):\n{prompt}")
    if a.claim:
        print(f"\n# Claimed {s['key']} block {b['n']} for {a.session or br}. The claim ends when the block's rows are done on this checkout's BACKLOG.md, or with `release {s['key']}`.")
    return 0


def do_claim(path, key, session, block=None, branch=None, repo=None, lane_keys=()):
    """Record the claim and reserve lane numbers for the block's lanes; returns {lane key: number}."""
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    def fn(c):
        old = c["claims"].get(key) or {}
        numbers = dict(old.get("numbers", {})) if old.get("block") == block else {}
        need = [k for k in lane_keys if k not in numbers]
        if need and repo:
            for k, n in zip(need, allocate(repo, c, len(need))):
                numbers[k] = n
            c.setdefault("reserved", []).extend(numbers[k] for k in need)
        c["claims"][key] = {"session": session, "at": now, "block": block, "branch": branch, "numbers": numbers}
        c.setdefault("history", []).append({"stream": key, "session": session, "block": block, "at": now, "event": "claim"})
        return numbers
    return with_claims(path, fn)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--repo", default=REPO)
    ap.add_argument("--claims", default=DEFAULT_CLAIMS)
    ap.add_argument("--local", action="store_true", help="read this working tree instead of origin/main (no fetch)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")
    p = sub.add_parser("next"); p.add_argument("--session", default=os.environ.get("CAIMAN_SESSION"), help="a session that continues its own stream; omit to hand out a new block"); p.add_argument("--claim", action="store_true")
    p = sub.add_parser("show"); p.add_argument("key")
    p = sub.add_parser("claim"); p.add_argument("key"); p.add_argument("--session", default=None)
    p = sub.add_parser("release"); p.add_argument("key")
    p = sub.add_parser("gate"); p.add_argument("name"); p.add_argument("value", choices=["met", "unmet"])
    p = sub.add_parser("render"); p.add_argument("--check", action="store_true")
    sub.add_parser("validate")
    a = ap.parse_args(argv)
    for k, v in (("source", "working tree"), ("branches", set()), ("merged", set()), ("prs", {}), ("gh", False)):
        WORLD[k] = v
    if not a.local and a.cmd in ("status", "next", "claim", "show"):
        load_world(a.repo)
    data = load_streams(a.repo)
    rows = load_backlog(a.repo)
    keys = {s["key"] for s in data["streams"]}
    if a.cmd == "status":
        return cmd_status(a, data, rows)
    if a.cmd == "next":
        return cmd_next(a, data, rows)
    if a.cmd == "show":
        s = next((x for x in data["streams"] if x["key"] == a.key), None)
        if not s:
            print(f"no stream {a.key}", file=sys.stderr); return 2
        b, pending = next_block(s, rows)
        print(brief(s, b, pending, rows) if b else f"stream {a.key} is done")
        return 0
    if a.cmd == "claim":
        if a.key not in keys:
            print(f"no stream {a.key}", file=sys.stderr); return 2
        s = next(x for x in data["streams"] if x["key"] == a.key)
        b, _ = next_block(s, rows)
        if not b:
            print(f"stream {a.key} is done"); return 1
        b, pending = next_block(s, rows)
        br = branch_name(s, b)
        numbers = do_claim(a.claims, a.key, a.session or br, b["n"], br, a.repo, [ln["key"] for ln in pending])
        br, prompt = handout(s, dict(b, lanes=pending), numbers)
        print(f"claimed {a.key} block {b['n']} for {a.session or br}\n\nBRANCH: {br}\nPROMPT (paste as the pane's first message):\n{prompt}"); return 0
    if a.cmd == "release":
        def fn(c):
            c["claims"].pop(a.key, None)
            c.setdefault("history", []).append({"stream": a.key, "event": "release",
                                                "at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")})
        with_claims(a.claims, fn); print(f"released {a.key}"); return 0
    if a.cmd == "gate":
        if a.name not in data.get("gates", {}):
            print(f"no gate {a.name}; known: {', '.join(data.get('gates', {}))}", file=sys.stderr); return 2
        data["gates"][a.name]["met"] = a.value == "met"
        save_streams(a.repo, data); print(f"gate {a.name} {a.value}"); return 0
    if a.cmd == "render":
        files = render(a.repo, data, rows)
        stale = []
        for rel, txt in files.items():
            p = os.path.join(a.repo, rel)
            try:
                with open(p) as fh:
                    cur = fh.read()
            except FileNotFoundError:
                cur = None
            if cur != txt:
                stale.append(rel)
                if not a.check:
                    with open(p, "w") as f:
                        f.write(txt)
        if a.check:
            if stale:
                print("STREAMS: stale: " + ", ".join(stale) + " (run python3 tools/streams.py render)"); return 1
            print("STREAMS: views current"); return 0
        print(f"wrote {len(stale)} of {len(files)} views")
        return 0
    if a.cmd == "validate":
        errs = []
        seen = {}
        lane_keys = set()
        for s in data["streams"]:
            if s.get("gate", "now") not in ("now",) and s.get("gate") not in data.get("gates", {}):
                errs.append(f"{s['key']}: unknown gate {s.get('gate')}")
            for b, ln in iter_lanes(s):
                if ln["key"] in lane_keys:
                    errs.append(f"lane key {ln['key']} twice")
                lane_keys.add(ln["key"])
                if not 1 <= len(ln["ids"]) <= 6:
                    errs.append(f"{ln['key']}: {len(ln['ids'])} rows (1 to 6)")
                if len(ln.get("checks", [])) > 5:
                    errs.append(f"{ln['key']}: more than 5 checks")
                for i in ln["ids"]:
                    if i not in rows:
                        errs.append(f"{ln['key']}: {i} not in BACKLOG.md")
                    if i in seen:
                        errs.append(f"{i} in {seen[i]} and {ln['key']}")
                    seen[i] = ln["key"]
        for e in data.get("excluded", []):
            if e["id"] in seen:
                errs.append(f"{e['id']} excluded and in lane {seen[e['id']]}")
        for e in errs:
            print("STREAMS: " + e)
        print(f"STREAMS: {'FAIL' if errs else 'PASS'} ({len(data['streams'])} streams, {len(lane_keys)} lanes, {len(seen)} rows)")
        return 1 if errs else 0
    return 2


if __name__ == "__main__":
    sys.exit(main())
