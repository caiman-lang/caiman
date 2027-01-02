#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/run_clib_footprint.sh"
run_benchmark 1brc "$@" <<'END_PYTHON'
# Fixed-width station records, e.g. A;-03.8 followed by LF. Temperatures
# stay in integer tenths. Each station owns [min, sum, count, max].
SOURCE = r"""
fn digit(b: borrow Bytes, p: Int): Int {
    widen(bytes_get(b, p)) - 48
}

fn scan(b: borrow Bytes, n: Int, stats: var Vec[Int]): Bool {
    if n % 8 != 0 { return false; }
    var p = 0;
    while p < n {
        let id = widen(bytes_get(b, p)) - 65;
        let sign = widen(bytes_get(b, p + 2));
        let a = digit(b, p + 3);
        let d = digit(b, p + 4);
        let u = digit(b, p + 6);
        if id < 0 || id >= 26 || widen(bytes_get(b, p + 1)) != 59 ||
           (sign != 43 && sign != 45) || widen(bytes_get(b, p + 5)) != 46 ||
           widen(bytes_get(b, p + 7)) != 10 ||
           a < 0 || a > 9 || d < 0 || d > 9 || u < 0 || u > 9 { return false; }
        let magnitude = 100 * a + 10 * d + u;
        let t = if sign == 45 { -magnitude } else { magnitude };
        let i = 4 * id;
        if stats[i + 2] == 0 || t < stats[i] { stats[i] = t; }
        if stats[i + 2] == 0 || t > stats[i + 3] { stats[i + 3] = t; }
        stats[i + 1] = stats[i + 1] + t;
        stats[i + 2] = stats[i + 2] + 1;
        p = p + 8;
    }
    true
}

fn read_all(f: borrow File, buf: var Bytes, stats: var Vec[Int]): Bool with Disk {
    var offset = 0;
    while true {
        var used = 0;
        while used < 65536 {
            match file_read_at(f, offset, buf, used, 65536 - used) {
                Err(_) => { return false; },
                Ok(n) => {
                    if n == 0 { return scan(buf, used, stats); }
                    used = used + n;
                    offset = offset + n;
                },
            }
        }
        if !scan(buf, used, stats) { return false; }
    }
    false
}

// A mean is exactly sum/count. Include both in the checksum so a
// floating-point conversion or decimal rounding cannot mask a mismatch.
// The offset keeps the dividend positive even for a billion -99.9 rows.
fn checksum(stats: borrow Vec[Int]): Int {
    var digest = 1;
    var i = 0;
    while i < 104 {
        digest = (digest * 1000003 + 1000000000000 + stats[i]) % 1000000007;
        i = i + 1;
    }
    digest
}

fn run(): Int with Disk {
    var stats = vec_fill(104, 0);
    if arg(0) == "batch" {
        let b = bytes_from_str(arg(1));
        if !scan(b, bytes_len(b), stats) { print("invalid record"); return 1; }
        var i = 0;
        while i < 104 {
            print(stats[i], stats[i + 1], stats[i + 2], stats[i + 3]);
            i = i + 4;
        }
        return 0;
    }
    if arg(0) == "digest" {
        var i = 0;
        while i < 104 {
            stats[i] = match parse_int(arg(i + 1)) {
                Ok(n) => n,
                Err(_) => { print("invalid subtotal"); return 1; },
            };
            i = i + 1;
        }
    } else {
        let f = match file_open_read(arg(0)) {
            Ok(file) => file,
            Err(_) => { print("open failed"); return 1; },
        };
        let valid = arena region {
            var buf = bytes_new_in(region, 65536);
            read_all(f, buf, stats)
        };
        discard f.close();
        if !valid { print("read failed or invalid record"); return 1; }
    }
    print(checksum(stats));
    0
}

pub fn main() with Disk {
    let rc = run();
    if rc != 0 { exit(rc); }
}
"""


def workload(h):
    import hashlib
    import random

    exe = h.build(SOURCE)
    seed = 314159
    rng = random.Random(seed)
    block = bytearray()
    for _ in range(min(h.rows, 50_000)):
        station = chr(65 + rng.randrange(26))
        t = rng.randrange(-999, 1000)
        sign = "-" if t < 0 else "+"
        block.extend(f"{station};{sign}{abs(t)//10:02}.{abs(t)%10}\n".encode("ascii"))

    # Repeat a seeded block in full mode, plus an exact prefix for any
    # remainder. Bound memory independently of the requested file size.
    copies, tail = divmod(h.rows * 8, len(block))
    path = h.tmp / "weather.txt"
    sha = hashlib.sha256()
    with path.open("wb") as out:
        for _ in range(copies):
            out.write(block)
            sha.update(block)
        out.write(block[:tail])
        sha.update(block[:tail])

    # The interpreter has a simulated disk. Pass complete records in
    # bounded arguments and combine its station subtotals exactly.
    totals = [[0, 0, 0, 0] for _ in range(26)]
    for data, times in ((block, copies), (block[:tail], 1)):
        for start in range(0, len(data), 65536):
            batch = data[start:start + 65536].decode("ascii")
            lines = h.interpret(["batch", batch]).splitlines()
            if len(lines) != len(totals):
                raise ValueError("incomplete station table")
            for i, line in enumerate(lines):
                low, total, count, high = map(int, line.split())
                if count:
                    lo, acc, n, hi = totals[i]
                    totals[i] = [min(low, lo) if n else low, acc + total * times,
                                 n + count * times, max(high, hi) if n else high]
    if sum(row[2] for row in totals) != h.rows:
        raise ValueError("interpreter row count mismatch")
    expected = h.interpret(["digest"] + [str(v) for row in totals for v in row])
    h.measure(exe, [str(path)], expected=expected)
    h.extra.update(rows=h.rows, seed=seed, dataset_sha256=sha.hexdigest(),
                   stations=26, row_bytes=8, interpreter_checksum=expected)
END_PYTHON
