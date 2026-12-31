#!/usr/bin/env python3
"""Unit tests for tools/dispatch.py: pure decision functions on fake state, plus the state file on a temp directory.
Run: python3 tools/test_dispatch.py   (stdlib only; no ps, no git, nothing is launched)."""
import argparse
import copy
import json
import os
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import dispatch as d  # noqa: E402
import goal_lint  # noqa: E402

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def item(iid, **kw):
    base = {"id": iid, "kind": "lane", "title": "t " + iid, "goal": None, "host": "linux", "model": "sonnet-high",
            "priority": "P2", "depends_on": [], "conflict": "", "resource": "build", "status": "ready"}
    base.update(kw)
    if base["kind"] == "lane" and base["goal"] is None and base["status"] not in ("blocked", "held-owner", "done"):
        base["goal"] = f"{iid[-3:]}-goal"
    return base


def queue(*items):
    return {"version": 1, "updated": "2026-10-28", "items": list(items)}


def facts(**kw):
    f = {"lanes": {}, "gates": [], "heavy": [], "mem_avail_mb": 20000, "swap_total_mb": 8000, "swap_used_mb": 0, "load1": 1.0,
         "cpus": 12, "tmp_free_mb": 6000, "stop": False, "flags": [], "log_exit": {}, "worktrees": {}}
    f.update(kw)
    return f


def state(**kw):
    s = d.default_state()
    s.update(kw)
    return s


def ids(p):
    return [s["id"] for s in p["starts"]]


def lane(n, **kw):
    return item(f"L{n}", goal=f"{n}-goal", **kw)


class Ps(unittest.TestCase):
    def test_lane_and_gate_parsing_ignores_command_text(self):
        text = """
 100 bash /bin/bash /repo/tools/launch_lane.sh 285 285-goal main Run at most one full gate
 101 bash /bin/bash -c eval 'pgrep -af launch_lane.sh 111 tools/gate.sh'
 102 bash bash tools/gate.sh
 103 cargo cargo test --test mir_diff
 104 mir_diff-1a2b mir_diff-1a2b --nocapture
 105 claude claude -p /goal @lanes/queue/301-x.md
 106 launch_lane.sh /repo/tools/launch_lane.sh 301 301-goal main note
 107 bash bash /repo/tools/launch_lane.sh notdigits x y z
"""
        rows = d.parse_ps(text)
        self.assertEqual(d.lanes_from_ps(rows), {"285": 100, "301": 106})
        self.assertEqual(d.gates_from_ps(rows), [102])
        self.assertEqual(d.heavy_from_ps(rows), ["cargo", "mir_diff-1a2b"])

    def test_meminfo(self):
        m = d.read_meminfo("MemAvailable:   2048000 kB\nSwapTotal: 8192000 kB\nSwapFree: 1024000 kB\n")
        self.assertEqual((m["mem_avail_mb"], m["swap_used_mb"]), (2000, 7000))


class GateScope(unittest.TestCase):
    """B-1164: a gate.sh process counts only when it runs inside a worktree of this repository."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        t = os.path.realpath(self.tmp.name)
        self.t = t
        self.proc = os.path.join(t, "proc")
        self.roots = [os.path.join(t, "wt", "caiman"), os.path.join(t, "wt", "caiman-lane-1")]
        for p in self.roots + [os.path.join(t, "wt", "caiman-lane-10"), os.path.join(t, "other", "proj"), os.path.join(t, "home")]:
            os.makedirs(p)
        os.makedirs(os.path.join(self.roots[1], "prototype"))

    def tearDown(self):
        self.tmp.cleanup()

    def cwd(self, pid, target):
        os.makedirs(os.path.join(self.proc, str(pid)), exist_ok=True)
        os.symlink(target, os.path.join(self.proc, str(pid), "cwd"))

    def rows(self):
        return d.parse_ps(f"""
 201 bash bash tools/gate.sh
 202 bash bash tools/gate.sh
 203 bash bash {self.roots[0]}/tools/gate.sh
 204 bash bash tools/gate.sh
 205 bash bash tools/gate.sh
 206 bash bash {self.t}/other/proj/gate.sh
""")

    def setup_procs(self):
        self.cwd(201, os.path.join(self.roots[1], "prototype"))        # inside a lane worktree
        self.cwd(202, os.path.join(self.t, "other", "proj"))            # another project
        self.cwd(203, os.path.join(self.t, "home"))                      # started from home, absolute script path in the repo
        # 204: no /proc entry (ended, or another user's)
        self.cwd(205, os.path.join(self.t, "wt", "caiman-lane-10"))     # prefix of a worktree name only
        self.cwd(206, os.path.join(self.t, "home"))                      # absolute script path outside every worktree

    def test_proc_cwd_reads_the_link_and_none_when_missing(self):
        self.cwd(300, os.path.join(self.t, "home"))
        self.assertEqual(d.proc_cwd(300, self.proc), os.path.join(self.t, "home"))
        self.assertIsNone(d.proc_cwd(301, self.proc))

    def test_path_inside_is_by_components(self):
        self.assertTrue(d.path_inside("/a/caiman-lane-1", ["/a/caiman-lane-1"]))
        self.assertTrue(d.path_inside("/a/caiman-lane-1/tools", ["/a/caiman-lane-1"]))
        self.assertFalse(d.path_inside("/a/caiman-lane-10", ["/a/caiman-lane-1"]))
        self.assertFalse(d.path_inside("/a/caiman-lane-10/tools", ["/a/caiman-lane-1"]))
        self.assertFalse(d.path_inside("/a", ["/a/caiman-lane-1"]))

    def test_gates_from_ps_with_mocked_predicate(self):
        rows = self.rows()
        self.assertEqual(d.gates_from_ps(rows, lambda pid, argv: pid == 202), [202])
        self.assertEqual(d.gates_from_ps(rows, lambda pid, argv: False), [])

    def test_one_argument_keeps_the_old_behaviour(self):
        self.assertEqual(d.gates_from_ps(self.rows()), [201, 202, 203, 204, 205, 206])

    def test_repo_predicate_on_a_fake_proc_tree(self):
        self.setup_procs()
        pred = d.gate_in_repo(self.roots, self.proc)
        self.assertEqual(d.gates_from_ps(self.rows(), pred), [201, 203])

    def test_foreign_cwd_unreadable_cwd_and_prefix_path_do_not_count(self):
        self.setup_procs()
        pred = d.gate_in_repo(self.roots, self.proc)
        rows = {pid: argv for pid, _c, argv in self.rows()}
        self.assertFalse(pred(202, rows[202]))     # cwd outside every worktree
        self.assertFalse(pred(204, rows[204]))     # cwd cannot be read
        self.assertFalse(pred(205, rows[205]))     # caiman-lane-10 is not inside caiman-lane-1
        self.assertFalse(pred(206, rows[206]))     # absolute script path outside every worktree
        self.assertTrue(pred(201, rows[201]))
        self.assertTrue(pred(203, rows[203]))

    def test_worktrees_same_basename_in_different_parents_both_stay_in_scope(self):
        """B-1640: worktrees() must not key by basename and drop one root from collect_facts()."""
        wt1 = os.path.join(self.t, "parent1", "same-name")
        wt2 = os.path.join(self.t, "parent2", "same-name")
        porcelain = (
            f"worktree {wt1}\nHEAD 1111111\nbranch refs/heads/main\n\n"
            f"worktree {wt2}\nHEAD 2222222\nbranch refs/heads/lane/001-a\n\n"
        )
        fake_res = mock.Mock(returncode=0, stdout=porcelain)
        with mock.patch("subprocess.run", return_value=fake_res):
            wts = d.worktrees(wt1)
        roots = [w["path"] for w in wts.values()]
        self.assertEqual(sorted(roots), sorted([wt1, wt2]))
        # collect_facts builds gate_in_repo from those roots
        os.makedirs(wt1, exist_ok=True)
        os.makedirs(wt2, exist_ok=True)
        self.cwd(210, wt1)
        self.cwd(211, wt2)
        pred = d.gate_in_repo(roots, self.proc)
        ps = d.parse_ps(" 210 bash bash tools/gate.sh\n 211 bash bash tools/gate.sh\n")
        self.assertEqual(d.gates_from_ps(ps, pred), [210, 211])


class Schema(unittest.TestCase):
    def errs(self, q, exists=lambda g: True):
        return [m for s, m in d.check_queue(q, exists) if s == "ERROR"]

    def test_clean(self):
        self.assertEqual(self.errs(queue(lane("001"), lane("002", depends_on=["L001"]))), [])

    def test_duplicate_unknown_cycle_enums(self):
        q = queue(lane("001"), lane("001"), lane("002", depends_on=["NOPE"]), lane("003", status="weird"))
        e = " | ".join(self.errs(q))
        self.assertIn("duplicate id", e)
        self.assertIn("unknown dependency", e)
        self.assertIn("status 'weird'", e)
        q = queue(lane("001", depends_on=["L002"]), lane("002", depends_on=["L003"]), lane("003", depends_on=["L001"]))
        self.assertTrue(any("cycle" in m for m in self.errs(q)))

    def test_missing_goal_file_and_goalless_ready_lane(self):
        self.assertTrue(any("does not exist" in m for m in self.errs(queue(lane("001")), exists=lambda g: False)))
        bad = item("Lx", goal=None, status="ready")
        bad["goal"] = None
        self.assertTrue(any("needs a goal file" in m for m in self.errs(queue(bad))))
        ok = item("Ly", goal=None, status="blocked", blocked_reason="why")
        self.assertEqual(self.errs(queue(ok)), [])

    def test_opus_needs_reason_and_w_rules(self):
        self.assertTrue(any("opus_reason" in m for m in self.errs(queue(lane("001", model="opus-high")))))
        self.assertEqual(self.errs(queue(lane("001", validator="opus-high", opus_reason="memory (117.25)"))), [])
        self.assertTrue(any("gate-heavy" in m for m in self.errs(queue(lane("001", host="windows", resource="gate-heavy")))))
        self.assertTrue(any("cannot run on host W" in m for m in self.errs(queue(item("T1", kind="train", host="windows", goal=None)))))

    def test_cascade_needs_members(self):
        self.assertTrue(any("cascade_done" in m for m in self.errs(queue(item("C1", kind="train", goal=None, cascade_done=True)))))

    def test_seed_file_is_valid(self):
        q = d.load_queue(os.path.join(REPO, "lanes", "work_queue.json"))
        exists = d.goal_exists_in(REPO)
        self.assertEqual([m for s, m in d.check_queue(q, exists) if s == "ERROR"], [])


class Plan(unittest.TestCase):
    def go(self, q, st=None, f=None, **kw):
        return d.plan(q, st or state(), f or facts(), **kw)

    def test_slot_limit_counts_unclaimed_processes(self):
        q = queue(*[lane(f"{n:03d}") for n in range(1, 7)])
        p = self.go(q, f=facts(lanes={"900": 1}))
        self.assertEqual(len(p["starts"]), d.LIMITS["linux_lanes_max"] - 1)
        self.assertTrue(any("holds a slot" in n for n in p["notes"]))
        p = self.go(q, f=facts(lanes={"900": 1, "901": 2, "902": 3, "903": 4}))
        self.assertEqual(p["starts"], [])
        self.assertIn("slots full", p["skipped"][0][1])

    def test_priority_then_file_order(self):
        q = queue(lane("001", priority="P3"), lane("002", priority="P1"), lane("003", priority="P2"), lane("004", priority="P2"), lane("005"))
        self.assertEqual(ids(self.go(q)), ["L002", "L003", "L004", "L005"])

    def test_dependencies_and_conflict_groups(self):
        q = queue(lane("001"), lane("002", depends_on=["L001"]), lane("003", conflict="g"), lane("004", conflict="g"))
        p = self.go(q)
        self.assertEqual(ids(p), ["L001", "L003"])
        reasons = dict(p["skipped"])
        self.assertIn("waits for L001", reasons["L002"])
        self.assertIn("conflict group g", reasons["L004"])
        st = state(items={"L001": {"status": "done"}})
        self.assertIn("L002", ids(self.go(q, st=st)))

    def test_running_conflict_member_blocks_group(self):
        q = queue(lane("003", conflict="g", status="running"), lane("004", conflict="g"))
        p = self.go(q, f=facts(lanes={"003": 9}))
        self.assertEqual(p["starts"], [])

    def test_ready_with_unmet_dep_is_not_started_even_when_blocked_item_has_reason(self):
        q = queue(lane("001", status="blocked", blocked_reason="AD2"), lane("002", depends_on=["L001"]))
        p = self.go(q)
        self.assertEqual(p["starts"], [])
        self.assertIn("blocked: AD2", dict(p["skipped"])["L001"])

    def test_ram_floor_and_load(self):
        q = queue(lane("001"), item("D1", kind="docs", goal=None, resource="light"))
        p = self.go(q, f=facts(mem_avail_mb=1000))
        self.assertEqual(ids(p), ["D1"])
        self.assertIn("RAM available", dict(p["skipped"])["L001"])
        p = self.go(q, f=facts(load1=40.0))
        self.assertEqual(ids(p), ["D1"])

    def test_gate_is_exclusive_and_needs_ram_and_worktree(self):
        g = item("G1", kind="gate", goal=None, resource="gate-heavy", train="T9")
        p = self.go(queue(g), f=facts(worktrees={}))
        self.assertIn("worktree", p["skipped"][0][1])
        wt = {"caiman-train-T9": {"path": "/x", "branch": "b"}}
        self.assertEqual(ids(self.go(queue(g), f=facts(worktrees=wt))), ["G1"])
        self.assertIn("a gate is running", self.go(queue(g), f=facts(worktrees=wt, gates=[5]))["skipped"][0][1])
        self.assertIn("RAM", self.go(queue(g), f=facts(worktrees=wt, mem_avail_mb=8000))["skipped"][0][1])
        self.assertIn("/tmp", self.go(queue(g), f=facts(worktrees=wt, tmp_free_mb=500))["skipped"][0][1])

    def test_two_gate_heavy_items_do_not_start_together(self):
        a = lane("001", resource="gate-heavy")
        b = lane("002", resource="gate-heavy")
        self.assertEqual(ids(self.go(queue(a, b))), ["L001"])

    def test_gate_heavy_lane_waits_for_pending_train_flow(self):
        t = item("T1", kind="train", goal=None, resource="light", members=["L001"])
        done = lane("001", status="train-ready")
        long_fuzz = lane("146", resource="gate-heavy")
        p = self.go(queue(done, t, long_fuzz))
        self.assertEqual(ids(p), ["T1"])
        self.assertIn("train flow", dict(p["skipped"])["L146"])
        st = state(items={"T1": {"status": "done"}})
        self.assertEqual(ids(self.go(queue(done, t, long_fuzz), st=st)), ["L146"])

    def test_train_members_must_be_train_ready(self):
        t = item("T1", kind="train", goal=None, resource="light", members=["L001", "L002"])
        q = queue(lane("001", status="train-ready"), lane("002", status="validating"), t)
        self.assertIn("member L002", dict(self.go(q)["skipped"])["T1"])
        q = queue(lane("001", status="train-ready"), lane("002", status="train-ready"), t)
        self.assertEqual(ids(self.go(q)), ["T1"])

    def test_one_train_step_at_a_time(self):
        a = item("TA", kind="train", goal=None, resource="light")
        b = item("TB", kind="train", goal=None, resource="light")
        self.assertEqual(ids(self.go(queue(a, b))), ["TA"])

    def test_quiet_window_only_on_request_and_alone(self):
        q = queue(lane("208", resource="quiet-window"), lane("001"))
        p = self.go(q)
        self.assertEqual(ids(p), ["L001"])
        self.assertIn("--window", dict(p["skipped"])["L208"])
        # requested while a lane runs: drain, start nothing new
        p = self.go(q, f=facts(lanes={"900": 1}), window=True)
        self.assertEqual(p["starts"], [])
        self.assertIn("draining", dict(p["skipped"])["L001"] + dict(p["skipped"])["L208"])
        # requested and quiet: the window item starts alone
        p = self.go(q, window=True)
        self.assertEqual(ids(p), ["L208"])
        # a running quiet-window item stops other starts
        q2 = queue(lane("208", resource="quiet-window", status="running"), lane("001"))
        p = self.go(q2, f=facts(lanes={"208": 3}))
        self.assertEqual(p["starts"], [])
        # a stray cargo process means the host is not quiet
        p = self.go(q, f=facts(heavy=["cargo"]), window=True)
        self.assertEqual(p["starts"], [])

    def test_kill_switch(self):
        self.assertEqual(self.go(queue(lane("001")), f=facts(stop=True))["starts"], [])

    def test_exited_lane_needs_validator_and_does_not_hold_a_slot(self):
        q = queue(lane("010", status="running"), lane("011"))
        st = state(items={"L010": {"status": "running", "host": "linux"}})
        p = self.go(q, st=st, f=facts(log_exit={"010": (0, 1.0)}))
        self.assertEqual(p["attention"][0]["what"], "exited")
        self.assertIn("exit=0", p["attention"][0]["text"])
        self.assertEqual(ids(p), ["L011"])

    def test_unclaimed_process_is_adopted(self):
        q = queue(lane("010"))
        p = self.go(q, f=facts(lanes={"010": 7}))
        self.assertEqual(p["attention"][0]["what"], "unclaimed")
        self.assertEqual(p["starts"], [])

    def test_gate_item_running_without_process_asks_for_action(self):
        g = item("G1", kind="gate", goal=None, resource="gate-heavy", train="T9", status="running")
        p = self.go(queue(g), st=state(items={"G1": {"status": "running", "host": "linux"}}))
        self.assertEqual(p["attention"][0]["what"], "gate-gone")

    def test_nightly_red_blocks_closeout_only(self):
        c = item("C1", kind="train", goal=None, resource="light", members=["L001"], cascade_done=True)
        q = queue(lane("001", status="train-ready"), c, item("D1", kind="docs", goal=None, resource="light"))
        p = self.go(q, f=facts(flags=["nightly-red-abc"]))
        self.assertEqual(ids(p), ["D1"])
        self.assertIn("nightly", dict(p["skipped"])["C1"])

    def test_windows_offline_cap_and_rules(self):
        w = [lane(f"{n}", host="windows") for n in (170, 240, 193)]
        p = self.go(queue(*w))
        self.assertEqual(p["starts"], [])
        self.assertIn("offline", p["skipped"][0][1])
        online = state(hosts={"windows": {"online": True}})
        p = self.go(queue(*w), st=online)
        self.assertEqual(len(p["starts"]), min(d.LIMITS["windows_lanes_max"], d.LIMITS["windows_lanes_sized"]))
        self.assertTrue(all(s["mode"] == "w-brief" for s in p["starts"]))
        # laptop slots are independent of W
        p = self.go(queue(*w, lane("001")), st=online, f=facts(lanes={"900": 1, "901": 2, "902": 3}))
        self.assertIn("L001", ids(p))

    def test_windows_measurement_stays_off_build_lanes(self):
        m = item("M1", kind="measurement", goal="217w-x", host="windows", resource="quiet-window", model="none")
        busy = state(hosts={"windows": {"online": True}}, items={"W1": {"status": "running", "host": "windows"}})
        w1 = lane("170", host="windows", status="running")
        w1["id"] = "W1"
        q = queue(w1, m)
        p = self.go(q, st=busy)
        self.assertEqual(p["starts"], [])
        self.assertIn("W build lanes", dict(p["skipped"])["M1"])
        # a running W measurement stops W lanes
        q = queue(item("M1", kind="measurement", goal="217w-x", host="windows", resource="quiet-window", model="none", status="running"),
                  lane("170", host="windows"))
        st = state(hosts={"windows": {"online": True}}, items={"M1": {"status": "running", "host": "windows"}})
        p = self.go(q, st=st)
        self.assertEqual(p["starts"], [])

    def test_any_host_lane_falls_back_to_windows(self):
        q = queue(lane("001", host="any"))
        online = state(hosts={"windows": {"online": True}})
        p = self.go(q, st=online, f=facts(lanes={"900": 1, "901": 2, "902": 3, "903": 4}))
        self.assertEqual(p["starts"], [{"id": "L001", "host": "windows", "mode": "w-brief"}])
        # a docs item with host any never goes to W
        q = queue(item("D1", kind="docs", goal=None, host="any", resource="light"))
        self.assertEqual(self.go(q, st=online)["starts"][0]["host"], "linux")

    def test_only_host_filter(self):
        q = queue(lane("001"), lane("002", host="windows"))
        online = state(hosts={"windows": {"online": True}})
        self.assertEqual(ids(self.go(q, st=online, only_host="windows")), ["L002"])

    def test_goal_file_missing_skips(self):
        p = self.go(queue(lane("001")), goal_exists=lambda g: False)
        self.assertIn("missing", p["skipped"][0][1])

    def test_held_owner_and_done_are_never_started(self):
        q = queue(lane("001", status="held-owner"), lane("002", status="done"))
        p = self.go(q)
        self.assertEqual(p["starts"], [])
        self.assertEqual([o[0] for o in p["owner"]], ["L001"])


class Commands(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(lambda: __import__("shutil").rmtree(self.tmp, ignore_errors=True))
        self.q = queue(lane("001", status="train-ready"), lane("002", status="train-ready"),
                       item("C1", kind="train", goal=None, resource="light", members=["L001", "L002"], cascade_done=True),
                       lane("003", host="windows"))
        os.makedirs(os.path.join(self.tmp, "lanes"))
        d.atomic_write(os.path.join(self.tmp, "lanes", "work_queue.json"), d.dump_queue(self.q))
        self.args = argparse.Namespace(queue=os.path.join(self.tmp, "lanes", "work_queue.json"), state=os.path.join(self.tmp, "state.json"),
                                       repo=self.tmp, check=False, strict=False)

    def test_claim_done_block_mark_and_cascade(self):
        self.assertIn("claimed", d.do_claim(self.args, "L003", "windows"))
        self.assertEqual(d.effective(self.q, d.load_state(self.args.state))["L003"]["status"], "running")
        with self.assertRaises(SystemExit):
            d.do_claim(self.args, "L003", "windows")          # not ready any more
        with self.assertRaises(SystemExit):
            d.do_claim(self.args, "L001", "windows")          # a linux item
        d.do_mark(self.args, "L003", "blocked", reason="no RAM")
        e = d.effective(self.q, d.load_state(self.args.state))["L003"]
        self.assertEqual((e["status"], e["reason"]), ("blocked", "no RAM"))
        d.do_mark(self.args, "C1", "done")
        eff = d.effective(self.q, d.load_state(self.args.state))
        self.assertEqual([eff[i]["status"] for i in ("L001", "L002", "C1")], ["done"] * 3)
        with self.assertRaises(SystemExit):
            d.do_mark(self.args, "NOPE", "done")
        with self.assertRaises(SystemExit):
            d.do_mark(self.args, "L001", "flying")

    def test_state_write_is_atomic_json_and_log_is_capped(self):
        for n in range(120):
            d.do_mark(self.args, "L003", "ready", note=str(n))
        with open(self.args.state) as fh:
            st = json.load(fh)
        self.assertLessEqual(len(st["log"]), 100)
        self.assertEqual([f for f in os.listdir(self.tmp) if f.startswith(".tmp-")], [])

    def test_corrupt_state_is_not_reset(self):
        with open(self.args.state, "w") as fh:
            fh.write("{not json")
        with self.assertRaises(SystemExit):
            d.load_state(self.args.state)

    def test_dump_roundtrip_and_render_deterministic_and_check(self):
        text = d.dump_queue(self.q)
        self.assertEqual(json.loads(text)["items"], self.q["items"])
        self.assertEqual(d.dump_queue(json.loads(text)), text)
        self.assertEqual(d.render_view(self.q), d.render_view(copy.deepcopy(self.q)))
        msg, code = d.cmd_render(self.args, self.q)
        self.assertEqual(code, 0)
        self.args.check = True
        self.assertEqual(d.cmd_render(self.args, self.q)[1], 0)
        self.q["items"][0]["title"] = "changed"
        self.assertEqual(d.cmd_render(self.args, self.q)[1], 1)

    def test_fold_copies_live_status_and_keeps_running(self):
        d.do_mark(self.args, "C1", "done")
        d.do_claim(self.args, "L003", "windows")
        d.cmd_fold(self.args, d.load_queue(self.args.queue), d.load_state(self.args.state))
        q2 = d.load_queue(self.args.queue)
        status = {i["id"]: i["status"] for i in q2["items"]}
        self.assertEqual((status["L001"], status["C1"], status["L003"]), ("done", "done", "ready"))
        st = d.load_state(self.args.state)
        self.assertIn("L003", st["items"])
        self.assertNotIn("C1", st["items"])
        self.assertEqual(d.cmd_render(argparse.Namespace(**dict(vars(self.args), check=True)), q2)[1], 0)


class GoalTracking(unittest.TestCase):
    """Lane 468: a goal file with no queue item, no done record and no allow-list entry is a WARN (DECISIONS 117.468)."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(lambda: __import__("shutil").rmtree(self.tmp, ignore_errors=True))
        for sub in ("lanes/queue", "lanes/done"):
            os.makedirs(os.path.join(self.tmp, sub))
        self.q = queue(lane("001"))

    def put(self, rel, text="x\n"):
        path = os.path.join(self.tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)

    def goal(self, name):
        self.put(f"lanes/queue/{name}.md")

    def allow(self, *lines):
        self.put("lanes/goal_allow.txt", "\n".join(lines) + "\n")

    def run_tracking(self):
        return d.goal_tracking(self.tmp, self.q)

    def warns(self, probs):
        return [m for s, m in probs if s == "WARN"]

    def errors(self, probs):
        return [m for s, m in probs if s == "ERROR"]

    def test_a_untracked_goal_is_a_warning_naming_it(self):
        self.goal("500-orphan")
        probs = self.run_tracking()
        self.assertEqual(len(probs), 1)
        self.assertEqual(probs[0][0], "WARN")
        self.assertIn("500-orphan", probs[0][1])
        self.assertIn("goal_allow.txt", probs[0][1])

    def test_b_goal_named_by_an_item_is_silent(self):
        self.goal("001-goal")
        self.assertEqual(self.run_tracking(), [])

    def test_c_done_record_of_the_same_id_backs_the_goal(self):
        self.goal("035-traits")
        self.goal("296-switch")
        self.goal("035b-fix")
        self.put("lanes/done/035-HANDOFF.md")
        self.put("lanes/done/296a-HANDOFF.md")
        msgs = self.warns(self.run_tracking())
        self.assertEqual(len(msgs), 2)
        self.assertFalse(any("035-traits" in m for m in msgs))
        self.assertTrue(any("296-switch" in m for m in msgs))     # a record of 296a does not back goal 296
        self.assertTrue(any("035b-fix" in m for m in msgs))       # a record of 035 does not back goal 035b

    def test_d_allow_list_line_silences_the_warning(self):
        self.goal("500-orphan")
        self.allow("# comment", "", "500-orphan deferred owner-gated chain, DECISIONS 103.1")
        self.assertEqual(self.run_tracking(), [])

    def test_e_redundant_entry_and_entry_without_a_file_are_warnings(self):
        self.goal("001-goal")
        self.goal("035-traits")
        self.put("lanes/done/035-HANDOFF.md")
        self.allow("001-goal done merged long ago", "035-traits done has a record now", "777-gone stale file was removed")
        probs = self.run_tracking()
        self.assertEqual(self.errors(probs), [])
        msgs = self.warns(probs)
        self.assertEqual(len(msgs), 3)
        self.assertTrue(any("001-goal" in m and "redundant" in m for m in msgs))
        self.assertTrue(any("035-traits" in m and "redundant" in m for m in msgs))
        self.assertTrue(any("777-gone" in m and "no goal file" in m for m in msgs))

    def test_f_malformed_allow_lines_are_errors(self):
        for line in ("500-orphan deferred", "500-orphan maybe some reason", "500-orphan  done   "):
            with self.subTest(line=line):
                self.goal("500-orphan")
                self.allow(line)
                errs = self.errors(self.run_tracking())
                self.assertEqual(len(errs), 1)
                self.assertIn("goal_allow.txt:1", errs[0])
        self.allow("500-orphan done first reason", "500-orphan stale second reason")
        errs = self.errors(self.run_tracking())
        self.assertEqual(len(errs), 1)
        self.assertIn("duplicate", errs[0])
        self.assertIn("goal_allow.txt:2", errs[0])

    def cli(self, *extra):
        self.put("lanes/work_queue.json", d.dump_queue(self.q))
        self.put("lanes/WORK_QUEUE.md", d.render_view(self.q))
        argv = ["--repo", self.tmp, "--state", os.path.join(self.tmp, "state.json"), "validate", *extra]
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), mock.patch.object(d, "collect_facts", return_value=facts()):
            code = d.main(argv)
        return code, buf.getvalue()

    def test_g_strict_fails_on_the_warning_and_a_clean_repository_passes(self):
        self.goal("001-goal")
        code, out = self.cli("--strict")
        self.assertEqual((code, "0 errors, 0 warnings" in out), (0, True), out)
        self.goal("500-orphan")
        code, out = self.cli()
        self.assertEqual(code, 0, out)
        self.assertIn("500-orphan", out)
        code, out = self.cli("--strict")
        self.assertEqual(code, 1, out)

    def test_h_subdirectories_and_non_goal_names_are_ignored(self):
        self.put("lanes/queue/sub/500-orphan.md")
        self.put("lanes/queue/README.md")
        self.put("lanes/queue/500-orphan.txt")
        self.put("lanes/queue/50-short.md")
        self.put("lanes/queue/500B-upper.md")
        self.put("lanes/queue/500ab-two.md")
        self.assertEqual(self.run_tracking(), [])

    def test_missing_allow_file_and_missing_directory_are_fine(self):
        self.assertEqual(self.run_tracking(), [])
        self.assertEqual(d.goal_tracking(os.path.join(self.tmp, "nowhere"), self.q), [])


class Briefs(unittest.TestCase):
    def test_launch_command_models(self):
        self.assertEqual(d.linux_launch_command(lane("193")), "bash ~/.cache/caiman/orch/L.sh 193 193-goal main")
        op = lane("285", model="opus-high", opus_reason="x")
        self.assertTrue(d.linux_launch_command(op).startswith("LANE_MODEL=claude-opus-5-5 LANE_EFFORT=high bash "))

    def test_lane_number_rules(self):
        self.assertEqual(d.lane_number({"goal": "217b-w-series"}), "217")
        self.assertEqual(d.lane_number({"goal": "217w-x", "lane": "217"}), "217")
        self.assertIsNone(d.lane_number({"goal": None}))

    def test_validator_brief_names_files_and_five_criteria(self):
        b = d.validator_brief(lane("285", validator="opus-high"))
        self.assertIn("lanes/done/285a-VALIDATION.md", b)
        self.assertIn("at most 5 blocking criteria", b)
        self.assertIn("opus at effort high", b)

    def test_validator_brief_runs_the_cheap_steps(self):
        b = d.validator_brief(lane("357"))
        self.assertIn("bash tools/cheap_steps.sh", b)
        self.assertIn("--matrix", b)
        self.assertIn("--leaks", b)
        self.assertIn("blocking only when the goal's own check names the step", b)

    def test_train_assembler_brief_runs_the_cheap_steps(self):
        t = item("T32", kind="train", title="assemble train T32", goal=None, train="T32", members=["L328", "L329"], model="sonnet-high")
        b = d.agent_brief(t, queue(t))
        self.assertIn("bash tools/cheap_steps.sh --matrix", b)
        self.assertIn("a FAIL goes back to the assembler, not to the gate", b)
        self.assertIn("do NOT run the gate", b)

    def test_validator_item_for_a_std_lane_names_the_cheap_steps(self):
        v = item("V357", kind="validator", title="validate lane 357 (adds a std function)", goal="357-goal", model="sonnet-high")
        b = d.agent_brief(v, queue(v))
        self.assertIn("bash tools/cheap_steps.sh", b)
        self.assertIn("std/", b)

    def test_validator_brief_names_the_four_leak_targets(self):
        b = d.validator_brief(lane("546"))
        for term in ("alloc_runtime", "test_runner", "rec_c", "is_c", "prototype/src/cgen.rs", "runtime/rt_",
                     "leak seed", "B-1569"):
            self.assertIn(term, b)
        self.assertEqual(set(goal_lint.LEAK_TARGETS), set(d.LEAK_TARGETS))

    def test_validator_brief_asks_soundness_work_to_run_programs(self):
        b = d.validator_brief(lane("546"))
        for term in ("100.3", "--run-mir", "--emit-c", "-O0", "-O2", "fsanitize=undefined,address"):
            self.assertIn(term, b)

    def test_train_assembler_brief_runs_every_reached_integration_target(self):
        t = item("T50", kind="train", title="assemble train T50", goal=None, train="T50", members=["L494", "L546"], model="sonnet-high")
        b = d.agent_brief(t, queue(t))
        self.assertIn("integration target", b)
        for name in ("alloc_runtime", "test_runner", "rec_c", "is_c"):
            self.assertIn(name, b)
        self.assertIn("not only --bins", b)

    def test_validator_and_assembler_name_poison_and_detect_leaks_and_seed(self):
        """B-1874: validator brief and assembler line name -DRT_FRAME_POISON, ASAN_OPTIONS=detect_leaks=1, and leak seeds."""
        vb = d.validator_brief(lane("546"))
        self.assertIn("-DRT_FRAME_POISON", vb)
        self.assertIn("ASAN_OPTIONS=detect_leaks=1", vb)
        t = item("T51", kind="train", title="assemble train T51", goal=None, train="T51", members=["L546"], model="sonnet-high")
        ab = d.agent_brief(t, queue(t))
        self.assertIn("-DRT_FRAME_POISON", ab)
        self.assertIn("ASAN_OPTIONS=detect_leaks=1", ab)
        self.assertIn("leak seed", ab)

    def test_assembler_brief_says_board_written_at_assembly(self):
        """B-1926: assembler brief says BOARD.md is written at assembly."""
        t = item("T56", kind="train", title="assemble train T56", goal=None, train="T56", members=["L547"], model="sonnet-high")
        ab = d.agent_brief(t, queue(t))
        self.assertIn("BOARD.md", ab)
        self.assertIn("written at assembly", ab)

    def test_validator_item_brief_carries_the_leak_line(self):
        v = item("V546", kind="validator", title="validate lane 546", goal="546-goal", model="sonnet-high")
        b = d.agent_brief(v, queue(v))
        for name in ("alloc_runtime", "test_runner", "rec_c", "is_c"):
            self.assertIn(name, b)

    def test_note_matches_launch_script(self):
        text = d.read_text(os.path.join(REPO, "tools", "launch_lane.sh"))
        if text:
            self.assertIn(d.NOTE_FIXED, text)

    def test_windows_brief_has_no_launch_and_fixed_note(self):
        b = d.windows_brief(lane("170", host="windows"), "/nonexistent")
        self.assertIn("SendMessage", b)
        self.assertIn(d.NOTE_FIXED, b)
        self.assertIn("Never run tools/gate.sh", b)


if __name__ == "__main__":
    unittest.main(verbosity=1)
