#!/usr/bin/env python3
"""Seeded event-file generator for lane 346 (written from the note, not from std/stream.cm).

    gen_events.py OUT --seed S --n N [--crlf] [--no-final-newline] [--keys K] [--churn P] [--bad-rate R] [--hostile]

Normal lines are `key,ts,amount`. About 5 percent of lines are late (more than 60 s behind the newest time), 0.5
percent are far in the future (more than one hour), 2 percent are malformed (several shapes, some over 256 bytes), 20
percent are out of order inside the allowed lateness, and a few keys burst or send a large amount, so the velocity and
outlier rules fire. --churn P is the chance that a line uses a never-seen key (keys then churn through the table).
--hostile writes random bytes, huge and negative numbers, empty lines, lone CR, 300-byte lines and a 10^6-byte tail with
no line feed instead.
"""
import argparse
import random

BAD_SHAPES = [
    lambda r: b"",
    lambda r: b"abc",
    lambda r: b"1,2",
    lambda r: b"1,2,3,4",
    lambda r: b"-1,5,5",
    lambda r: b"1,-5,5",
    lambda r: b"1,5,-5",
    lambda r: b" 1,2,3",
    lambda r: b"1,2,3 ",
    lambda r: b"9223372036854775808,1,1",
    lambda r: b"1e3,2,3",
    lambda r: b"1,2,3\r\r",
    lambda r: b"\r",
    lambda r: b"1," + b"2" * 300 + b",3",
    lambda r: b"x" * 300,
    lambda r: b"1,2," + b"9" * 1000,
    lambda r: b"1,99999999999999,5",       # ts above 2^42
    lambda r: b"1,5,2000000000000",         # amount above 2^40
    lambda r: bytes(r.randrange(1, 256) for _ in range(r.randrange(1, 40))).replace(b"\n", b"?"),
]


def generate(seed, n, crlf=False, final_newline=True, keys=300, churn=0.0, bad_rate=0.02):
    r = random.Random(seed)
    eol = b"\r\n" if crlf else b"\n"
    lines = []
    t = 1_000_000
    next_new = 10_000_000
    burst = []
    for _ in range(n):
        x = r.random()
        if x < bad_rate:
            lines.append(r.choice(BAD_SHAPES)(r))
            continue
        t += r.randrange(0, 3000)
        if burst:
            key, ts, amt = burst.pop()
        else:
            if churn and r.random() < churn:
                key = next_new
                next_new += 1
            else:
                key = r.randrange(1, keys + 1)
            ts = t
            amt = r.randrange(1000, 10000)
            y = r.random()
            if y < 0.05:  # late
                ts = max(0, t - 60000 - r.randrange(1, 120000))
            elif y < 0.055:  # future
                ts = t + 3600000 + r.randrange(1, 100000)
            elif y < 0.25:  # out of order, inside the allowed lateness
                ts = max(0, t - r.randrange(0, 50000))
            if r.random() < 0.02:
                amt = r.randrange(20000, 90000)
            if r.random() < 0.01:
                burst = [(key, ts + 500 * i, amt) for i in range(r.randrange(4, 8), 0, -1)]
        lines.append(b"%d,%d,%d" % (key, ts, amt))
    data = eol.join(lines)
    if final_newline:
        data += eol
    return data


def hostile(seed):
    r = random.Random(seed)
    parts = [bytes(r.randrange(0, 256) for _ in range(5000)).replace(b"\r", b"").replace(b"\n", b"") + b"\n"]
    parts += [b"1," + b"7" * 1000 + b",5\n", b"-1,2,3\n", b"1,-2,3\n", b"9223372036854775808,1,1\n",
              b"18446744073709551616,1,1\n", b"\n", b"\n", b"\r\n", b"\r", b"\n", b"1,2,3\n",
              b"5," + b"1" * 300 + b",1\n", b"x" * 300 + b"\n", b"1,1000000,5\n", b"1,1000000,5\r\n"]
    parts.append(generate(seed + 1, 2000))
    parts.append(b"7" * 1_000_000)  # no line feed: an incomplete last line, never processed
    return b"".join(parts)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--n", type=int, default=20000)
    ap.add_argument("--crlf", action="store_true")
    ap.add_argument("--no-final-newline", action="store_true")
    ap.add_argument("--keys", type=int, default=300)
    ap.add_argument("--churn", type=float, default=0.0)
    ap.add_argument("--bad-rate", type=float, default=0.02)
    ap.add_argument("--hostile", action="store_true")
    a = ap.parse_args()
    data = hostile(a.seed) if a.hostile else generate(a.seed, a.n, a.crlf, not a.no_final_newline, a.keys, a.churn, a.bad_rate)
    with open(a.out, "wb") as f:
        f.write(data)
