#!/usr/bin/env python3
"""One-way export of BACKLOG.md rows to GitHub Issues via gh CLI. Stdlib only.

Source: docs/plans/ENGINEERING_SYSTEM.md section 2.3 and row E6.
Default mode is --dry-run (plans writes without executing any gh write calls).

Usage:
  python3 tools/backlog_export.py                         dry-run on BACKLOG.md
  python3 tools/backlog_export.py --dry-run --existing F  dry-run against existing issues JSON
  python3 tools/backlog_export.py --apply                 list live issues and apply <= 100 writes
  python3 tools/backlog_export.py --emit-state F          write resulting issue snapshot JSON
  python3 tools/backlog_export.py --repo OWNER/REPO       target GitHub repository
  python3 tools/backlog_export.py --train T70             train name for close comments
  python3 tools/backlog_export.py --max-writes N          cap writes (0..100, default 100)
  python3 tools/backlog_export.py --json                  emit machine-readable plan JSON

Exit: 0 success, 1 privacy abort or gh failure, 2 usage error or unreadable input.
"""
import argparse
import json
import os
import re
import shlex
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
import backlog_check as bc  # noqa: E402

MAX_WRITES_HARD = 100
TITLE_ITEM_CAP = 100
REPO_RE = re.compile(r"^(?:[A-Za-z0-9._-]+/)?[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$")
MARKER_RE = re.compile(r"<!--\s*backlog:(B-\d+)\s*-->")
EXPORT_TOKEN_RE = re.compile(r"(?:^|\s)export:(?:\S+)?")
GFI_TOKEN_RE = re.compile(r"(?:^|\s)export:gfi(?:\s|$)")

# Same scan classes as tools/publish_audit.sh (written so this file itself has 0 findings).
PRIVACY_PATTERNS = (
    ("EMAIL", re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")),
    ("IPV4", re.compile(r"\b(?!127\.0\.0\.1\b|0\.0\.0\.0\b)(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b")),
    ("HOST", re.compile(r"/home/[a-z]|/Users/[A-Za-z0-9_]|C:\\Users\\|\.[l]an\b|\.[i]nternal\b")),
    ("KEY", re.compile(
        r"-----BEGIN [A-Z ]*(PRIVATE|PUBLIC) KEY"
        r"|AKIA[0-9A-Z]{16}"
        r"|ghp_[A-Za-z0-9]{20,}"
        r"|xox[baprs]-[A-Za-z0-9-]{10,}"
        r"|sk-[A-Za-z0-9]{20,}"
        r"|(?:api[_-]?key|secret|token|passwd|password)\s*[:=]\s*['\"][^'\" ]{8,}"
    )),
)


def default_root():
    return os.path.dirname(HERE)


def row_line_numbers(text):
    """Map backlog ID -> 1-based line number in BACKLOG.md."""
    lines = {}
    for lineno, ln in enumerate(text.splitlines(), 1):
        m = bc.ROW.match(ln)
        if m and m.group(1) not in lines:
            lines[m.group(1)] = lineno
    return lines


def load_allowlist(root):
    path = os.path.join(root, "tools", "publish_audit.allow")
    if not os.path.isfile(path):
        return []
    patterns = []
    with open(path, encoding="utf-8") as fh:
        for raw in fh:
            ln = raw.rstrip("\r\n")
            if not ln.strip() or ln.lstrip().startswith("#"):
                continue
            try:
                patterns.append(re.compile(ln))
            except re.error:
                continue
    return patterns


def load_terms(terms_path):
    if not terms_path:
        return []
    try:
        with open(terms_path, encoding="utf-8") as fh:
            content = fh.read()
    except OSError as err:
        raise ValueError(f"cannot read PUBLISH_AUDIT_TERMS file {terms_path}: {err}") from err
    terms = []
    for raw in content.replace("\r", "").splitlines():
        t = raw.strip()
        if not t or t.startswith("#"):
            continue
        terms.append(t)
    return terms


def check_privacy(rows, line_map, allow_patterns, terms):
    """Return list of human-readable privacy findings (without leaking private terms)."""
    findings = []
    lowered_terms = [t.casefold() for t in terms]
    for row in rows:
        bid = row[0]
        lineno = line_map.get(bid, 1)
        fields = (("item", row[1]), ("source", row[2]), ("note", row[8]))
        for field_name, val in fields:
            if not val:
                continue
            audit_line = f"BACKLOG.md:{lineno}:{val}"
            for cls, pat in PRIVACY_PATTERNS:
                if pat.search(val):
                    if any(ap.search(audit_line) for ap in allow_patterns):
                        continue
                    findings.append(f"{cls} hit in {bid} ({field_name})")
            if lowered_terms:
                val_cf = val.casefold()
                if any(term in val_cf for term in lowered_terms):
                    findings.append(f"TERMS hit in {bid} ({field_name})")
    return findings


def normalize_existing(data):
    """Validate and normalize existing issue objects; return (issues_list, by_bid_dict)."""
    if not isinstance(data, list):
        raise ValueError("existing issues JSON must be a list")
    normalized = []
    by_bid = {}
    for idx, raw in enumerate(data):
        if not isinstance(raw, dict):
            raise ValueError(f"existing issue at index {idx} must be an object")
        num = raw.get("number")
        if not isinstance(num, int) or isinstance(num, bool) or num <= 0:
            raise ValueError(f"existing issue at index {idx} has invalid 'number'")
        title = raw.get("title")
        body = raw.get("body")
        state = raw.get("state")
        labels_raw = raw.get("labels", [])
        if not isinstance(title, str) or not isinstance(body, str) or not isinstance(state, str):
            raise ValueError(f"existing issue #{num} must have string title, body, state")
        st_low = state.lower()
        if st_low not in ("open", "closed"):
            raise ValueError(f"existing issue #{num} has invalid state {state!r}")
        if not isinstance(labels_raw, list):
            raise ValueError(f"existing issue #{num} labels must be a list")
        labels = []
        for lb in labels_raw:
            if isinstance(lb, str):
                labels.append(lb)
            elif isinstance(lb, dict) and isinstance(lb.get("name"), str):
                labels.append(lb["name"])
            else:
                raise ValueError(f"existing issue #{num} has invalid label entry")
        issue = {
            "number": num,
            "title": title,
            "body": body,
            "state": st_low,
            "labels": sorted(set(labels)),
        }
        normalized.append(issue)
        m = MARKER_RE.search(body)
        if m:
            bid = m.group(1)
            prev = by_bid.get(bid)
            if prev is None:
                by_bid[bid] = issue
            elif prev["state"] == "closed" and issue["state"] == "open":
                by_bid[bid] = issue
            elif prev["state"] == issue["state"] and issue["number"] < prev["number"]:
                by_bid[bid] = issue
    return normalized, by_bid


def format_title(bid, item):
    return f"[{bid}] {item[:TITLE_ITEM_CAP]}"


def format_body(row):
    bid, item, source, sev, state, stream, cat, pri, note = row
    lines = [
        item,
        "",
        f"- **Backlog ID:** {bid}",
        f"- **Source:** {source}",
        f"- **Severity:** {sev}",
        f"- **Stream:** {stream}",
        f"- **Category:** {cat}",
        f"- **Priority:** {pri}",
        f"- **State:** {state}",
    ]
    if note:
        lines.append(f"- **Note:** {note}")
    lines.append("")
    lines.append(f"<!-- backlog:{bid} -->")
    return "\n".join(lines)


def compute_labels(row):
    _bid, _item, _source, sev, state, _stream, cat, pri, note = row
    sw = bc.state_word(state)
    labels = ["backlog", f"area:{cat}", pri]

    if cat == "checker-soundness":
        labels.append("type:soundness")
    elif sev == "high":
        labels.append("type:bug")
    elif cat == "docs-process":
        labels.append("type:docs")
    elif cat == "testing":
        labels.append("type:test")
    elif cat in ("benchmarks", "profiling", "measurement-method"):
        labels.append("type:perf")
    elif cat == "tooling-devex":
        labels.append("type:chore")
    else:
        labels.append("type:feature")

    if sw == "parked":
        labels.append("status:parked")
    elif cat == "owner-decision":
        labels.append("status:needs-owner-decision")
    elif sw == "scheduled":
        labels.append("status:in-lane")
    else:
        labels.append("status:ready")

    if GFI_TOKEN_RE.search(note):
        labels.append("good first issue")

    return sorted(set(labels))


def select_candidates(rows, by_bid):
    """Return candidate rows in file order: active P0/P1/export: rows + matched done/rejected/parked rows."""
    candidates = []
    for row in rows:
        bid, _item, _source, _sev, state, _stream, _cat, pri, note = row
        sw = bc.state_word(state)
        if sw in ("open", "scheduled"):
            if pri in ("P0", "P1") or EXPORT_TOKEN_RE.search(note):
                candidates.append(row)
        elif sw in ("done", "rejected", "parked"):
            if bid in by_bid:
                candidates.append(row)
    return candidates


def close_comment(bid, train):
    if train:
        return f"Closed: row {bid} marked done in BACKLOG.md (train {train})."
    return f"Closed: row {bid} marked done in BACKLOG.md."


def plan_ops(candidates, by_bid, train=None):
    """Compute write operations for candidate rows."""
    ops = []
    for row in candidates:
        bid, item, _source, _sev, state, _stream, _cat, _pri, _note = row
        sw = bc.state_word(state)
        ex = by_bid.get(bid)

        if sw in ("open", "scheduled"):
            title = format_title(bid, item)
            body = format_body(row)
            labels = compute_labels(row)
            if ex is None:
                ops.append({
                    "action": "create",
                    "id": bid,
                    "title": title,
                    "body": body,
                    "labels": labels,
                    "write_cost": 1,
                })
            else:
                ex_labels = set(ex["labels"])
                target_labels = set(labels)
                need_reopen = ex["state"] != "open"
                need_edit = (
                    ex["title"] != title
                    or ex["body"] != body
                    or ex_labels != target_labels
                )
                if not need_reopen and not need_edit:
                    continue
                ops.append({
                    "action": "update",
                    "id": bid,
                    "number": ex["number"],
                    "reopen": need_reopen,
                    "edit": need_edit,
                    "title": title,
                    "body": body,
                    "labels": labels,
                    "add_labels": sorted(target_labels - ex_labels),
                    "remove_labels": sorted(ex_labels - target_labels),
                    "title_changed": ex["title"] != title,
                    "body_changed": ex["body"] != body,
                    "write_cost": (1 if need_reopen else 0) + (1 if need_edit else 0),
                })
        elif sw == "done" and ex is not None:
            if ex["state"] == "open":
                ops.append({
                    "action": "close",
                    "id": bid,
                    "number": ex["number"],
                    "comment": close_comment(bid, train),
                    "write_cost": 1,
                })
        elif sw == "rejected" and ex is not None:
            if ex["state"] == "open":
                ops.append({
                    "action": "close_not_planned",
                    "id": bid,
                    "number": ex["number"],
                    "reason": "not planned",
                    "write_cost": 1,
                })
        elif sw == "parked" and ex is not None:
            if ex["state"] == "open":
                title = format_title(bid, item)
                body = format_body(row)
                labels = compute_labels(row)
                ex_labels = set(ex["labels"])
                target_labels = set(labels)
                if ex["title"] == title and ex["body"] == body and ex_labels == target_labels:
                    continue
                ops.append({
                    "action": "update",
                    "id": bid,
                    "number": ex["number"],
                    "reopen": False,
                    "edit": True,
                    "title": title,
                    "body": body,
                    "labels": labels,
                    "add_labels": sorted(target_labels - ex_labels),
                    "remove_labels": sorted(ex_labels - target_labels),
                    "title_changed": ex["title"] != title,
                    "body_changed": ex["body"] != body,
                    "write_cost": 1,
                })
    return ops


def cap_ops(ops, max_writes):
    """Enforce hard write budget <= max_writes. Returns (kept_ops, total_write_cost, capped_from)."""
    kept = []
    used = 0
    total_cost = sum(op["write_cost"] for op in ops)
    for op in ops:
        cost = op["write_cost"]
        if used + cost > max_writes:
            return kept, used, total_cost
        kept.append(op)
        used += cost
    return kept, used, None


def gh_commands_for_op(op, repo=None):
    repo_args = ["--repo", repo] if repo else []
    action = op["action"]
    if action == "create":
        cmd = ["gh", "issue", "create", "--title", op["title"], "--body", op["body"]]
        for lb in op["labels"]:
            cmd.extend(["--label", lb])
        return [cmd + repo_args]
    if action == "update":
        cmds = []
        num = str(op["number"])
        if op.get("reopen"):
            cmds.append(["gh", "issue", "reopen", num] + repo_args)
        if op.get("edit", True):
            cmd = ["gh", "issue", "edit", num]
            if op.get("title_changed", True):
                cmd.extend(["--title", op["title"]])
            if op.get("body_changed", True):
                cmd.extend(["--body", op["body"]])
            for lb in op.get("add_labels", []):
                cmd.extend(["--add-label", lb])
            for lb in op.get("remove_labels", []):
                cmd.extend(["--remove-label", lb])
            cmds.append(cmd + repo_args)
        return cmds
    if action == "close":
        return [["gh", "issue", "close", str(op["number"]), "--comment", op["comment"]] + repo_args]
    if action == "close_not_planned":
        return [["gh", "issue", "close", str(op["number"]), "--reason", op["reason"]] + repo_args]
    raise ValueError(f"unknown action: {action}")


def simulate_state(existing_issues, ops, created_numbers=None):
    """Apply planned ops to a copy of existing_issues for --emit-state."""
    by_num = {
        iss["number"]: {
            "number": iss["number"],
            "title": iss["title"],
            "body": iss["body"],
            "state": iss["state"],
            "labels": list(iss["labels"]),
        }
        for iss in existing_issues
    }
    next_num = max(by_num.keys(), default=0) + 1
    created_numbers = created_numbers or {}

    for op in ops:
        act = op["action"]
        if act == "create":
            num = created_numbers.get(op["id"])
            if num is None or num in by_num:
                while next_num in by_num:
                    next_num += 1
                num = next_num
                next_num += 1
            by_num[num] = {
                "number": num,
                "title": op["title"],
                "body": op["body"],
                "state": "open",
                "labels": sorted(set(op["labels"])),
            }
        elif act == "update":
            iss = by_num[op["number"]]
            iss["state"] = "open"
            iss["title"] = op["title"]
            iss["body"] = op["body"]
            iss["labels"] = sorted(set(op["labels"]))
        elif act in ("close", "close_not_planned"):
            by_num[op["number"]]["state"] = "closed"

    return [by_num[k] for k in sorted(by_num)]


def fetch_existing_live(repo=None):
    cmd = ["gh", "issue", "list", "--state", "all", "--limit", "1000",
           "--json", "number,title,body,state,labels"]
    if repo:
        cmd.extend(["--repo", repo])
    res = subprocess.run(cmd, check=True, capture_output=True, text=True)
    return json.loads(res.stdout)


def format_op_line(op):
    act = op["action"]
    bid = op["id"]
    if act == "create":
        return f"CREATE {bid} {op['title']} labels={','.join(op['labels'])}"
    if act == "update":
        return f"UPDATE #{op['number']} {bid} labels={','.join(op['labels'])}"
    if act == "close":
        return f"CLOSE #{op['number']} {bid} ({op['comment']})"
    if act == "close_not_planned":
        return f"CLOSE_NOT_PLANNED #{op['number']} {bid}"
    return f"{act.upper()} {bid}"


def build_parser():
    ap = argparse.ArgumentParser(
        prog="backlog_export.py",
        description="One-way export of BACKLOG.md rows to GitHub Issues (default: --dry-run).",
    )
    ap.add_argument("--dry-run", action="store_true", help="Plan writes without running gh writes (default)")
    ap.add_argument("--apply", action="store_true", help="Execute planned writes via gh CLI")
    ap.add_argument("--root", metavar="DIR", default=None, help="Repository root containing BACKLOG.md")
    ap.add_argument("--existing", metavar="FILE", default=None, help="JSON snapshot of existing GitHub issues")
    ap.add_argument("--emit-state", metavar="FILE", default=None, help="Write resulting issue snapshot JSON")
    ap.add_argument("--repo", metavar="[HOST/]OWNER/REPO", default=None, help="Target GitHub repository")
    ap.add_argument("--train", metavar="TEXT", default=None, help="Train name included in close comments")
    ap.add_argument("--max-writes", type=int, default=MAX_WRITES_HARD,
                    help=f"Maximum issue writes per run (0..{MAX_WRITES_HARD}, default {MAX_WRITES_HARD})")
    ap.add_argument("--json", action="store_true", help="Print plan summary as JSON")
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)

    if args.dry_run and args.apply:
        ap.error("cannot combine --dry-run and --apply")
    if args.max_writes < 0 or args.max_writes > MAX_WRITES_HARD:
        ap.error(f"--max-writes must be between 0 and {MAX_WRITES_HARD}")
    if args.repo is not None and not REPO_RE.fullmatch(args.repo):
        ap.error("--repo must be OWNER/REPO or HOST/OWNER/REPO")

    dry_run = not args.apply
    root = args.root or default_root()
    backlog_file = os.path.join(root, "BACKLOG.md")
    if not os.path.isfile(backlog_file):
        print(f"backlog_export: BACKLOG.md not found at {backlog_file}", file=sys.stderr)
        return 2
    try:
        with open(backlog_file, encoding="utf-8") as fh:
            backlog_text = fh.read()
    except OSError as err:
        print(f"backlog_export: cannot read {backlog_file}: {err}", file=sys.stderr)
        return 2

    rows = bc.parse(backlog_text)
    line_map = row_line_numbers(backlog_text)

    if args.existing is not None:
        try:
            with open(args.existing, encoding="utf-8") as fh:
                raw_existing = json.load(fh)
            existing_issues, by_bid = normalize_existing(raw_existing)
        except (OSError, ValueError) as err:
            print(f"backlog_export: cannot read --existing {args.existing}: {err}", file=sys.stderr)
            return 2
    elif dry_run:
        existing_issues, by_bid = [], {}
    else:
        try:
            raw_existing = fetch_existing_live(repo=args.repo)
            existing_issues, by_bid = normalize_existing(raw_existing)
        except (subprocess.CalledProcessError, OSError, ValueError) as err:
            print(f"backlog_export: failed to list GitHub issues: {err}", file=sys.stderr)
            return 1

    candidates = select_candidates(rows, by_bid)

    # Mandatory privacy gate BEFORE any write, plan output, or --emit-state.
    try:
        terms = load_terms(os.environ.get("PUBLISH_AUDIT_TERMS"))
    except ValueError as err:
        print(f"backlog_export: {err}", file=sys.stderr)
        return 2
    allow_patterns = load_allowlist(root)
    privacy_hits = check_privacy(candidates, line_map, allow_patterns, terms)
    if privacy_hits:
        for hit in privacy_hits:
            print(f"backlog_export: privacy abort: {hit}", file=sys.stderr)
        return 1

    all_ops = plan_ops(candidates, by_bid, train=args.train)
    ops, writes_planned, capped_from = cap_ops(all_ops, args.max_writes)
    if capped_from is not None:
        print(
            f"backlog_export: WARNING: capped at {args.max_writes} writes ({capped_from} pending)",
            file=sys.stderr,
        )

    created_numbers = {}
    if not dry_run:
        for op in ops:
            for cmd in gh_commands_for_op(op, repo=args.repo):
                print(shlex.join(cmd), flush=True)
                try:
                    res = subprocess.run(cmd, check=True, capture_output=True, text=True)
                except (subprocess.CalledProcessError, OSError) as err:
                    print(f"backlog_export: gh failed for {op['id']}: {err}", file=sys.stderr)
                    return 1
                if op["action"] == "create":
                    m = re.search(r"/(\d+)\s*$", res.stdout or "")
                    if m:
                        created_numbers[op["id"]] = int(m.group(1))

    if args.emit_state is not None:
        new_state = simulate_state(existing_issues, ops, created_numbers=created_numbers)
        try:
            parent = os.path.dirname(os.path.abspath(args.emit_state))
            if parent:
                os.makedirs(parent, exist_ok=True)
            with open(args.emit_state, "w", encoding="utf-8") as fh:
                json.dump(new_state, fh, indent=2)
                fh.write("\n")
        except OSError as err:
            print(f"backlog_export: cannot write --emit-state {args.emit_state}: {err}", file=sys.stderr)
            return 2

    counts = {"create": 0, "update": 0, "close": 0, "close_not_planned": 0}
    for op in ops:
        counts[op["action"]] += 1

    if args.json:
        payload = {
            "dry_run": dry_run,
            "total_rows": len(rows),
            "candidate_rows": len(candidates),
            "writes": writes_planned,
            "capped_from": capped_from,
            "counts": counts,
            "ops": ops,
        }
        print(json.dumps(payload, indent=2))
    else:
        for op in ops:
            print(format_op_line(op))
        mode = "dry-run" if dry_run else "apply"
        print(
            f"backlog_export ({mode}): {len(candidates)} candidate rows, "
            f"{writes_planned} writes "
            f"(create={counts['create']}, update={counts['update']}, "
            f"close={counts['close']}, close_not_planned={counts['close_not_planned']})"
        )

    return 0


if __name__ == "__main__":
    sys.exit(main())
