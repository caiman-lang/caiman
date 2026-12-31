#!/usr/bin/env python3
"""Lane 297 tests for the preregistration 024c scripts (docs/spec/PROFILING.md section 12): bench/t2c_overhead.py and
bench/t3c_compare.py, on synthetic data. No perf, no broker, no loadgen2, no caiman compiler and no run mode. The one
subprocess that does real work is gcc and nm on one tiny C file (test_nm_table_equals_symbols); temporary files live in
tempfile directories that are removed afterwards.  Run from the repository root:  python3 bench/test_prereg_024c.py"""
import gzip, hashlib, itertools, json, math, os, random, shutil, subprocess, sys, tempfile, unittest
from collections import Counter
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE)
import t2c_overhead as t2c  # noqa: E402
import t3b_compare as t3b  # noqa: E402
import t3c_compare as t3c  # noqa: E402

FN = ["fn%02d" % i for i in range(12)]  # resolved non-wrapper names of the synthetic table
WRAP = {"__libc_send": 0x402100, "epoll_wait": 0x402200, "__syscall_cancel_arch": 0x402300}  # the 11.1 wrappers


def write_json(path, obj):
    with open(path, "w") as f:
        json.dump(obj, f, indent=1)


def fake_provenance():
    """A complete provenance block: every key the renderer and the replay read."""
    build = {"c": "prof.c", "c_sha256": "d" * 64, "flags": ["-O2", "-g"], "binary_sha256": "e" * 64}
    return {"commit": "3" * 40, "dirty": False, "porcelain": [], "time_start": "2026-10-23T09:00:00",
            "time_end": "2026-10-23T11:00:00", "broker": "broker/broker.cm", "broker_cm_sha256": "b" * 64,
            "compiler": "prototype/target/release/caiman-proto", "compiler_sha256": "c" * 64, "cflags": "-O2",
            "CAIMAN_CFLAGS": "unset", "gcc": "gcc (GCC) 15.2.1", "perf": "perf version 6.18", "glibc": "ldd (GNU libc) 2.44",
            "kernel": "6.18.55-1-lts", "perf_event_paranoid": "2", "host": "laptop Intel(R) Core(TM) i7-10750H",
            "builds": {"R": dict(build, c="rel.c", flags=["-O2"]), "P0": dict(build), "P": dict(build)},
            "loadgen": {"path": "bench/loadgen2/target/release/loadgen2", "origin": "bench/loadgen2", "sha256": "f" * 64},
            "load_start": [0.5, 0.6, 0.7], "load_end": [0.6, 0.6, 0.7],
            "gates_start": {"tools/gate.sh": [], "mir_diff": []}, "gates_end": {"tools/gate.sh": [], "mir_diff": []}}


def synthetic_set(seed=7, h_zero=False):
    """A complete T2c set: ROUNDS rounds per mode in the P2 orders, deterministic pseudo-random counts, then computed.
    h_zero makes P0 identical to R (h = 0 in every round), so that the bar is met."""
    rng = random.Random(seed)
    modes = {}
    for mode in t2c.MODES:
        rows = []
        for k in range(t2c.ROUNDS):
            r_req = rng.randint(90000, 110000)
            p0_req = r_req * (1 + rng.uniform(0.0, 0.03))
            p_req = p0_req * (1 + rng.uniform(0.0, 0.03))
            ok_r = rng.randint(19950, 20000)
            row = {"round": k, "order": list(t2c.order_of(k)), "R": {"instructions": int(r_req * ok_r), "ok": ok_r}}
            if h_zero:
                row["P0"] = dict(row["R"])
            else:
                ok0 = rng.randint(19950, 20000)
                row["P0"] = {"instructions": int(p0_req * ok0), "ok": ok0}
            ok_p = rng.randint(19950, 20000)
            row["P"] = {"instructions": int(p_req * ok_p), "ok": ok_p}
            rows.append(row)
        modes[mode] = {"rounds": rows}
    res = {"schema": t2c.SCHEMA, "method": t2c.METHOD, "smoke": False, "constants": t2c.constants_block(),
           "run_variables": t2c.RUN_VARIABLES, "provenance": fake_provenance(), "modes": modes}
    t2c.compute(res)
    return res


def nm_text():
    lines = ["%016x %016x T %s" % (0x401000 + 0x100 * i, 0x100, n) for i, n in enumerate(FN)]
    lines += ["%016x %016x T %s" % (a, 0x100, n) for n, a in WRAP.items()]
    return "\n".join(lines) + "\n"


def weights(perf_reversed=False, wrap_scale=1):
    """Leaf counts per name: the sampler's (12 - k) * 40 per resolved name; reversed for the perf side on request."""
    w = {n: 40 * ((k + 1) if perf_reversed else (12 - k)) for k, n in enumerate(FN)}
    w.update({"__libc_send": 100 * wrap_scale, "epoll_wait": 50 * wrap_scale, "__syscall_cancel_arch": 50 * wrap_scale})
    return w


def write_set(d, specs):
    """A synthetic T3c set in the directory d (created here): nm.txt, provenance.json, and one run per spec with its raw
    profile, perf ip text and meta. A spec may set perf_reversed, wrap_scale and dropped (dropped > 0 makes the run INVALID).
    The logged validity and plan line come from t3c.RunPlan, as run mode writes them."""
    os.makedirs(d)
    with open(os.path.join(d, "nm.txt"), "w") as f:
        f.write(nm_text())
    build = {"nm_sha256": t2c.sha256_file(os.path.join(d, "nm.txt"))}  # the table of the measured binary (compare checks it)
    write_json(os.path.join(d, "provenance.json"),
               {"commit": "4" * 40, "dirty": False, "run_variables": t3c.RUN_VARIABLES, "build": build})
    addr = {n: 0x401000 + 0x100 * i + 0x10 for i, n in enumerate(FN)}
    addr.update({n: a + 0x10 for n, a in WRAP.items()})
    plan = t3c.RunPlan()
    for i, spec in enumerate(specs, 1):
        dropped = spec.get("dropped", 0)
        s_w = weights(False, spec.get("wrap_scale", 1))
        p_w = weights(spec.get("perf_reversed", False), spec.get("wrap_scale", 1))
        raw = {"run": {"dropped": dropped}, "cpu": [{"n": w, "pc": ["0x%x" % addr[n]]} for n, w in s_w.items()]}
        ip = "".join("%12x\n" % addr[n] for n, w in p_w.items() for _ in range(w))
        with open(os.path.join(d, "run%d.prof.raw.json" % i), "w") as f:
            json.dump(raw, f)
        with open(os.path.join(d, "run%d.perf.ip" % i), "w") as f:
            f.write(ip)
        reasons = ["dropped samples %d (need 0)" % dropped] if dropped else []
        line = plan.record(i, not reasons, reasons)
        write_json(os.path.join(d, "run%d.meta.json" % i), {
            "run": i, "smoke": False, "port": 20000 + i, "chunk": t3c.CHUNK, "chunks": [{"ok": 100000, "errors": 0, "rc": 0}],
            "requests": 100000, "utime_target_s": 20.0, "utime_at_stop_s": 20.01, "rusage_user_s": 9.0, "rusage_sys_s": 1.0,
            "broker_exit": 0, "perf_exit": 0, "load_before": [0.1, 0.1, 0.1], "load_after": [0.1, 0.1, 0.1],
            "started": "2026-10-23T10:00:00", "stopped": "2026-10-23T10:01:00", "ended_by": "target",
            "valid": not reasons, "invalid_reasons": reasons, "sampler_resolved_nonwrapper": 3120,
            "perf_resolved_nonwrapper": 3120, "dropped": dropped, "cpu_entries": len(s_w), "plan_line": line})


def dumped(result):
    return json.dumps(result, indent=1, sort_keys=True)


class T2cTests(unittest.TestCase):

    def test_01_t2c_orders(self):
        self.assertEqual(t2c.ORDERS, (("R", "P0", "P"), ("R", "P", "P0"), ("P0", "R", "P"), ("P0", "P", "R"),
                                      ("P", "R", "P0"), ("P", "P0", "R")))
        for k in range(24):
            self.assertEqual(t2c.order_of(k), t2c.ORDERS[k % 6])
        counts = Counter(t2c.order_of(k) for k in range(24))
        self.assertEqual(sorted(counts.values()), [4] * 6)
        self.assertEqual(sorted(t2c.ORDERS), sorted(itertools.permutations(("R", "P0", "P"))))

    def test_02_t2c_constants_and_coverage(self):
        self.assertEqual((t2c.ROUNDS, t2c.N), (24, 20000))
        self.assertEqual(t2c.MODES, ("produce", "fetch"))
        self.assertEqual((t2c.LO_RANK, t2c.HI_RANK), (7, 18))
        self.assertEqual((t2c.BAR_H_PCT, t2c.MAX_WIDTH_PP), (1.0, 2.0))
        self.assertEqual((t2c.SMOKE_ROUNDS, t2c.SMOKE_N), (1, 2000))
        self.assertEqual(t2c.FP_FLAGS, ["-g", "-fno-omit-frame-pointer", "-Wno-unused-function", "-Wno-unused-variable"])
        self.assertEqual(t2c.P0_FLAGS, ["-g", "-Wno-unused-function", "-Wno-unused-variable"])
        self.assertEqual(t2c.SCHEMA, "caiman-t2c/1")
        # P(7 <= B <= 17) for B ~ Binomial(24, 1/2): the coverage of the 7th to the 18th sorted value
        self.assertEqual(round(sum(math.comb(24, k) for k in range(7, 18)) / 2 ** 24, 3), 0.977)

    def test_03_order_statistics(self):
        values = list(range(1, 25))
        random.Random(3).shuffle(values)
        self.assertEqual(t2c.summary(values), {"median": 12.5, "lo": 7, "hi": 18, "width_pp": 11})
        with self.assertRaises(ValueError):
            t2c.summary(values[:23])

    def test_04_width_rule_and_bar(self):
        self.assertTrue(t2c.verdict({"median": 0.99, "width_pp": 2.0})["met"])
        self.assertFalse(t2c.verdict({"median": 1.0, "width_pp": 1.0})["met"])  # strictly below the bar
        noisy = t2c.verdict({"median": 0.0, "width_pp": 2.0001})
        self.assertTrue(noisy["too_noisy"])
        self.assertFalse(noisy["met"])

    def test_05_figures_hand_computed(self):
        row = {"R": {"instructions": 1000000, "ok": 1000}, "P0": {"instructions": 1010000, "ok": 1000},
               "P": {"instructions": 1030000, "ok": 1000}}
        fig = t2c.figures(row)
        self.assertEqual(fig["per_req"], {"R": 1000.0, "P0": 1010.0, "P": 1030.0})
        self.assertAlmostEqual(fig["h_pct"], 1.0, places=9)  # 1010 / 1000 - 1
        self.assertAlmostEqual(fig["f_pct"], (1030 / 1010 - 1) * 100, places=9)
        self.assertAlmostEqual(fig["t_pct"], 3.0, places=9)  # 1030 / 1000 - 1

    def test_06_replay_round_trip_and_mutations(self):
        res = synthetic_set()
        with tempfile.TemporaryDirectory() as tmp:
            def store(name, obj):
                path = os.path.join(tmp, name + ".json")
                write_json(path, obj)
                return path
            ok, text = t2c.replay(store("clean", res), check_script=False)
            self.assertTrue(ok, text)
            self.assertIn("319 values recomputed", text)  # 288 per-request and figure values, 24 summary, 6 verdict, 1 c2
            self.assertIn("all equal to the stored ones", text)

            def mutated(name, change):
                obj = json.loads(json.dumps(res))
                change(obj)
                ok2, text2 = t2c.replay(store(name, obj), check_script=False)
                self.assertFalse(ok2, name)
                self.assertIn("replay: FAILED", text2, name)

            mutated("h_pct", lambda o: o["modes"]["produce"]["rounds"][3].__setitem__(
                "h_pct", o["modes"]["produce"]["rounds"][3]["h_pct"] + 0.5))
            mutated("order", lambda o: o["modes"]["produce"]["rounds"][2].__setitem__("order", ["R", "P0", "P"]))
            mutated("round", lambda o: o["modes"]["fetch"]["rounds"].pop(5))
            mutated("median", lambda o: o["modes"]["fetch"]["h"].__setitem__(
                "median", o["modes"]["fetch"]["h"]["median"] + 0.1))
            mutated("dirty", lambda o: o["provenance"].__setitem__("dirty", True))

    def test_07_render_c2_only_when_both_modes_meet_the_bar(self):
        text = t2c.render(synthetic_set(h_zero=True))
        self.assertIn("h verdict: median below +1.0: yes; width <= 2.0 pp: yes; bar MET", text)
        self.assertIn("C2: MET", text.splitlines()[-1])
        self.assertNotIn("C2: MET", t2c.render(synthetic_set()))
        self.assertIn("C2: NOT MET", t2c.render(synthetic_set()).splitlines()[-1])
        one_miss = synthetic_set(h_zero=True)  # the fetch mode misses (its P0 counts are 5 percent above R); produce meets
        for row in one_miss["modes"]["fetch"]["rounds"]:
            row["P0"]["instructions"] = int(row["P0"]["instructions"] * 1.05)
        t2c.compute(one_miss)
        text = t2c.render(one_miss)
        self.assertIn("bar NOT MET", text)
        self.assertIn("C2: NOT MET", text.splitlines()[-1])
        self.assertNotIn("C2: MET", text)

    def test_08_refusal_rules(self):
        inside = os.path.join(REPO, "scratch", "l297", "unit-test-out")  # never created by the tests
        with mock.patch.dict(os.environ):
            os.environ.pop("CAIMAN_CFLAGS", None)
            self.assertEqual(t2c.refusals(inside, False, [], []), [])
            self.assertEqual(t2c.refusals(inside, True, [], ["?? new.py"]), [])  # smoke ignores a dirty tree
            self.assertTrue(t2c.refusals(inside, False, [], ["?? new.py"]))  # a live set does not
            self.assertTrue(t2c.refusals(os.path.join(tempfile.gettempdir(), "unit-test-out"), False, [], []))  # not scratch/
            self.assertTrue(t2c.refusals(inside, False, ["t2c.json"], []))  # output of an earlier set
            os.environ["CAIMAN_CFLAGS"] = "-O3"
            self.assertTrue(t2c.refusals(inside, True, [], []))
            os.environ["CAIMAN_CFLAGS"] = ""  # set but empty: not refused
            self.assertEqual(t2c.refusals(inside, True, [], []), [])

    def test_09_024b_scripts_unchanged(self):
        def sha(name):
            with open(os.path.join(REPO, "bench", name), "rb") as f:
                return hashlib.sha256(f.read()).hexdigest()
        self.assertEqual(sha("t2b_overhead.py"), "bceb804b2e6f7b436f96a6fd169c39f6814999c10fef1ad31fcf4d3217992009")
        # Re-pinned 2026-11-07 (owner, flag 20261101-0625-L400): the only change since the 024b freeze is "-lm" appended to the gcc link line by 57f7a422 (lane 161), common to the R, P0 and P builds; nothing measured changed.
        self.assertEqual(sha("t3b_compare.py"), "1f6156b462f572af4d334d7b32674504ce2d76973d6b3601f07a58b006e6378a")

    def test_22_one_checked_stops_on_a_broker_failure(self):
        def fake_one(status):  # a stand-in for t2b.one whose perf stat process (its first Popen) exits with status
            def one(exe, mode, n, lg, scratch):
                p = t2c.t2b.subprocess.Popen(["sh", "-c", "exit %d" % status])
                p.wait()
                return (100, 10)
            return one

        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.object(t2c.t2b, "one", fake_one(3)):
                with self.assertRaises(RuntimeError):
                    t2c.one_checked("exe", "produce", 10, "lg", tmp)
            self.assertIs(t2c.t2b.subprocess, subprocess)  # restored after the exception
            with mock.patch.object(t2c.t2b, "one", fake_one(0)):
                self.assertEqual(t2c.one_checked("exe", "produce", 10, "lg", tmp), (100, 10))
            self.assertIs(t2c.t2b.subprocess, subprocess)


class T3cTests(unittest.TestCase):

    def test_10_nm_table_equals_symbols(self):
        if not (shutil.which("gcc") and shutil.which("nm")):
            self.skipTest("gcc or nm is not installed")
        src = "int f(void){return 1;} int main(void){return f();}\n"
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in (("plain", src), ("anchor", "char rt_prof_anchor[16];\n" + src)):
                c, exe = os.path.join(tmp, name + ".c"), os.path.join(tmp, name)
                with open(c, "w") as f:
                    f.write(text)
                subprocess.run(["gcc", "-o", exe, c], check=True, capture_output=True, timeout=120)
                listing = subprocess.run(["nm", "-n", "-S", "--defined-only", exe], capture_output=True, text=True, check=True,
                                         timeout=60).stdout
                want, got = t3b.Symbols(exe), t3c.NmTable(listing)
                self.assertTrue(got.addrs)
                self.assertEqual(got.addrs, want.addrs, name)
                self.assertEqual(got.sizes, want.sizes, name)
                self.assertEqual(got.names, want.names, name)
                self.assertEqual(got.anchor, want.anchor, name)
                if name == "anchor":
                    self.assertIsNotNone(got.anchor)

    def test_11_one_name_per_address_on_both_sides(self):
        table = t3c.NmTable("0000000000401000 0000000000000040 T __memcpy_avx_unaligned_erms\n"
                            "0000000000401000 0000000000000040 T __memmove_avx_unaligned_erms\n"
                            "0000000000402000 0000000000000080 T __libc_malloc\n"
                            "0000000000402000 0000000000000080 T malloc\n")
        raw = {"cpu": [{"n": 3, "pc": ["0x401010"]}, {"n": 2, "pc": ["0x402020"]}]}
        ip = "".join("%12x\n" % a for a in [0x401010] * 3 + [0x402020] * 2)
        expect = Counter({"__memcpy_avx_unaligned_erms": 3, "__libc_malloc": 2})
        self.assertEqual(t3b.sampler_counts(raw, table)[0], expect)
        self.assertEqual(t3c.perf_counts(ip, table, t3c.bias(raw, table))[0], expect)

    def test_12_wrapper_filter_on_both_sides(self):
        # one table: a name that is not a wrapper, three wrappers and a runtime function, with the same leaves on both sides
        starts = {"rt_crc_hw.constprop.0": 0x401000, "__libc_send": 0x401100, "__syscall_cancel_arch": 0x401200,
                  "broker_broker__serve_step": 0x401300, "epoll_wait": 0x401400}
        table = t3c.NmTable("".join("%016x %016x T %s\n" % (a, 0x100, n) for n, a in starts.items()))
        w = {"rt_crc_hw.constprop.0": 10, "__libc_send": 4, "__syscall_cancel_arch": 3, "broker_broker__serve_step": 20,
             "epoll_wait": 2}
        raw = {"cpu": [{"n": c, "pc": ["0x%x" % (starts[n] + 0x10)]} for n, c in w.items()]}
        ip = "".join(("%12x\n" % (starts[n] + 0x10)) * c for n, c in w.items())
        s_counts = t3b.sampler_counts(raw, table)[0]
        p_counts = t3c.perf_counts(ip, table, t3c.bias(raw, table))[0]
        s_res, s_wrap, _ = t3c.split(s_counts)
        p_res, p_wrap, _ = t3c.split(p_counts)
        wrappers = {"__libc_send", "__syscall_cancel_arch", "epoll_wait"}
        self.assertEqual(set(s_counts) - set(s_res) - {t3c.UNKNOWN}, wrappers)
        self.assertEqual(set(p_counts) - set(p_res) - {t3c.UNKNOWN}, wrappers)
        self.assertEqual(s_res, p_res)
        self.assertEqual((s_wrap, p_wrap), (9, 9))
        self.assertEqual(t3c.shares_pct(s_res), t3c.shares_pct(p_res))
        self.assertEqual(table.name(0x401010), "rt_crc_hw.constprop.0")

    def test_13_unknown_leaves_count_in_totals_only(self):
        table = t3c.NmTable("0000000000401000 0000000000000100 T rt_crc_hw.constprop.0\n"
                            "0000000000401100 0000000000000100 T broker_broker__serve_step\n")
        raw = {"cpu": [{"n": 2, "pc": ["0x0"]}, {"n": 5, "pc": ["0x401500"]}, {"n": 10, "pc": ["0x401010"]}]}
        ip = "0\n" * 2 + "401500\n" * 5 + "401010\n" * 10  # 0x401500 is past the last sized symbol
        s_counts, s_total = t3b.sampler_counts(raw, table)
        p_counts, p_total = t3c.perf_counts(ip, table, t3c.bias(raw, table))
        self.assertEqual((s_counts[t3c.UNKNOWN], p_counts[t3c.UNKNOWN]), (7, 7))
        self.assertEqual((s_total, p_total), (17, 17))  # the (b) denominator keeps the unknown leaves
        s_res, _, s_unk = t3c.split(s_counts)
        self.assertEqual((s_res, s_unk), ({"rt_crc_hw.constprop.0": 10}, 7))
        self.assertEqual(t3c.shares_pct(s_res), {"rt_crc_hw.constprop.0": 100.0})

    def test_14_validity_rule(self):
        self.assertEqual(t3c.validity(1000, 1000, 0, [0, 0]), (True, []))
        bad_cases = ((999, 1000, 0, [0]), (1000, 999, 0, [0]), (1000, 1000, 1, [0]), (1000, 1000, 0, [1]), (1000, 1000, 0, []))
        for args in bad_cases:
            ok, why = t3c.validity(*args)
            self.assertFalse(ok, args)
            self.assertTrue(why, args)

    def test_15_replacement_rule(self):
        def drive(seq):
            plan = t3c.RunPlan()
            for i, v in enumerate(seq, 1):
                plan.record(i, v, () if v else ("reason",))
                if plan.done:
                    break
            return plan

        p = drive([True, True, False, True, True, True])
        self.assertEqual((p.done, p.set_valid, p.replacements), (True, True, 1))
        self.assertEqual(len(p.valid_runs) + len(p.invalid_runs), 6)
        p = drive([False, False, True, True, True, True, True])
        self.assertEqual((p.set_valid, len(p.valid_runs) + len(p.invalid_runs)), (True, 7))
        p = drive([True, False, True, False, True, False])
        self.assertEqual((p.done, p.set_valid, p.replacements), (True, False, 2))
        self.assertEqual(len(p.valid_runs) + len(p.invalid_runs), 6)
        p = drive([True, False, False, True, True, True, True])
        self.assertEqual((p.set_valid, len(p.valid_runs) + len(p.invalid_runs)), (True, 7))
        with self.assertRaises(RuntimeError):
            p.record(8, True)

    def test_16_compare_end_to_end_pass_fail_and_determinism(self):
        with tempfile.TemporaryDirectory() as tmp:
            good = os.path.join(tmp, "good")
            write_set(good, [{}] * 5)
            res = t3c.compare(good)
            self.assertEqual(res["overall"], "MET")
            self.assertTrue(res["a"]["pass"] and res["b"]["pass"])
            self.assertEqual((res["valid_runs"], res["replacements"]), ([1, 2, 3, 4, 5], 0))
            self.assertEqual(len(res["a"]["common"]), 10)
            text = dumped(res)
            self.assertEqual(text, dumped(t3c.compare(good)))  # compare twice: identical bytes
            self.assertNotIn(tmp, text)  # no absolute path in the result
            self.assertIn("overall: MET", t3c.render(res))
            bad_a = os.path.join(tmp, "bad_a")
            write_set(bad_a, [{"perf_reversed": True}] * 5)
            self.assertEqual(t3c.compare(bad_a)["a"]["pass"], False)
            self.assertEqual(t3c.compare(bad_a)["overall"], "NOT MET")
            bad_b = os.path.join(tmp, "bad_b")
            write_set(bad_b, [{"wrap_scale": 30}] * 5)
            self.assertEqual(t3c.compare(bad_b)["b"]["pass"], False)
            self.assertEqual(t3c.compare(bad_b)["overall"], "NOT MET")

    def test_17_gzip_files_read_the_same(self):
        with tempfile.TemporaryDirectory() as tmp:
            plain = os.path.join(tmp, "plain")
            write_set(plain, [{}] * 5)
            gz = os.path.join(tmp, "gz")
            shutil.copytree(plain, gz)
            for i in range(1, 6):
                for name in ("run%d.prof.raw.json" % i, "run%d.perf.ip" % i):
                    src = os.path.join(gz, name)
                    with open(src, "rb") as f, gzip.open(src + ".gz", "wb") as g:
                        g.write(f.read())
                    os.remove(src)
            self.assertEqual(dumped(t3c.compare(gz)), dumped(t3c.compare(plain)))
            both = os.path.join(tmp, "both")
            shutil.copytree(plain, both)
            src = os.path.join(both, "run1.perf.ip")
            with open(src, "rb") as f, gzip.open(src + ".gz", "wb") as g:
                g.write(f.read())
            with self.assertRaises(SystemExit):
                t3c.compare(both)

    def test_18_compare_rejects_logs_that_do_not_match(self):
        with tempfile.TemporaryDirectory() as tmp:
            def edited(name, change):
                d = os.path.join(tmp, name)
                write_set(d, [{}] * 5)
                path = os.path.join(d, "run2.meta.json")
                with open(path) as f:
                    meta = json.load(f)
                change(meta)
                write_json(path, meta)
                return d

            with self.assertRaises(SystemExit):  # logged valid disagrees with the data
                t3c.compare(edited("valid", lambda m: m.__setitem__("valid", False)))
            with self.assertRaises(SystemExit):  # a smoke run is never compared
                t3c.compare(edited("smoke", lambda m: m.__setitem__("smoke", True)))
            with self.assertRaises(SystemExit):  # a stopped run is never compared
                t3c.compare(edited("stopped", lambda m: m.__setitem__("stopped", True)))
            with self.assertRaises(SystemExit):  # the logged plan line must be the replayed one
                t3c.compare(edited("plan", lambda m: m.__setitem__("plan_line", "run 2: valid (2 of 5 valid)x")))

    def test_19_invalid_set_is_not_computed(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = os.path.join(tmp, "invalid")
            write_set(d, [{}, {"dropped": 1}, {}, {"dropped": 1}, {}, {"dropped": 1}])  # V I V I V I: no replacement left
            res = t3c.compare(d)
            self.assertEqual(res["overall"], "INVALID")
            self.assertEqual((res["valid_runs"], res["replacements"]), ([1, 3, 5], 2))
            self.assertFalse(res["a"]["pass"])
            self.assertFalse(res["b"]["pass"])
            self.assertIn("(a) not computed", t3c.render(res))

    def test_20_bias_applies_to_both_sides(self):
        table = t3c.NmTable("0000000000401000 0000000000000100 T fnA\n0000000000401100 0000000000000100 b rt_prof_anchor\n")
        raw = {"binary": {"anchor": "0x402100"}, "cpu": [{"n": 4, "pc": ["0x402010"]}]}  # PIE: the binary moved by 0x1000
        self.assertEqual(t3c.bias(raw, table), 0x1000)
        s_counts = t3b.sampler_counts(raw, table)[0]
        p_counts = t3c.perf_counts(("%12x\n" % 0x402010) * 4, table, t3c.bias(raw, table))[0]
        self.assertEqual(s_counts, Counter({"fnA": 4}))
        self.assertEqual(p_counts, Counter({"fnA": 4}))

    def test_21_t3c_constants_and_wrapper_rule(self):
        self.assertEqual((t3c.RUNS, t3c.MAX_REPLACEMENTS, t3c.MIN_RESOLVED), (5, 2, 1000))
        self.assertEqual((t3c.HZ, t3c.PERF_EVENT, t3c.PERF_FREQ), (100, "task-clock:u", 1000))
        self.assertEqual((t3c.PERF_ATTACH_WAIT_S, t3c.READY_TIMEOUT_S), (1.0, 60))
        self.assertEqual((t3c.CHUNK, t3c.UTIME_TARGET_S, t3c.SMOKE_UTIME_S), (100000, 20.0, 2.0))
        self.assertEqual((t3c.TOP_N, t3c.MIN_COMMON, t3c.MAX_GAP_PP), (t3b.TOP_N, 7, 5.0))
        self.assertEqual(t3c.STATIC_FLAGS, ["-g", "-fno-omit-frame-pointer", "-Wno-unused-function", "-Wno-unused-variable",
                                            "-static"])
        self.assertEqual((t3c.UNKNOWN, t3c.SCHEMA), ("[unknown]", "caiman-t3c/1"))
        for name in ("__libc_send", "__libc_read", "epoll_wait", "__syscall_cancel_arch", "__GI___libc_write", "__pread64"):
            self.assertTrue(t3b.is_wrapper(name), name)
        for name in ("rt_crc_hw.constprop.0", "broker_broker__serve_step", "malloc"):
            self.assertFalse(t3b.is_wrapper(name), name)

    def test_23_nm_txt_must_match_the_measured_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = os.path.join(tmp, "changed")
            write_set(d, [{}] * 5)
            with open(os.path.join(d, "nm.txt"), "a") as f:  # the table is changed after the measurement
                f.write("0000000000402400 0000000000000010 T fn_added\n")
            with self.assertRaises(SystemExit) as cm:
                t3c.compare(d)
            self.assertIn("nm_sha256", str(cm.exception.code))

    def test_24_size0_entries_name_and_count_the_samples_above_them(self):
        # the last kept entry has no extent (size 0, like data_start): every address above it is named by it
        table = t3c.NmTable("0000000000401000 0000000000000100 T fnA\n0000000000401100 0000000000000000 W data_start\n")
        self.assertEqual(table.size0, {"data_start"})
        cases = {1: ([(0x401500, 4), (0x401010, 3)], [0x401500] * 2 + [0x401010] * 3),
                 2: ([(0x401010, 3)], [0x401010] * 3)}
        with tempfile.TemporaryDirectory() as tmp:
            for i, (cpu, ips) in cases.items():
                write_json(os.path.join(tmp, "run%d.prof.raw.json" % i),
                           {"run": {"dropped": 0}, "cpu": [{"n": n, "pc": ["0x%x" % a]} for a, n in cpu]})
                write_json(os.path.join(tmp, "run%d.meta.json" % i),
                           {"chunks": [{"ok": 1, "errors": 0, "rc": 0}], "requests": 1, "rusage_user_s": 1.0,
                            "rusage_sys_s": 0.0})
                with open(os.path.join(tmp, "run%d.perf.ip" % i), "w") as f:
                    f.write("".join("%12x\n" % a for a in ips))
            r1, r2 = t3c.read_run(tmp, 1, table), t3c.read_run(tmp, 2, table)
        self.assertEqual((r1["sampler_size0"], r1["perf_size0"]), ({"data_start": 4}, {"data_start": 2}))
        self.assertEqual((r2["sampler_size0"], r2["perf_size0"]), ({}, {}))  # empty dicts when none

    def test_25_render_reports_samples_named_by_size0_entries(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = os.path.join(tmp, "set")
            write_set(d, [{}] * 5)
            res = t3c.compare(d)
            self.assertIn("samples named by a size-0 nm entry: none", t3c.render(res))
            res["runs"][1]["sampler_size0"], res["runs"][1]["perf_size0"] = {"fn03": 4}, {"fn03": 2}
            text = t3c.render(res)
            self.assertIn("run 2: samples named by a size-0 nm entry (no extent): sampler {'fn03': 4}; perf {'fn03': 2}",
                          text)
            self.assertNotIn("samples named by a size-0 nm entry: none", text)


if __name__ == "__main__":
    unittest.main()
