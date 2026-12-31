#!/usr/bin/env python3
"""Tests for tools/host_lease.py (lane 893). Run: python3 tools/test_host_lease.py   (stdlib only).
Every test uses its own temporary lease folder and temporary git worktrees; no test touches the repository."""
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(REPO, "tools", "host_lease.py")
PY = sys.executable
GIT = ["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid"]


def sh_count(marker, code=3):
    """A command that appends one line to marker each time it runs, then exits with code."""
    return ["sh", "-c", 'echo x >> "$1"; exit ' + str(code), "sh", marker]


def read_text(path):
    with open(path) as f:
        return f.read()


def runs_of(marker):
    return len(read_text(marker).split()) if os.path.exists(marker) else 0


class LeaseCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = self._tmp.name
        self.leases = os.path.join(self.tmp, "leases")
        self.env = dict(os.environ, CAIMAN_LEASE_DIR=self.leases)
        self.children = []

    def tearDown(self):
        # A test that kills its own runner may leave the command it started; stop those too.
        for pid in self.children:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
        self._tmp.cleanup()

    def repo(self, name="wt"):
        """A fresh git worktree with one commit, under the temporary folder."""
        path = os.path.join(self.tmp, name)
        os.makedirs(path)
        subprocess.run(["git", "init", "-q", path], check=True)
        with open(os.path.join(path, "tracked.txt"), "w") as f:
            f.write("one\n")
        subprocess.run(["git", "-C", path, "add", "tracked.txt"], check=True)
        subprocess.run(GIT + ["-C", path, "commit", "-q", "-m", "init"], check=True)
        return path

    def run_tool(self, *args, timeout=60):
        return subprocess.run([PY, TOOL, *args], capture_output=True, text=True, env=self.env, timeout=timeout)

    def lease_run(self, wt, gate, command, resource="vm", extra=()):
        return self.run_tool("run", "--gate", gate, "--resource", resource, "--worktree", wt, *extra, "--", *command)


class CapacityAndAttach(LeaseCase):
    def test_second_vm_run_waits_and_starts_after_the_first_ends(self):
        wt1, wt2 = self.repo("wt1"), self.repo("wt2")
        # Each command writes its start and its end time; the second must start after the first ends.
        timer = ("import sys,time; p=sys.argv[1]; open(p+'.start','w').write(repr(time.time())); "
                 "time.sleep(1.5); open(p+'.end','w').write(repr(time.time()))")
        stamp_a, stamp_b = os.path.join(self.tmp, "a"), os.path.join(self.tmp, "b")
        first = subprocess.Popen([PY, TOOL, "run", "--gate", "g-first", "--resource", "vm", "--worktree", wt1, "--",
                                  PY, "-c", timer, stamp_a], stdout=subprocess.PIPE, text=True, env=self.env)
        self.assertEqual(first.stdout.readline().split()[0], "RUN")
        second = subprocess.Popen([PY, TOOL, "run", "--gate", "g-second", "--resource", "vm", "--worktree", wt2, "--",
                                   PY, "-c", timer, stamp_b], stdout=subprocess.PIPE, text=True, env=self.env)
        out2 = second.communicate(timeout=60)[0].splitlines()
        first.communicate(timeout=60)
        first.stdout.close()
        self.assertEqual((first.returncode, second.returncode), (0, 0))
        self.assertTrue(out2[0].startswith("WAIT gate held by "), out2)
        self.assertIn(wt1, out2[0])
        start_a, end_a = (float(read_text(stamp_a + s)) for s in (".start", ".end"))
        start_b, end_b = (float(read_text(stamp_b + s)) for s in (".start", ".end"))
        print(f"\n  first  start {start_a:.3f} end {end_a:.3f}\n  second start {start_b:.3f} end {end_b:.3f}\n  {out2[0]}")
        self.assertGreaterEqual(start_b, end_a, "the second run started before the first ended")

    def test_same_key_while_running_attaches_and_takes_its_exit_code(self):
        wt = self.repo()
        marker = os.path.join(self.tmp, "m")
        cmd = ["sh", "-c", 'echo x >> "$1"; sleep 1.5; exit 3', "sh", marker]
        first = subprocess.Popen([PY, TOOL, "run", "--gate", "g", "--resource", "vm", "--worktree", wt, "--", *cmd],
                                 stdout=subprocess.PIPE, text=True, env=self.env)
        self.assertEqual(first.stdout.readline().split()[0], "RUN")
        second = self.lease_run(wt, "g", sh_count(marker, 9))
        first.communicate(timeout=60)
        first.stdout.close()
        self.assertEqual(second.returncode, 3, second.stdout)  # the stored code of the first run, not 9
        self.assertTrue(second.stdout.startswith("ATTACH "), second.stdout)
        self.assertEqual(runs_of(marker), 1, "the same key must not run twice")


class OneGateAtATime(LeaseCase):
    """Lane 893 diagnoses: a macOS check and a VM gate overlapping made timing tests fail, so every gate takes the
    one host gate slot, whatever its resource."""

    def test_macos_check_waits_for_a_vm_gate_and_the_reverse(self):
        wt1, wt2 = self.repo("wt1"), self.repo("wt2")
        timer = ("import sys,time; p=sys.argv[1]; open(p+'.start','w').write(repr(time.time())); "
                 "time.sleep(1.0); open(p+'.end','w').write(repr(time.time()))")
        stamp_vm, stamp_mac = os.path.join(self.tmp, "vm"), os.path.join(self.tmp, "mac")
        first = subprocess.Popen([PY, TOOL, "run", "--gate", "g-vm", "--resource", "vm", "--worktree", wt1, "--",
                                  PY, "-c", timer, stamp_vm], stdout=subprocess.PIPE, text=True, env=self.env)
        self.assertEqual(first.stdout.readline().split()[0], "RUN")
        second = subprocess.Popen([PY, TOOL, "run", "--gate", "g-mac", "--resource", "macos_check", "--worktree", wt2,
                                   "--", PY, "-c", timer, stamp_mac], stdout=subprocess.PIPE, text=True, env=self.env)
        out2 = second.communicate(timeout=60)[0].splitlines()
        first.communicate(timeout=60)
        first.stdout.close()
        self.assertEqual((first.returncode, second.returncode), (0, 0))
        self.assertTrue(out2[0].startswith("WAIT gate held by "), out2)
        self.assertGreaterEqual(float(read_text(stamp_mac + ".start")), float(read_text(stamp_vm + ".end")),
                                "a macos_check run overlapped a vm gate")

    def test_two_macos_checks_never_run_together(self):
        wt1, wt2 = self.repo("wt1"), self.repo("wt2")
        timer = ("import sys,time; p=sys.argv[1]; open(p+'.start','w').write(repr(time.time())); "
                 "time.sleep(1.0); open(p+'.end','w').write(repr(time.time()))")
        stamp_a, stamp_b = os.path.join(self.tmp, "a"), os.path.join(self.tmp, "b")
        first = subprocess.Popen([PY, TOOL, "run", "--gate", "g-a", "--resource", "macos_check", "--worktree", wt1,
                                  "--", PY, "-c", timer, stamp_a], stdout=subprocess.PIPE, text=True, env=self.env)
        self.assertEqual(first.stdout.readline().split()[0], "RUN")
        second = subprocess.Popen([PY, TOOL, "run", "--gate", "g-b", "--resource", "macos_check", "--worktree", wt2,
                                   "--", PY, "-c", timer, stamp_b], stdout=subprocess.PIPE, text=True, env=self.env)
        out2 = second.communicate(timeout=60)[0].splitlines()
        first.communicate(timeout=60)
        first.stdout.close()
        self.assertTrue(out2[0].startswith("WAIT gate held by "), out2)
        self.assertGreaterEqual(float(read_text(stamp_b + ".start")), float(read_text(stamp_a + ".end")))


class ReuseAndDirty(LeaseCase):
    def test_finished_clean_run_is_reused_and_force_runs_again(self):
        wt = self.repo()
        marker = os.path.join(self.tmp, "m")
        first = self.lease_run(wt, "g", sh_count(marker, 3))
        self.assertEqual(first.returncode, 3)
        self.assertTrue(first.stdout.startswith("RUN "), first.stdout)
        again = self.lease_run(wt, "g", sh_count(marker, 3))
        self.assertEqual(again.returncode, 3)
        self.assertTrue(again.stdout.startswith("REUSE FAIL "), again.stdout)
        self.assertEqual(runs_of(marker), 1, "REUSE must not run the command")
        forced = self.lease_run(wt, "g", sh_count(marker, 3), extra=("--force",))
        self.assertTrue(forced.stdout.startswith("RUN "), forced.stdout)
        self.assertEqual(runs_of(marker), 2)

    def test_dirty_worktree_never_reuses(self):
        wt = self.repo()
        marker = os.path.join(self.tmp, "m")
        self.assertTrue(self.lease_run(wt, "g", sh_count(marker, 0)).stdout.startswith("RUN "))
        with open(os.path.join(wt, "tracked.txt"), "a") as f:
            f.write("edited\n")
        dirty = self.lease_run(wt, "g", sh_count(marker, 0))
        self.assertTrue(dirty.stdout.startswith("RUN "), dirty.stdout)
        self.assertEqual(runs_of(marker), 2, "a dirty tree re-runs")
        # The run made in a dirty tree is never reused, even after the tree is clean again.
        subprocess.run(GIT + ["-C", wt, "checkout", "-q", "--", "tracked.txt"], check=True)
        clean = self.lease_run(wt, "g", sh_count(marker, 0))
        self.assertTrue(clean.stdout.startswith("RUN "), clean.stdout)
        self.assertEqual(runs_of(marker), 3)


class Crash(LeaseCase):
    def start_victim(self, wt, gate, command):
        victim = subprocess.Popen([PY, TOOL, "run", "--gate", gate, "--resource", "vm", "--worktree", wt, "--", *command],
                                  stdout=subprocess.PIPE, text=True, env=self.env)
        self.assertEqual(victim.stdout.readline().split()[0], "RUN")
        runs = os.path.join(self.leases, "runs")
        child = json.loads(read_text(os.path.join(runs, os.listdir(runs)[0], "run.json")))["child"]
        self.children.append(child)
        return victim, child

    def test_kill_nine_of_wrapper_and_command_releases_the_lease(self):
        wt1, wt2 = self.repo("wt1"), self.repo("wt2")
        victim, child = self.start_victim(wt1, "g-hang", ["sh", "-c", "sleep 30"])
        victim.send_signal(signal.SIGKILL)
        victim.wait(timeout=30)
        victim.stdout.close()
        os.kill(child, signal.SIGKILL)
        time.sleep(0.5)  # let the kernel reap the command and drop its copy of the locks
        nxt = self.lease_run(wt2, "g-next", sh_count(os.path.join(self.tmp, "m"), 0))
        self.assertTrue(nxt.stdout.startswith("RUN "), nxt.stdout)
        self.assertEqual(nxt.returncode, 0)

    def test_kill_nine_of_wrapper_keeps_the_lease_while_the_command_runs(self):
        wt1, wt2 = self.repo("wt1"), self.repo("wt2")
        victim, child = self.start_victim(wt1, "g-sleep", ["sh", "-c", "sleep 3"])
        t0 = time.time()
        victim.send_signal(signal.SIGKILL)
        victim.wait(timeout=30)
        victim.stdout.close()
        stamp = os.path.join(self.tmp, "second.start")
        nxt = self.lease_run(wt2, "g-second", ["sh", "-c", 'date +%s > "$1"', "sh", stamp])
        t1 = time.time()
        lines = nxt.stdout.splitlines()
        self.assertTrue(lines[0].startswith("WAIT gate held by "), nxt.stdout)
        self.assertTrue(lines[1].startswith("RUN "), nxt.stdout)
        self.assertGreaterEqual(t1 - t0, 2.0, "the second run did not wait for the orphaned command")
        print(f"\n  second run started {t1 - t0:.1f}s after the wrapper was killed (command sleeps 3s)")


class UnwritableLeaseDir(LeaseCase):
    """B-2180: an unwritable CAIMAN_LEASE_DIR prints a single-line error naming the path and exits non-zero."""

    def assert_clean_error(self, bad_dir):
        wt = self.repo()
        res = subprocess.run(
            [PY, TOOL, "run", "--gate", "g", "--resource", "vm", "--worktree", wt, "--", "true"],
            capture_output=True, text=True, env=dict(os.environ, CAIMAN_LEASE_DIR=bad_dir), timeout=30,
        )
        self.assertNotEqual(res.returncode, 0, "expected non-zero exit for unwritable lease dir")
        combined = (res.stdout + res.stderr).strip()
        self.assertNotIn("Traceback", combined, combined)
        lines = [ln for ln in combined.splitlines() if ln.strip()]
        self.assertEqual(len(lines), 1, f"expected single-line error, got: {lines!r}")
        self.assertIn(bad_dir, lines[0], f"expected path {bad_dir!r} in error line: {lines[0]!r}")

    def test_file_parent_as_lease_dir_prints_one_line_error(self):
        blocker = os.path.join(self.tmp, "not_a_dir")
        with open(blocker, "w") as f:
            f.write("x\n")
        self.assert_clean_error(os.path.join(blocker, "leases"))

    def test_readonly_parent_lease_dir_prints_one_line_error(self):
        if os.geteuid() == 0:
            self.skipTest("root bypasses directory mode 0555")
        ro = os.path.join(self.tmp, "ro")
        os.makedirs(ro)
        os.chmod(ro, 0o555)
        try:
            self.assert_clean_error(os.path.join(ro, "leases"))
        finally:
            os.chmod(ro, 0o755)


class HoldAndParentEnv(LeaseCase):
    """B-2179: `host_lease.py hold` takes the host gate slot for direct script runs and `run` exports CAIMAN_HOST_LEASE_HELD=1."""

    def test_run_sets_parent_held_env_and_hold_skips_double_lock(self):
        wt = self.repo()
        out_file = os.path.join(self.tmp, "env.txt")
        # Inside `host_lease.py run`, CAIMAN_HOST_LEASE_HELD=1 is set and a nested `hold` does not deadlock.
        r = self.lease_run(
            wt, "g-wrap",
            [PY, TOOL, "hold", "--resource", "macos_check", "--worktree", wt, "--",
             PY, "-c", f"import os; open({out_file!r}, 'w').write(os.environ.get('CAIMAN_HOST_LEASE_HELD', ''))"],
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(read_text(out_file), "1")

    def test_hold_blocks_overlapping_run_gate(self):
        wt1, wt2 = self.repo("wt1"), self.repo("wt2")
        stamp_a, stamp_b = os.path.join(self.tmp, "a"), os.path.join(self.tmp, "b")
        timer = ("import sys,time; p=sys.argv[1]; open(p+'.start','w').write(repr(time.time())); "
                 "time.sleep(1.0); open(p+'.end','w').write(repr(time.time()))")
        p1 = subprocess.Popen(
            [PY, TOOL, "hold", "--resource", "macos_check", "--worktree", wt1, "--", PY, "-c", timer, stamp_a],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=self.env,
        )
        deadline = time.time() + 10
        while not os.path.exists(stamp_a + ".start") and time.time() < deadline:
            time.sleep(0.05)
        self.assertTrue(os.path.exists(stamp_a + ".start"))
        p2 = subprocess.Popen(
            [PY, TOOL, "run", "--gate", "g2", "--resource", "vm", "--worktree", wt2, "--", PY, "-c", timer, stamp_b],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=self.env,
        )
        out2, err2 = p2.communicate(timeout=30)
        out1, err1 = p1.communicate(timeout=30)
        self.assertEqual((p1.returncode, p2.returncode), (0, 0), (out1, err1, out2, err2))
        self.assertTrue(out2.startswith("WAIT gate held by "), out2)
        self.assertGreaterEqual(float(read_text(stamp_b + ".start")), float(read_text(stamp_a + ".end")))




if __name__ == "__main__":
    unittest.main(verbosity=2)
