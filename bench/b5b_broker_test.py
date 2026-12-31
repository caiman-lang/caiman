#!/usr/bin/env python3
"""Lane 012 broker tests on the I/O shape (Fable F4 B1 and N2); run by broker/run_all.sh as B.
  fetch_then_close    clients that send a Fetch and close (at once, after 100 B, after a pause, after shutdown, reset
                      with SO_LINGER (1,0), slow reader of 64 KiB at 1 KiB a read): the broker must survive (sendfile
                      raised SIGPIPE on a closed peer), sendfile on and off, epoll on and off.
  conns_2200_bounded  2,200 simultaneous connections, three request rounds: the broker CPU per request stays bounded
                      (each connection holds two descriptors, a socket and a File; past the fd table the scheduler fell
                      back to poll(2) and cost 14x).
  b5b_broker_test.py [BIN]  (default scratch/broker/caiman-broker-bin)"""
import os, resource, shutil, signal, socket, struct, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.dont_write_bytecode = True  # the test client's .pyc is tracked
sys.path.insert(0, os.path.join(REPO, "kafka-subset/tests"))
import client as C
WRAP = os.path.join(REPO, "broker/caiman-broker")
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(REPO, "scratch/broker/caiman-broker-bin")
CONNS = int(os.environ.get("B5B_CONNS", "2200"))
MAX_CPU_US_PER_REQUEST = 150  # fast path measured 25 us (epoll, 2,000 connections); the poll cliff 400 us and more
resource.setrlimit(resource.RLIMIT_NOFILE, (resource.getrlimit(resource.RLIMIT_NOFILE)[1],) * 2)

def start(env):
    d = tempfile.mkdtemp(prefix="b5bbt.", dir="/dev/shm")
    port = C.free_port()
    e = dict(os.environ); e.update(env); e["CAIMAN_BROKER_BIN"] = BIN
    p = subprocess.Popen([WRAP, "--data-dir", d, "--port", str(port), "--policy", "none"], stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, env=e)
    for _ in range(200):
        line = p.stdout.readline()
        if b"READY" in line or not line: break
    return p, port, d

def stop(p, d):
    if p.poll() is None: p.send_signal(signal.SIGTERM)
    try: p.wait(30)
    except subprocess.TimeoutExpired: p.kill(); p.wait()
    shutil.rmtree(d, ignore_errors=True)

def raw(api, ver, corr, body):
    msg = C.i16(api) + C.i16(ver) + C.i32(corr) + C.nstr("b5b") + body
    return C.i32(len(msg)) + msg

def recv_frame(s):
    s.settimeout(20)
    hdr = b""
    while len(hdr) < 4:
        c = s.recv(4 - len(hdr))
        if not c: return None
        hdr += c
    k, = struct.unpack(">i", hdr); body = b""
    while len(body) < k:
        c = s.recv(k - len(body))
        if not c: return None
        body += c
    return body

def fetch_then_close(sendfile, epoll):
    p, port, d = start({"CAIMAN_SENDFILE": sendfile, "CAIMAN_EPOLL": epoll})
    c = C.Conn(port)
    for i in range(100): c.produce(C.make_batch([bytes([i & 255]) * 100 for _ in range(100)]), acks=-1)
    c.close()
    fetch = raw(1, 4, 5, C.i32(-1) + C.i32(0) + C.i32(1) + C.i32(1 << 20) + b"\x00" + C.i32(1) + C.nstr("events") + C.i32(1) + C.i32(0) + C.i64(0) + C.i32(1 << 20))
    clients = 0
    for mode in ("at once", "read 100", "pause", "shutdown", "reset", "slow"):
        for _ in range(40):
            clients += 1
            try:
                s = socket.create_connection(("127.0.0.1", port)); s.sendall(fetch)
                if mode == "read 100":
                    got = b""
                    while len(got) < 100: got += s.recv(100 - len(got))
                elif mode == "pause": time.sleep(0.005)
                elif mode == "shutdown": s.shutdown(socket.SHUT_WR); time.sleep(0.005)
                elif mode == "reset": s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))  # close sends RST
                elif mode == "slow":
                    got = 0  # the response is about 1 MB; read 64 KiB at 1 KiB a read, 2 ms apart
                    while got < 65536:
                        c = s.recv(1024)
                        if not c: break
                        got += len(c); time.sleep(0.002)
                s.close()
            except OSError:
                time.sleep(0.2)  # a dead broker resets the client; the check below names it
            if p.poll() is not None: stop(p, d); return "broker died (exit %s) in mode '%s' after %d clients" % (p.poll(), mode, clients)
    c = C.Conn(port); err, _, data = c.fetch(0)[:3]; c.close()
    alive = p.poll() is None
    stop(p, d)
    if not alive: return "broker not alive after %d clients" % clients
    if err != 0 or len(data) < 1_000_000: return "final Fetch wrong: err %s, %d bytes" % (err, len(data))
    return None

def cpu_ticks(pid):
    with open("/proc/%d/stat" % pid) as f: st = f.read().split(")")[-1].split()
    return int(st[11]) + int(st[12])

def conns_bounded(n):
    p, port, d = start({})
    meta = raw(3, 1, 1, C.i32(1) + C.nstr("events"))
    socks = []
    t0 = cpu_ticks(p.pid)
    for _ in range(n): socks.append(socket.create_connection(("127.0.0.1", port)))
    bad = 0
    for _ in range(3):
        for s in socks:  # one request in flight at a time: every wait of the scheduler is a wait over all connections
            s.sendall(meta)
            if recv_frame(s) is None: bad += 1
    ticks = cpu_ticks(p.pid) - t0
    for s in socks: s.close()
    alive = p.poll() is None
    stop(p, d)
    us = ticks * 10000.0 / (3 * n)  # a tick is 10 ms
    print("  %d connections, %d requests: %d CPU ticks, %.0f us per request (limit %d), bad %d" % (n, 3 * n, ticks, us, MAX_CPU_US_PER_REQUEST, bad), flush=True)
    if not alive or bad: return "broker alive %s, bad replies %d" % (alive, bad)
    if us > MAX_CPU_US_PER_REQUEST: return "CPU per request %.0f us over the limit %d" % (us, MAX_CPU_US_PER_REQUEST)
    return None

fails = 0
for sf in ("1", "0"):
    for ep in ("1", "0"):
        r = fetch_then_close(sf, ep)
        print("fetch_then_close sendfile=%s epoll=%s: %s" % (sf, ep, r or "PASS"), flush=True); fails += r is not None
_rt_os = os.environ.get("RT_OS", "")
if (_rt_os in ("portable", "macos") or (_rt_os == "" and sys.platform == "darwin")) and "B5B_CONNS" not in os.environ:
    # The portable and macos rt_os (lane 025; macos is the default on Darwin) have no persistent reactor yet: every wait is a poll over all connections, O(connections)
    # per request by design (docs/design/PLATFORM.md). The 2,200-connection CPU bound is a property of epoll; 200 connections still
    # check that many simultaneous connections are served correctly and within the same limit.
    CONNS = 200
r = conns_bounded(CONNS)
print("conns_%d_bounded: %s" % (CONNS, r or "PASS"), flush=True); fails += r is not None
sys.exit(1 if fails else 0)
