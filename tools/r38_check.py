#!/usr/bin/env python3
"""R38 acceptance checker (B-878, PLAN_PERF_V1 R38, DECISIONS 117.209).

No tuning step is accepted whose predicted counter in `caiman-stats/1` did not move in the
predicted direction; a flat counter while instructions fall means the model was wrong.

Usage:
  python3 tools/r38_check.py step --counter NAME --expect down|up --before A.json --after B.json [--min-change K] [--instr-before X --instr-after Y]
  python3 tools/r38_check.py items [--predictions FILE]

Exit codes:
  0  predicted counter moved (or 0 tuning steps / all accepted items passed)
  1  REJECT: predicted counter did not move in the predicted direction
  2  usage, missing file, bad schema, or missing/invalid counter
"""
import argparse
import json
import os
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_PREDICTIONS = os.path.join(REPO_ROOT, "bench", "primitives", "predictions.json")


class DataError(Exception):
    """Missing file, invalid JSON/schema, or missing/non-integer counter (exit 2)."""


def load_stats_record(path):
    try:
        with open(path, encoding="utf-8") as fh:
            raw = fh.read().strip()
    except OSError as exc:
        raise DataError(f"cannot read stats record {path!r}: {exc}") from exc
    if not raw:
        raise DataError(f"empty stats record {path!r}")
    try:
        obj = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise DataError(f"invalid JSON in {path!r}: {exc}") from exc
    if not isinstance(obj, dict):
        raise DataError(f"stats record {path!r} is not a JSON object")
    if obj.get("schema") != "caiman-stats/1":
        raise DataError(f"stats record {path!r} has schema {obj.get('schema')!r}, expected 'caiman-stats/1'")
    return obj


def get_counter(rec, name, path):
    if name not in rec:
        raise DataError(f"missing counter {name!r} in {path!r}")
    val = rec[name]
    if isinstance(val, bool) or not isinstance(val, int):
        raise DataError(f"counter {name!r} in {path!r} is not an integer: {val!r}")
    return val


def check_step(counter, expect, before_path, after_path, min_change=1, instr_before=None, instr_after=None):
    if expect not in ("up", "down"):
        raise DataError(f"invalid expect direction {expect!r}; use 'up' or 'down'")
    if isinstance(min_change, bool) or not isinstance(min_change, int) or min_change < 1:
        raise DataError(f"--min-change must be an integer >= 1, got {min_change!r}")
    if (instr_before is None) != (instr_after is None):
        raise DataError("--instr-before and --instr-after must be provided together")

    before_rec = load_stats_record(before_path)
    after_rec = load_stats_record(after_path)
    b_val = get_counter(before_rec, counter, before_path)
    a_val = get_counter(after_rec, counter, after_path)

    delta = a_val - b_val
    moved = (delta <= -min_change) if expect == "down" else (delta >= min_change)
    if moved:
        return 0, f"ACCEPT: R38, {counter} moved {expect} ({b_val} -> {a_val}, delta={delta}, min_change={min_change})"

    lines = [
        f"REJECT: R38, the predicted counter did not move ({counter}: {b_val} -> {a_val}, expected {expect} by >= {min_change})"
    ]
    if instr_before is not None and instr_after is not None and a_val == b_val and instr_after < instr_before:
        lines.append(
            f"MODEL WRONG: instructions fell ({instr_before} -> {instr_after}) while {counter} stayed flat ({b_val})"
        )
    return 1, "\n".join(lines)


def _resolve_path(path, base_dir):
    if os.path.exists(path):
        return path
    cand = os.path.join(base_dir, path)
    if os.path.exists(cand):
        return cand
    cand_repo = os.path.join(REPO_ROOT, path)
    if os.path.exists(cand_repo):
        return cand_repo
    return path


def cmd_items(predictions_path):
    try:
        with open(predictions_path, encoding="utf-8") as fh:
            data = json.load(fh)
    except (OSError, json.JSONDecodeError) as exc:
        print(f"r38_check: cannot read predictions file {predictions_path!r}: {exc}", file=sys.stderr)
        return 2
    if not isinstance(data, dict) or not isinstance(data.get("items"), list):
        print(f"r38_check: {predictions_path!r} must be a JSON object with an 'items' list", file=sys.stderr)
        return 2

    base_dir = os.path.dirname(os.path.abspath(predictions_path))
    steps = [it for it in data["items"] if isinstance(it, dict) and it.get("step") is not None]
    if not steps:
        print("0 tuning steps")
        return 0

    failed = 0
    for it in steps:
        item_id = it.get("id", "<unknown>")
        step = it["step"]
        if not isinstance(step, dict):
            print(f"r38_check: item {item_id} has non-object 'step'", file=sys.stderr)
            return 2
        if not step.get("accepted"):
            continue
        for req in ("counter", "expect", "before", "after"):
            if req not in step:
                print(f"r38_check: item {item_id} step missing {req!r}", file=sys.stderr)
                return 2
        before_p = _resolve_path(step["before"], base_dir)
        after_p = _resolve_path(step["after"], base_dir)
        try:
            rc, msg = check_step(
                step["counter"],
                step["expect"],
                before_p,
                after_p,
                min_change=step.get("min_change", 1),
                instr_before=step.get("instr_before"),
                instr_after=step.get("instr_after"),
            )
        except DataError as exc:
            print(f"r38_check: item {item_id}: {exc}", file=sys.stderr)
            return 2
        if rc != 0:
            print(f"item {item_id}: {msg}")
            failed += 1

    print(f"{len(steps)} tuning steps checked, {failed} failed")
    return 1 if failed else 0


def build_parser():
    ap = argparse.ArgumentParser(description="Check R38 counter-movement rule against caiman-stats/1 records.")
    sub = ap.add_subparsers(dest="cmd", required=True)

    sp = sub.add_parser("step", help="Check one tuning step against before/after caiman-stats/1 JSON files.")
    sp.add_argument("--counter", required=True, help="Counter key in caiman-stats/1 record")
    sp.add_argument("--expect", required=True, choices=("up", "down"), help="Predicted direction")
    sp.add_argument("--before", required=True, help="Path to before caiman-stats/1 JSON record")
    sp.add_argument("--after", required=True, help="Path to after caiman-stats/1 JSON record")
    sp.add_argument("--min-change", type=int, default=1, help="Minimum absolute counter change (default: 1)")
    sp.add_argument("--instr-before", type=int, default=None, help="Optional instruction count before step")
    sp.add_argument("--instr-after", type=int, default=None, help="Optional instruction count after step")

    ip = sub.add_parser("items", help="Check prediction items that carry a `step` record.")
    ip.add_argument("--predictions", default=DEFAULT_PREDICTIONS, help="Path to predictions.json")
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    if args.cmd == "step":
        try:
            rc, msg = check_step(
                args.counter,
                args.expect,
                args.before,
                args.after,
                min_change=args.min_change,
                instr_before=args.instr_before,
                instr_after=args.instr_after,
            )
        except DataError as exc:
            print(f"r38_check: {exc}", file=sys.stderr)
            return 2
        print(msg)
        return rc
    return cmd_items(args.predictions)


if __name__ == "__main__":
    sys.exit(main())
