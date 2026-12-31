#!/usr/bin/env python3
"""Lane 141 broker test (C3): pipelined requests and split frames are answered correctly and in order.
  pipeline_2_8_64   D Produces sent in one write; D replies must arrive in order with consecutive base offsets, then a
                    Fetch pipelined behind Metadata and ApiVersions in one write must answer all three in order.
  split_header      a Produce whose 4-byte size prefix is sent in two writes (1 + 3 bytes), a pause between; and one cut
                    inside the body; and two requests whose boundary falls inside the second one's prefix.
  python3 bench/l141_pipeline_test.py [BIN]  (default scratch/broker/caiman-broker-bin)"""
import os, shutil, signal, socket, struct, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(REPO, "kafka-subset/tests"))
import client as C
WRAP = os.path.join(REPO, "broker/caiman-broker")
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(REPO, "scratch/broker/caiman-broker-bin")

def start():
    d = tempfile.mkdtemp(prefix="l141pt.", dir="/dev/shm"); port = C.free_port()
    e = dict(os.environ); e["CAIMAN_BROKER_BIN"] = BIN
    p = subprocess.Popen([WRAP, "--data-dir", d, "--port", str(port), "--policy", "none"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=e)
    for _ in range(200):
        line = p.stdout.readline()
        if b"READY" in line or not line: break
    return p, port, d

def stop(p, d):
    if p.poll() is None: p.send_signal(signal.SIGTERM)
    try: p.wait(30)
    except subprocess.TimeoutExpired: p.kill(); p.wait()
    shutil.rmtree(d, ignore_errors=True)

def frame(api, ver, corr, body):
    msg = C.i16(api) + C.i16(ver) + C.i32(corr) + C.nstr("l141") + body
    return C.i32(len(msg)) + msg

def produce(corr, v):
    body = C.nstr(None) + C.i16(-1) + C.i32(5000) + C.i32(1) + C.nstr("events") + C.i32(1) + C.i32(0) + C.nbytes(C.make_batch([v], 0))
    return frame(0, 3, corr, body)

def fetch(corr, off):
    body = C.i32(-1) + C.i32(0) + C.i32(1) + C.i32(1 << 20) + b"\x00" + C.i32(1) + C.nstr("events") + C.i32(1) + C.i32(0) + C.i64(off) + C.i32(1 << 20)
    return frame(1, 4, corr, body)

def recvn(s, n):
    out = bytearray()
    while len(out) < n:
        c = s.recv(n - len(out))
        if not c: raise ConnectionError("closed")
        out += c
    return bytes(out)

def reply(s):
    k, = struct.unpack(">i", recvn(s, 4)); r = recvn(s, k)
    return struct.unpack(">i", r[:4])[0], r

def base_of(r):
    return struct.unpack(">q", r[26:34])[0]

def conn(port):
    s = socket.create_connection(("127.0.0.1", port), timeout=20); s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1); return s

def check(name, ok, why=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else ": " + why)); return ok

def main():
    ok = True
    p, port, d = start()
    try:
        s = conn(port); nxt = 0; corr = 100
        for depth in (2, 8, 64):
            reqs = [produce(corr + i, b"p%04d" % (nxt + i)) for i in range(depth)]
            s.sendall(b"".join(reqs))
            good = True; why = ""
            for i in range(depth):
                c, r = reply(s)
                if c != corr + i or base_of(r) != nxt + i: good = False; why = "reply %d corr %d base %d" % (i, c, base_of(r)); break
            ok &= check("produce pipelined %d deep" % depth, good, why)
            nxt += depth; corr += depth
        mixed = frame(18, 0, 900, b"") + frame(3, 1, 901, C.i32(1) + C.nstr("events")) + fetch(902, 0) + produce(903, b"mix")
        s.sendall(mixed)
        got = [reply(s)[0] for _ in range(4)]
        ok &= check("api, metadata, fetch, produce pipelined in order", got == [900, 901, 902, 903], str(got))
        nxt += 1
        # split header: 1 + 3 bytes of the size prefix, with a pause
        req = produce(950, b"split1")
        s.sendall(req[:1]); time.sleep(0.1); s.sendall(req[1:4]); time.sleep(0.1); s.sendall(req[4:])
        c, r = reply(s); ok &= check("header split 1+3 bytes", c == 950 and base_of(r) == nxt, "corr %d base %d" % (c, base_of(r))); nxt += 1
        req = produce(951, b"split2")
        s.sendall(req[:2]); time.sleep(0.1); s.sendall(req[2:])
        c, r = reply(s); ok &= check("header split 2+2 bytes", c == 951 and base_of(r) == nxt, "corr %d base %d" % (c, base_of(r))); nxt += 1
        req = produce(952, b"split3")
        s.sendall(req[:len(req) // 2]); time.sleep(0.1); s.sendall(req[len(req) // 2:])
        c, r = reply(s); ok &= check("body split in two reads", c == 952 and base_of(r) == nxt, "corr %d base %d" % (c, base_of(r))); nxt += 1
        a, b = produce(953, b"edge1"), produce(954, b"edge2")
        s.sendall(a + b[:2]); time.sleep(0.1); s.sendall(b[2:])
        c1, r1 = reply(s); c2, r2 = reply(s)
        ok &= check("boundary inside the next prefix", (c1, c2) == (953, 954) and base_of(r1) == nxt and base_of(r2) == nxt + 1, "%d %d" % (c1, c2)); nxt += 2
        s.close()
        s = conn(port)
        s.sendall(fetch(970, 0)); c, r = reply(s)
        ok &= check("fetch after all of it answers", c == 970)
        s.close()
    except Exception as e:
        ok = False; print("FAIL exception: %r" % (e,))
    finally:
        alive = p.poll() is None
        stop(p, d)
    ok &= check("broker still alive", alive)
    print("P: PASS" if ok else "P: FAIL")
    return 0 if ok else 1

if __name__ == "__main__":
    sys.exit(main())
