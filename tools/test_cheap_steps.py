#!/usr/bin/env python3
"""Tests for tools/cheap_steps.sh (lane 357, B-1096, B-1185). Run: python3 tools/test_cheap_steps.py   (stdlib only).
The script is run on the real tree for one cheap step and on a scratch copy of tools/ and the decisions files for the failing cases."""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(REPO, "tools", "cheap_steps.sh")
DEFAULT_STEPS = ["platform_boundary", "platform_rule_seeded", "unchecked_guard_seeded", "decisions_index", "core_map",
                 "complexity_ratchet", "docs_board_backlog", "cheap_steps_tests", "core_map_tests", "printed_sweep_tests",
                 "labels_check", "labels_tests"]
# Lane 910: a cheap run sets CHEAP_STEPS_NESTED for its children, and this file runs as the cheap_steps_tests step. Its seeded-red tests
# run cheap_steps on scratch copies of this file, and each copy runs them again: so under the variable they are skipped (NESTED), which
# keeps the step short and the recursion at zero. Run by hand (`python3 tools/test_cheap_steps.py`) they all run.
def _live_parent():
    """Lane 920 (B-2258, B-2260): the variable is the parent's token (pid + nonce); a value that names no running run is not nesting."""
    tok = os.environ.get("CHEAP_STEPS_NESTED", "")
    nonce = os.environ.get("CHEAP_STEPS_NONCE", "")
    try:
        with open(tok, encoding="utf-8") as f:
            parts = f.read().strip().split()
        if len(parts) != 2 or not nonce or parts[1] != nonce:
            return False
        os.kill(int(parts[0]), 0)
        return True
    except (OSError, ValueError):
        return False


NESTED = _live_parent()
NESTED_SKIP = "lane 910: inside a cheap run (CHEAP_STEPS_NESTED) the seeded-red checks are not run; run python3 tools/test_cheap_steps.py by hand"


def run(*args, root=None, env_extra=None):
    env = dict(os.environ)
    env.pop("CHEAP_LANE", None)  # lane mode is opt-in: a CHEAP_LANE of the caller must not reach the strict cases
    env.pop("CHEAP_STEPS_NESTED", None)  # each run starts as a top-level run unless a test says otherwise (env_extra)
    env.pop("CHEAP_STEPS_NONCE", None)
    if root:
        env["CHEAP_ROOT"] = root
    env.update(env_extra or {})
    return subprocess.run(["bash", SCRIPT, *args], capture_output=True, text=True, env=env, cwd=REPO, timeout=600)


def listing(*args):
    out = run("--list", *args)
    assert out.returncode == 0, out.stderr
    return [line.split("\t", 1) for line in out.stdout.splitlines()]


def scratch_copy(extra=()):
    """A tree with tools/ and the decisions files only (plus the paths in extra): most steps fail on it, decisions_index runs for real."""
    root = tempfile.mkdtemp(prefix="cheap_steps_")
    shutil.copytree(os.path.join(REPO, "tools"), os.path.join(root, "tools"), ignore=shutil.ignore_patterns("__pycache__"))
    for name in ("DECISIONS.md", "DECISIONS_INDEX.md"):
        shutil.copy(os.path.join(REPO, name), root)
    for rel in extra:
        src, dst = os.path.join(REPO, rel), os.path.join(root, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if os.path.isdir(src):
            shutil.copytree(src, dst)
        else:
            shutil.copy(src, dst)
    return root


BOARD_STEP = "docs_board_backlog"
NOTE_547 = "note: board row of lane 547 differs (BOARD.md is written by the train)"


def board_tree(branch=None):
    """A tree for the step docs_board_backlog (lane 547): the real tools/board.py, every other tool of the step a stub that
    prints one line and exits 0, two goal files (547 and 548) and a BOARD.md written by the real `board.py --write`.
    No git repository is created; with `branch` the tree gets a hand-made .git directory whose HEAD names that branch."""
    root = tempfile.mkdtemp(prefix="cheap_board_")
    os.makedirs(os.path.join(root, "tools"))
    shutil.copy(os.path.join(REPO, "tools", "board.py"), os.path.join(root, "tools", "board.py"))
    for _, cmds in listing():
        for tool in re.findall(r"python3 (tools/\S+\.py)", cmds):
            if tool != "tools/board.py":
                with open(os.path.join(root, tool), "w", encoding="utf-8") as f:
                    f.write("import sys\nprint('stub', sys.argv[0], *sys.argv[1:])\n")
    os.makedirs(os.path.join(root, "lanes", "queue"))
    os.makedirs(os.path.join(root, "lanes", "done"))
    for n in ("547", "548"):
        with open(os.path.join(root, "lanes", "queue", "%s-x.md" % n), "w", encoding="utf-8") as f:
            f.write("# Lane %s: x\n\nPriority: P2\n" % n)
    if branch:
        for d in ("objects", "refs"):
            os.makedirs(os.path.join(root, ".git", d))
        with open(os.path.join(root, ".git", "HEAD"), "w", encoding="utf-8") as f:
            f.write("ref: refs/heads/%s\n" % branch)
    out = subprocess.run(["python3", "tools/board.py", "--write"], cwd=root, capture_output=True, text=True)
    assert out.returncode == 0, out.stdout + out.stderr
    return root


def add_handoff(root, lane):
    """The lane's handoff with a Validator line: its Validator cell no longer matches BOARD.md."""
    with open(os.path.join(root, "lanes", "done", "%s-HANDOFF.md" % lane), "w", encoding="utf-8") as f:
        f.write("# Lane %s handoff\nKey result: x\nValidator: allMet true.\n" % lane)


def step_log(root):
    with open(os.path.join(root, "scratch", "cheap", BOARD_STEP + ".log"), encoding="utf-8") as f:
        return f.read()


# Documented exceptions to "every cheap command appears in tools/gate.sh" (lane 908, B-1315). The key is the exact command text of one
# cheap step; the value is the reason. tools/gate.sh is protected, so a lane that adds a command to an existing cheap step names it
# here until the gate line exists; once gate.sh has the command the entry is stale and this test fails until it is removed.
# Empty since lane 929 (B-2255): the gate's core_map_check runs `core_map.py --check-generated` (class StaleCoreMap pins it).
GATE_EXCEPTIONS = {}


# Lane 910: commands of whole cheap steps that tools/gate.sh does not run yet, each mapped to (step, reason); the step must be the
# one that lists the command. Like GATE_EXCEPTIONS, an entry is stale, and this test fails, once gate.sh contains its command.
# Empty since lane 929 (B-2257): gate.sh has a `run` line for each of the five helper-tool steps (class GateSteps pins them).
NOT_IN_GATE = {}


class ListMatchesGate(unittest.TestCase):
    def test_exceptions_are_documented_and_still_needed(self):
        with open(os.path.join(REPO, "tools", "gate.sh"), encoding="utf-8") as f:
            gate = f.read()
        for cmd, reason in GATE_EXCEPTIONS.items():
            self.assertTrue(reason.strip(), cmd)
            self.assertNotIn(cmd, gate, "gate.sh has `%s`: remove its exception from GATE_EXCEPTIONS" % cmd)
        for cmd, (step, reason) in NOT_IN_GATE.items():
            self.assertTrue(reason.strip(), cmd)
            self.assertNotIn(cmd, gate, "gate.sh has `%s`: remove its entry from NOT_IN_GATE" % cmd)

    def test_default_set(self):
        self.assertEqual([n for n, _ in listing()], DEFAULT_STEPS)

    def test_flags_add_steps(self):
        self.assertEqual([n for n, _ in listing("--matrix")], DEFAULT_STEPS + ["coverage_matrix"])
        self.assertEqual([n for n, _ in listing("--matrix", "--leaks")][-2:], ["coverage_matrix", "leaks_baseline"])

    def test_every_listed_command_appears_in_gate_sh(self):
        with open(os.path.join(REPO, "tools", "gate.sh"), encoding="utf-8") as f:
            gate = f.read()
        checked = 0
        for name, cmds in listing("--matrix"):
            for seg in re.findall(r"(?:python3|bash) tools/[^|;&>\n]*", cmds):
                # a --bin or --git argument is the one place a lane or a train worktree differs from the gate
                text = re.split(r" --bin | --git ", seg)[0].strip()
                if text in GATE_EXCEPTIONS:
                    self.assertEqual(name, "core_map")  # an exception covers one command of one step
                    checked += 1
                    continue
                if text in NOT_IN_GATE:
                    self.assertEqual(name, NOT_IN_GATE[text][0])  # a documented gap (lane 910): named, not a blanket skip
                    checked += 1
                    continue
                self.assertIn(text, gate, "step %s: `%s` is not in tools/gate.sh" % (name, text))
                checked += 1
        self.assertGreaterEqual(checked, 20)


    def test_help_prints_full_header(self):
        out = run("--help")
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn("Needs a built caiman-proto", out.stdout)
        self.assertIn("CHEAP_ROOT=", out.stdout)

    def test_coverage_matrix_header_and_budget(self):
        with open(SCRIPT, encoding="utf-8") as f:
            text = f.read()
        m = re.search(r"(?m)^#.*coverage_matrix.*$", text)
        self.assertIsNotNone(m)
        self.assertNotIn("632 s", m.group(0))
        self.assertRegex(m.group(0), r"6,?600 s")
        bm = re.search(r"coverage_matrix\)\s*limit=(\d+)\s*;;", text)
        self.assertIsNotNone(bm)
        self.assertGreaterEqual(int(bm.group(1)), 7200)


class NewSteps(unittest.TestCase):
    """Lane 910 (B-1318, B-1448, B-1990, B-2111): the helper tools' own tests run as cheap steps."""
    NEW = {
        "cheap_steps_tests": "python3 tools/test_cheap_steps.py",
        "core_map_tests": "python3 tools/test_core_map.py",
        "printed_sweep_tests": "python3 tools/test_printed_sweep.py",
        "labels_check": "python3 tools/labels_check.py && python3 tools/labels_check.py --self-test",
        "labels_tests": "python3 tools/test_labels.py",
    }

    def test_list_names_the_new_steps(self):
        listed = dict(listing())
        for name, cmds in self.NEW.items():
            self.assertIn(name, listed)
            self.assertEqual(listed[name], cmds)


class Runs(unittest.TestCase):
    def test_one_clean_step_passes(self):
        out = run("--only", "decisions_index")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertRegex(out.stdout, r"(?m)^PASS  decisions_index \(\d+s\)$")
        self.assertIn("CHEAP: PASS", out.stdout)

    def test_unknown_step_is_refused(self):
        out = run("--only", "nope")
        self.assertEqual(out.returncode, 2)

    def test_stale_decisions_index_fails_and_names_the_step(self):
        root = scratch_copy()
        try:
            with open(os.path.join(root, "DECISIONS_INDEX.md"), "a", encoding="utf-8") as f:
                f.write("a stale line\n")
            out = run("--only", "decisions_index", root=root)
            self.assertEqual(out.returncode, 1, out.stdout)
            self.assertRegex(out.stdout, r"(?m)^FAIL  decisions_index \(")
            self.assertIn("CHEAP: FAIL", out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    @unittest.skipIf(NESTED, NESTED_SKIP)  # runs the whole default set, which includes this file's step: not inside a cheap run
    def test_every_step_runs_after_a_fail(self):
        root = scratch_copy()
        try:
            with open(os.path.join(root, "DECISIONS_INDEX.md"), "a", encoding="utf-8") as f:
                f.write("a stale line\n")
            out = run(root=root)
            self.assertEqual(out.returncode, 1)
            for name in DEFAULT_STEPS:
                self.assertRegex(out.stdout, r"(?m)^(PASS|FAIL) +%s \(" % name, "no result line for %s" % name)
            self.assertRegex(out.stdout, r"(?m)^FAIL  decisions_index \(")
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: FAIL"))
        finally:
            shutil.rmtree(root, ignore_errors=True)


class LaneMode(unittest.TestCase):
    """Lane 547: in a lane, a difference of the lane's own board rows is a note; the default and the gate stay strict."""

    def run_step(self, *args, root, env_extra=None):
        return run("--only", BOARD_STEP, *args, root=root, env_extra=env_extra)

    def test_lane_mode_turns_the_lane_s_own_board_row_into_a_note(self):
        root = board_tree()
        try:
            add_handoff(root, "547")
            out = self.run_step("--lane", "547", root=root)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^PASS  %s \(" % BOARD_STEP)
            self.assertIn(NOTE_547, out.stdout)
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: PASS"))
            log = step_log(root)
            self.assertIn("lane 547: Validator differs", log)  # the check ran and printed its problem
            self.assertIn("+ python3 tools/docs_check.py", log)  # F1: the later commands of the step ran
            self.assertIn("+ python3 tools/docs_move.py --check", log)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_strict_mode_fails_on_the_same_difference(self):
        root = board_tree(branch="main")  # a non-lane branch
        try:
            add_handoff(root, "547")
            out = self.run_step(root=root)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  %s \(" % BOARD_STEP)
            self.assertIn("lane 547: Validator differs", out.stdout)
            self.assertNotIn("note: board row", out.stdout)
            self.assertNotIn("+ python3 tools/docs_check.py", step_log(root))  # the step stops at the first failing command
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: FAIL"))
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_strict_mode_fails_on_a_missing_row(self):
        root = board_tree(branch="main")
        try:
            with open(os.path.join(root, "lanes", "queue", "549-new.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 549: new\n\nPriority: P2\n")
            out = self.run_step(root=root)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  %s \(" % BOARD_STEP)
            self.assertIn("lane 549 missing from BOARD.md", out.stdout)
            self.assertNotIn("note: board row", out.stdout)
            self.assertIn("--lane NNN", out.stdout)
            self.assertIn("board.py --write", out.stdout)
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: FAIL"))
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_lane_mode_still_fails_on_another_lane_or_a_gates_line(self):
        def other_lane(root):
            add_handoff(root, "548")

        def own_and_other(root):
            add_handoff(root, "547")
            add_handoff(root, "548")

        def gates_line(root):
            add_handoff(root, "547")
            with open(os.path.join(root, "BOARD.md"), "a", encoding="utf-8") as f:
                f.write("\n103.69 trigger: a line the files do not have\n")

        def missing_row(root):
            add_handoff(root, "547")
            with open(os.path.join(root, "lanes", "queue", "549-z.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 549: z\n\nPriority: P2\n")

        def no_priority(root):
            add_handoff(root, "547")
            with open(os.path.join(root, "lanes", "queue", "548-x.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 548: x\n")  # Title and Priority of another lane differ

        for name, seed in (("other lane", other_lane), ("own and other lane", own_and_other), ("gates line", gates_line),
                           ("missing row", missing_row), ("changed goal of another lane", no_priority)):
            with self.subTest(name):
                root = board_tree()
                try:
                    seed(root)
                    out = self.run_step("--lane", "547", root=root)
                    self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
                    self.assertRegex(out.stdout, r"(?m)^FAIL  %s \(" % BOARD_STEP)
                    self.assertNotIn("note: board row", out.stdout)
                finally:
                    shutil.rmtree(root, ignore_errors=True)

    def test_lane_mode_waives_missing_own_board_row(self):
        root = board_tree()
        try:
            with open(os.path.join(root, "lanes", "queue", "549-new.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 549: new\n\nPriority: P2\n")
            out = self.run_step("--lane", "549", root=root)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^PASS  %s \(" % BOARD_STEP)
            self.assertIn("note: board row of lane 549", out.stdout)
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: PASS"))
            self.assertIn("+ python3 tools/docs_check.py", step_log(root))
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_lane_mode_waives_missing_own_board_row_while_other_row_differs_fails(self):
        root = board_tree()
        try:
            with open(os.path.join(root, "lanes", "queue", "549-new.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 549: new\n\nPriority: P2\n")
            with open(os.path.join(root, "lanes", "queue", "548-x.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 548: changed\n\nPriority: P2\n")
            out = self.run_step("--lane", "549", root=root)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  %s \(" % BOARD_STEP)
            self.assertIn("lane 548: Title differs", out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_lane_mode_matches_the_lane_id_exactly(self):
        root = board_tree()
        try:
            add_handoff(root, "547")
            out = self.run_step("--lane", "047", root=root)  # another lane id: 547 is not 047
            self.assertEqual(out.returncode, 1, out.stdout)
            out = self.run_step("--lane", "54", root=root)  # not a lane id
            self.assertEqual(out.returncode, 2)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_a_letter_suffixed_row_of_the_lane_is_its_own(self):
        root = board_tree()
        try:
            with open(os.path.join(root, "lanes", "queue", "547b-x.md"), "w", encoding="utf-8") as f:
                f.write("# Lane 547b: x\n\nPriority: P2\n")
            subprocess.run(["python3", "tools/board.py", "--write"], cwd=root, capture_output=True, check=True)
            add_handoff(root, "547b")
            out = self.run_step("--lane", "547", root=root)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn(NOTE_547, out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_the_env_var_and_the_branch_switch_the_mode_on(self):
        root = board_tree()
        try:
            add_handoff(root, "547")
            out = self.run_step(root=root, env_extra={"CHEAP_LANE": "547"})
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn(NOTE_547, out.stdout)
            out = self.run_step(root=root, env_extra={"CHEAP_LANE": "not-an-id"})
            self.assertEqual(out.returncode, 2)  # set but without an id, and no lane branch: refused, not silently strict
        finally:
            shutil.rmtree(root, ignore_errors=True)
        for branch, rc in (("lane/547-a-name", 0), ("lane/547b-a-name", 0), ("lane/abc-547-x", 1), ("xlane/547-x", 1),
                           ("train/T51", 1), ("main", 1), ("lane/5470-x", 1)):
            with self.subTest(branch):
                root = board_tree(branch=branch)
                try:
                    add_handoff(root, "547")
                    out = self.run_step(root=root)
                    self.assertEqual(out.returncode, rc, out.stdout + out.stderr)
                    self.assertEqual(NOTE_547 in out.stdout, rc == 0)
                finally:
                    shutil.rmtree(root, ignore_errors=True)

    def test_a_last_line_without_a_newline_is_still_read(self):
        root = board_tree()
        try:
            stub = ("import sys\nif '--check' in sys.argv:\n"
                    "    sys.stdout.write('board: lane 547: Validator differs (a)\\nboard: lane 548: Pri differs (x)')\n    sys.exit(1)\n")
            with open(os.path.join(root, "tools", "board.py"), "w", encoding="utf-8") as f:
                f.write(stub)
            out = self.run_step("--lane", "547", root=root)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertNotIn("note: board row", out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_list_text_of_board_check_is_unchanged(self):
        base = dict(listing())
        self.assertIn("python3 tools/board.py --check", base[BOARD_STEP].split(" && "))
        self.assertEqual(dict(listing("--lane", "547")), base)  # F3: the mode changes how the result is read, not the listing
        self.assertEqual(dict(listing()), base)


def hand_made_git(root, branch):
    """A hand-made .git whose HEAD names `branch` (the same device as board_tree(branch=...))."""
    for d in ("objects", "refs"):
        os.makedirs(os.path.join(root, ".git", d), exist_ok=True)
    with open(os.path.join(root, ".git", "HEAD"), "w", encoding="utf-8") as f:
        f.write("ref: refs/heads/%s\n" % branch)


SLEEPER = ("import os, sys, time\n"
           "open('stub.pid', 'w').write(str(os.getpid()))\n"  # cwd is the scratch root
           "time.sleep(%d)\n")


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


class Hardening(unittest.TestCase):
    """Lane 557: an empty --only list (B-1313), a per-step timeout (B-1314), the missing binary in a lane (B-1769),
    CHEAP_LANE on a train, main or another lane's branch (B-1927)."""

    def sleeper_tree(self, seconds):
        root = scratch_copy()
        with open(os.path.join(root, "tools", "check_platform.py"), "w", encoding="utf-8") as f:
            f.write(SLEEPER % seconds)
        return root

    def stub_pid(self, root):
        with open(os.path.join(root, "stub.pid"), encoding="utf-8") as f:
            return int(f.read())

    def test_an_empty_only_list_is_refused(self):
        for arg in (",", ",,", " ", " , ", "\t"):
            with self.subTest(repr(arg)):
                out = run("--only", arg)
                self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
                self.assertIn("--only needs a step name", out.stderr)
                self.assertNotIn("CHEAP: PASS", out.stdout)
        self.assertEqual(run("--only", "decisions_index,").returncode, 0)  # a trailing comma after a name stays fine

    def test_a_hung_step_ends_as_a_fail_and_the_next_step_still_runs(self):
        root = self.sleeper_tree(30)
        pid = None
        try:
            t0 = time.time()
            out = run("--only", "platform_boundary,decisions_index", root=root, env_extra={"CHEAP_STEP_TIMEOUT": "2"})
            elapsed = time.time() - t0
            self.assertLessEqual(elapsed, 20, out.stdout)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  platform_boundary \(\d+s, rc=124, timed out after 2s, see scratch/cheap/platform_boundary\.log\)$")
            self.assertRegex(out.stdout, r"(?m)^PASS  decisions_index \(")
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: FAIL"))
            with open(os.path.join(root, "scratch", "cheap", "platform_boundary.log"), encoding="utf-8") as f:
                self.assertIn("timed out after 2s", f.read())
            pid = self.stub_pid(root)
            self.assertFalse(alive(pid), "the hung command (pid %d) is still running" % pid)
        finally:
            if pid is not None and alive(pid):
                os.kill(pid, 9)  # only our own stub, by the pid it recorded
            shutil.rmtree(root, ignore_errors=True)

    def test_a_timeout_of_zero_means_no_limit(self):
        root = self.sleeper_tree(3)
        try:
            out = run("--only", "platform_boundary", root=root, env_extra={"CHEAP_STEP_TIMEOUT": "0"})
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^PASS  platform_boundary \(")
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_a_bad_timeout_value_is_refused(self):
        for val in ("abc", "-1", "1 2", "1.5", "2s", " 5", "+3", "\u0663"):  # the last is an Arabic-Indic digit three
            with self.subTest(val):
                out = run("--only", "decisions_index", env_extra={"CHEAP_STEP_TIMEOUT": val})
                self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
                self.assertIn("CHEAP_STEP_TIMEOUT", out.stderr)
                self.assertNotIn("CHEAP: PASS", out.stdout)

    def test_a_hung_command_in_the_board_branch_of_lane_mode_ends_as_a_fail(self):
        root = board_tree()
        pid = None
        try:
            with open(os.path.join(root, "tools", "board.py"), "w", encoding="utf-8") as f:
                f.write(SLEEPER % 30)
            t0 = time.time()
            out = run("--only", BOARD_STEP, "--lane", "547", root=root, env_extra={"CHEAP_STEP_TIMEOUT": "2"})
            self.assertLessEqual(time.time() - t0, 20, out.stdout)
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  %s \(\d+s, rc=124, timed out after 2s," % BOARD_STEP)
            self.assertNotIn("note: board row", out.stdout)
            pid = self.stub_pid(root)
            self.assertFalse(alive(pid))
        finally:
            if pid is not None and alive(pid):
                os.kill(pid, 9)
            shutil.rmtree(root, ignore_errors=True)

    def guard_tree(self):
        """A tree whose test_unchecked_guard.sh is a stub: it fails when CAIMAN_PROTO is not executable, as the real one does."""
        root = tempfile.mkdtemp(prefix="cheap_guard_")
        os.makedirs(os.path.join(root, "tools"))
        with open(os.path.join(root, "tools", "test_unchecked_guard.sh"), "w", encoding="utf-8") as f:
            f.write('#!/usr/bin/env bash\n[ -x "${CAIMAN_PROTO:-}" ] || exit 2\necho guard ran\n')
        return root

    def test_a_missing_binary_skips_the_guard_step_in_lane_mode_only(self):
        root = self.guard_tree()
        try:
            env = {"CAIMAN_BIN": os.path.join(root, "nonexistent")}
            out = run("--only", "unchecked_guard_seeded", "--lane", "547", root=root, env_extra=env)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^SKIP +unchecked_guard_seeded \(no built caiman-proto at .*nonexistent; set CAIMAN_BIN or build\)$")
            self.assertNotRegex(out.stdout, r"(?m)^(PASS|FAIL) +unchecked_guard_seeded")
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: PASS"))
            out = run("--only", "unchecked_guard_seeded", root=root, env_extra=env)  # no lane mode: a tree with no git directory is strict
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  unchecked_guard_seeded \(")
            self.assertNotIn("SKIP", out.stdout)
            self.assertTrue(out.stdout.rstrip().endswith("CHEAP: FAIL"))
            hand_made_git(root, "train/T51")  # a train checkout is strict too
            out = run("--only", "unchecked_guard_seeded", root=root, env_extra=env)
            self.assertEqual(out.returncode, 1, out.stdout)
            self.assertNotIn("SKIP", out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_a_built_binary_runs_the_guard_step_in_lane_mode(self):
        root = self.guard_tree()
        try:
            stub = os.path.join(root, "caiman-proto")
            with open(stub, "w", encoding="utf-8") as f:
                f.write("#!/bin/sh\nexit 0\n")
            os.chmod(stub, 0o755)
            out = run("--only", "unchecked_guard_seeded", "--lane", "547", root=root, env_extra={"CAIMAN_BIN": stub})
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^PASS  unchecked_guard_seeded \(")
            self.assertNotIn("SKIP", out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_only_the_guard_step_is_skipped_for_a_missing_binary(self):
        root = self.guard_tree()
        try:
            out = run("--only", "coverage_matrix", "--lane", "547", root=root, env_extra={"CAIMAN_BIN": os.path.join(root, "nonexistent")})
            self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
            self.assertRegex(out.stdout, r"(?m)^FAIL  coverage_matrix \(")
            self.assertNotIn("SKIP", out.stdout)
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_cheap_lane_is_refused_on_a_train_or_main_branch(self):
        for branch in ("main", "train/T51"):
            for args in ((), ("--list",)):
                with self.subTest(branch + " " + " ".join(args)):
                    root = board_tree(branch=branch)
                    try:
                        out = run("--only", BOARD_STEP, *args, root=root, env_extra={"CHEAP_LANE": "547"})
                        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
                        self.assertIn("CHEAP_LANE", out.stderr)
                        self.assertIn(branch, out.stderr)
                        self.assertNotIn("CHEAP: PASS", out.stdout)
                    finally:
                        shutil.rmtree(root, ignore_errors=True)

    def test_cheap_lane_must_match_the_lane_branch(self):
        root = board_tree(branch="lane/547-x")
        try:
            add_handoff(root, "547")
            out = run("--only", BOARD_STEP, root=root, env_extra={"CHEAP_LANE": "548"})
            self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
            self.assertIn("547", out.stderr)
            self.assertIn("548", out.stderr)
            for env, args in (({"CHEAP_LANE": "547"}, ()), ({}, ())):  # the equal pair and the branch alone
                out = run("--only", BOARD_STEP, *args, root=root, env_extra=env)
                self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
                self.assertIn(NOTE_547, out.stdout)
            out = run("--only", BOARD_STEP, "--lane", "547", root=root, env_extra={"CHEAP_LANE": "548"})  # --lane on the command line wins
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        finally:
            shutil.rmtree(root, ignore_errors=True)
        for branch in ("lane/547b-x", "feature/y", "scratch-validator"):  # a letter suffix, and any other branch, keep working
            with self.subTest(branch):
                root = board_tree(branch=branch)
                try:
                    add_handoff(root, "547")
                    out = run("--only", BOARD_STEP, root=root, env_extra={"CHEAP_LANE": "547"})
                    self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
                finally:
                    shutil.rmtree(root, ignore_errors=True)
        root = board_tree(branch="lane/547b-x")
        try:
            out = run("--only", BOARD_STEP, root=root, env_extra={"CHEAP_LANE": "548"})
            self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        finally:
            shutil.rmtree(root, ignore_errors=True)


class StaleCoreMap(unittest.TestCase):
    """Lane 908 (B-1315, C2): a stale CORE_MAP.json or docs/generated/CORE_MAP.md is a FAIL, and the step rewrites neither file."""

    def setUp(self):
        self.root = scratch_copy()
        self.addCleanup(shutil.rmtree, self.root, ignore_errors=True)
        os.makedirs(os.path.join(self.root, "docs", "generated"))
        self.files = ["CORE_MAP.json", os.path.join("docs", "generated", "CORE_MAP.md")]
        out = subprocess.run(["python3", "tools/core_map.py", "--root", self.root], cwd=self.root, capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)

    def snapshot(self):
        result = {}
        for f in self.files:
            with open(os.path.join(self.root, f), "rb") as fh:
                result[f] = fh.read()
        return result

    def test_stale_json_fails_and_is_left_alone(self):
        with open(os.path.join(self.root, "CORE_MAP.json"), "a", encoding="utf-8") as f:
            f.write("stale\n")
        before = self.snapshot()
        out = run("--only", "core_map", root=self.root)
        self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
        self.assertRegex(out.stdout, r"(?m)^FAIL  core_map \(")
        self.assertIn("CHEAP: FAIL", out.stdout)
        self.assertEqual(self.snapshot(), before, "the step rewrote a tracked file")

    def test_stale_markdown_fails_and_is_left_alone(self):
        with open(os.path.join(self.root, "docs", "generated", "CORE_MAP.md"), "a", encoding="utf-8") as f:
            f.write("stale\n")
        before = self.snapshot()
        out = run("--only", "core_map", root=self.root)
        self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
        self.assertRegex(out.stdout, r"(?m)^FAIL  core_map \(")
        self.assertEqual(self.snapshot(), before, "the step rewrote a tracked file")

    def gate_step(self):
        """Lane 929 (B-2255): the body of core_map_check, read from tools/gate.sh and run on the scratch tree as the gate runs it."""
        with open(os.path.join(REPO, "tools", "gate.sh"), encoding="utf-8") as f:
            gate = f.read()
        self.assertRegex(gate, r"(?m)^run core_map core_map_check$")
        m = re.search(r"(?ms)^core_map_check\(\) \{\n.*?^\}\n", gate)
        self.assertTrue(m, "tools/gate.sh has no core_map_check function")
        return subprocess.run(["bash", "-s"], input="set -u\n" + m.group(0) + "core_map_check\n", cwd=self.root,
                              env=dict(os.environ, REPO=self.root), capture_output=True, text=True, timeout=120)

    def test_gate_step_passes_on_current_files(self):
        before = self.snapshot()
        out = self.gate_step()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_gate_step_fails_on_a_stale_file_and_rewrites_nothing(self):
        for f in self.files:
            with self.subTest(stale=f):
                with open(os.path.join(self.root, f), "rb") as fh:
                    current = fh.read()
                with open(os.path.join(self.root, f), "ab") as fh:
                    fh.write(b"\n")  # CORE_MAP.json stays valid JSON: only the comparison with a fresh generation can see it
                before = self.snapshot()
                out = self.gate_step()
                after = self.snapshot()
                with open(os.path.join(self.root, f), "wb") as fh:
                    fh.write(current)  # current again for the next file
                self.assertEqual(after, before, "the gate step rewrote a tracked file")
                self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
                self.assertIn("is stale", out.stdout)


class GateSteps(unittest.TestCase):
    """Lane 929 (B-2257): tools/gate.sh has one unconditional `run` line per helper-tool step, with the commands --list prints."""

    def test_gate_has_one_run_line_per_new_step(self):
        with open(os.path.join(REPO, "tools", "gate.sh"), encoding="utf-8") as f:
            gate = f.read()
        for name, cmds in NewSteps.NEW.items():
            lines = re.findall(r"(?m)^run %s (.*)$" % re.escape(name), gate)
            self.assertEqual(len(lines), 1, "tools/gate.sh needs exactly one `run %s ...` line at column 0" % name)
            self.assertIn(cmds, lines[0], "the gate step %s does not run the commands of the cheap step" % name)
        # the gate runs the whole self-test: a CHEAP_STEPS_NESTED left in the caller's shell must not shorten it (B-2258)
        self.assertRegex(gate, r"(?m)^run cheap_steps_tests env -u CHEAP_STEPS_NESTED python3 tools/test_cheap_steps\.py")


class Nesting(unittest.TestCase):
    """Lane 910: cheap_steps passes CHEAP_STEPS_NESTED to its children, and the self-test step does not run itself inside a nested run.
    Lane 920 (B-2258): the value is the token of the parent run (a file holding its live pid); any other value is refused, exit 2."""

    def live_token(self, nonce="test-nonce-1"):
        fd, path = tempfile.mkstemp(suffix=".token")
        with os.fdopen(fd, "w") as f:
            f.write(f"{os.getpid()} {nonce}\n")  # this test process is alive for the whole test
        self.addCleanup(os.remove, path)
        return path

    def test_a_child_of_a_cheap_run_sees_the_guard(self):
        root = scratch_copy()
        self.addCleanup(shutil.rmtree, root, ignore_errors=True)
        with open(os.path.join(root, "tools", "test_cheap_steps.py"), "w", encoding="utf-8") as f:
            f.write('import os\nprint("child CHEAP_STEPS_NESTED=" + os.environ.get("CHEAP_STEPS_NESTED", "-"))\nprint("child CHEAP_STEPS_NONCE=" + os.environ.get("CHEAP_STEPS_NONCE", "-"))\n')  # a stub self-test
        out = run("--only", "cheap_steps_tests", root=root)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertRegex(out.stdout, r"(?m)^PASS  cheap_steps_tests \(\d+s\)$")
        with open(os.path.join(root, "scratch", "cheap", "cheap_steps_tests.log"), encoding="utf-8") as f:
            log = f.read()
            self.assertRegex(log, r"child CHEAP_STEPS_NESTED=/\S+/run-\d+\.token\n")  # the parent's token, not a bare 1
            self.assertRegex(log, r"child CHEAP_STEPS_NONCE=\S+\n")

    def test_a_nested_run_skips_the_self_test(self):
        out = run("--only", "cheap_steps_tests", env_extra={"CHEAP_STEPS_NESTED": self.live_token("n1"), "CHEAP_STEPS_NONCE": "n1"})
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertRegex(out.stdout, r"(?m)^SKIP  cheap_steps_tests \(")
        self.assertNotIn("FAIL", out.stdout)

    def test_a_leaked_guard_value_is_refused(self):
        out = run("--only", "cheap_steps_tests", env_extra={"CHEAP_STEPS_NESTED": "1"})
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("names no running cheap run", out.stderr)
        self.assertNotIn("SKIP", out.stdout)
        self.assertNotIn("CHEAP: PASS", out.stdout)

    def test_a_token_of_a_run_that_ended_is_refused(self):
        dead = subprocess.Popen([sys.executable, "-c", "pass"])
        dead.wait()
        path = self.live_token()
        with open(path, "w") as f:
            f.write(str(dead.pid))  # a pid that is no longer running
        out = run("--only", "cheap_steps_tests", env_extra={"CHEAP_STEPS_NESTED": path})
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertNotIn("SKIP", out.stdout)

    def test_a_bare_pid_token_without_nonce_is_refused(self):
        path = self.live_token()
        with open(path, "w") as f:
            f.write(str(os.getpid()) + "\n")
        out = run("--only", "cheap_steps_tests", env_extra={"CHEAP_STEPS_NESTED": path})
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertNotIn("SKIP", out.stdout)

    def test_a_mismatched_nonce_is_refused_on_pid_reuse(self):
        path = self.live_token()
        with open(path, "w") as f:
            f.write(f"{os.getpid()} nonce-current\n")
        out = run("--only", "cheap_steps_tests", env_extra={"CHEAP_STEPS_NESTED": path, "CHEAP_STEPS_NONCE": "nonce-stale"})
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertNotIn("SKIP", out.stdout)

    def test_existing_exit_trap_is_preserved(self):
        root = scratch_copy()
        self.addCleanup(shutil.rmtree, root, ignore_errors=True)
        trap_log = os.path.join(root, "trap.out")
        bash_env = os.path.join(root, "bashenv.sh")
        with open(bash_env, "w", encoding="utf-8") as f:
            f.write('unset BASH_ENV\ntrap \'echo PRESERVED_TRAP >> "%s"\' EXIT\n' % trap_log)
        out = run("--only", "decisions_index", root=root, env_extra={"BASH_ENV": bash_env})
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertTrue(os.path.isfile(trap_log), "existing EXIT trap was overwritten")
        with open(trap_log, encoding="utf-8") as f:
            self.assertIn("PRESERVED_TRAP", f.read())
        self.assertEqual([n for n in os.listdir(os.path.join(root, "scratch", "cheap")) if n.endswith(".token")], [])


def git_dir():
    """The git directory of this checkout: the self-test of printed_sweep reads `git ls-files` and the scratch copies have no git."""
    return subprocess.run(["git", "-C", REPO, "rev-parse", "--absolute-git-dir"], capture_output=True, text=True, check=True).stdout.strip()


def inject_red(test_file):
    """A mutator for scratch_copy: one failing test class placed before the main block of tools/<test_file>."""
    def mutate(root):
        path = os.path.join(root, "tools", test_file)
        with open(path, encoding="utf-8") as f:
            text = f.read()
        marker = '\nif __name__ == "__main__":'  # the last one: this file's own text mentions the marker in a string above
        at = text.rfind(marker)
        assert at >= 0, test_file
        red = ('\n\nclass SeededRed(unittest.TestCase):\n'
               '    def test_seeded_red(self):\n'
               '        self.fail("seeded red: injected by tools/test_cheap_steps.py")\n')
        with open(path, "w", encoding="utf-8") as f:
            f.write(text[:at] + red + text[at:])
    return mutate


def mutate_label(root):
    """A seeded bad colour in the copy of .github/labels.yml: labels_check must fail on it."""
    path = os.path.join(root, ".github", "labels.yml")
    with open(path, encoding="utf-8") as f:
        text = f.read()
    text, n = re.subn(r'color: "[0-9a-f]{6}"', 'color: "ZZZZZZ"', text, count=1)
    assert n == 1, "no colour line in .github/labels.yml"
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


class SeededRed(unittest.TestCase):
    """Lane 910 (C2): each new step FAILs on a scratch copy with one failing assertion (or bad label) injected, and PASSes on a clean copy."""

    def seeded(self, step, mutate, extra=(), env_for=None):
        bad_root = scratch_copy(extra)
        self.addCleanup(shutil.rmtree, bad_root, ignore_errors=True)
        mutate(bad_root)
        clean_root = scratch_copy(extra)
        self.addCleanup(shutil.rmtree, clean_root, ignore_errors=True)
        bad = run("--only", step, root=bad_root, env_extra=env_for(bad_root) if env_for else None)
        good = run("--only", step, root=clean_root, env_extra=env_for(clean_root) if env_for else None)
        self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
        self.assertRegex(bad.stdout, r"(?m)^FAIL  %s \(" % step)
        self.assertIn("CHEAP: FAIL", bad.stdout)
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
        self.assertRegex(good.stdout, r"(?m)^PASS  %s \(\d+s\)$" % step)
        self.assertIn("CHEAP: PASS", good.stdout)

    @unittest.skipIf(NESTED, NESTED_SKIP)
    def test_cheap_steps_tests(self):
        self.seeded("cheap_steps_tests", inject_red("test_cheap_steps.py"))

    @unittest.skipIf(NESTED, NESTED_SKIP)
    def test_core_map_tests(self):
        # the test reads the std programs of the tree (core_map.std_tests on the scratch root), so they are copied too
        self.seeded("core_map_tests", inject_red("test_core_map.py"), extra=(os.path.join("prototype", "tests", "std"),))

    @unittest.skipIf(NESTED, NESTED_SKIP)
    def test_printed_sweep_tests(self):
        self.seeded("printed_sweep_tests", inject_red("test_printed_sweep.py"),
                    env_for=lambda root: {"GIT_DIR": git_dir(), "GIT_WORK_TREE": root})

    @unittest.skipIf(NESTED, NESTED_SKIP)
    def test_labels_check(self):
        self.seeded("labels_check", mutate_label, extra=(os.path.join(".github", "labels.yml"),))

    @unittest.skipIf(NESTED, NESTED_SKIP)
    def test_labels_tests(self):
        self.seeded("labels_tests", inject_red("test_labels.py"), extra=(os.path.join(".github", "labels.yml"),))


if __name__ == "__main__":
    unittest.main(verbosity=1)
