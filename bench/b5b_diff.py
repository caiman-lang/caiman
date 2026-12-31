#!/usr/bin/env python3
"""Lane 012: differential test of two Caiman broker binaries (before/after an index or I/O change): the same Produce
sequence (batches of 1 to 60 records of 1 to 700 bytes, some pipelined), then Fetch at every offset around the log and
many max_bytes values, on a live broker and again after a restart (recovery rebuilds the index). Raw replies must be equal.
  b5b_diff.py BASE_BIN NEW_BIN [ENV K=V for NEW]
Then b5b_diff_mixes (Fable F4 N6): 177 replies of request mixes the first part does not exercise (empty log, acks 0 and 1,
other topics and partitions, two topics or partitions per request, multi-batch and empty/null record sets, request-level
and partition-level max_bytes, negative max_bytes, offsets far past the end, pipelined pairs) on BASE, NEW and the naive
Rust reference (kafka-subset/target/release/kafka-subset, skipped when not built). BASE and NEW must be equal; NEW may
differ from the reference only where max_bytes = -1 (KNOWN_MAX_BYTES_MINUS_1: Caiman reads it unsigned and returns everything
that fits in 2^32-1 bytes, the reference one batch; pre-existing, 9 differences)."""
import os, random, signal, socket, struct, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.dont_write_bytecode = True  # the test client's .pyc is tracked
sys.path.insert(0, os.path.join(REPO, "kafka-subset/tests"))
import client as C
WRAP = os.path.join(REPO, "broker/caiman-broker")

RUST = os.path.join(REPO, "kafka-subset/target/release/kafka-subset")

def start(binp, d, env):
    port = C.free_port()
    e = dict(os.environ); e.update(env)
    if binp == "RUST":
        cmd = [RUST, "--data-dir", d, "--port", str(port), "--policy", "none", "--window-ms", "5"]
    else:
        e["CAIMAN_BROKER_BIN"] = binp
        cmd = [WRAP, "--data-dir", d, "--port", str(port), "--policy", "none"]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=e)
    for _ in range(100):
        if b"READY" in p.stdout.readline(): break
    return p, port

def stop(p):
    p.send_signal(signal.SIGTERM); p.wait(30)

def raw_fetch(conn, off, mb):
    body = C.i32(-1) + C.i32(0) + C.i32(1) + C.i32(mb) + b"\x00" + C.i32(1) + C.nstr("events") + C.i32(1) + C.i32(0) + C.i64(off) + C.i32(mb)
    return conn.call(1, 4, body)

def fetches(conn, nxt):
    out = []
    for off in sorted(set([-1, 0, 1, 2, nxt - 1, nxt, nxt + 1, nxt + 5] + random.Random(5).sample(range(0, nxt), min(120, nxt)))):
        for mb in (0, 1, 60, 130, 700, 4096, 30000, 200000, 1 << 20, 1 << 30):
            out.append(raw_fetch(conn, off, mb))
    return out

def run(binp, env):
    rnd = random.Random(42)
    d = tempfile.mkdtemp(prefix="b5bdiff.", dir="/dev/shm")
    p, port = start(binp, d, env)
    c = C.Conn(port); nxt = 0; res = []
    for i in range(400):
        n = rnd.choice([1, 1, 2, 5, 17, 60]); vals = [bytes(rnd.randrange(256) for _ in range(rnd.choice([1, 30, 100, 700]))) for _ in range(n)]
        r = c.produce(C.make_batch(vals), acks=-1); res.append(r); nxt += n
    res.append(("bad-batch", c.produce(b"\x00" * 70, acks=-1)))
    res += fetches(c, nxt); c.close(); stop(p)
    p, port = start(binp, d, env); c = C.Conn(port)
    res += fetches(c, nxt); res.append(c.produce(C.make_batch([b"x"] * 3), acks=-1)); res += fetches(c, nxt + 3)
    c.close(); stop(p); return res


# ----- b5b_diff_mixes -----
def raw_req(api, ver, corr, body):
    msg = C.i16(api) + C.i16(ver) + C.i32(corr) + C.nstr("b5b") + body
    return C.i32(len(msg)) + msg

def recv_frame(sock):
    sock.settimeout(10)
    hdr = b""
    while len(hdr) < 4:
        c = sock.recv(4 - len(hdr))
        if not c: return None
        hdr += c
    k, = struct.unpack(">i", hdr); body = b""
    while len(body) < k:
        c = sock.recv(k - len(body))
        if not c: return None
        body += c
    return body

def prod(parts, acks=-1):  # parts: [(topic, [(partition, batch_bytes)])]
    b = C.nstr(None) + C.i16(acks) + C.i32(5000) + C.i32(len(parts))
    for t, ps in parts:
        b += C.nstr(t) + C.i32(len(ps))
        for idx, bb in ps: b += C.i32(idx) + C.nbytes(bb)
    return b

def fetch(parts, rmb=1 << 20):  # parts: [(topic, [(partition, offset, max_bytes)])]
    b = C.i32(-1) + C.i32(0) + C.i32(1) + C.i32(rmb) + b"\x00" + C.i32(len(parts))
    for t, ps in parts:
        b += C.nstr(t) + C.i32(len(ps))
        for idx, off, mb in ps: b += C.i32(idx) + C.i64(off) + C.i32(mb)
    return b

def meta(topics):
    if topics is None: return C.i32(-1)
    return C.i32(len(topics)) + b"".join(C.nstr(t) for t in topics)

def script(port):
    """Returns [(known_difference, reply)]: known_difference marks a Fetch with a partition-level max_bytes of -1."""
    PORT = struct.pack(">i", port)
    s = socket.create_connection(("127.0.0.1", port)); s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    out = []; corr = [0]
    def call(api, ver, body, reply=True, known=False):
        corr[0] += 1; s.sendall(raw_req(api, ver, corr[0], body))
        if reply:
            r = recv_frame(s)
            if api == 3 and r: r = r.replace(PORT, b"PORT")
            out.append((known, r))
    for off in (0, -1, 1, 5):  # empty log
        for mb in (0, 1, 1 << 20): call(1, 4, fetch([("events", [(0, off, mb)])]))
    call(3, 1, meta(["events"])); call(3, 1, meta(["other"])); call(3, 1, meta(None)); call(3, 1, meta(["events", "other"]))
    call(18, 0, b"")
    b1 = C.make_batch([b"a", b"bb", b"ccc"]); b2 = C.make_batch([b"x" * 50] * 7, base_offset=99)
    call(0, 3, prod([("events", [(0, b1)])], acks=1))
    call(0, 3, prod([("events", [(0, b2)])], acks=0), reply=False)
    call(3, 1, meta(["events"]))                                        # sync point after acks=0
    call(0, 3, prod([("events", [(0, b1 + b2)])]))                      # two batches in one record set
    call(0, 3, prod([("events", [(1, b1)])]))                           # partition 1
    call(0, 3, prod([("other", [(0, b1)])]))                            # other topic
    call(0, 3, prod([("events", [(0, b1)]), ("other", [(0, b2)])]))     # two topics
    call(0, 3, prod([("events", [(0, b1), (1, b2)])]))                  # two partitions of events
    call(0, 3, prod([("events", [(0, b"")])]))                          # empty record set
    call(0, 3, prod([("events", [(0, None)])]))                         # null record set
    call(0, 3, prod([]))                                                # no topics
    n = 3 + 7 + 10 + 3 + 3  # offsets appended to events/0 so far
    for off in (0, 1, 2, 3, 9, 10, 12, 13, 22, 23, 24, 25, 26, n - 1, n, n + 1, n + 100, -1, -5, 1 << 40):
        for mb in (0, 1, 60, 100, 200, 1 << 20, -1):
            call(1, 4, fetch([("events", [(0, off, mb)])]), known=(mb == -1))
    call(1, 4, fetch([("events", [(0, 0, 1 << 20)])], rmb=10)); call(1, 4, fetch([("events", [(0, 0, 10)])], rmb=1 << 20))
    call(1, 4, fetch([("events", [(1, 0, 1 << 20)])])); call(1, 4, fetch([("other", [(0, 0, 1 << 20)])]))
    call(1, 4, fetch([("events", [(0, 0, 100), (1, 0, 100)])])); call(1, 4, fetch([("events", [(0, 5, 1 << 20)]), ("other", [(0, 0, 1 << 20)])]))
    call(1, 4, fetch([("events", [(0, 0, 1 << 20), (0, 10, 1 << 20)])]))  # the same partition twice
    call(1, 4, fetch([]))
    corr[0] += 1; a = raw_req(1, 4, corr[0], fetch([("events", [(0, 0, 100)])]))
    corr[0] += 1; b = raw_req(1, 4, corr[0], fetch([("events", [(0, 3, 100)])]))
    s.sendall(a + b); out.append((False, recv_frame(s))); out.append((False, recv_frame(s)))  # a pipelined pair
    s.close()
    return out

def run_mix(binp, env):
    d = tempfile.mkdtemp(prefix="b5bmix.", dir="/dev/shm")
    p, port = start(binp, d, env)
    try: return script(port)
    finally: stop(p)

def mixes(base, new, env):
    rb = run_mix(base, {}); rn = run_mix(new, env)
    bad = [i for i, (x, y) in enumerate(zip(rb, rn)) if x != y]
    print("b5b_diff_mixes: base vs new: %d replies, differences %d %s" % (len(rb), len(bad), bad[:5]))
    ok = not bad and len(rb) == len(rn)
    if os.path.exists(RUST):
        rr = run_mix("RUST", {})
        diff = [i for i, (x, y) in enumerate(zip(rr, rn)) if x[1] != y[1]]
        unknown = [i for i in diff if not rn[i][0]]
        print("b5b_diff_mixes: Rust reference vs new: %d differences, %d of them at max_bytes=-1 (known, pre-existing; 9 expected), %d unexplained %s"
              % (len(diff), len(diff) - len(unknown), len(unknown), unknown[:5]))
        ok = ok and not unknown and len(rr) == len(rn)
    else:
        print("b5b_diff_mixes: Rust reference not built; skipped")
    return ok

a = run(sys.argv[1], {}); b = run(sys.argv[2], dict(x.split("=", 1) for x in sys.argv[3:]))
bad = [i for i, (x, y) in enumerate(zip(a, b)) if x != y]
print("compared", len(a), "replies; differences:", len(bad), bad[:5])
ok_mix = mixes(sys.argv[1], sys.argv[2], dict(x.split("=", 1) for x in sys.argv[3:]))
sys.exit(1 if bad or len(a) != len(b) or not ok_mix else 0)
