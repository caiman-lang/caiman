#!/usr/bin/env python3
"""Lane 401: makes the committed broker profile bench/profiles/L401/broker.prof.json (python3 standard library only).

Steps, each one blocking call: (1) build the broker with the profile build (`caiman-proto --emit-c --profile
broker/broker.cm`, gcc with the default flags of tools/cflags.py plus `-g -fno-omit-frame-pointer -static`: libc frames then resolve), (2) start it by the
relative path `./broker` in a scratch directory with CAIMAN_PROF=all, CAIMAN_PROF_HZ=500 and CAIMAN_PROF_OUT set (so
`binary.path` and the file names hold no absolute path of the host), (3) run loadgen2 Fetch (it prepopulates an empty log with 10000 records first), then Produce, N requests each
(the broker is the process the script started; it is stopped by that pid with SIGTERM, which writes the profile),
(4) `prof.py resolve RAW --binary ./broker -o OUT`, (5) `prof.py stamp OUT --commit SHA --flags ... --host ...`.

  prof_broker.py [--requests 40000] [--hz 500] [--modes all] [--out bench/profiles/L401/broker.prof.json]
                 [--scratch scratch/prof_broker] [--compiler PATH] [--loadgen PATH] [--host-label laptop] [--keep]
`--host-label` (default `laptop`) names the machine in the stamp, which reads `<label> <CPU model>`; the script never reads the
machine's network name (a committed profile must not carry a personal name; pass `host-w` on host W).
Regenerate the committed fixture (after the profile format or the broker's function set changes):
  cd prototype && cargo build --release && cd .. && python3 bench/prof_broker.py
The broker and the load client run under an address-space limit of 6 GB; scratch is deleted unless --keep. The profile is a
record of one run on a loaded laptop: a fixture for the readers (tools/prof.py, tools/test_prof.py), not a performance result."""
import argparse, hashlib, json, os, resource, shutil, signal, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
sys.path.insert(0, HERE)
import cflags  # noqa: E402  (tools/cflags.py: the one definition of the default C flags)
import t2b_overhead as t2b  # noqa: E402  (loadgen, lg_args, wait_ready: imported, not edited)

AS_LIMIT = 6000000 * 1024  # `ulimit -v 6000000` (kilobytes)
MAX_BYTES = 900 * 1024  # the size cap of the fixture: a larger run lowers the load, the cap is not raised


def host_stamp(label):
    """The `--host` value of the stamp step: the label and the CPU model from lscpu (or `?`); never the machine name."""
    return label + " " + (sh("sh", "-c", "lscpu | sed -n 's/^Model name: *//p'") or "?")


def limit():
    resource.setrlimit(resource.RLIMIT_AS, (AS_LIMIT, AS_LIMIT))


def sh(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True, cwd=REPO).stdout.strip()


def build(compiler, scratch, cm):
    """Profile build of the broker. Returns (binary path, flags). The source path is the relative `broker/broker.cm`."""
    c_path, exe = os.path.join(scratch, "broker.c"), os.path.join(scratch, "run", "broker")
    emit = subprocess.run([compiler, "--emit-c", "--profile", cm, "-o", c_path], capture_output=True, text=True, cwd=REPO)
    if emit.returncode != 0:
        raise SystemExit("--emit-c --profile failed: " + emit.stderr.strip())
    flags = cflags.split() + ["-g", "-fno-omit-frame-pointer", "-static", "-Wno-unused-function", "-Wno-unused-variable"]
    cc = subprocess.run(["gcc"] + flags + ["-o", exe, c_path, "-lm"], capture_output=True, text=True)
    if cc.returncode != 0:
        raise SystemExit("gcc failed: " + cc.stderr.strip()[-800:])
    return exe, flags


def drive(run_dir, raw, modes, hz, requests, lg):
    """Starts ./broker with the arguments and environment that broker/caiman-broker passes (segment path, port, policy none,
    window 5, sendfile 1; CAIMAN_EPOLL=1), runs Fetch then Produce, stops the broker by its pid. The profile is written at SIGTERM."""
    port = 20000 + (os.getpid() * 13 + int(time.time() * 1000)) % 12000  # below the ephemeral range (lane 198b)
    env = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_EPOLL="1", CAIMAN_PROF=modes, CAIMAN_PROF_HZ=str(hz), CAIMAN_PROF_OUT=raw)
    if os.path.exists(raw):
        os.remove(raw)
    err = open(os.path.join(run_dir, "broker.err"), "w")
    p = subprocess.Popen(["./broker", os.path.join("data", "00000000000000000000.log"), str(port), "none", "5", "1"], cwd=run_dir, env=env,
                         stdout=subprocess.PIPE, stderr=err, preexec_fn=limit)
    try:
        t2b.wait_ready(p)
        done = {}
        for mode in ("fetch", "produce"):  # Fetch first: loadgen2 prepopulates from offset 0, so the log must be empty
            r = subprocess.run([lg, "--port", str(port)] + t2b.lg_args(mode, requests), capture_output=True, text=True,
                               timeout=1800, preexec_fn=limit)
            if r.returncode != 0:
                raise SystemExit("loadgen2 %s exit %d: %s" % (mode, r.returncode, r.stderr.strip()[-400:]))
            done[mode] = next((json.loads(l).get("ok") for l in reversed(r.stdout.splitlines()) if l.startswith("{")), None)
            print("loadgen2 %s: ok=%s of %d" % (mode, done[mode], requests), flush=True)
        p.send_signal(signal.SIGTERM)
        p.wait(timeout=300)
    finally:
        if p.poll() is None:  # failure path: nothing may be left running (the pid is the one this script started)
            p.kill()
            p.wait()
    if not os.path.exists(raw):
        raise SystemExit("the broker wrote no profile (exit %s); see %s" % (p.returncode, os.path.join(run_dir, "broker.err")))
    return done


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--requests", type=int, default=40000, help="requests per phase (Fetch, then Produce)")
    ap.add_argument("--hz", type=int, default=500)
    ap.add_argument("--modes", default="all", help="CAIMAN_PROF value (all, or cpu,heap when the STOP RULE applies)")
    ap.add_argument("--out", default="bench/profiles/L401/broker.prof.json")
    ap.add_argument("--scratch", default="scratch/prof_broker")
    ap.add_argument("--compiler", default=os.environ.get("CAIMAN_PROTO", "prototype/target/release/caiman-proto"))
    ap.add_argument("--loadgen", default=None, help="loadgen2 binary (default: bench/t2b_overhead.py loadgen())")
    ap.add_argument("--host-label", default="laptop", help="machine label in the stamp (default laptop; host-w on host W)")
    ap.add_argument("--keep", action="store_true", help="keep the scratch directory")
    a = ap.parse_args(argv)
    ab = lambda p: p if os.path.isabs(p) else os.path.join(REPO, p)
    scratch, out, compiler = ab(a.scratch), ab(a.out), ab(a.compiler)
    if not os.path.exists(compiler):
        raise SystemExit("compiler not built: %s (run cargo build --release in prototype/)" % compiler)
    lg = ab(a.loadgen) if a.loadgen else t2b.loadgen()[0]
    commit = sh("git", "rev-parse", "--short", "HEAD") + ("+dirty" if sh("git", "status", "--porcelain") else "")  # before the output exists
    shutil.rmtree(scratch, ignore_errors=True)
    run_dir = os.path.join(scratch, "run")
    os.makedirs(os.path.join(run_dir, "data"))
    try:
        cm = "broker/broker.cm"
        exe, flags = build(compiler, scratch, cm)
        raw = os.path.join(run_dir, "raw.prof.json")
        drive(run_dir, raw, a.modes, a.hz, a.requests, lg)
        os.makedirs(os.path.dirname(out), exist_ok=True)
        prof = [sys.executable, "-I", os.path.join(REPO, "tools", "prof.py")]
        for step in (prof + ["resolve", raw, "--binary", exe, "-o", out],
                     prof + ["stamp", out, "--commit", commit,
                             "--flags", "gcc " + " ".join(flags), "--host", host_stamp(a.host_label),
                             "--note", "lane 401 broker fixture: broker sha256 %s, loadgen2 Fetch (after its prepopulation) then Produce, %d requests each, "
                             "CAIMAN_PROF=%s at %d Hz; a record of one run on a loaded laptop, not a performance result" %
                             (hashlib.sha256(open(ab(cm), "rb").read()).hexdigest()[:12], a.requests, a.modes, a.hz)]):
            r = subprocess.run(step, capture_output=True, text=True, cwd=REPO)
            if r.returncode != 0:
                raise SystemExit("%s failed: %s" % (step[3], r.stderr.strip()))
            print(r.stdout.strip(), flush=True)
        size = os.path.getsize(out)
        print("%s: %d bytes%s" % (os.path.relpath(out, REPO), size,
                                  "" if size <= MAX_BYTES else " (over the %d byte cap: lower --requests or --hz)" % MAX_BYTES))
        return 0 if size <= MAX_BYTES else 1
    finally:
        if not a.keep:
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
