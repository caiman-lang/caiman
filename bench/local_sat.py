#!/usr/bin/env python3
"""Local (laptop, native Linux) saturation points for lane 007. Standard library only.

Same idea as bench/wslc/sat_matrix.py but with host processes: broker B (Caiman B3, C via gcc -O2 -static) or C (tuned
Rust twin) or the null server, and loadgen2 in timed closed-loop mode. The broker's CPU over the measured window comes
from loadgen2 --cpu-pid (summed task schedstat at the window start and end), so "cores" is exact for the window.

Binaries come from --bin-dir (default scratch/b3bin: built from commit da06188, the B3 source of the W images).
The B broker is started with five positional arguments: segment path, port, policy ("none"), window in ms ("5") and the
sendfile flag ("0" = no sendfile, the old meaning of a missing fifth argument). Since lane 313 the broker checks its fifth
argument at start and exits 2 ("argument is not an integer") without it; the B3 binaries ignore it. "0" keeps points
recorded before and after comparable. `local_sat.py --self-test` checks the command line and needs no binary.

Spec keys (comma separated): b=B|C|N (N = null server), wl=H1|H2|H3, conns, threads, pipe, pin=0|1, data=disk|shm.
    data=shm puts the broker's data directory on /dev/shm (tmpfs) so file writes cannot wait on a disk.
A sampler thread reads the broker's thread states (R/S/D) and wchan every ~1 ms inside the measured window.
    pin=1 pins the broker to --broker-cpu and the load generator to the other CPUs of the allowed set (taskset).
Usage: local_sat.py --out scratch/local_sat.jsonl --spec b=B,wl=H1 --repeat 3 --shuffle 1
"""
import argparse
import contextlib
import io
import json
import os
import platform
import random
import shutil
import statistics
import tempfile
import threading
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import harness_v2 as h  # noqa: E402

REPO = HERE.parent
WL = {"H1": dict(records=100, conns=64), "H2": dict(records=100, conns=256), "H3": dict(records=1000, conns=64)}
DEFAULTS = dict(b="B", wl="H1", threads="4", pipe="1", pin="0", data="disk")


def parse_spec(text):
    sp = dict(DEFAULTS)
    for kv in text.split(","):
        if kv.strip():
            k, v = kv.split("=", 1)
            sp[k.strip()] = v.strip()
    sp["conns"] = sp.get("conns") or str(WL[sp["wl"]]["conns"])
    return sp


def spec_key(sp):
    return ",".join("%s=%s" % (k, sp[k]) for k in sorted(sp))


def ticks(pid):
    f = Path("/proc/%d/stat" % pid).read_text().rsplit(")", 1)[1].split()
    return int(f[11]), int(f[12])


def sample_states(pid, t_start, t_end, out):
    """State letters and wchan of every task of pid, sampled back to back between two monotonic times."""
    time.sleep(max(0.0, t_start - time.monotonic()))
    counts, wch, n = {}, {}, 0
    tdir = Path("/proc/%d/task" % pid)
    while time.monotonic() < t_end:
        for t in tdir.iterdir():
            try:
                stt = (t / "stat").read_text().rsplit(")", 1)[1].split()[0]
                w = (t / "wchan").read_text().strip() if stt != "R" else "-"
            except (OSError, IndexError):
                continue
            counts[stt] = counts.get(stt, 0) + 1
            if stt != "R":
                wch[w] = wch.get(w, 0) + 1
            n += 1
    out.update(samples=n, states={k: v / max(n, 1) for k, v in counts.items()},
               wchan={k: v / max(n, 1) for k, v in sorted(wch.items(), key=lambda kv: -kv[1])[:4]})


def broker_cmd(bindir, data, port, pre):
    """Argument list that starts the B broker: segment, port, policy, window ms, sendfile flag (lane 411, B-1163)."""
    return pre + [str(bindir / "caiman-broker-bin"), str(data / "00000000000000000000.log"), str(port), "none", "5", "0"]


def _loadavg():
    try:
        return h.loadavg()
    except OSError:
        try:
            return "%.2f %.2f %.2f" % os.getloadavg()
        except OSError:
            return "unknown"


def _compiler_commit():
    try:
        r = subprocess.run(["git", "-C", str(REPO), "rev-parse", "--short=12", "HEAD"], capture_output=True, text=True, timeout=5)
        if r.returncode == 0 and r.stdout.strip():
            return r.stdout.strip()
    except Exception:
        pass
    return "unknown"


def provenance():
    return {
        "host": platform.node() or os.uname().nodename,
        "loadavg": _loadavg(),
        "commit": _compiler_commit(),
    }


def self_test():
    cmd = broker_cmd(Path("/bin-dir"), Path("/data"), 1234, ["taskset", "-c", "2"])
    assert cmd[:3] == ["taskset", "-c", "2"], cmd
    args = cmd[3:]
    assert args[0] == "/bin-dir/caiman-broker-bin", args
    assert len(args) - 1 == 5, args  # five arguments after the binary
    assert args[1:] == ["/data/00000000000000000000.log", "1234", "none", "5", "0"], args
    assert broker_cmd(Path("/b"), Path("/d"), 1, [])[1:] == ["/d/00000000000000000000.log", "1", "none", "5", "0"]

    # Stub-based test of run_point() and main(): covers B/C/N command wiring, CPU/stat parsing, and provenance output.
    global ticks, sample_states
    orig_ticks, orig_sample = ticks, sample_states
    orig_sched = getattr(os, "sched_getaffinity", None)
    orig_free_port, orig_ready, orig_stop = h.free_port, h._read_ready, h.stop
    orig_popen, orig_run = subprocess.Popen, subprocess.run
    tmp = Path(tempfile.mkdtemp(prefix="local_sat_selftest."))
    try:
        class StubProc:
            def __init__(self, pid):
                self.pid = pid
                self.stdout = io.BytesIO(b"READY 12345\n")

        seen_cmds = []
        tick_calls = [0]

        orig_popen = subprocess.Popen

        def stub_popen(cmd_arg, **kwargs):
            if cmd_arg and cmd_arg[0] == "git":
                return orig_popen(cmd_arg, **kwargs)
            seen_cmds.append(list(cmd_arg))
            return StubProc(4242)

        def stub_run(cmd_arg, **kwargs):
            if len(cmd_arg) >= 2 and cmd_arg[0] == "git":
                return orig_run(cmd_arg, **kwargs)
            seen_cmds.append(list(cmd_arg))
            payload = {
                "achieved_rps": 12345.0,
                "p50_us": 400.0,
                "p99_us": 900.0,
                "errors": 0,
                "loadgen_cpu_fraction": 0.25,
                "broker_cpu_ns": 2_000_000_000,
                "wall_s": 2.0,
                "ok_window": 24690,
            }
            return subprocess.CompletedProcess(cmd_arg, 0, stdout=json.dumps(payload) + "\n", stderr="")

        def stub_ticks(pid):
            tick_calls[0] += 1
            return (100, 50) if tick_calls[0] % 2 == 1 else (300, 150)

        def stub_sample(pid, t_start, t_end, out):
            out.update(samples=4, states={"R": 0.75, "S": 0.25}, wchan={"futex": 0.25})

        os.sched_getaffinity = lambda _pid: {0, 1, 2, 3}
        h.free_port = lambda: 45678
        h._read_ready = lambda _p, _t: "READY"
        h.stop = lambda _p: None
        ticks = stub_ticks
        sample_states = stub_sample
        subprocess.Popen = stub_popen
        subprocess.run = stub_run

        bindir = tmp / "bin"
        bindir.mkdir()
        out_jsonl = tmp / "out.jsonl"
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            main([
                "--out", str(out_jsonl),
                "--spec", "b=B,wl=H1,pin=1,data=disk",
                "--spec", "b=C,wl=H2,pin=0,data=disk",
                "--spec", "b=N,wl=H3,pin=0,data=disk",
                "--bin-dir", str(bindir),
                "--window", "4",
                "--warm", "1",
            ])
        printed = buf.getvalue()
        assert "host " in printed and "load " in printed and "commit " in printed, printed
        recs = [json.loads(ln) for ln in out_jsonl.read_text().splitlines() if ln.strip()]
        assert len(recs) == 3, recs
        for r in recs:
            assert r["status"] == "ok", r
            assert r["rps"] == 12345.0, r
            assert r["host"] and r["commit"] and r["loadavg_before"] and r["loadavg_after"], r
            assert abs(r["broker_cores"] - 1.0) < 1e-9, r
            assert abs(r["broker_sys_share"] - (100 / 300)) < 1e-9, r
        b_cmd = seen_cmds[0]
        assert b_cmd[:3] == ["taskset", "-c", "2"] and b_cmd[4:] == [str(REPO / "scratch" / "local_sat_data" / "00000000000000000000.log"), "45678", "none", "5", "0"], b_cmd
        lg_cmd = seen_cmds[1]
        assert "--cpu-pid" in lg_cmd and lg_cmd[lg_cmd.index("--cpu-pid") + 1] == "4242", lg_cmd
    finally:
        ticks, sample_states = orig_ticks, orig_sample
        if orig_sched is not None:
            os.sched_getaffinity = orig_sched
        elif hasattr(os, "sched_getaffinity"):
            delattr(os, "sched_getaffinity")
        h.free_port, h._read_ready, h.stop = orig_free_port, orig_ready, orig_stop
        subprocess.Popen, subprocess.run = orig_popen, orig_run
        shutil.rmtree(tmp, ignore_errors=True)
    print("local_sat self-test ok")


def run_point(sp, bindir, window, warm, broker_cpu):
    wl = WL[sp["wl"]]
    port = h.free_port()
    data = (Path("/dev/shm") / "caiman_local_sat_data") if sp["data"] == "shm" else REPO / "scratch" / "local_sat_data"
    shutil.rmtree(data, ignore_errors=True)
    data.mkdir(parents=True)
    pre, lg_pre = [], []
    cpus = sorted(os.sched_getaffinity(0))
    if sp["pin"] == "1":
        pre = ["taskset", "-c", str(broker_cpu)]
        lg_pre = ["taskset", "-c", ",".join(str(c) for c in cpus if c != broker_cpu)]
    env = dict(os.environ, CAIMAN_TRACE="off")
    if sp["b"] == "B":
        cmd = broker_cmd(bindir, data, port, pre)
    elif sp["b"] == "C":
        cmd = pre + [str(bindir / "tuned-kafka-subset"), "--data-dir", str(data), "--port", str(port), "--policy",
                     "none", "--window-ms", "5"]
    else:
        cmd = pre + [str(bindir / "nullserver"), "--port", str(port)]
    prov = provenance()
    rec = {"spec": spec_key(sp), **sp, "host": prov["host"], "commit": prov["commit"],
           "window_s": window, "warm_s": warm, "loadavg_before": prov["loadavg"]}
    proc = None
    try:
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
        h._read_ready(proc, 15)
        t0 = ticks(proc.pid)
        args = lg_pre + [str(bindir / "loadgen2"), "--port", str(port), "--threads", sp["threads"], "--conns",
                         sp["conns"], "--pipeline", sp["pipe"], "--duration", str(window), "--warmup-seconds",
                         str(warm), "--records", str(wl["records"]), "--size", "100", "--mode", "produce",
                         "--cpu-pid", str(proc.pid)]
        smp = {}
        t_now = time.monotonic()
        th = threading.Thread(target=sample_states, args=(proc.pid, t_now + 0.2 + warm + 1.0, t_now + 0.2 + warm + window - 1.0, smp))
        th.start()
        p = subprocess.run(args, capture_output=True, text=True, timeout=300)
        th.join()
        rec["state_samples"], rec["states"], rec["wchan"] = smp.get("samples"), smp.get("states"), smp.get("wchan")
        t1 = ticks(proc.pid)
        js = [ln for ln in p.stdout.splitlines() if ln.startswith("{")]
        lg = json.loads(js[-1])
        wall = lg["wall_s"]
        rec.update(status="ok", rps=lg["achieved_rps"], p50_us=lg["p50_us"], p99_us=lg["p99_us"], errors=lg["errors"],
                   lg_frac=lg["loadgen_cpu_fraction"], broker_cores=lg["broker_cpu_ns"] / 1e9 / wall,
                   cpu_us_per_req=lg["broker_cpu_ns"] / 1000.0 / max(lg["ok_window"], 1),
                   broker_sys_share=(t1[1] - t0[1]) / max(1, (t1[0] - t0[0]) + (t1[1] - t0[1])), ok_window=lg["ok_window"])
    except Exception as e:  # a failed point is recorded, not fatal
        rec["status"] = "failed: %s" % e
    finally:
        h.stop(proc)
    rec["loadavg_after"] = _loadavg()
    shutil.rmtree(data, ignore_errors=True)
    return rec


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out")
    ap.add_argument("--self-test", action="store_true", help="check the broker command line and exit")
    ap.add_argument("--spec", action="append", default=[])
    ap.add_argument("--repeat", type=int, default=1)
    ap.add_argument("--shuffle", type=int, default=None)
    ap.add_argument("--window", type=int, default=8)
    ap.add_argument("--warm", type=int, default=2)
    ap.add_argument("--bin-dir", default=str(REPO / "scratch" / "b3bin"))
    ap.add_argument("--broker-cpu", type=int, default=2)
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    if not a.out:
        ap.error("the following arguments are required: --out")
    prov = provenance()
    print("host %s  load %s  commit %s" % (prov["host"], prov["loadavg"], prov["commit"]), flush=True)
    specs = [parse_spec(s) for s in a.spec]
    for r in range(a.repeat):
        order = list(specs)
        if a.shuffle is not None:
            random.Random(a.shuffle + r).shuffle(order)
        for sp in order:
            rec = run_point(sp, Path(a.bin_dir), a.window, a.warm, a.broker_cpu)
            rec["repeat"], rec["ts"] = r, time.strftime("%Y-%m-%dT%H:%M:%S")
            with open(a.out, "a") as fh:
                fh.write(json.dumps(rec) + "\n")
            print(rec["spec"], {k: (round(v, 3) if isinstance(v, float) else v) for k, v in rec.items()
                                if k in ("status", "rps", "p99_us", "lg_frac", "broker_cores", "broker_sys_share",
                                         "cpu_us_per_req", "states", "wchan", "loadavg_after")}, flush=True)


if __name__ == "__main__":
    main()
