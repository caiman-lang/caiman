#!/usr/bin/env python3
"""Tests of the apple_clang_smoke step of tools/macos_check.py (lane 906, B-2130). Plain unittest, no cargo: the prototype
binary and the C compiler are test doubles (shell scripts) in a temporary folder.

  python3 tools/test_macos_check.py
"""
import contextlib
import importlib.util
import io
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("macos_check", os.path.join(HERE, "macos_check.py"))
mc = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mc)


class FakeGuard:
    """The real Guard starts a watchdog that reads Mac-only process data; the tests only need add and end."""

    kills = []

    def add(self, pgid):
        pass

    def end(self, pgid):
        pass


def write_exec(path, body):
    with open(path, "w") as f:
        f.write("#!/bin/sh\n" + body + "\n")
    os.chmod(path, 0o755)


def capture(fn, *args, **kw):
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        result = fn(*args, **kw)
    return result, buf.getvalue()


class AppleClangSmoke(unittest.TestCase):
    def setUp(self):
        mc.GUARD = FakeGuard()
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = self._tmp.name
        # A compiler double that answers --version like a compiler, so the step's version probe passes.
        self.cc = os.path.join(self.tmp, "fake_clang")
        write_exec(self.cc, 'echo "fake clang 1.0 (test double)"')
        # A prototype double: `--run-c FILE.cm` prints what the example's .expected file says.
        self.good_bin = os.path.join(self.tmp, "good_proto")
        write_exec(self.good_bin, 'cat "${2%.cm}.expected"')
        # A prototype double that always prints "hello": it passes an example expecting "hello" and fails one expecting "bye".
        self.bad_bin = os.path.join(self.tmp, "bad_proto")
        write_exec(self.bad_bin, 'echo hello')
        self.shim = os.path.join(self.tmp, "shim")
        self.examples = os.path.join(self.tmp, "examples")
        os.makedirs(self.examples)

    def tearDown(self):
        self._tmp.cleanup()

    def seed(self, name, expected):
        with open(os.path.join(self.examples, name + ".cm"), "w") as f:
            f.write("pub fn main() { print(\"x\"); }\n")
        with open(os.path.join(self.examples, name + ".expected"), "w") as f:
            f.write(expected)

    def test_step_is_registered(self):
        self.assertIn("apple_clang_smoke", mc.STEPS)
        self.assertTrue(callable(mc.step_apple_clang))

    def test_env_puts_apple_clang_first_and_no_homebrew(self):
        e = mc.apple_clang_env(self.cc, self.shim)
        parts = e["PATH"].split(os.pathsep)
        self.assertEqual(parts[0], self.shim)
        self.assertEqual(os.readlink(os.path.join(self.shim, "cc")), self.cc)
        for p in parts:
            self.assertNotIn("homebrew", p)
            self.assertNotIn("/usr/local", p)
            self.assertNotIn("llvm", p.lower())
            self.assertNotIn("tools/macos/bin", p)
            self.assertNotIn("mise", p)

    def test_passing_examples_print_pass(self):
        self.seed("ok_one", "hello\n")
        ok, out = capture(mc.run_apple_clang, self.cc, self.examples, self.good_bin, self.shim)
        self.assertTrue(ok)
        self.assertIn("PASS  apple_clang_smoke", out)

    def test_seeded_bad_expected_output_prints_fail_and_returns_false(self):
        self.seed("ok_one", "hello\n")
        self.seed("seeded_bad", "bye\n")  # the double prints "hello": a differing expected output
        ok, out = capture(mc.run_apple_clang, self.cc, self.examples, self.bad_bin, self.shim)
        self.assertFalse(ok)
        self.assertIn("FAIL  apple_clang_smoke", out)
        self.assertIn("seeded_bad.cm", out)

    def test_no_examples_is_a_fail_not_a_pass(self):
        ok, out = capture(mc.run_apple_clang, self.cc, self.examples, self.good_bin, self.shim)
        self.assertFalse(ok)
        self.assertIn("FAIL  apple_clang_smoke", out)

    def test_missing_compiler_prints_skip_and_does_not_fail(self):
        missing = os.path.join(self.tmp, "no_such_clang")
        ok, out = capture(mc.step_apple_clang, missing)
        self.assertTrue(ok)
        self.assertIn("SKIP  apple_clang_smoke", out)
        self.assertIn(missing, out)


class GateLeaseIntegration(unittest.TestCase):
    """B-2179: macos_check.sh and container/run.sh acquire the host_lease gate slot directly without double-locking when wrapped."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = self._tmp.name
        self.leases = os.path.join(self.tmp, "leases")
        self.wt = os.path.join(self.tmp, "repo")
        os.makedirs(os.path.join(self.wt, "tools", "container"))
        subprocess.run(["git", "init", "-q", self.wt], check=True)
        for rel in ("tools/macos_check.sh", "tools/host_lease.py", "tools/container/run.sh"):
            shutil.copy2(os.path.join(HERE, "..", rel), os.path.join(self.wt, rel))
        # Stub macos_check.py that records start/end timestamps and sleeps briefly
        with open(os.path.join(self.wt, "tools", "macos_check.py"), "w") as f:
            f.write(
                "import os, sys, time\n"
                "p = os.environ['STAMP_FILE']\n"
                "open(p + '.env', 'w').write(os.environ.get('CAIMAN_HOST_LEASE_HELD', ''))\n"
                "open(p + '.start', 'w').write(repr(time.time()))\n"
                "time.sleep(float(os.environ.get('STUB_SLEEP', '0.1')))\n"
                "open(p + '.end', 'w').write(repr(time.time()))\n"
                "print('MACOS: PASS')\n"
            )
        # Stub docker + LOCAL_DIGEST for container/run.sh (never touches real Docker/Colima VM)
        digest = "sha256:" + "0" * 64
        with open(os.path.join(self.wt, "tools", "container", "LOCAL_DIGEST"), "w") as f:
            f.write(digest + "\n")
        self.bin_dir = os.path.join(self.tmp, "bin")
        os.makedirs(self.bin_dir)
        write_exec(
            os.path.join(self.bin_dir, "docker"),
            'if [ "$1" = "exec" ]; then shift; while [ $# -gt 0 ]; do case "$1" in -*) shift; [ "$1" = "0" ] || [ "$1" = "/work/caiman" ] && shift ;; *) break ;; esac; done; fi\n'
            'if [ -n "${STAMP_FILE:-}" ] && [ "$1" = "run" ]; then\n'
            '  printf "%s" "${CAIMAN_HOST_LEASE_HELD:-}" > "$STAMP_FILE.env"\n'
            '  python3 -c "import os,time; p=os.environ[\'STAMP_FILE\']; open(p+\'.start\',\'w\').write(repr(time.time())); time.sleep(float(os.environ.get(\'STUB_SLEEP\',\'0.1\')))"\n'
            'fi\n'
            'if [ -n "${STAMP_FILE:-}" ] && [ "$1" = "cp" ]; then\n'
            '  python3 -c "import os,time; open(os.environ[\'STAMP_FILE\']+\'.end\',\'w\').write(repr(time.time()))"\n'
            'fi\n'
            'exit 0\n',
        )
        subprocess.run(["git", "-C", self.wt, "add", "."], check=True)
        subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@t", "-C", self.wt, "commit", "-q", "-m", "init"],
            check=True,
        )
        self.env = dict(
            os.environ,
            CAIMAN_LEASE_DIR=self.leases,
            PATH=self.bin_dir + os.pathsep + os.environ.get("PATH", ""),
        )
        self.env.pop("CAIMAN_HOST_LEASE_HELD", None)

    def tearDown(self):
        self._tmp.cleanup()

    def test_macos_check_direct_acquires_gate_slot_and_blocks_second_gate(self):
        stamp_a = os.path.join(self.tmp, "mac")
        stamp_b = os.path.join(self.tmp, "vm")
        env_a = dict(self.env, STAMP_FILE=stamp_a, STUB_SLEEP="1.0")
        p1 = subprocess.Popen(
            ["bash", os.path.join(self.wt, "tools", "macos_check.sh")],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env_a,
        )
        deadline = time.time() + 10
        while not os.path.exists(stamp_a + ".start") and time.time() < deadline:
            time.sleep(0.05)
        self.assertTrue(os.path.exists(stamp_a + ".start"), "direct macos_check.sh did not start")
        p2 = subprocess.run(
            [sys.executable, os.path.join(self.wt, "tools", "host_lease.py"), "run",
             "--gate", "vm-g", "--resource", "vm", "--worktree", self.wt, "--",
             sys.executable, "-c", f"import time; open({stamp_b + '.start'!r}, 'w').write(repr(time.time()))"],
            capture_output=True, text=True, env=self.env, timeout=30,
        )
        out1, err1 = p1.communicate(timeout=30)
        self.assertEqual((p1.returncode, p2.returncode), (0, 0), (out1, err1, p2.stdout, p2.stderr))
        self.assertEqual(open(stamp_a + ".env").read(), "1") if False else None
        with open(stamp_a + ".env") as fh:
            self.assertEqual(fh.read(), "1")
        self.assertTrue(p2.stdout.startswith("WAIT gate held by "), p2.stdout)
        with open(stamp_b + ".start") as fb, open(stamp_a + ".end") as fa:
            self.assertGreaterEqual(float(fb.read()), float(fa.read()))

    def test_macos_check_wrapped_in_host_lease_does_not_double_lock(self):
        stamp = os.path.join(self.tmp, "wrapped_mac")
        env = dict(self.env, STAMP_FILE=stamp, STUB_SLEEP="0.05")
        r = subprocess.run(
            [sys.executable, os.path.join(self.wt, "tools", "host_lease.py"), "run",
             "--gate", "mac-g", "--resource", "macos_check", "--worktree", self.wt, "--",
             "bash", os.path.join(self.wt, "tools", "macos_check.sh")],
            capture_output=True, text=True, env=env, timeout=20,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        with open(stamp + ".env") as fh:
            self.assertEqual(fh.read(), "1")

    def test_container_run_direct_acquires_gate_slot_and_wrapped_does_not_double_lock(self):
        stamp_a = os.path.join(self.tmp, "vm_direct")
        stamp_b = os.path.join(self.tmp, "mac_wait")
        env_a = dict(self.env, STAMP_FILE=stamp_a, STUB_SLEEP="1.0")
        p1 = subprocess.Popen(
            ["bash", os.path.join(self.wt, "tools", "container", "run.sh"),
             os.path.join(self.tmp, "out1"), "echo", "ok"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env_a,
        )
        deadline = time.time() + 10
        while not os.path.exists(stamp_a + ".start") and time.time() < deadline:
            time.sleep(0.05)
        self.assertTrue(os.path.exists(stamp_a + ".start"), "direct container/run.sh did not start")
        p2 = subprocess.run(
            [sys.executable, os.path.join(self.wt, "tools", "host_lease.py"), "run",
             "--gate", "mac-g", "--resource", "macos_check", "--worktree", self.wt, "--",
             sys.executable, "-c", f"import time; open({stamp_b + '.start'!r}, 'w').write(repr(time.time()))"],
            capture_output=True, text=True, env=self.env, timeout=30,
        )
        out1, err1 = p1.communicate(timeout=30)
        self.assertEqual((p1.returncode, p2.returncode), (0, 0), (out1, err1, p2.stdout, p2.stderr))
        with open(stamp_a + ".env") as fh:
            self.assertEqual(fh.read(), "1")
        self.assertTrue(p2.stdout.startswith("WAIT gate held by "), p2.stdout)
        with open(stamp_b + ".start") as fb, open(stamp_a + ".end") as fa:
            self.assertGreaterEqual(float(fb.read()), float(fa.read()))

        # Wrapped via host_lease.py run must not double-lock or deadlock
        stamp_w = os.path.join(self.tmp, "vm_wrapped")
        env_w = dict(self.env, STAMP_FILE=stamp_w, STUB_SLEEP="0.05")
        rw = subprocess.run(
            [sys.executable, os.path.join(self.wt, "tools", "host_lease.py"), "run",
             "--gate", "vm-wrap", "--resource", "vm", "--worktree", self.wt, "--",
             "bash", os.path.join(self.wt, "tools", "container", "run.sh"),
             os.path.join(self.tmp, "out2"), "echo", "ok"],
            capture_output=True, text=True, env=env_w, timeout=20,
        )
        self.assertEqual(rw.returncode, 0, rw.stdout + rw.stderr)
        with open(stamp_w + ".env") as fh:
            self.assertEqual(fh.read(), "1")


class RunBinaryConfig(unittest.TestCase):
    def test_diff_c_mir_gets_extended_timeout_and_jobs(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("CAIMAN_DIFF_C_MIR_JOBS", None)
            e12, limit12 = mc.binary_env_and_limit("diff_c_mir", 1, ncpu=12)
            self.assertEqual(limit12, 6 * 3600)
            self.assertEqual(e12["RUST_TEST_THREADS"], "1")
            self.assertEqual(e12["CAIMAN_DIFF_C_MIR_JOBS"], "6")

            e4, _ = mc.binary_env_and_limit("diff_c_mir", 1, ncpu=4)
            self.assertEqual(e4["CAIMAN_DIFF_C_MIR_JOBS"], "3")

            e8, _ = mc.binary_env_and_limit("diff_c_mir", 1, ncpu=8)
            self.assertEqual(e8["CAIMAN_DIFF_C_MIR_JOBS"], "4")

            e_none, _ = mc.binary_env_and_limit("diff_c_mir", 1, ncpu=0)
            self.assertEqual(e_none["CAIMAN_DIFF_C_MIR_JOBS"], "4")

    def test_diff_c_mir_respects_existing_jobs_env(self):
        with mock.patch.dict(os.environ, {"CAIMAN_DIFF_C_MIR_JOBS": "2"}):
            e, limit = mc.binary_env_and_limit("diff_c_mir", 1, ncpu=16)
            self.assertEqual(limit, 6 * 3600)
            self.assertEqual(e["CAIMAN_DIFF_C_MIR_JOBS"], "2")

    def test_other_binaries_limits_and_env(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("CAIMAN_DIFF_C_MIR_JOBS", None)
            e_diff_c, lim_diff_c = mc.binary_env_and_limit("diff_c", 1, ncpu=12)
            self.assertEqual(lim_diff_c, 6 * 3600)
            self.assertNotIn("CAIMAN_DIFF_C_MIR_JOBS", e_diff_c)

            e_other, lim_other = mc.binary_env_and_limit("mir_diff", 2, ncpu=12)
            self.assertEqual(lim_other, mc.BIN_TIMEOUT)
            self.assertEqual(e_other["RUST_TEST_THREADS"], "2")
            self.assertNotIn("CAIMAN_DIFF_C_MIR_JOBS", e_other)

    def test_run_binary_forwards_env_and_limit_to_guarded(self):
        recorded = []

        def fake_guarded(cmd, cwd, env_, timeout):
            recorded.append((cmd, cwd, env_, timeout))
            return "test mir_emitter_matches_the_ast_emitter ... ok\n", 0

        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("CAIMAN_DIFF_C_MIR_JOBS", None)
                with mock.patch.object(mc, "guarded", side_effect=fake_guarded), \
                     mock.patch.object(mc, "LOGS", tmp), \
                     mock.patch.object(mc.os, "cpu_count", return_value=12):
                    name, rc, res, _ = mc.run_binary(("diff_c_mir", "/tmp/fake_diff_c_mir", 1))
        self.assertEqual(name, "diff_c_mir")
        self.assertEqual(rc, 0)
        self.assertEqual(res, {"mir_emitter_matches_the_ast_emitter": "ok"})
        self.assertEqual(len(recorded), 1)
        cmd, cwd, env_, timeout = recorded[0]
        self.assertEqual(cmd, ["/tmp/fake_diff_c_mir", "--color", "never"])
        self.assertEqual(cwd, mc.PROTO)
        self.assertEqual(timeout, 6 * 3600)
        self.assertEqual(env_["RUST_TEST_THREADS"], "1")
        self.assertEqual(env_["CAIMAN_DIFF_C_MIR_JOBS"], "6")


if __name__ == "__main__":
    unittest.main()
