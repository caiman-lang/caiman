#!/usr/bin/env python3
"""Lane 344 (B-986): the Python oracle of the checks C1 to C3. Standard library only (datetime, zoneinfo, subprocess zdump).

  oracle.py civil              prints the lines civil_prog.cm must print
  oracle.py iso                prints the lines iso_prog.cm must print
  oracle.py zone-data          prints the Caiman functions tdata and gdata that the test inserts into zone_prog.cm (zdump transitions)
  oracle.py zone-expect        prints the lines zone_prog.cm must print (computed here, from zoneinfo)
  oracle.py zone-summary       prints the counts of the sets above

The generator is the one of the programs: an LCG seeded 344, x = x * 1103515245 + 12345 mod 2^31.
"""
import calendar
import datetime as dt
import re
import subprocess
import sys
import zoneinfo

EPOCH = dt.datetime(1970, 1, 1)
UTC = dt.timezone.utc
MS_MIN = -62135596800000
MS_MAX = 253402300799999
ZONES = ["UTC", "America/Caracas", "America/Bogota", "America/Mexico_City", "America/New_York", "America/Sao_Paulo",
         "Europe/London", "Europe/Madrid", "Asia/Tokyo"]
EDGES = [-62135596800000, 253402300799999, -1, 0, 1, 951782400000, 951868799999, -2203977600000, -2203891200001, 2145916799999,
         2145916800000, 1793376000000, -62135596800001, 253402300800000, 1709164800000, -86400000]


def nxt(x):
    return (x * 1103515245 + 12345) % 2147483648


def instant(x1, x2, dense):
    raw = x1 * 2147483648 + x2
    return raw % 4133980800000 - 31536000000 if dense else raw % 315537897600000 - 62135596800000


def civil_line(ms, off):
    try:
        d = EPOCH + dt.timedelta(milliseconds=ms + off * 1000)
    except OverflowError:
        return "C %d %d none" % (ms, off)
    return "C %d %d %d %d %d %d %d %d %d %d %d" % (ms, off, d.year, d.month, d.day, d.hour, d.minute, d.second,
                                                  d.microsecond // 1000, d.isoweekday(), d.timetuple().tm_yday)


def days_from_ms(ms):
    return ms // 86400000


def add_months(days, n):
    d = (EPOCH + dt.timedelta(days=days)).date()
    t = d.year * 12 + (d.month - 1) + n
    y, m = divmod(t, 12)
    m += 1
    if y < 1 or y > 9999:
        return None
    dd = min(d.day, calendar.monthrange(y, m)[1])
    return (dt.date(y, m, dd) - dt.date(1970, 1, 1)).days


def civil():
    out = []
    x = 344
    for i in range(5000):
        if i < len(EDGES):
            ms = EDGES[i]
        else:
            x = nxt(x)
            a = x
            x = nxt(x)
            ms = instant(a, x, i % 2 == 0)
        for off in (0, 3600, -16200):
            out.append(civil_line(ms, off))
        days = days_from_ms(ms)
        wd = 0
        if -719162 <= days <= 2932896:
            wd = (dt.date(1970, 1, 1) + dt.timedelta(days=days)).isoweekday()
        out.append("D %d %d %d %d" % (ms, days, days, wd))
    for _ in range(1000):
        x = nxt(x)
        a = x
        x = nxt(x)
        day = (a * 2147483648 + x) % 3652059 - 719162
        x = nxt(x)
        n = x % 61 - 30
        for tag, k in (("M", n), ("Y", n * 12)):
            r = add_months(day, k)
            out.append("%s %d %d %s" % (tag, day, n, "none" if r is None else r))
    out.append("INV 24 INVERSE_BAD 0 TEXT 2000 TEXT_BAD 0")
    return out


def iso_text(ms, off):
    if abs(off) > 64800 or off % 60 != 0:
        return "false"
    try:
        d = (EPOCH + dt.timedelta(milliseconds=ms + off * 1000))
    except OverflowError:
        return "false"
    tz = dt.timezone(dt.timedelta(seconds=off))
    s = d.replace(tzinfo=tz).isoformat(timespec="milliseconds")
    if off == 0:
        assert s.endswith("+00:00")
        s = s[:-6] + "Z"
    return s


def iso():
    out = []
    x = 344
    for i in range(500):
        x = nxt(x)
        a = x
        x = nxt(x)
        ms = instant(a, x, i % 2 == 0)
        x = nxt(x)
        off_min = x % 1561 - 720
        off_min = {0: -270, 1: 345, 2: 0, 3: 840, 4: -720}.get(i, off_min)
        out.append("I %d %d %s" % (ms, off_min * 60, iso_text(ms, off_min * 60)))
    for ms, off in [(0, 64860), (0, -64860), (0, 3601), (0, 30), (0, 90000), (-62135596800000, -3600), (253402300799999, 3600),
                    (0, 64800), (0, -64800)]:
        out.append("I %d %d %s" % (ms, off, iso_text(ms, off)))
    out.append("ROUNDTRIP_BAD 0")
    return out


def offset_at(zone, sec):
    t = dt.datetime(1970, 1, 1, tzinfo=UTC) + dt.timedelta(seconds=sec)
    return int(t.astimezone(zoneinfo.ZoneInfo(zone)).utcoffset().total_seconds())


def local_instants(zone, local_sec):
    """UTC seconds whose local reading is local_sec: [] for a gap, one, or two for an overlap."""
    cands = {offset_at(zone, p) for p in (local_sec - 129600, local_sec - 43200, local_sec, local_sec + 43200, local_sec + 129600)}
    return sorted({local_sec - o for o in cands if offset_at(zone, local_sec - o) == o})


ZDUMP = re.compile(r"^\S+\s+(\w{3} \w{3}\s+\d+ \d\d:\d\d:\d\d (-?\d+)) UT = .* isdst=\d gmtoff=-?\d+$")


def zdump_seconds(zone):
    """UTC seconds of every transition line of `zdump -v -c 1970,2038` in 1970..2037 (the second before and the second of each change),
    or None when zdump is absent."""
    try:
        r = subprocess.run(["zdump", "-v", "-c", "1970,2038", zone], capture_output=True, text=True, check=True)
    except (OSError, subprocess.CalledProcessError):
        return None
    res = []
    for ln in r.stdout.splitlines():
        m = ZDUMP.match(ln)
        if not m or not (1970 <= int(m.group(2)) <= 2037):
            continue
        t = dt.datetime.strptime(" ".join(m.group(1).split()), "%a %b %d %H:%M:%S %Y").replace(tzinfo=UTC)
        res.append(int((t - dt.datetime(1970, 1, 1, tzinfo=UTC)).total_seconds()))
    return res


LOCAL_ZONES = ("America/New_York", "Europe/Madrid", "Europe/London", "America/Sao_Paulo", "America/Mexico_City", "America/Caracas")


def zone_data():
    """{zone: (transition seconds from zdump, [(t, offset before, offset after)])}; empty lists when zdump is absent."""
    res = {}
    for z in ZONES:
        zs = zdump_seconds(z) or []
        tri = []
        if z in LOCAL_ZONES:
            for t in sorted(set(zs)):
                before, after = offset_at(z, t - 1), offset_at(z, t)
                if before != after:
                    tri.append((t, before, after))
        res[z] = (zs, tri)
    return res


def zone_source(data):
    """The Caiman functions tdata(zone) and gdata(zone) inserted into zone_prog.cm."""
    def fn(name, pick):
        out = ["fn %s(zone: Str): Str {" % name]
        for z in ZONES:
            txt = pick(data[z])
            if txt:
                out.append('    if zone == "%s" {' % z)
                out.append('        return "%s";' % txt)
                out.append("    }")
        out.append('    ""')
        out.append("}")
        return "\n".join(out)
    return (fn("tdata", lambda d: ",".join(str(t) for t in d[0])) + "\n\n" +
            fn("gdata", lambda d: ",".join("%d:%d:%d" % tr for tr in d[1])))


def zone_expect(data):
    out = []
    x = 344
    for z in ZONES:
        for _ in range(2000):
            x = nxt(x)
            a = x
            x = nxt(x)
            sec = (a * 2147483648 + x) % 2145916800
            x = nxt(x)
            ms = sec * 1000 + x % 1000
            out.append("O %s %d %d" % (z, ms, offset_at(z, ms // 1000)))
        for t in data[z][0]:
            out.append("O %s %d %d" % (z, t * 1000, offset_at(z, t)))
        for ms in (0, 2145916799999):
            out.append("O %s %d %d" % (z, ms, offset_at(z, ms // 1000)))
        for t, before, after in data[z][1]:
            lo, hi = (t + before, t + after) if after > before else (t + after, t + before)
            for local in (lo - 1, lo, (lo + hi) // 2, hi - 1, hi):
                for later in (0, 1):
                    got = local_instants(z, local)
                    if not got:
                        res = "none"
                    else:
                        res = str((got[-1] if later else got[0]) * 1000)
                    out.append("L %s %d %d %s" % (z, local * 1000, later, res))
    out.append("DONE")
    return out


def zone_summary(data):
    lines = []
    for z in ZONES:
        zs, tri = data[z]
        lines.append("%-20s random=2000 zdump_transition_seconds=%d local_edge_cases=%d (x5 readings x2 modes)" % (z, len(zs), len(tri)))
    if all(not data[z][0] for z in ("America/New_York", "Europe/Madrid")):
        lines.append("zdump absent: the transition rows and the local rows were not generated (SKIP)")
    return lines


def main(argv):
    cmd = argv[1]
    if cmd == "civil":
        print("\n".join(civil()))
    elif cmd == "iso":
        print("\n".join(iso()))
    elif cmd == "zone-data":
        print(zone_source(zone_data()))
    elif cmd == "zone-expect":
        print("\n".join(zone_expect(zone_data())))
    elif cmd == "zone-summary":
        print("\n".join(zone_summary(zone_data())))
    else:
        sys.exit("unknown command " + cmd)


if __name__ == "__main__":
    main(sys.argv)
