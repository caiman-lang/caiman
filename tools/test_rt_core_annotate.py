#!/usr/bin/env python3
"""Tests of tools/rt_core_annotate.py: the --regenerate guard (B-247) and the check that tools/core_map.py --check runs (B-121), lane 237;
the sigaction, setitimer and sigprocmask syscalls (B-942) and the estimate snapshot that catches a stale line (B-127), lane 394.
Each test works on a copy of runtime/; the real files are never written."""
import contextlib, io, json, os, re, shutil, sys, tempfile, unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rt_core_annotate as rca  # noqa: E402
import core_map as cm  # noqa: E402


def run(argv, rt):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        rc = rca.main(argv, rt)
    return rc, out.getvalue()


def snapshot(rt):
    return {os.path.join(d, f): open(os.path.join(d, f)).read() for d, _, fs in os.walk(rt) for f in fs if f.endswith(".h")}


class Guard(unittest.TestCase):
    def setUp(self):
        self.rt = os.path.join(tempfile.mkdtemp(), "runtime")
        self.addCleanup(shutil.rmtree, os.path.dirname(self.rt))
        shutil.copytree(rca.RT, self.rt, ignore=shutil.ignore_patterns("tests"))

    def test_regenerate_without_hot_refuses_and_writes_nothing(self):
        before = snapshot(self.rt)
        rc, out = run(["--regenerate"], self.rt)
        self.assertEqual(rc, 2)
        self.assertEqual(snapshot(self.rt), before)
        self.assertIn("runtime.rt_alloc.rt_frame_alloc hot=", out)     # a curated value is named

    def test_default_mode_keeps_curated_lines(self):
        before = snapshot(self.rt)
        rc, _ = run([], self.rt)
        self.assertEqual(rc, 0)
        self.assertEqual(snapshot(self.rt), before)

    def test_check_fails_on_a_missing_line_and_default_mode_restores_it(self):
        path = os.path.join(self.rt, "os", "linux", "sys.h")
        lines = open(path).read().split("\n")
        k = next(i for i, l in enumerate(lines) if l.startswith("// core: id=runtime.sys.rt_os_ctx_pc "))
        del lines[k]
        open(path, "w").write("\n".join(lines))
        rc, out = run(["--check"], self.rt)
        self.assertEqual(rc, 1)
        self.assertIn("os/linux/sys.h: 1 function(s) have no core comment", out)
        self.assertEqual(run([], self.rt)[0], 0)
        self.assertEqual(run(["--check"], self.rt)[0], 0)

    def test_core_map_check_includes_the_annotation_check(self):
        root = os.path.dirname(self.rt)
        for d in ("bench", "std"):
            if os.path.isdir(os.path.join(os.path.dirname(rca.RT), d)):
                shutil.copytree(os.path.join(os.path.dirname(rca.RT), d), os.path.join(root, d), ignore=shutil.ignore_patterns("results", "*.cm"))
        path = os.path.join(self.rt, "os", "linux", "sys.h")
        lines = open(path).read().split("\n")
        k = next(i for i, l in enumerate(lines) if l.startswith("// core: id=runtime.sys.rt_os_ctx_pc "))
        del lines[k]
        open(path, "w").write("\n".join(lines))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc_bad = cm.main(["--check", "--root", root])
        self.assertEqual(rc_bad, 1)
        self.assertIn("have no core comment", out.getvalue())


def add_call(rt, fn, call="read(0, 0, 0);"):
    """Adds one statement as the first line of the body of fn in the header that defines it; returns the path."""
    for d, _, fs in os.walk(rt):
        for f in fs:
            path = os.path.join(d, f)
            if f.endswith(".h") and "portable" not in d and "macos" not in d:
                lines = open(path).read().split("\n")
                for i, l in enumerate(lines):
                    if l.startswith("static inline") and (" %s(" % fn) in l and l.rstrip().endswith("{"):
                        lines.insert(i + 1, "    " + call)
                        open(path, "w").write("\n".join(lines))
                        return path
    raise AssertionError(fn)


class SignalSyscalls(unittest.TestCase):
    """B-942: sigaction, setitimer and sigprocmask are syscalls."""

    def estimate(self, name):
        files = [m.group(1) for m in (re.match(r'#include "([^"]+)"', l) for l in open(os.path.join(rca.RT, "rt.h"))) if m] + rca.EXTRA
        funcs = rca.analyse(sorted(set(files)))
        closed = rca.closure(funcs)
        return closed[name][0]

    def test_arm_and_disarm_make_two_syscalls(self):
        self.assertEqual(self.estimate("rt_os_arm"), 2)
        self.assertEqual(self.estimate("rt_os_disarm"), 2)

    def test_the_three_names_are_in_the_table(self):
        self.assertLessEqual({"sigaction", "setitimer", "sigprocmask"}, rca.SYSCALLS)

    def test_the_lines_of_arm_and_disarm_say_two_syscalls(self):
        text = open(os.path.join(rca.RT, "os", "linux", "sys.h")).read()
        for fn in ("rt_os_arm", "rt_os_disarm"):
            m = re.search(r"^// core: id=runtime\.sys\.%s (.*)$" % fn, text, re.M)
            self.assertIn("cost=syscall", m.group(1))
            self.assertIn("syscalls=2", m.group(1))


class EstimateSnapshot(unittest.TestCase):
    """B-127: runtime/core_estimates.json records the estimates a person last reviewed; --check fails where a body edit moved one."""

    def setUp(self):
        self.rt = os.path.join(tempfile.mkdtemp(), "runtime")
        self.addCleanup(shutil.rmtree, os.path.dirname(self.rt))
        shutil.copytree(rca.RT, self.rt, ignore=shutil.ignore_patterns("tests"))

    def test_the_tree_passes_and_the_snapshot_lists_every_function(self):
        rc, out = run(["--check"], self.rt)
        self.assertEqual(rc, 0, out)
        snap = json.load(open(os.path.join(rca.RT, "core_estimates.json")))
        m = re.search(r"estimates: (\d+) functions", out)
        self.assertEqual(int(m.group(1)), len(snap))
        self.assertEqual(set(snap["runtime.sys.rt_os_arm"]), {"cost", "alloc", "syscalls"})

    def test_an_added_syscall_makes_check_name_the_function_and_accept_clears_it(self):
        add_call(self.rt, "rt_free_block")
        rc, out = run(["--check"], self.rt)
        self.assertEqual(rc, 1)
        line = next(l for l in out.split("\n") if l.startswith("stale? runtime.rt_alloc.rt_free_block:"))
        self.assertIn("estimate was cost=O1 alloc=no syscalls=0, now cost=syscall alloc=no syscalls=1", line)
        self.assertIn("rt_core_annotate.py --accept-estimates", line)
        before = snapshot(self.rt)
        rc, _ = run(["--accept-estimates"], self.rt)
        self.assertEqual(rc, 0)
        self.assertEqual(snapshot(self.rt), before)      # headers are not touched
        self.assertEqual(run(["--check"], self.rt)[0], 0)

    def test_a_comment_only_edit_does_not_fire(self):
        add_call(self.rt, "rt_free_block", "/* a comment */ // and another")
        self.assertEqual(run(["--check"], self.rt)[0], 0)

    def test_a_function_with_a_line_and_no_snapshot_entry_fails(self):
        path = os.path.join(self.rt, "core_estimates.json")
        snap = json.load(open(path))
        del snap["runtime.sys.rt_os_ctx_pc"]
        json.dump(snap, open(path, "w"))
        rc, out = run(["--check"], self.rt)
        self.assertEqual(rc, 1)
        self.assertIn("stale? runtime.sys.rt_os_ctx_pc: no snapshot entry", out)

    def test_default_mode_adds_a_new_function_to_the_snapshot(self):
        path = os.path.join(self.rt, "os", "linux", "sys.h")
        lines = open(path).read().split("\n")
        k = next(i for i, l in enumerate(lines) if l.startswith("// core: id=runtime.sys.rt_os_ctx_pc "))
        del lines[k]
        open(path, "w").write("\n".join(lines))
        snap_path = os.path.join(self.rt, "core_estimates.json")
        snap = json.load(open(snap_path))
        del snap["runtime.sys.rt_os_ctx_pc"]
        json.dump(snap, open(snap_path, "w"))
        self.assertEqual(run([], self.rt)[0], 0)
        self.assertIn("runtime.sys.rt_os_ctx_pc", json.load(open(snap_path)))
        self.assertEqual(run(["--check"], self.rt)[0], 0)

    def test_core_map_check_runs_the_snapshot_check(self):
        root = os.path.dirname(self.rt)
        for d in ("bench", "std"):
            if os.path.isdir(os.path.join(os.path.dirname(rca.RT), d)):
                shutil.copytree(os.path.join(os.path.dirname(rca.RT), d), os.path.join(root, d), ignore=shutil.ignore_patterns("results", "*.cm"))
        add_call(self.rt, "rt_free_block")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = cm.main(["--check", "--root", root])
        self.assertEqual(rc, 1)
        self.assertIn("stale? runtime.rt_alloc.rt_free_block", out.getvalue())


if __name__ == "__main__":
    unittest.main()
