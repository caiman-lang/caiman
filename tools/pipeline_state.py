#!/usr/bin/env python3
"""Read and write pipeline state files (the common envelope of docs/design/PIPELINE_OPERATING_MODEL.md section 4).

The operator persists stage results with this tool; no workflow reads or writes a state file. stdlib only.
Every write is atomic (temp file in the same directory, fsync, rename), keeps the previous file as <state>.bak, and is refused
when the result is not valid JSON or no longer has the envelope keys. Shape checks of the outputs themselves belong to
`python3 tools/pipeline_check.py --validate-state <state>`.
"""
import json
import os
import re
import shutil
import sys
import tempfile

KINDS = ("research", "plan", "pattern", "implement")
ENVELOPE = ("schema", "slug", "kind", "upstream", "stages", "outputs", "blocking", "flags")
SLUG = re.compile(r"[a-z0-9][a-z0-9-]*")
STAGE = re.compile(r"[a-z][a-z0-9_]*(-[0-9]{1,3})?")   # stage id, or <stage>-<n> for a repeating stage (the name the workflow logs, e.g. plan-1)
STATUS = ("running", "done", "partial", "failed")        # closed set; running is written at start and replaced when the stage returns
RUN_ID = re.compile(r"[A-Za-z0-9_.:-]{0,80}")

USAGE = """usage: pipeline_state.py <command> ...
  get <state> [dotted.path]                 print the whole state, or the value at a dotted path (list items by index: stages.0.name)
  init <state> --slug S --kind K [--upstream P]
                                            create a new envelope (refuses to overwrite, and refuses when <state>.bak exists: a re-init would reset
                                            the budget and spent counters); K is research|plan|pattern|implement. The only command that creates a state:
                                            every other command (get included) refuses a missing, empty, null or malformed state
  put-output <state> <stage> <json-file>    store the file's JSON object WHOLE under outputs.<stage> (replaces, never merges); for an implement state the
                                            snapshot may not lower control.spentUsd or change control.budgetUsd
  log-stage <state> <stage> <json-file>     append the stage entry, or update it by name (new fields overwrite old ones);
                                            name defaults to <stage> (a repeating stage uses <stage>-<n>, the name the workflow logs), run_id to null,
                                            started_note to "", status is required and one of running|done|partial|failed;
                                            a finished entry also replaces a `running` entry of the bare stage name (never two entries for one run)
  close-stale <state>                       mark every `running` entry failed (note "closed stale"); the operator runs it only after checking that
                                            no run id of those entries is alive (start procedure, SKILL.md section 3)
  set-lane <state> <lane> <field> <value>   not supported for implement states (see the error text)
  usage                                     print this text
  --self-test                               run the tool's own tests on a scratch directory
exit codes: 0 ok, 1 refused or failed (one line on stderr), 2 bad command line"""


class Refuse(Exception):
    pass


def load(path):
    try:
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
    except FileNotFoundError:
        raise Refuse("%s does not exist (only `init` creates a state; a missing state is never an empty default)" % path)
    except json.JSONDecodeError as e:
        raise Refuse("%s is empty or not valid JSON: %s (never treated as an empty state)" % (path, e))
    if not isinstance(data, dict) or not data:
        raise Refuse("%s: top level must be a non-empty object (a null or empty state is refused)" % path)
    miss = [k for k in ENVELOPE if k not in data]
    if miss:
        raise Refuse("%s: not a pipeline state (missing envelope keys: %s)" % (path, ", ".join(miss)))
    if data["schema"] != 1 or data["kind"] not in KINDS or not (isinstance(data["slug"], str) and SLUG.fullmatch(data["slug"])):
        raise Refuse("%s: schema must be 1, kind one of %s and slug a plain slug" % (path, "|".join(KINDS)))
    if not isinstance(data["stages"], list) or not isinstance(data["outputs"], dict) or not isinstance(data["blocking"], list) or not isinstance(data["flags"], list):
        raise Refuse("%s: stages/blocking/flags must be lists and outputs an object (null or malformed members are refused)" % path)
    return data


def load_obj(path, what):
    try:
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
    except FileNotFoundError:
        raise Refuse("%s does not exist" % path)
    except json.JSONDecodeError as e:
        raise Refuse("%s is not valid JSON: %s" % (path, e))
    if not isinstance(data, dict):
        raise Refuse("%s: %s must be a JSON object" % (path, what))
    return data


def write_atomic(path, data):
    """Serialise, re-parse (refuse anything that is not valid JSON), keep .bak, replace atomically."""
    try:
        text = json.dumps(data, indent=2, ensure_ascii=False, allow_nan=False) + "\n"
        back = json.loads(text)
    except (TypeError, ValueError) as e:
        raise Refuse("refusing to write invalid JSON: %s" % e)
    if back != data:
        raise Refuse("refusing to write: the data does not survive a JSON round trip")
    miss = [k for k in ENVELOPE if k not in back]
    if miss:
        raise Refuse("refusing to write: envelope keys missing: %s" % ", ".join(miss))
    d = os.path.dirname(os.path.abspath(path))
    os.makedirs(d, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".tmp-", suffix=".json", dir=d)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())
        if os.path.exists(path):
            shutil.copy2(path, path + ".bak")
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def cmd_get(a):
    if len(a) not in (1, 2):
        raise SystemExit(usage_err("get <state> [dotted.path]"))
    node = load(a[0])
    if len(a) == 2:
        for part in [p for p in a[1].split(".") if p]:
            if isinstance(node, dict) and part in node:
                node = node[part]
            elif isinstance(node, list) and part.lstrip("-").isdigit() and -len(node) <= int(part) < len(node):
                node = node[int(part)]
            else:
                raise Refuse("path %s not found (stopped at %r)" % (a[1], part))
    print(json.dumps(node, indent=2, ensure_ascii=False))


def cmd_init(a):
    opts, pos = {}, []
    i = 0
    while i < len(a):
        if a[i] in ("--slug", "--kind", "--upstream") and i + 1 < len(a):
            opts[a[i]] = a[i + 1]
            i += 2
        else:
            pos.append(a[i])
            i += 1
    if len(pos) != 1 or "--slug" not in opts or "--kind" not in opts:
        raise SystemExit(usage_err("init <state> --slug S --kind K [--upstream P]"))
    if not SLUG.fullmatch(opts["--slug"]):
        raise Refuse("slug %r must match %s" % (opts["--slug"], SLUG.pattern))
    if opts["--kind"] not in KINDS:
        raise Refuse("kind %r must be one of %s" % (opts["--kind"], "|".join(KINDS)))
    if os.path.exists(pos[0]) or os.path.lexists(pos[0]):
        raise Refuse("%s already exists (init never overwrites)" % pos[0])
    if os.path.exists(pos[0] + ".bak"):
        raise Refuse("%s.bak exists: a state was here before, and a new init would reset its budget and spent counters. Restore the old state from the .bak, or have a human remove both files" % pos[0])
    write_atomic(pos[0], {"schema": 1, "slug": opts["--slug"], "kind": opts["--kind"], "upstream": opts.get("--upstream"),
                          "stages": [], "outputs": {}, "blocking": [], "flags": []})
    print("created %s" % pos[0])


def stage_name(s):
    if not STAGE.fullmatch(s):
        raise Refuse("stage %r must match %s (the stage id from the manifest)" % (s, STAGE.pattern))
    return s


def cmd_put_output(a):
    if len(a) != 3:
        raise SystemExit(usage_err("put-output <state> <stage> <json-file>"))
    st = load(a[0])
    obj = load_obj(a[2], "an output")
    if st["kind"] == "implement":
        check_budget_monotonic(st, obj)
    st["outputs"][stage_name(a[1])] = obj
    write_atomic(a[0], st)
    print("outputs.%s stored (%d keys)" % (a[1], len(obj)))


def _control(o):
    c = o.get("control") if isinstance(o, dict) else None
    return c if isinstance(c, dict) else {}


def check_budget_monotonic(st, new):
    """An implement snapshot may not lower the spent counter or change the total budget (a stale or reset snapshot would hand back spent money)."""
    nc = _control(new)
    old = [_control(o) for o in st["outputs"].values()]
    spent = [c["spentUsd"] for c in old if isinstance(c.get("spentUsd"), (int, float)) and not isinstance(c.get("spentUsd"), bool)]
    if spent and isinstance(nc.get("spentUsd"), (int, float)) and nc["spentUsd"] < max(spent):
        raise Refuse("refusing: control.spentUsd would drop from %s to %s (the budget cannot be reset by writing an older snapshot)" % (max(spent), nc["spentUsd"]))
    bud = [c["budgetUsd"] for c in old if isinstance(c.get("budgetUsd"), (int, float)) and not isinstance(c.get("budgetUsd"), bool)]
    if bud and "budgetUsd" in nc and nc["budgetUsd"] != bud[0] and nc["budgetUsd"] != max(bud):
        raise Refuse("refusing: control.budgetUsd would change from %s to %s (a human changes the total budget by editing the state deliberately)" % (bud[0], nc["budgetUsd"]))
    if bud and "budgetUsd" not in nc and "control" in new:
        raise Refuse("refusing: the snapshot's control has no budgetUsd")


def cmd_log_stage(a):
    if len(a) != 3:
        raise SystemExit(usage_err("log-stage <state> <stage> <json-file>"))
    st = load(a[0])
    stage_name(a[1])
    entry = load_obj(a[2], "a stage entry")
    name = entry.get("name", a[1])
    if not isinstance(name, str) or not name:
        raise Refuse("stage entry name must be a non-empty string")
    if entry.get("status") not in STATUS:
        raise Refuse("stage entry needs a status, one of %s" % "|".join(STATUS))
    if not STAGE.fullmatch(name):
        raise Refuse("stage entry name %r must match %s" % (name, STAGE.pattern))
    if "run_id" in entry and entry["run_id"] is not None and not (isinstance(entry["run_id"], str) and RUN_ID.fullmatch(entry["run_id"])):
        raise Refuse("run_id must match %s" % RUN_ID.pattern)
    entry["name"] = name
    if "tokens" in entry:
        entry["tokens"] = norm_tokens(entry["tokens"])
    if entry["status"] != "running":
        # the operator may have recorded running under the bare stage name; the finished entry replaces it
        bare = re.sub(r"-[0-9]+$", "", name)
        if bare != name:
            st["stages"] = [x for x in st["stages"] if not (isinstance(x, dict) and x.get("name") == bare and x.get("status") == "running")]
    for i, old in enumerate(st["stages"]):
        if isinstance(old, dict) and old.get("name") == name:
            merged = dict(old)
            merged.update(entry)
            st["stages"][i] = merged
            action = "updated"
            break
    else:
        entry.setdefault("run_id", None)
        entry.setdefault("tokens", 0)
        entry.setdefault("started_note", "")
        st["stages"].append(entry)
        action = "appended"
    write_atomic(a[0], st)
    print("stages: %s %s" % (action, name))


def cmd_close_stale(a):
    if len(a) != 1:
        raise SystemExit(usage_err("close-stale <state>"))
    st = load(a[0])
    n = 0
    for x in st["stages"]:
        if isinstance(x, dict) and x.get("status") == "running":
            x["status"] = "failed"
            x["started_note"] = (str(x.get("started_note") or "") + " [closed stale: the run did not return]").strip()[:300]
            n += 1
    write_atomic(a[0], st)
    print("closed %d stale running entr%s as failed" % (n, "y" if n == 1 else "ies"))


def norm_tokens(t):
    """tokens is a number or an object (per stage); anything else becomes 0 (the default), a numeric string becomes a number."""
    if isinstance(t, bool) or t is None:
        return 0
    if isinstance(t, (int, float, dict)):
        return t
    if isinstance(t, str):
        try:
            return float(t) if "." in t else int(t)
        except ValueError:
            return 0
    return 0


def cmd_set_lane(a):
    if len(a) != 4:
        raise SystemExit(usage_err("set-lane <state> <lane> <field> <value>"))
    st = load(a[0])
    if st["kind"] != "implement":
        raise Refuse("set-lane applies to implement states only (this one is kind %s)" % st["kind"])
    raise Refuse("set-lane is not supported: implement-wave.js infers lane states itself. Lane records live only inside the latest "
                 "snapshot (outputs.<mode> with the highest seq), which the workflow rewrites on every run; it moves planned -> launched "
                 "when the lane worktree exists and launched -> built when the lane log has an exit marker. Launch the lane and run the "
                 "next mode; persist results with put-output and log-stage only")


def usage_err(s):
    sys.stderr.write("usage: pipeline_state.py %s\n" % s)
    return 2


def main(argv):
    if not argv or argv[0] in ("usage", "-h", "--help"):
        print(USAGE)
        return 0 if argv else 2
    if argv[0] == "--self-test":
        return self_test()
    cmds = {"get": cmd_get, "init": cmd_init, "put-output": cmd_put_output, "log-stage": cmd_log_stage, "set-lane": cmd_set_lane, "close-stale": cmd_close_stale}
    if argv[0] not in cmds:
        sys.stderr.write("unknown command %r\n%s\n" % (argv[0], USAGE))
        return 2
    try:
        cmds[argv[0]](argv[1:])
    except Refuse as e:
        sys.stderr.write("pipeline_state: %s\n" % e)
        return 1
    except OSError as e:
        sys.stderr.write("pipeline_state: %s\n" % e)
        return 1
    return 0


def self_test():
    import contextlib
    import io
    bad = []

    def run(*a):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                rc = main(list(a))
            except SystemExit as e:
                rc = e.code
        return rc, out.getvalue(), err.getvalue()

    def expect(desc, cond):
        print(("ok   " if cond else "FAIL ") + desc)
        if not cond:
            bad.append(desc)
    with tempfile.TemporaryDirectory() as t:
        s, f = os.path.join(t, "s.json"), os.path.join(t, "o.json")
        expect("init creates", run("init", s, "--slug", "demo", "--kind", "plan", "--upstream", "docs/research/mechanisms/demo.state.json")[0] == 0)
        expect("init refuses to overwrite", run("init", s, "--slug", "demo", "--kind", "plan")[0] == 1)
        expect("init refuses a bad kind", run("init", os.path.join(t, "x.json"), "--slug", "demo", "--kind", "nope")[0] == 1)
        expect("get path", run("get", s, "slug")[1].strip() == '"demo"')
        json.dump({"b": [1, {"c": 2}], "a": 1}, open(f, "w"))
        expect("put-output stores whole", run("put-output", s, "sequence", f)[0] == 0 and load(s)["outputs"]["sequence"] == {"b": [1, {"c": 2}], "a": 1})
        json.dump({"z": 9}, open(f, "w"))
        run("put-output", s, "sequence", f)
        expect("put-output replaces, never merges", load(s)["outputs"]["sequence"] == {"z": 9})
        expect("get nested path", run("get", s, "outputs.sequence.z")[1].strip() == "9")
        expect("get missing path fails", run("get", s, "outputs.nope")[0] == 1)
        expect(".bak holds the previous file", os.path.exists(s + ".bak") and "sequence" in load(s + ".bak")["outputs"])
        open(f, "w").write("{not json")
        before = open(s).read()
        expect("put-output refuses invalid JSON input", run("put-output", s, "sequence", f)[0] == 1 and open(s).read() == before)
        json.dump([1], open(f, "w"))
        expect("put-output refuses a non-object", run("put-output", s, "sequence", f)[0] == 1)
        json.dump({"status": "running", "run_id": "r1"}, open(f, "w"))
        run("log-stage", s, "sequence", f)
        json.dump({"status": "done", "tokens": 5}, open(f, "w"))
        run("log-stage", s, "sequence", f)
        stg = load(s)["stages"]
        expect("log-stage updates by name", len(stg) == 1 and stg[0]["status"] == "done" and stg[0]["run_id"] == "r1" and stg[0]["tokens"] == 5)
        json.dump({"status": "running", "tokens": {"agents": 2, "output": 7}}, open(f, "w"))
        run("log-stage", s, "other", f)
        json.dump({"status": "running", "tokens": "oops"}, open(f, "w"))
        run("log-stage", s, "third", f)
        stg3 = load(s)["stages"]
        expect("log-stage keeps object tokens and normalises junk", stg3[-2]["tokens"] == {"agents": 2, "output": 7} and stg3[-1]["tokens"] == 0)
        json.dump({"name": "plan-1", "status": "done"}, open(f, "w"))
        run("log-stage", s, "plan", f)
        expect("log-stage appends a new name", [x["name"] for x in load(s)["stages"]][:4] == ["sequence", "other", "third", "plan-1"])
        json.dump({"name": "plan-2", "status": "running"}, open(f, "w"))
        run("log-stage", s, "plan-2", f)
        json.dump({"status": "done"}, open(f, "w"))
        expect("log-stage accepts <stage>-<n> as the stage argument", run("log-stage", s, "plan-2", f)[0] == 0 and load(s)["stages"][-1]["status"] == "done")
        json.dump({"name": "merge", "status": "running"}, open(f, "w"))
        run("log-stage", s, "merge", f)
        json.dump({"name": "merge-1", "status": "done"}, open(f, "w"))
        run("log-stage", s, "merge-1", f)
        expect("a finished merge-1 replaces the running bare entry", [x["name"] for x in load(s)["stages"]].count("merge") == 0)
        json.dump({"status": "ok"}, open(f, "w"))
        expect("log-stage refuses a status outside the closed set", run("log-stage", s, "sequence", f)[0] == 1)
        json.dump({"status": "done", "run_id": "r1; id"}, open(f, "w"))
        expect("log-stage refuses a run_id with shell characters", run("log-stage", s, "sequence", f)[0] == 1)
        json.dump({"name": "x y", "status": "done"}, open(f, "w"))
        expect("log-stage refuses a name with a space", run("log-stage", s, "sequence", f)[0] == 1)
        expect("log-stage refuses a stage argument with a path", run("log-stage", s, "../x", f)[0] == 1)
        json.dump({"status": "running", "run_id": "dead"}, open(f, "w"))
        run("log-stage", s, "stale", f)
        rc, out, _ = run("close-stale", s)
        expect("close-stale marks running entries failed", rc == 0 and all(x["status"] != "running" for x in load(s)["stages"]) and [x for x in load(s)["stages"] if x["name"] == "stale"][0]["status"] == "failed")
        json.dump({"status": 1}, open(f, "w"))
        expect("log-stage needs a status string", run("log-stage", s, "sequence", f)[0] == 1)
        expect("set-lane on a non-implement state refuses", run("set-lane", s, "1", "state", "launched")[0] == 1)
        i = os.path.join(t, "i.json")
        run("init", i, "--slug", "demo", "--kind", "implement", "--upstream", "docs/plans/demo.state.json")
        rc, _, err = run("set-lane", i, "7", "state", "launched")
        expect("set-lane on an implement state refuses and says why", rc == 1 and "infers lane states" in err)
        # fail closed: a missing, empty, null or malformed state is an error for get and every writer (only init creates one)
        for desc, body in (("a zero-byte file", ""), ("null", "null"), ("an empty object", "{}"), ("a list", "[]"), ("an envelope with null outputs", json.dumps({"schema": 1, "slug": "d", "kind": "plan", "upstream": None, "stages": [], "outputs": None, "blocking": [], "flags": []})),
                           ("an envelope with a bad kind", json.dumps({"schema": 1, "slug": "d", "kind": "x", "upstream": None, "stages": [], "outputs": {}, "blocking": [], "flags": []}))):
            z = os.path.join(t, "z.json")
            open(z, "w").write(body)
            rc, out, err = run("get", z)
            expect("get refuses %s (never an empty default)" % desc, rc == 1 and out == "")
            expect("put-output refuses %s" % desc, run("put-output", z, "x", f)[0] == 1 and open(z).read() == body)
            os.unlink(z)
        expect("get refuses a missing state", run("get", os.path.join(t, "nope.json"))[0] == 1)
        expect("get of a missing path inside a good state is an error, not null", run("get", s, "outputs.nothing.here")[0] == 1)
        # the budget cannot be reset by re-init or by writing an older snapshot
        b = os.path.join(t, "b.json")
        run("init", b, "--slug", "demo", "--kind", "implement")
        json.dump({"seq": 2, "control": {"budgetUsd": 600, "spentUsd": 300, "laneBudgetUsd": 150}, "waves": {}}, open(f, "w"))
        expect("an implement snapshot is stored", run("put-output", b, "plan", f)[0] == 0)
        json.dump({"seq": 3, "control": {"budgetUsd": 600, "spentUsd": 0, "laneBudgetUsd": 150}, "waves": {}}, open(f, "w"))
        expect("a snapshot that lowers spentUsd is refused", run("put-output", b, "validate", f)[0] == 1)
        json.dump({"seq": 3, "control": {"budgetUsd": 99999, "spentUsd": 300, "laneBudgetUsd": 150}, "waves": {}}, open(f, "w"))
        expect("a snapshot that raises the total budget is refused", run("put-output", b, "validate", f)[0] == 1)
        json.dump({"seq": 3, "control": {"spentUsd": 300, "laneBudgetUsd": 150}, "waves": {}}, open(f, "w"))
        expect("a snapshot whose control lacks the budget is refused", run("put-output", b, "validate", f)[0] == 1)
        json.dump({"seq": 3, "control": {"budgetUsd": 600, "spentUsd": 450, "laneBudgetUsd": 150}, "waves": {}}, open(f, "w"))
        expect("a snapshot that spends more is stored", run("put-output", b, "validate", f)[0] == 0)
        os.unlink(b)
        rc, _, err = run("init", b, "--slug", "demo", "--kind", "implement")
        expect("re-init after the state file was deleted is refused (the .bak remembers it)", rc == 1 and ".bak" in err and not os.path.exists(b))
        open(s, "w").write('{"schema": 1}')
        expect("a non-envelope file is refused", run("put-output", s, "x", f)[0] == 1)
        expect("unknown command is 2", run("frobnicate")[0] == 2)
    print("pipeline_state self-test: %s" % ("PASS" if not bad else "FAIL (%d)" % len(bad)))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
