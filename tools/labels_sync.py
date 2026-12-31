#!/usr/bin/env python3
"""Make the repository's labels equal .github/labels.yml, with the gh CLI. Stdlib only.

Lane 872 (E3). Source: docs/plans/ENGINEERING_SYSTEM.md section 1.3.

It reads the file with tools/labels_check.py and refuses to run if the check finds a problem. Then, in order:
  gh label edit OLD --name NEW       for an entry with 'was: OLD', when OLD exists and NEW does not
  gh label create NAME --color HEX --description TEXT --force      for every entry (creates or updates)
  gh label delete NAME --yes         for every existing label that is not in the file

Usage:
  python3 tools/labels_sync.py --dry-run                   print the create commands, run nothing
  python3 tools/labels_sync.py --dry-run --existing FILE   also print the renames and deletes; FILE is the
                                                           output of: gh label list --json name --limit 1000
  python3 tools/labels_sync.py --repo OWNER/REPO ...       target a specific GitHub repository
  python3 tools/labels_sync.py                             list the labels with gh, then run the commands
  python3 tools/labels_sync.py --file PATH ...             another labels file
--dry-run starts no process, so without --existing it cannot know the existing labels.
Exit: 0 done, 1 the labels file has problems or a gh command failed, 2 usage error or unreadable file.
"""
import argparse
import json
import os
import re
import shlex
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import labels_check  # noqa: E402

LIST_CMD = ["gh", "label", "list", "--json", "name", "--limit", "1000"]
REPO_RE = re.compile(r"^(?:[A-Za-z0-9._-]+/)?[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$")


def names_from_json(data):
    """Names from a JSON list of strings or of {"name": ...} objects."""
    if not isinstance(data, list):
        raise ValueError("expected a JSON list of names or of {\"name\": ...} objects")
    out = []
    for item in data:
        if isinstance(item, str):
            name = item
        elif isinstance(item, dict) and isinstance(item.get("name"), str):
            name = item["name"]
        else:
            raise ValueError("expected a JSON list of names or of {\"name\": ...} objects")
        if not name or not name.strip():
            raise ValueError("label name in existing JSON must be a non-empty string")
        out.append(name)
    return out


def plan(entries, existing, repo=None):
    """argv lists to run, in order. existing is None (unknown) or a list of remote names."""
    repo_args = ["--repo", repo] if repo else []
    creates = [["gh", "label", "create", e["name"], "--color", e["color"],
                "--description", e["description"], "--force"] + repo_args for e in entries]
    if existing is None:
        return creates
    remote = {n.casefold(): n for n in existing}          # GitHub compares label names without case
    wanted = {e["name"].casefold() for e in entries}
    renames, renamed = [], set()
    for e in entries:
        old = e.get("was")
        if old and old.casefold() in remote and e["name"].casefold() not in remote:
            renames.append(["gh", "label", "edit", remote[old.casefold()], "--name", e["name"]] + repo_args)
            renamed.add(old.casefold())
    deletes = [["gh", "label", "delete", remote[k], "--yes"] + repo_args
               for k in sorted(remote) if k not in wanted and k not in renamed]
    return renames + creates + deletes


def main(argv=None):
    ap = argparse.ArgumentParser(prog="labels_sync.py",
                                 description="Make the repository labels equal .github/labels.yml (section 1.3).")
    ap.add_argument("--file", metavar="PATH", default=labels_check.DEFAULT_PATH)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--existing", metavar="FILE", default=None)
    ap.add_argument("--repo", metavar="[HOST/]OWNER/REPO", default=None)
    args = ap.parse_args(argv)
    if args.existing and not args.dry_run:
        ap.error("--existing is only for --dry-run (a live run lists the labels with gh)")
    if args.repo is not None and not REPO_RE.fullmatch(args.repo):
        ap.error("--repo must be OWNER/REPO or HOST/OWNER/REPO")
    try:
        text = labels_check.read_text(args.file)
    except (OSError, UnicodeDecodeError) as err:
        print("labels_sync: cannot read %s: %s" % (args.file, err), file=sys.stderr)
        return 2
    problems = labels_check.check(text)
    if problems:
        for p in problems:
            print("labels_check: " + p)
        print("labels_sync: refused, the labels file has %d problems" % len(problems))
        return 1
    entries = labels_check.parse(text)[0]
    if args.dry_run:
        existing = None
        if args.existing:
            try:
                with open(args.existing, encoding="utf-8") as fh:
                    existing = names_from_json(json.load(fh))
            except (OSError, ValueError) as err:
                print("labels_sync: cannot use --existing FILE: %s" % err, file=sys.stderr)
                return 2
        for cmd in plan(entries, existing, repo=args.repo):
            print(shlex.join(cmd))
        if existing is None:
            print("# dry-run: no --existing file, so renames and deletes are not computed")
        return 0
    try:
        list_cmd = LIST_CMD + (["--repo", args.repo] if args.repo else [])
        out = subprocess.run(list_cmd, check=True, capture_output=True, text=True).stdout
        existing = names_from_json(json.loads(out))
        for cmd in plan(entries, existing, repo=args.repo):
            print(shlex.join(cmd), flush=True)
            subprocess.run(cmd, check=True)
    except (subprocess.CalledProcessError, OSError, ValueError) as err:
        print("labels_sync: failed: %s" % err, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
