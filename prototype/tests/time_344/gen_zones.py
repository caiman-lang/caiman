#!/usr/bin/env python3
"""Lane 344 (B-986): writes std/timedata.cm, the vendored time zone rules of std/time.cm.

The only reader of the host's zone data. For each zone it runs `zdump -v -c 1970,2038 NAME`, skips the lines for the extremes
of time, keeps the transitions (the pair of lines around each change of UT offset), and writes one hex text per zone:

  header  1 byte format (1), 4 bytes number of rows, 8 bytes first covered second (0 = 1970-01-01), 8 bytes first second
          not covered (2145916800 = 2038-01-01), all big-endian
  rows    12 bytes each: 8 bytes UTC second of the change (signed), 4 bytes offset in seconds after it (signed); row 0 stands
          for "before the first change" and carries the offset in force on 1970-01-01 (its second is -62135596800)

Usage:  gen_zones.py OUT.cm [--date YYYY-MM-DD]      (the date goes in the header comment; default: today)
        gen_zones.py --print-version                 (the tzdata version of the host, or exit 2)
Python standard library only. The Rust test prototype/tests/time_344.rs regenerates into a temporary file and compares.
"""
import datetime as dt
import os
import re
import struct
import subprocess
import sys

ZONES = ["UTC", "America/Caracas", "America/Bogota", "America/Mexico_City", "America/New_York", "America/Sao_Paulo",
         "Europe/London", "Europe/Madrid", "Asia/Tokyo"]
FROM_SEC = 0
TO_SEC = 253402300800  # 10000-01-01T00:00:00Z (covers 1970-01-01 through 9999-12-31)
EXPLICIT_END_SEC = 2145916800  # 2038-01-01T00:00:00Z
FIRST_ROW_SEC = -62135596800
LINE = re.compile(r"^\S+\s+(\w{3} \w{3}\s+\d+ \d\d:\d\d:\d\d (-?\d+)) UT = .* isdst=(\d) gmtoff=(-?\d+)$")


def zoneinfo_dirs():
    dirs = ["/usr/share/zoneinfo", "/usr/share/lib/zoneinfo", "/usr/lib/zoneinfo", "/etc/zoneinfo"]
    return [d for d in os.environ.get("TZDIR", "").split(":") + dirs if d]


def tzdata_version():
    """The version in the first line of tzdata.zi of the zone directory zdump uses, or None."""
    for d in zoneinfo_dirs():
        p = os.path.join(d, "tzdata.zi")
        if os.path.exists(p):
            with open(p) as f:
                m = re.match(r"#\s*version\s+(\S+)", f.readline())
                if m:
                    return m.group(1)
    return None


def _parse_posix_offset(s, i):
    """Parses `[+-]hh[:mm[:ss]]`; POSIX TZ sign is west-positive, so east-of-UTC is negated."""
    sign = 1
    if i < len(s) and s[i] in "+-":
        if s[i] == "-":
            sign = -1
        i += 1
    m = re.match(r"(\d+)(?::(\d+))?(?::(\d+))?", s[i:])
    if not m:
        raise ValueError("bad POSIX TZ offset in %r at %d" % (s, i))
    hh = int(m.group(1))
    mm = int(m.group(2) or 0)
    ss = int(m.group(3) or 0)
    return -sign * (hh * 3600 + mm * 60 + ss), i + m.end()


def _parse_posix_name(s, i):
    if i < len(s) and s[i] == "<":
        end = s.index(">", i + 1)
        return end + 1
    m = re.match(r"[A-Za-z]+", s[i:])
    if not m:
        raise ValueError("bad POSIX TZ name in %r at %d" % (s, i))
    return i + m.end()


def _parse_posix_rule(part):
    m = re.match(r"^M(\d+)\.(\d+)\.(\d+)(?:/([+-]?\d+(?::\d+){0,2}))?$", part)
    if not m:
        raise ValueError("unsupported POSIX TZ rule %r" % part)
    month, week, dow = int(m.group(1)), int(m.group(2)), int(m.group(3))
    sec = 7200
    if m.group(4):
        ts = m.group(4)
        sign = -1 if ts.startswith("-") else 1
        ts = ts.lstrip("+-")
        parts = [int(x) for x in ts.split(":")]
        sec = sign * (parts[0] * 3600 + (parts[1] if len(parts) > 1 else 0) * 60 + (parts[2] if len(parts) > 2 else 0))
    return month, week, dow, sec


def posix_tz_for(zone):
    """Reads the TZif footer POSIX TZ rule for `zone` and returns (has_dst, std_off, dst_off, sm, sw, sd, ssec, em, ew, ed, esec)."""
    for d in zoneinfo_dirs():
        p = os.path.join(d, zone)
        if os.path.exists(p):
            with open(p, "rb") as f:
                data = f.read()
            tz_str = data.rstrip(b"\n").rsplit(b"\n", 1)[-1].decode("ascii")
            i = _parse_posix_name(tz_str, 0)
            std_off, i = _parse_posix_offset(tz_str, i)
            if i == len(tz_str):
                return (0, std_off, std_off, 0, 0, 0, 0, 0, 0, 0, 0)
            i = _parse_posix_name(tz_str, i)
            if i < len(tz_str) and tz_str[i] != ",":
                dst_off, i = _parse_posix_offset(tz_str, i)
            else:
                dst_off = std_off + 3600
            if i >= len(tz_str) or tz_str[i] != ",":
                raise ValueError("expected DST transition rules in %r" % tz_str)
            rules = tz_str[i + 1:].split(",")
            if len(rules) != 2:
                raise ValueError("expected two DST rules in %r" % tz_str)
            sm, sw, sd, ssec = _parse_posix_rule(rules[0])
            em, ew, ed, esec = _parse_posix_rule(rules[1])
            return (1, std_off, dst_off, sm, sw, sd, ssec, em, ew, ed, esec)
    raise SystemExit("zoneinfo file not found for " + zone)


def zdump(zone):
    r = subprocess.run(["zdump", "-v", "-c", "1970,2038", zone], capture_output=True, text=True, check=True)
    return r.stdout.splitlines()


def rows_for(zone):
    """[(utc second, offset)]: row 0 for the start, then one row per change of offset in 1970..2037."""
    lines = []
    end_off = None
    for ln in zdump(zone):
        m = LINE.match(ln)
        if not m:
            continue
        text, year, _isdst, off = m.group(1), int(m.group(2)), m.group(3), int(m.group(4))
        if year == 2147485547 and end_off is None:
            end_off = off
        if not (1970 <= year <= 2037):
            continue
        t = dt.datetime.strptime(" ".join(text.split()), "%a %b %d %H:%M:%S %Y").replace(tzinfo=dt.timezone.utc)
        lines.append((int((t - dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)).total_seconds()), off))
    if not lines:
        if end_off is None:
            raise SystemExit("no usable zdump line for " + zone)
        return [(FIRST_ROW_SEC, end_off)]
    if len(lines) % 2:
        raise SystemExit("odd number of transition lines for " + zone)
    rows = [(FIRST_ROW_SEC, lines[0][1])]
    for i in range(0, len(lines), 2):
        (t0, o0), (t1, o1) = lines[i], lines[i + 1]
        if t1 != t0 + 1 or o0 != rows[-1][1]:
            raise SystemExit("unpaired transition lines for %s at %d" % (zone, t0))
        if o1 != o0:
            rows.append((t1, o1))
    if end_off is not None and rows[-1][1] != end_off:
        raise SystemExit("last row disagrees with the end-of-range line for " + zone)
    return rows


def hex_for(rows, posix):
    b = struct.pack(">BIqq", 2, len(rows), FROM_SEC, TO_SEC)
    for t, o in rows:
        b += struct.pack(">qi", t, o)
    b += struct.pack(">BiiBBBiBBBi", *posix)
    return b.hex()


def build(date):
    version = tzdata_version()
    if version is None:
        raise SystemExit("tzdata version not found")
    out = []
    out.append("// std/timedata.cm: GENERATED, do not edit. The vendored time zone rules of std/time.cm (lane 344; B-986; B-1199; docs/spec/STD_TIME.md).")
    out.append("// Source: tzdata %s on the laptop that generated it, %s, by prototype/tests/time_344/gen_zones.py from `zdump -v -c 1970,2038 NAME` and TZif POSIX rules." % (version, date))
    out.append("// Zones: " + ", ".join(ZONES) + ". Covered: 1970-01-01T00:00:00Z to 9999-12-31T23:59:59Z (valid to 253402300800 seconds).")
    out.append("// Each text is the hex of one zone: format byte 2, row count (4 bytes), first covered second (8), first second not covered (8),")
    out.append("// then 12 bytes per row (UTC second of the change, signed 8 bytes; offset in seconds after it, signed 4 bytes; row 0 is 1970-01-01),")
    out.append("// followed by 23 bytes of POSIX TZ rule for >= 2038 (has_dst 1, std_off 4, dst_off 4, start m/w/d/sec 1/1/1/4, end m/w/d/sec 1/1/1/4).")
    out.append("// Whether tzdata matches the law of each country is not verified here. The host's zone files are read only by the generator.")
    out.append("")
    out.append("// The hex text of a shipped zone by its tzdata name (case-sensitive), or None.")
    out.append("// core: id=std.timedata.time_zone_hex cost=O1 alloc=no syscalls=0 hot=none")
    out.append("fn time_zone_hex(name: Str): Option[Str] {")
    for z in ZONES:
        rows = rows_for(z)
        posix = posix_tz_for(z)
        out.append('    if name == "%s" {' % z)
        out.append("        return Some(\"%s\");" % hex_for(rows, posix))
        out.append("    }")
    out.append("    None")
    out.append("}")
    return "\n".join(out) + "\n"


def main(argv):
    if argv[1:] == ["--print-version"]:
        v = tzdata_version()
        if v is None:
            sys.exit(2)
        print(v)
        return
    if len(argv) < 2:
        sys.exit("usage: gen_zones.py OUT.cm [--date YYYY-MM-DD]")
    date = dt.date.today().isoformat()
    if "--date" in argv:
        date = argv[argv.index("--date") + 1]
    with open(argv[1], "w") as f:
        f.write(build(date))


if __name__ == "__main__":
    main(sys.argv)
