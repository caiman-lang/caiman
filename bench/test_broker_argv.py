#!/usr/bin/env python3
"""Lane 483 (B-1533, B-1560): the broker takes five positional arguments (segment, port, policy, window ms, sendfile flag;
broker/broker.cm `main`, DECISIONS 117.313), so a bench script that starts the binary directly builds its list with
bench/broker_argv.py `broker_argv`, never by hand.

  python3 bench/test_broker_argv.py        (or: python3 -m unittest bench.test_broker_argv)

Two parts, standard library only, no compiler needed:
 - the sweep: an `ast` walk over every bench/**/*.py and tools/**/*.py that fails on a list or tuple literal (or a `+`
   chain of list literals) whose second-last element is a policy string (`none` or `fsync`) and last element is not `"0"`
   or `"1"`: the four-argument form `... segment, port, policy, window`. bench/broker_argv.py is the one exempt file.
 - the self-tests of the helper, and (when the broker binary is built under scratch/broker) one live READY check."""
import ast, os, signal, subprocess, sys, tempfile, threading, unittest
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE)
POLICIES = ("none", "fsync")
EXEMPT = {os.path.join("bench", "broker_argv.py"): "builds the list"}  # repo-relative path -> reason
SKIP_DIRS = {"target", "node_modules", "__pycache__", ".git", "scratch"}
BROKER_BIN = os.path.join(REPO, "scratch", "broker", "caiman-broker-bin")


def bench_files():
    for base in (HERE, os.path.join(REPO, "tools")):
        if not os.path.isdir(base):
            continue
        for root, dirs, files in os.walk(base):
            dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS)
            for f in sorted(files):
                if f.endswith(".py"):
                    yield os.path.join(root, f)


def _is_str(node):
    return isinstance(node, ast.Constant) and isinstance(node.value, str)


def _is_zero_or_one_str(node):
    return _is_str(node) and node.value in ("0", "1")


def _four_arg_tail(elts, min_len=5):
    """True when a broker argv sequence ends with a policy constant and a last element that is not `"0"` or `"1"`."""
    return (len(elts) >= min_len and _is_str(elts[-2]) and elts[-2].value in POLICIES
            and not _is_zero_or_one_str(elts[-1]))


def _chain_tail(node):
    """The elements of the list literals at the right end of a `a + b + [..] + [..]` chain (the part that is known)."""
    ops = []
    while isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        ops.append(node.right)
        node = node.left
    ops.append(node)
    elts = []
    for op in ops:  # right to left
        if not isinstance(op, (ast.List, ast.Tuple)):
            break
        elts = list(op.elts) + elts
    return elts


def four_argument_sites(source, filename="<src>"):
    """Line numbers of the list literals in `source` that end with a policy and a window and no sendfile flag."""
    hits = set()
    for node in ast.walk(ast.parse(source, filename)):
        if isinstance(node, (ast.List, ast.Tuple)) and _four_arg_tail(node.elts, min_len=5):
            hits.add(node.lineno)
        elif (isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add)
              and _four_arg_tail(_chain_tail(node), min_len=2)
              and not (isinstance(node.right, (ast.List, ast.Tuple)) and _four_arg_tail(node.right.elts, min_len=5))):
            hits.add(node.lineno)  # a split tail such as `pre + [.., "none"] + ["5"]` (a whole tail is caught as the list)
    return sorted(hits)


def sweep():
    """[(repo-relative file, line)] of every four-argument broker list under bench/ and tools/."""
    found = []
    for path in bench_files():
        rel = os.path.relpath(path, REPO)
        if rel in EXEMPT:
            continue
        with open(path, encoding="utf-8") as fh:
            src = fh.read()
        found += [(rel, ln) for ln in four_argument_sites(src, rel)]
    return found


def helper():
    import broker_argv  # inside the test so a missing helper is an error of the self-tests, not of the sweep
    return broker_argv


class Sweep(unittest.TestCase):
    def test_detector(self):
        bad = [
            "x = [b, seg, str(port), 'none', '5']",
            "x = (b, seg, p, 'fsync', '5')",
            "x = [b, seg, p, 'none', str(5)]",
            "x = [b, seg, p, 'none', f'{w}']",
            "x = [b, seg, p, 'none', w]",
            "x = [b, seg, p, 'none', 5]",
            "x = pre + [b, seg, p, 'none', '5']",
            "x = pre + [b, seg, p, 'none'] + ['5']",
            "x = pre + ['none', str(5)]",
        ]
        good = ["x = [b, seg, p, 'none', '5', '0']", "x = [b, seg, p, 'none', '5', '1']", "x = ['none', '5', 'extra']",
                "x = [b, seg, p, 'none', '0']", "x = [b, seg, p, 'fsync', '1']",
                "x = pre + broker_argv(b, seg, p)", "x = ['a', 'none']", "x = []", "x = ['none', 'five']"]
        for s in bad:
            self.assertEqual(len(four_argument_sites(s)), 1, s)
        for s in good:
            self.assertEqual(four_argument_sites(s), [], s)

    def test_no_four_argument_list_under_bench(self):
        found = sweep()
        self.assertEqual(found, [], "four-argument broker list in bench/ or tools/ (use broker_argv.broker_argv; the broker needs the "
                         "sendfile flag, B-1533 / B-1763):\n" + "\n".join("  %s:%d" % f for f in found))


class Helper(unittest.TestCase):
    def test_order_and_length(self):
        a = helper().broker_argv("/bin/b", "/d/seg", 4321)
        self.assertEqual(a, ["/bin/b", "/d/seg", "4321", "none", "5", "0"])
        self.assertEqual(len(a) - 1, 5)
        self.assertTrue(all(isinstance(x, str) for x in a))

    def test_explicit_values(self):
        a = helper().broker_argv("/bin/b", "/d/seg", 0, policy="fsync", window_ms=20, sendfile=1)
        self.assertEqual(a, ["/bin/b", "/d/seg", "0", "fsync", "20", "1"])
        self.assertEqual(helper().broker_argv("b", "s", 65535)[2], "65535")

    def test_bad_port(self):
        for bad in (-1, 65536, "80", None, 1.5, True):
            with self.assertRaises(ValueError, msg=repr(bad)) as cm:
                helper().broker_argv("b", "s", bad)
            self.assertIn("port", str(cm.exception))

    def test_bad_policy(self):
        for bad in ("sync", "", "NONE", None, 5):
            with self.assertRaises(ValueError, msg=repr(bad)) as cm:
                helper().broker_argv("b", "s", 1, policy=bad)
            self.assertIn("policy", str(cm.exception))

    def test_bad_flag(self):
        for bad in (2, -1, "1", None, True):
            with self.assertRaises(ValueError, msg=repr(bad)) as cm:
                helper().broker_argv("b", "s", 1, sendfile=bad)
            self.assertIn("sendfile", str(cm.exception))

    def test_bad_window(self):
        for bad in (-1, "5", None, 2.5):
            with self.assertRaises(ValueError, msg=repr(bad)) as cm:
                helper().broker_argv("b", "s", 1, window_ms=bad)
            self.assertIn("window", str(cm.exception))

    def test_wrapped_in_front(self):
        a = ["perf", "stat", "-e", "instructions:u", "--"] + helper().broker_argv("/bin/b", "/d/seg", 7)
        self.assertEqual(a[:5], ["perf", "stat", "-e", "instructions:u", "--"])
        self.assertEqual(a[5:], ["/bin/b", "/d/seg", "7", "none", "5", "0"])

    def test_missing_loadgen_one_line(self):
        want = "loadgen2 is not built: run (cd bench/loadgen2 && cargo build --release)"
        with tempfile.TemporaryDirectory() as d:
            missing = os.path.join(d, "loadgen2")
            with self.assertRaises(SystemExit) as cm:
                helper().require_loadgen(missing)
            self.assertEqual(cm.exception.code, want)
            self.assertNotIn("\n", want)
            open(missing, "w").close()  # present, not executable
            with self.assertRaises(SystemExit) as cm:
                helper().require_loadgen(missing)
            self.assertEqual(cm.exception.code, want)
            os.chmod(missing, 0o755)
            helper().require_loadgen(missing)  # executable: returns

    def test_t2b_and_t3c_require_loadgen_before_build(self):
        import types
        import t2b_overhead
        import t3c_compare
        want = helper().LOADGEN_MESSAGE
        with tempfile.TemporaryDirectory() as d:
            old_here = t2b_overhead.HERE
            t2b_overhead.HERE = d
            try:
                with self.assertRaises(SystemExit) as cm:
                    t2b_overhead.loadgen()
                self.assertEqual(cm.exception.code, want)

                exe = os.path.join(d, "loadgen2", "target", "release", "loadgen2")
                os.makedirs(os.path.dirname(exe), exist_ok=True)
                open(exe, "w").close()
                os.chmod(exe, 0o755)
                self.assertEqual(t2b_overhead.loadgen(), (exe, "bench/loadgen2"))

                os.unlink(exe)
                comp = os.path.join(d, "caiman-proto")
                broker = os.path.join(d, "broker.cm")
                open(comp, "w").close()
                open(broker, "w").close()
                called = []
                old_build = t3c_compare.build_static
                old_dirty = t3c_compare.t2c.dirty_lines
                t3c_compare.build_static = lambda *a, **kw: called.append(a)
                t3c_compare.t2c.dirty_lines = lambda: []
                try:
                    args = types.SimpleNamespace(out="scratch/test_t3c_require_loadgen", compiler=comp, broker=broker, smoke=False)
                    with self.assertRaises(SystemExit) as cm2:
                        t3c_compare.cmd_run(args)
                    self.assertEqual(cm2.exception.code, want)
                    self.assertEqual(called, [])
                finally:
                    t3c_compare.build_static = old_build
                    t3c_compare.t2c.dirty_lines = old_dirty
            finally:
                t2b_overhead.HERE = old_here


@unittest.skipUnless(os.access(BROKER_BIN, os.X_OK), "broker not built (bash broker/build.sh)")
class Live(unittest.TestCase):
    def test_broker_prints_ready(self):
        import socket
        s = socket.socket(); s.bind(("127.0.0.1", 0)); port = s.getsockname()[1]; s.close()
        with tempfile.TemporaryDirectory() as d:
            env = dict(os.environ, CAIMAN_TRACE="off")
            p = subprocess.Popen(helper().broker_argv(BROKER_BIN, os.path.join(d, "seg"), port), stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, env=env, text=True)
            timer = threading.Timer(10, p.kill); timer.start()  # 10 s to READY, then the broker is killed
            try:
                line = p.stdout.readline()
                self.assertIn("READY", line, "no READY: " + (p.stderr.read() if p.poll() is not None else ""))
                p.send_signal(signal.SIGTERM)
                p.wait(timeout=30)
            finally:
                timer.cancel()
                if p.poll() is None:
                    p.kill(); p.wait()


if __name__ == "__main__":
    unittest.main()
