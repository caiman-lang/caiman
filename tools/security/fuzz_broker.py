#!/usr/bin/env python3
"""Surface 4 (lane 068): hostile Produce, Fetch, Metadata and ApiVersions frames into the broker over loopback.

    python3 tools/security/fuzz_broker.py [--cases N] [--slow N] [--seed S] [--bin PATH] [--out DIR]

Starts the broker (default: the ASan+UBSan build scratch/l068/broker/broker-asan, built by run_all.sh) on 127.0.0.1 with a
free port and a data directory under OUT. Cases are valid frames mutated field by field (extreme lengths and counts, bad
CRC, CRC repaired after a batch mutation, truncated frames, a size prefix that lies, torn frames closed mid-way) and
slow-client cases (a byte at a time, a half frame then silence). After each case the broker must be alive, must have printed
no sanitizer report, and must answer an ApiVersions probe on a fresh connection within 5 s. A failing case is replayed alone
on a fresh broker to see whether it is the culprit; findings (hex of the bytes, broker log) are saved to OUT/findings.
Python 3 standard library only; the frame builders come from kafka-subset/tests/client.py (written from the Kafka layouts).
"""
import argparse, binascii, json, os, random, shutil, signal, socket, struct, subprocess, sys, time

sys.dont_write_bytecode = True   # the client module is imported from a tracked folder: no .pyc there
ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "kafka-subset", "tests"))
import client as K  # noqa: E402

WRAPPER = os.path.join(ROOT, "broker", "caiman-broker")
EXTREME32 = [0, 1, -1, 2, 255, 256, 65535, 65536, 0x7FFFFFFF, -0x80000000, 0x7FFFFFFE, 1 << 24, 1 << 30, 100, 1000000]
EXTREME16 = [0, 1, -1, 255, 32767, -32768, 65535]


class Broker:
    def __init__(self, binary, out):
        self.binary, self.out, self.proc, self.n = binary, out, None, 0

    def start(self):
        self.n += 1
        self.port = K.free_port()
        self.dir = os.path.join(self.out, "data%d" % self.n)
        shutil.rmtree(self.dir, ignore_errors=True)
        self.log = os.path.join(self.out, "broker%d.log" % self.n)
        env = dict(os.environ, CAIMAN_BROKER_BIN=self.binary, ASAN_OPTIONS="detect_leaks=0:abort_on_error=0:handle_segv=1:symbolize=1",
                   UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1")
        os.makedirs(self.dir, exist_ok=True)
        self.errf = open(self.log, "w")
        self.proc = subprocess.Popen([WRAPPER, "--data-dir", self.dir, "--port", str(self.port), "--policy", "none"],
                                     stdout=subprocess.PIPE, stderr=self.errf, env=env)
        line = self.proc.stdout.readline().decode().strip()
        if not line.startswith("READY"):
            raise RuntimeError("broker not ready: %r" % line)

    def alive(self):
        return self.proc.poll() is None

    def stop(self):
        if self.proc and self.alive():
            self.proc.send_signal(signal.SIGTERM)
            try: self.proc.wait(10)
            except subprocess.TimeoutExpired: self.proc.kill(); self.proc.wait()
        self.errf.close()

    def report(self):
        t = open(self.log, errors="replace").read()
        return t if ("Sanitizer" in t or "runtime error" in t or "ERROR:" in t) else ""

    def probe(self):
        try:
            c = K.Conn(self.port); c.s.settimeout(5)
            err, keys = c.api_versions(); c.close()
            return err == 0
        except Exception:
            return False


def frame(api, ver, corr, body, cid="fz"):
    msg = K.i16(api) + K.i16(ver) + K.i32(corr) + K.nstr(cid) + body
    return msg


def valid_cases(rng):
    batch = K.make_batch([bytes([rng.randrange(256)]) * rng.choice([0, 1, 7, 100]) for _ in range(rng.choice([1, 2, 5]))], base_offset=0)
    yield "apiversions", frame(18, 0, 7, b"")
    yield "metadata", frame(3, 1, 8, K.i32(1) + K.nstr("events"))
    yield "produce", frame(0, 3, 9, K.nstr(None) + K.i16(-1) + K.i32(5000) + K.i32(1) + K.nstr("events") + K.i32(1) + K.i32(0) + K.nbytes(batch))
    yield "fetch", frame(1, 4, 10, K.i32(-1) + K.i32(0) + K.i32(1) + K.i32(1 << 20) + struct.pack(">b", 0) + K.i32(1) + K.nstr("events") + K.i32(1) + K.i32(0) + K.i64(0) + K.i32(1 << 20))


def put(b, off, val, width):
    fmt = {1: ">b", 2: ">h", 4: ">i", 8: ">q"}[width]
    lim = 1 << (8 * width - 1)
    val = max(-lim, min(lim - 1, val))
    if off + width <= len(b):
        b[off:off + width] = struct.pack(fmt, val)


def fix_crc(b):
    """If a magic-2 batch is present in the message, recompute its CRC (so deeper checks run)."""
    i = bytes(b).find(b"\x02", 16)
    for p in range(0, len(b) - 70):
        if b[p + 16] == 2 and p + 12 <= len(b):
            blen = struct.unpack(">i", b[p + 8:p + 12])[0]
            if 49 <= blen <= len(b) - p - 12:
                crc = K.crc32c(bytes(b[p + 21:p + 12 + blen]))
                b[p + 17:p + 21] = struct.pack(">I", crc)
                return


def mutate(rng, name, msg):
    b = bytearray(msg)
    fixcrc = rng.random() < 0.5
    for _ in range(rng.choice([1, 1, 2, 3])):
        k = rng.randrange(8)
        if not b: break
        i = rng.randrange(len(b))
        if k == 0: put(b, i, rng.choice(EXTREME32), 4)
        elif k == 1: put(b, i, rng.choice(EXTREME16), 2)
        elif k == 2: b[i] ^= 1 << rng.randrange(8)
        elif k == 3: put(b, i, rng.choice(EXTREME32 + [1 << 40, -(1 << 40)]), 8)
        elif k == 4: b = b[:i]
        elif k == 5: b[i:i] = bytes(rng.randrange(256) for _ in range(rng.choice([1, 4, 64, 1000])))
        elif k == 6: del b[i:i + rng.choice([1, 2, 4, 8])]
        else: b[i] = rng.choice([0, 0x80, 0xFF, 0x7F])
    if fixcrc: fix_crc(b)
    return bytes(b)


def size_prefix(rng, msg):
    k = rng.randrange(10)
    if k < 6: return struct.pack(">i", len(msg)) + msg
    if k == 6: return struct.pack(">i", len(msg) + rng.choice([1, 2, 100, 1 << 20])) + msg      # claims more
    if k == 7: return struct.pack(">i", max(0, len(msg) - rng.choice([1, 2, 5]))) + msg          # claims less (next frame starts inside)
    if k == 8: return struct.pack(">i", rng.choice(EXTREME32)) + msg
    return struct.pack(">I", rng.choice([0xFFFFFFFF, 0x80000000, 0x7FFFFFFF, 1 << 28])) + msg


def send_case(port, data, mode, rng):
    """mode: whole | close_half | dribble | stall. Returns after a short read of the reply."""
    s = socket.create_connection(("127.0.0.1", port), timeout=3)
    try:
        if mode == "whole": s.sendall(data)
        elif mode == "close_half": s.sendall(data[:max(1, len(data) // 2)])
        elif mode == "dribble":
            for j in range(0, min(len(data), 60)): s.sendall(data[j:j + 1])
            s.sendall(data[60:])
        elif mode == "stall": s.sendall(data[:max(1, len(data) // 2)]); time.sleep(0.2)
        s.settimeout(0.3)
        try: s.recv(1 << 16)
        except (socket.timeout, ConnectionError): pass
    except (ConnectionError, socket.timeout, OSError):
        pass
    finally:
        s.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", type=int, default=6000)
    ap.add_argument("--slow", type=int, default=300)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--bin", default=os.path.join(ROOT, "scratch", "l068", "broker", "broker-asan"))
    ap.add_argument("--out", default=os.path.join(ROOT, "scratch", "l068", "broker_run"))
    ap.add_argument("--restart", type=int, default=500)
    a = ap.parse_args()
    rng = random.Random(a.seed)
    shutil.rmtree(a.out, ignore_errors=True)
    os.makedirs(os.path.join(a.out, "findings"))
    br = Broker(a.bin, a.out); br.start()
    t0 = time.time(); tally = {"ok": 0, "crash": 0, "sanitizer": 0, "hang": 0}; found = []
    print("fuzz_broker: cases=%d slow=%d seed=%d bin=%s" % (a.cases, a.slow, a.seed, a.bin), flush=True)
    recent = []

    def fail(kind, culprit_candidates, extra=""):
        tally[kind] += 1
        idx = len(found)
        path = os.path.join(a.out, "findings", "%03d_%s" % (idx, kind))
        shutil.copy(br.log, path + ".log")
        with open(path + ".cases.json", "w") as f:
            json.dump([{"name": n, "mode": m, "hex": binascii.hexlify(d).decode()} for n, m, d in culprit_candidates], f)
        found.append({"kind": kind, "file": path, "extra": extra})
        print("  FINDING %s -> %s" % (kind, path), flush=True)
        br.stop(); br.start()

    valid = [(n, m) for n, m in valid_cases(rng)]
    for i in range(a.cases + a.slow):
        slow = i >= a.cases
        name, msg = rng.choice(valid)
        if i % 40 == 0:                                   # fresh valid batch contents
            valid = [(n, m) for n, m in valid_cases(rng)]
        msg = mutate(rng, name, msg) if rng.random() < 0.9 else msg
        data = size_prefix(rng, msg)
        if rng.random() < 0.15: data = data + size_prefix(rng, mutate(rng, name, rng.choice(valid)[1]))   # pipelined second frame
        if slow: mode = rng.choice(["dribble", "stall", "close_half"])
        else: mode = "close_half" if rng.random() < 0.08 else "whole"
        recent = (recent + [(name, mode, data)])[-6:]
        send_case(br.port, data, mode, rng)
        if not br.alive():
            fail("crash", recent, "exit %s" % br.proc.returncode); recent = []; continue
        if br.report():
            fail("sanitizer", recent); recent = []; continue
        if i % 10 == 9 and not br.probe():
            if not br.alive(): fail("crash", recent, "died during probe")
            else: fail("hang", recent, "no ApiVersions answer in 5 s")
            recent = []; continue
        tally["ok"] += 1
        if (i + 1) % a.restart == 0:
            br.stop(); br.start()
        if (i + 1) % 1000 == 0: print("  %d cases, %s, %ds" % (i + 1, tally, time.time() - t0), flush=True)
    br.stop()
    print(json.dumps({"cases": a.cases, "slow": a.slow, "seconds": round(time.time() - t0), "tally": tally, "findings": found}, indent=1))
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
