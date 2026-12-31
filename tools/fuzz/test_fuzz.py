#!/usr/bin/env python3
"""Tests of the fuzz tools (lane 026): determinism, feature coverage, the reducer on a synthetic predicate.
Run: python3 tools/fuzz/test_fuzz.py"""
import importlib.util
import json
import os
import random
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))


def _load(mod_name, filename, deps=()):
    path = os.path.join(HERE, filename)
    spec = importlib.util.spec_from_file_location(mod_name, path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[mod_name] = mod
    sentinel = object()
    saved_mods = {k: sys.modules.get(k, sentinel) for k, _ in deps}
    saved_path = sys.path[:]
    for k, v in deps:
        sys.modules[k] = v
    try:
        spec.loader.exec_module(mod)
    finally:
        sys.path[:] = saved_path
        for k, prev in saved_mods.items():
            if prev is sentinel:
                sys.modules.pop(k, None)
            else:
                sys.modules[k] = prev
    return mod


def _load_path(mod_name, path):
    saved_path = sys.path[:]
    sys.path.insert(0, os.path.dirname(path))
    try:
        spec = importlib.util.spec_from_file_location(mod_name, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod
    finally:
        sys.path[:] = saved_path


gen = _load("fuzz_gen", "gen.py")
fuzz_run = _load("fuzz_run", "run.py", (("gen", gen),))
red = _load("fuzz_reduce", "reduce.py", (("run", fuzz_run),))
fuzz_report = _load("fuzz_report", "report.py")

# The features the lane lists (C1): ints of all widths, Bytes, Slice, Vec/Map/Option, var params, ownership modes,
# riverflows and channels, packages.
REQUIRED = ["int:" + t for t in gen.INT_TYPES] + [
    "bytes", "slice", "vec", "map", "option", "var_param", "unique_param", "borrow_param", "channel", "spawn", "join", "recv",
    "send", "package", "struct", "enum", "match", "decode", "arena", "race", "for", "while", "break", "continue", "result",
    "question", "recursion", "shift", "cell", "cancel", "pipeline", "resource", "growable",
    # var parameters of an integer, a struct and an enum; reassign after move of Bytes and of a unique struct (lane 241 M2)
    "var_param_int", "var_param_struct", "var_param_enum", "reassign_move_bytes", "reassign_move_unique",
]


class GenTests(unittest.TestCase):
    def test_deterministic_per_seed(self):
        for seed in (0, 1, 17, 301, 4242):
            self.assertEqual(gen.generate(seed), gen.generate(seed))
            self.assertEqual(gen.generate(seed, mutation=gen.mutation_for(seed)), gen.generate(seed, mutation=gen.mutation_for(seed)))

    def test_deterministic_across_processes_and_hash_seeds(self):
        outs = set()
        for hs in ("0", "1", "random"):
            env = dict(os.environ, PYTHONHASHSEED=hs)
            outs.add(subprocess.run([sys.executable, os.path.join(HERE, "gen.py"), "123"], capture_output=True, env=env).stdout)
        self.assertEqual(len(outs), 1)

    def test_seeds_differ(self):
        self.assertNotEqual(gen.generate(1)[0], gen.generate(2)[0])

    def test_feature_coverage_over_300_seeds(self):
        seen = set()
        for seed in range(300):
            first = gen.generate(seed)[0].splitlines()[0]
            seen.update(first[len("// features: "):].split(","))
        missing = [f for f in REQUIRED if f not in seen]
        self.assertEqual(missing, [])

    def test_mutants_cover_every_kind(self):
        kinds = {gen.mutation_for(s) for s in range(len(gen.Gen.MUTANTS))}
        self.assertEqual(kinds, set(gen.Gen.MUTANTS))

    def test_wide_bytes_getters_covered_across_fuzz_and_diff_tools(self):
        getters = ("bytes_get_i8(", "bytes_get_u16(", "bytes_get_u32(", "bytes_get_u64(")
        # 1. tools/fuzz/gen.py emits all four over 300 seeds
        seen_gen = set()
        for seed in range(300):
            src = gen.generate(seed)[0]
            for g in getters:
                if g in src:
                    seen_gen.add(g)
        self.assertEqual(sorted(seen_gen), sorted(getters))
        # 2. tools/bytes_access_diff.py covers all four in safe and err programs
        root = os.path.abspath(os.path.join(HERE, "..", ".."))
        spec_bad = importlib.util.spec_from_file_location("bytes_access_diff", os.path.join(root, "tools", "bytes_access_diff.py"))
        bad = importlib.util.module_from_spec(spec_bad)
        spec_bad.loader.exec_module(bad)
        all_bad = "\n".join(list(bad.safe_programs().values()) + list(bad.err_programs().values()))
        for g in getters:
            self.assertIn(g, all_bad)
        # 3. prototype/tools/fuzz_checker.py emits all four over 200 seeds
        spec_fc = importlib.util.spec_from_file_location("fuzz_checker", os.path.join(root, "prototype", "tools", "fuzz_checker.py"))
        fc = importlib.util.module_from_spec(spec_fc)
        spec_fc.loader.exec_module(fc)
        seen_fc = set()
        for seed in range(200):
            src = fc.generate(seed)[0]
            for g in getters:
                if g in src:
                    seen_fc.add(g)
        self.assertEqual(sorted(seen_fc), sorted(getters))

    def test_lent_then_change_arg_mutant_determinism_and_e0118(self):
        kind = "lent_then_change_arg"
        self.assertIn(kind, gen.Gen.MUTANTS)
        self.assertEqual(fuzz_run.MUTANT_CODES.get(kind), "E0118")
        seen_change = seen_move = False
        samples = []
        for seed in range(20):
            a = gen.generate(seed, mutation=kind)
            b = gen.generate(seed, mutation=kind)
            self.assertEqual(a, b)
            src = a[0]
            self.assertIn("// mutant: " + kind, src)
            if "mut_lend_chg(" in src:
                seen_change = True
                samples.append((seed, a))
            if "mut_take(" in src and "mut_lend_pair(" in src:
                seen_move = True
                samples.append((seed, a))
        self.assertTrue(seen_change and seen_move, "expected both var-change and unique-move call-arg forms")
        root = os.path.abspath(os.path.join(HERE, "..", ".."))
        proto = os.environ.get("CAIMAN_BIN") or os.environ.get("CAIMAN_PROTO")
        if not proto:
            for cand in ("prototype/target/release/caiman-proto", "prototype/target/debug/caiman-proto"):
                p = os.path.join(root, cand)
                if os.path.isfile(p):
                    proto = p
                    break
        if proto and os.path.isfile(proto):
            import tempfile, shutil
            env = dict(os.environ, CAIMAN_STD_ROOT=os.path.join(root, "std"))
            for seed, (src, files) in samples[:4]:
                d = tempfile.mkdtemp(prefix="fuzz_e0118_")
                try:
                    with open(os.path.join(d, "main.cm"), "w") as fh:
                        fh.write(src)
                    for rel, text in files.items():
                        p = os.path.join(d, rel)
                        os.makedirs(os.path.dirname(p), exist_ok=True)
                        with open(p, "w") as fh:
                            fh.write(text)
                    res = subprocess.run([proto, os.path.join(d, "main.cm")], capture_output=True, text=True, env=env)
                    self.assertNotEqual(res.returncode, 0, f"seed {seed} unexpectedly accepted")
                    self.assertIn("error[E0118]", res.stderr, f"seed {seed} missing E0118: {res.stderr}")
                finally:
                    shutil.rmtree(d, ignore_errors=True)


class ReducerTests(unittest.TestCase):
    def test_ddmin_keeps_only_what_the_predicate_needs(self):
        lines = ["l%d" % i for i in range(40)]
        pred = lambda ls: "l7" in ls and "l33" in ls  # noqa: E731
        self.assertEqual(sorted(red.ddmin(lines, pred)), ["l33", "l7"])

    def test_block_pass_removes_a_whole_block(self):
        lines = ["fn f() {", "    if x {", "        a;", "    }", "    b;", "}"]
        pred = lambda ls: "    b;" in ls and ls[0] == "fn f() {" and ls[-1] == "}"  # noqa: E731
        self.assertEqual(red.block_pass(lines, pred), ["fn f() {", "    b;", "}"])

    def test_literal_pass_shrinks_numbers(self):
        lines = ["print(123456);"]
        self.assertEqual(red.literal_pass(lines, lambda ls: True), ["print(0);"])


FILE_BUILTINS = [
    "file_create", "file_open", "file_open_read", "file_open_append",
    "file_append", "file_read_at", "file_size", "file_truncate", "file_sync",
]


def features_of(src):
    return src.splitlines()[0][len("// features: "):].split(",")


def _proto_bin():
    proto = os.environ.get("CAIMAN_BIN") or os.environ.get("CAIMAN_PROTO")
    if proto and os.path.isfile(proto):
        return proto
    for cand in ("prototype/target/release/caiman-proto", "prototype/target/debug/caiman-proto"):
        p = os.path.join(ROOT, cand)
        if os.path.isfile(p):
            return p
    return None


def _cc_bin():
    cc = os.environ.get("CC")
    if cc:
        return cc
    mac_cc = os.path.join(ROOT, "tools", "macos", "bin", "gcc")
    if sys.platform == "darwin" and os.path.isfile(mac_cc):
        return mac_cc
    return "gcc"


class CallgrindRunTests(unittest.TestCase):
    """Fail-first tests for B-1535 (--conns option and provenance in bench/callgrind_run.py)."""

    def test_self_test_flag_exits_zero(self):
        cg_path = os.path.join(ROOT, "bench", "callgrind_run.py")
        res = subprocess.run([sys.executable, cg_path, "--self-test"], capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)

    def test_conns_cli_and_provenance(self):
        cg_path = os.path.join(ROOT, "bench", "callgrind_run.py")
        cg = _load_path("bench_callgrind_run", cg_path)
        ap = cg.build_parser()
        args_default = ap.parse_args(["--c", "b.c", "--cm", "b.cm", "--mode", "produce"])
        self.assertEqual(args_default.conns, 64)
        args_one = ap.parse_args(["--c", "b.c", "--cm", "b.cm", "--mode", "fetch", "--conns", "1"])
        self.assertEqual(args_one.conns, 1)
        lg_prod = cg.loadgen_args("produce", 100, 64, 100, conns=1)
        self.assertEqual(lg_prod[lg_prod.index("--conns") + 1], "1")
        lg_fetch = cg.loadgen_args("fetch", 100, 64, 100, conns=16)
        self.assertEqual(lg_fetch[lg_fetch.index("--conns") + 1], "16")
        prov = cg.build_provenance(args_one, "broker", ["gcc", "-O2"], "valgrind-3.22", "host", "0123456789ab", "fedcba987654", "deadbeef")
        self.assertEqual(prov["conns"], 1)


class ModeTests(unittest.TestCase):
    """Fail-first tests for B-506 (extended fuzz reach modes in tools/fuzz/gen.py)."""

    def test_default_mode_is_unchanged(self):
        for seed in (0, 1, 17, 9000, 4242):
            self.assertEqual(gen.generate(seed), gen.generate(seed, mode=None))
            self.assertFalse([f for f in features_of(gen.generate(seed)[0]) if f.startswith("mode_")])

    def test_each_mode_is_deterministic_per_seed_and_hash_seed(self):
        for mode in gen.MODES:
            for seed in (3, 99):
                self.assertEqual(gen.generate(seed, mode=mode), gen.generate(seed, mode=mode))
            outs = set()
            for hs in ("0", "1", "random"):
                env = dict(os.environ, PYTHONHASHSEED=hs)
                outs.add(subprocess.run([sys.executable, os.path.join(HERE, "gen.py"), "123", "--mode", mode],
                                        capture_output=True, env=env).stdout)
            self.assertEqual(len(outs), 1, mode)

    def test_unknown_mode_is_refused(self):
        with self.assertRaises(ValueError):
            gen.generate(1, mode="nope")

    def test_long_mode_has_more_top_level_statements(self):
        counts = []
        for seed in range(50):
            g = gen.Gen(seed, False, None, "long")
            g.safe = random.Random(seed ^ 0xA5A5).random() < 0.8
            src = g.program()
            self.assertIn("mode_long", features_of(src))
            counts.append(g.main_stmts)
        self.assertTrue(all(31 <= c <= 80 for c in counts), counts)
        self.assertGreater(sum(1 for c in counts if c > 30), 40)
        for seed in range(50):
            g = gen.Gen(seed)
            g.safe = random.Random(seed ^ 0xA5A5).random() < 0.8
            g.program()
            self.assertTrue(6 <= g.main_stmts <= 30)

    def test_sim_and_sched_have_spawn_and_recv_and_no_disk_writes(self):
        for mode in ("sim", "sched"):
            for seed in range(20):
                src, _ = gen.generate(seed, mode=mode)
                self.assertIn("mode_" + mode, features_of(src))
                self.assertIn("spawn ", src)
                self.assertIn("recv(", src)
                self.assertNotIn("disk_write", src)
                self.assertNotIn("disk_sync", src)

    def test_sched_fanin_instances(self):
        for seed in range(20):
            src, _ = gen.generate(seed, mode="sched")
            self.assertIn("fanin", features_of(src))
            self.assertIn("with Spawn", src)
            self.assertIn("channel(", src)

    def test_fileio_uses_the_file_builtins_and_takes_disk(self):
        seen = set()
        for seed in range(100):
            src, _ = gen.generate(seed, mode="fileio")
            self.assertIn("mode_fileio", features_of(src))
            self.assertRegex(src, r"pub fn main\(\) with [^{]*\bDisk\b")
            for name in FILE_BUILTINS:
                if re.search(r"\b%s\(" % name, src):
                    seen.add(name)
        self.assertGreaterEqual(len(seen), 7, sorted(seen))


class RunnerTests(unittest.TestCase):
    """Fail-first tests for B-506 runner support and fast 3-way sample."""

    def test_trace_hash_lines_are_stripped(self):
        text = "a\ntrace-hash: 0x1f\nb\nx trace-hash: kept\n"
        self.assertEqual(fuzz_run.strip_trace_hash(text), "a\nb\nx trace-hash: kept\n")
        self.assertEqual(fuzz_run.strip_trace_hash(""), "")
        self.assertEqual(fuzz_run.strip_trace_hash("trace-hash: 1"), "")

    def test_modes_three_way_sample_with_proto(self):
        proto = _proto_bin()
        if not proto:
            self.skipTest("no caiman-proto binary")
        old_bin, old_oracle, old_cc = fuzz_run.BIN, fuzz_run.ORACLE, fuzz_run.CC
        fuzz_run.BIN = proto
        fuzz_run.ORACLE = proto
        fuzz_run.CC = _cc_bin()
        try:
            for mode in gen.MODES:
                for seed in (1, 2):
                    d = tempfile.mkdtemp(prefix="fz_mode_%s_" % mode)
                    try:
                        gen.write(seed, d, False, mode=mode)
                        cls, detail, _ = fuzz_run.run_program(
                            os.path.join(d, "main.cm"), d, use_c=True, seed=seed,
                            builds=[("O0", "-O0", False)], mode=mode,
                        )
                        self.assertIn(cls, ("agree", "unsupported"), f"{mode} seed {seed}: {cls}: {detail}")
                    finally:
                        shutil.rmtree(d, ignore_errors=True)
        finally:
            fuzz_run.BIN, fuzz_run.ORACLE, fuzz_run.CC = old_bin, old_oracle, old_cc


class ParserFuzzTests(unittest.TestCase):
    """Fail-first tests for B-072 (parser fuzz harness, mutator, reducer, SECURITY.md)."""

    def test_parser_seeds_valid(self):
        self.assertEqual(fuzz_run.crc32c(b"123456789"), 0xE3069283)
        for doc in fuzz_run.JSON_DOCS:
            json.loads(doc.decode("utf-8"))
        frames = fuzz_run.broker_frame_seeds()
        self.assertGreaterEqual(len(frames), 4)
        for fr in frames:
            self.assertEqual(struct.unpack(">i", fr[:4])[0], len(fr) - 4)
        kresps = fuzz_run.kafka_responses()
        self.assertEqual(set(kresps), {"api_versions", "metadata", "produce", "fetch"})

    def test_byte_mutator_deterministic_and_region_bounded(self):
        seeds = [b"\x00\x00\x00\x10" + b"ABCDEFGHIJKLMNOP"]
        a = fuzz_run.mutate_bytes(random.Random(42), seeds, region_of=lambda b: (0, 4))
        b = fuzz_run.mutate_bytes(random.Random(42), seeds, region_of=lambda b: (0, 4))
        self.assertEqual(a, b)
        self.assertEqual(a[4:], seeds[0][4:])

    def test_fix_broker_prefix_only_fixes_body_mutants(self):
        rng = random.Random(5)
        data = struct.pack(">I", 999) + b"x" * 10
        outs = [fuzz_run.fix_broker_prefix(rng, data, None) for _ in range(200)]
        fixed = sum(1 for o in outs if struct.unpack(">I", o[:4])[0] == 10)
        self.assertTrue(60 < fixed < 140, fixed)
        self.assertEqual(fuzz_run.fix_broker_prefix(rng, data, lambda b: (0, 4)), data)

    def test_byte_reducer_shrinks_finding(self):
        data = b"xxxxXYxxxxxxxxxxx"
        self.assertEqual(fuzz_run.reduce_bytes(data, lambda c: b"XY" in c, max_tests=500), b"XY")
        self.assertEqual(fuzz_run.reduce_bytes(b"abc", lambda c: c == b"abc"), b"abc")

    def test_parser_classifier(self):
        self.assertIsNone(fuzz_run.classify_parser_output(0, "records 1 sum 2\n"))
        self.assertEqual(fuzz_run.classify_parser_output(1, "==1==ERROR: AddressSanitizer: heap-buffer-overflow")[0],
                         "heap-buffer-overflow")
        self.assertEqual(fuzz_run.classify_parser_output(0, "x.c:9:3: runtime error: signed integer overflow")[0],
                         "ubsan: signed integer overflow")
        self.assertEqual(fuzz_run.classify_parser_output(1, "error: runtime error in `main`: integer overflow")[0],
                         "caiman-runtime-failure")
        self.assertEqual(fuzz_run.classify_parser_output("timeout", "")[0], "hang")

    def test_parser_harness_bounded_asan_ubsan(self):
        proto = _proto_bin()
        if not proto:
            self.skipTest("no caiman-proto binary")
        old_bin, old_cc = fuzz_run.BIN, fuzz_run.CC
        fuzz_run.BIN = proto
        fuzz_run.CC = _cc_bin()
        d = tempfile.mkdtemp(prefix="fz_parser_test_")
        try:
            summary = fuzz_run.run_parser_fuzz(
                parsers=["json", "jsonstream", "frame", "kafka"],
                count=50,
                seed=146,
                jobs=1,
                out_dir=os.path.join(d, "findings"),
                build_dir=os.path.join(d, "build"),
                batch_size=50,
            )
            self.assertEqual(summary["total_findings"], 0, summary)
            for p in ("json", "jsonstream", "frame", "kafka.api_versions", "kafka.metadata", "kafka.produce", "kafka.fetch"):
                self.assertEqual(summary["parsers"][p]["inputs"], 50)
        finally:
            fuzz_run.BIN, fuzz_run.CC = old_bin, old_cc
            shutil.rmtree(d, ignore_errors=True)

    def test_security_doc_records_fuzz_coverage_without_audit_claim(self):
        with open(os.path.join(ROOT, "docs", "SECURITY.md"), encoding="utf-8") as fh:
            sec = fh.read()
        self.assertIn("Status: current", sec)
        self.assertNotIn("A security pass with fuzzing of the broker and runtime parsers has not been run.", sec)
        self.assertIn("No third-party security audit", sec)
        self.assertIn("Do not describe the project as audited", sec)
        self.assertIn("Gate 7", sec)
        self.assertIn("frame", sec.lower())
        self.assertIn("json", sec.lower())
        self.assertIn("produce", sec.lower())
        self.assertIn("fetch", sec.lower())


class LongRunAndValgrindTests(unittest.TestCase):
    """Fail-first tests for B-464 (long-run metadata, timeout rerun, valgrind -DRT_NO_FRAME_POOL & report.py)."""

    def test_valgrind_classifier(self):
        self.assertEqual(fuzz_run.classify_valgrind(0, "", "", 0, ""), ("clean", ""))
        cls, detail = fuzz_run.classify_valgrind(99, "", "==12== Invalid read of size 4\n==12==    at 0x1: main", 0, "")
        self.assertEqual(cls, "valgrind-error")
        self.assertIn("Invalid read", detail)
        cls2, _ = fuzz_run.classify_valgrind(0, "", "==12== 16 bytes in 1 blocks are definitely lost", 0, "")
        self.assertEqual(cls2, "valgrind-error")

    def test_valgrind_drt_no_frame_pool_fixed_corpus(self):
        proto = _proto_bin()
        if not proto:
            self.skipTest("no caiman-proto binary")
        old_bin, old_cc = fuzz_run.BIN, fuzz_run.CC
        fuzz_run.BIN = proto
        fuzz_run.CC = _cc_bin()
        try:
            summary = fuzz_run.run_valgrind_corpus(per_mode=0, use_valgrind=False)
            self.assertEqual(summary["flags"], "-O0 -g -DRT_NO_FRAME_POOL")
            self.assertGreaterEqual(summary["counts"].get("clean", 0), 3, summary)
            for name, (cls, detail) in summary["programs"].items():
                self.assertIn(cls, ("clean", "unsupported", "rejected"), f"{name}: {cls}: {detail}")
        finally:
            fuzz_run.BIN, fuzz_run.CC = old_bin, old_cc

    def test_report_merges_fuzz_valgrind_and_parser_summaries(self):
        d = tempfile.mkdtemp(prefix="fz_rep_")
        try:
            r1 = {
                "commit": "abc1234",
                "gcc": "gcc 14",
                "engines": "ast,mir,c",
                "programs": 100,
                "seconds": 12.5,
                "wall_seconds": 14.0,
                "mode": "sched",
                "sched_programs_with_2plus_traces": 7,
                "load_start": [1.0, 1.1, 1.2],
                "load_end": [0.9, 1.0, 1.1],
                "classes": {"agree": 98, "bug-miscompile": 2},
                "completion": {"ok": 98},
                "features": {"fanin": 100},
                "bugs": [[1, "bug-miscompile", "diff1"], [2, "bug-miscompile", "diff2"]],
            }
            vg = {
                "kind": "valgrind-corpus",
                "flags": "-O0 -g -DRT_NO_FRAME_POOL",
                "valgrind": "not-installed",
                "counts": {"clean": 3},
                "programs": {"corpus/a.cm": ["clean", ""]},
            }
            pf = {
                "kind": "parser-fuzz",
                "seed": 146,
                "total_findings": 0,
                "parsers": {"json": {"inputs": 50, "crashes": 0, "hangs": 0, "runtime_failures": 0}},
            }
            p1, p2, p3 = os.path.join(d, "r1.json"), os.path.join(d, "vg.json"), os.path.join(d, "pf.json")
            for p, obj in ((p1, r1), (p2, vg), (p3, pf)):
                with open(p, "w") as fh:
                    json.dump(obj, fh)
            md = fuzz_report.format_markdown([p1, p2, p3])
            self.assertIn("Programs: 100", md)
            self.assertIn("sched_programs_with_2plus_traces", md)
            self.assertIn("-DRT_NO_FRAME_POOL", md)
            self.assertIn("json", md)
        finally:
            shutil.rmtree(d, ignore_errors=True)

    def test_long_run_cli_flags_and_max_failures_cap(self):
        d = tempfile.mkdtemp(prefix="fz_long_cli_")
        jout = os.path.join(d, "summary.json")
        old_one = fuzz_run.one

        def fake_one(seed, keep, use_c, mutants=False, mode=None):
            if seed == 2:
                return seed, "timeout", "ast", {"mode": mode or "default"}, [], 0.01
            return seed, "bug-miscompile", "diff_%d" % seed, {"mode": mode or "default"}, [], 0.01

        fuzz_run.one = fake_one
        try:
            fuzz_run.main(["--seeds", "0..9", "--jobs", "1", "--max-failures", "2", "--rerun-timeouts", "--json", jout, "--keep", ""])
            with open(jout) as fh:
                s = json.load(fh)
            self.assertEqual(s["stopped_early_reason"], "max_failures")
            self.assertTrue(s["incomplete"])
            self.assertIn("load_start", s)
            self.assertIn("load_end", s)
            self.assertIn("wall_seconds", s)
        finally:
            fuzz_run.one = old_one
            shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
