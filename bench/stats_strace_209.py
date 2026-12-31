#!/usr/bin/env python3
"""Lane 209 check C1, the strace half: each sys_* count of the caiman-stats/1 record against `strace -f -c` of the same run
(stdlib only). The method and the map from kinds to system call names are fixed in docs/spec/STATS_JSON.md section 3.

  stats_strace_209.py PROTO OUT.json [--requests 2000]

Fixtures: prototype/tests/stats_json/file_rw.cm and channels.cm, and broker/broker.cm under Produce load from
bench/loadgen2 (64 connections, pipeline 1, 100 records of 100 bytes per request, n + 64 warmup requests). Every binary
is built from `PROTO --emit-c` with the default C flags (tools/cflags.py) and runs under strace with CAIMAN_TRACE=off,
CAIMAN_STATS=1 and CAIMAN_STATS_JSON set; the empty program (prototype/tests/stats_json/empty.cm) runs the same way and
its counts are subtracted. A kind agrees when |strace difference - record| <= max(5 percent of the strace difference, 2).
Prints one table row per fixture and kind and writes them with provenance (DECISIONS 73.1) to OUT.json. Exit 1 when a
kind disagrees."""
import datetime, hashlib, json, os, signal, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)
W = os.path.join(REPO, "scratch", "l209", "strace")
LG = os.path.join(REPO, "bench", "loadgen2", "target", "release", "loadgen2")
FIX = os.path.join(REPO, "prototype", "tests", "stats_json")
# docs/spec/STATS_JSON.md section 3 (Linux x86-64 names as strace prints them)
MAP = {"sys_read": ["read"], "sys_write": ["write", "sendto", "sendfile"], "sys_pread": ["pread64"], "sys_fsync": ["fdatasync", "fsync"],
       "sys_poll": ["poll", "ppoll", "epoll_wait", "epoll_pwait"], "sys_accept": ["accept4", "accept"], "sys_open": ["openat", "open"],
       "sys_close": ["close"], "sys_other": ["epoll_ctl", "epoll_create1", "fcntl", "setsockopt", "getsockopt", "socket", "bind", "listen",
                                            "connect", "newfstatat", "fstat", "ftruncate"]}


def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-1500:]))
    return r


def build(proto, cm, name):
    c = os.path.join(W, name + ".c"); b = os.path.join(W, name)
    sh([proto, "--emit-c", cm, "-o", c]); sh(["gcc"] + cflags.split() + ["-o", b, c, "-lm"])
    return b


def env_for(record):
    e = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_STATS="1", CAIMAN_STATS_JSON=record, LC_ALL="C")
    e.pop("CAIMAN_EPOLL", None)
    return e


def parse_strace(path):
    """{syscall: calls} from a `strace -c` summary."""
    out = {}
    for line in open(path):
        f = line.split()
        if len(f) >= 5 and f[0][0].isdigit() and f[-1] != "total":
            out[f[-1]] = int(f[3])
    return out


def strace_run(binary, args, tag):
    """Runs binary under strace; returns (syscall counts, record)."""
    s = os.path.join(W, tag + ".strace"); rec = os.path.join(W, tag + ".json")
    for p in (s, rec):
        if os.path.exists(p):
            os.unlink(p)
    r = subprocess.run(["strace", "-f", "-c", "-o", s, "--", binary] + args, capture_output=True, text=True, env=env_for(rec))
    if r.returncode != 0:
        sys.exit("%s failed: %s" % (tag, r.stderr[-800:]))
    return parse_strace(s), json.load(open(rec))


def strace_broker(binary, requests, tag):
    require_loadgen(LG)
    s = os.path.join(W, tag + ".strace"); rec = os.path.join(W, tag + ".json")
    d = tempfile.mkdtemp(prefix="sb", dir=W)
    for p in (s, rec):
        if os.path.exists(p):
            os.unlink(p)
    port = 20000 + (os.getpid() * 17 + int(datetime.datetime.now().timestamp() * 1000)) % 20000
    p = subprocess.Popen(["strace", "-f", "-c", "-o", s, "--"] + broker_argv(binary, os.path.join(d, "seg"), port),
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, env=env_for(rec))
    stdout_lines = 0
    for line in p.stdout:  # blocking read of the READY line
        stdout_lines += 1
        if "READY" in line:
            break
    else:
        p.wait(); sys.exit("broker gave no READY line")
    kids = open("/proc/%d/task/%d/children" % (p.pid, p.pid)).read().split()
    a = ["--conns", "64", "--pipeline", "1", "--requests", str(requests + 64), "--warmup", "64", "--records", "100", "--size", "100"]
    lg = subprocess.run([LG, "--port", str(port)] + a, capture_output=True, text=True, timeout=3600)
    if lg.returncode != 0:
        p.kill(); sys.exit("loadgen failed: " + lg.stderr[-500:])
    os.kill(int(kids[0]), signal.SIGTERM)
    rest = p.stdout.read()
    stdout_lines += rest.count("\n")
    p.wait(timeout=300)
    subprocess.run(["rm", "-rf", d])
    return parse_strace(s), json.load(open(rec)), stdout_lines


def main(a):
    proto, out = a[0], a[1]
    requests = int(a[a.index("--requests") + 1]) if "--requests" in a else 2000
    os.makedirs(W, exist_ok=True)
    empty_b = build(proto, os.path.join(FIX, "empty.cm"), "empty")
    empty, empty_rec = strace_run(empty_b, [], "empty")
    runs = {}
    fb = build(proto, os.path.join(FIX, "file_rw.cm"), "file_rw")
    runs["file_rw"] = strace_run(fb, [os.path.join(W, "file_rw.dat")], "file_rw") + (0,)
    cb = build(proto, os.path.join(FIX, "channels.cm"), "channels")
    runs["channels"] = strace_run(cb, [], "channels") + (0,)
    bb = build(proto, os.path.join(REPO, "broker", "broker.cm"), "broker")
    runs["broker_produce"] = strace_broker(bb, requests, "broker")
    rows, bad = [], 0
    for name, (st, rec, stdout_lines) in runs.items():
        for kind, names in MAP.items():
            sf = sum(st.get(n, 0) for n in names); se = sum(empty.get(n, 0) for n in names)
            diff = sf - se; got = rec[kind]; allowed = max(0.05 * diff, 2)
            ok = abs(diff - got) <= allowed
            bad += 0 if ok else 1
            note = "%d stdout line(s) of the program (READY) are write calls not counted in sys_write" % stdout_lines if kind == "sys_write" and stdout_lines else ""
            rows.append({"fixture": name, "kind": kind, "strace_fixture": sf, "strace_empty": se, "strace_diff": diff, "record": got,
                         "allowed": round(allowed, 1), "agree": ok, "note": note})
            print("%-15s %-11s strace %6d - empty %3d = %6d   record %6d   allowed %6.1f   %s %s" % (name, kind, sf, se, diff, got, allowed, "ok" if ok else "DISAGREE", note), flush=True)
    g = lambda *x: subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
    prov = {"lane_commit": g("rev-parse", "--short", "HEAD"), "proto": proto, "proto_sha256": hashlib.sha256(open(proto, "rb").read()).hexdigest()[:12],
            "gcc": sh(["gcc", "-dumpfullversion"]).stdout.strip(), "cflags": cflags.default_cflags(), "label": cflags.label(),
            "strace": sh(["strace", "-V"]).stdout.splitlines()[0], "host": os.uname().nodename, "loadavg": os.getloadavg(),
            "date": datetime.datetime.now().isoformat(timespec="minutes"), "broker_sha256": hashlib.sha256(open(os.path.join(REPO, "broker", "broker.cm"), "rb").read()).hexdigest()[:12],
            "broker_load": "Produce, 64 conns, pipeline 1, 100 records of 100 bytes, %d requests + 64 warmup" % requests, "map": "docs/spec/STATS_JSON.md section 3"}
    json.dump({"provenance": prov, "empty_strace": empty, "rows": rows, "records": {k: v[1] for k, v in runs.items()}, "strace": {k: v[0] for k, v in runs.items()}},
              open(out, "w"), indent=1)
    print("%d of %d kinds agree" % (len(rows) - bad, len(rows)))
    return 1 if bad else 0


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1:]))
