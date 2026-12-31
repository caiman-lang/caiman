#!/usr/bin/env python3
"""Process harness for bench v2 local (host-process) runs. Standard library only.

Starts a broker or the null server with a READY handshake (one blocking select with a timeout), runs
loadgen2 and reads its one-line JSON, and stops the process. Every process started here is stopped by
the caller's finally block (stop()), never left running.
"""
import json
import os
import select
import socket
import subprocess
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
SCRATCH = REPO / "scratch" / "bench_v2"
LOADGEN2 = HERE / "loadgen2" / "target" / "release" / "loadgen2"
LOADGEN2_MANIFEST = HERE / "loadgen2" / "Cargo.toml"
NULLSERVER = HERE / "nullserver" / "target" / "release" / "nullserver"
NULLSERVER_MANIFEST = HERE / "nullserver" / "Cargo.toml"
READY_TIMEOUT_S = 15
BUILD_TIMEOUT_S = 900


def build(manifest, binary=None):
    p = subprocess.run(["cargo", "build", "--release", "--quiet", "--manifest-path", str(manifest)],
                       capture_output=True, text=True, timeout=BUILD_TIMEOUT_S)
    if p.returncode != 0:
        raise SystemExit("build failed: %s\n%s" % (manifest, (p.stdout + p.stderr)[-2000:]))
    if binary is not None and not Path(binary).exists():
        raise SystemExit("missing binary after build: %s" % binary)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def loadavg():
    return " ".join(Path("/proc/loadavg").read_text().split()[:3])


def _read_ready(proc, timeout):
    fd = proc.stdout.fileno()
    buf = b""
    deadline = time.monotonic() + timeout
    while b"\n" not in buf:
        left = deadline - time.monotonic()
        if left <= 0:
            raise RuntimeError("no READY line within %d s" % timeout)
        ready, _, _ = select.select([fd], [], [], left)
        if not ready:
            continue
        chunk = os.read(fd, 4096)
        if not chunk:
            raise RuntimeError("process exited before READY (rc=%s)" % proc.poll())
        buf += chunk
    line = buf.split(b"\n", 1)[0].decode(errors="replace").strip()
    if not line.startswith("READY"):
        raise RuntimeError("unexpected first line: %r" % line)
    return line


def start(cmd, errlog):
    """Starts cmd and waits for its READY line. Returns (proc, ready line). The caller must stop(proc)."""
    errlog.parent.mkdir(parents=True, exist_ok=True)
    with open(errlog, "w") as ef:
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=ef)
    try:
        return proc, _read_ready(proc, READY_TIMEOUT_S)
    except Exception:
        stop(proc)
        raise


def stop(proc):
    if proc is None:
        return
    try:
        proc.kill()
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        pass
    if proc.stdout:
        proc.stdout.close()


def run_loadgen(args, timeout):
    """Runs loadgen2 with args. Returns (rc, json dict or None, stderr text). Exit 1 still yields the JSON."""
    p = subprocess.run([str(LOADGEN2)] + [str(a) for a in args], capture_output=True, text=True, timeout=timeout)
    lines = [ln for ln in p.stdout.splitlines() if ln.startswith("{")]
    js = json.loads(lines[-1]) if lines else None
    return p.returncode, js, p.stderr.strip()


def vmhwm_kb(pid):
    try:
        for line in Path("/proc/%d/status" % pid).read_text().splitlines():
            if line.startswith("VmHWM:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None
