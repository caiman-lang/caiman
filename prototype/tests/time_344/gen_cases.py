#!/usr/bin/env python3
"""Lane 344 (B-986): writes the hand-chosen corpus rows of the std/time tests as `check` lines.

The expected values come from Python's datetime and zoneinfo (the oracle of this lane), never from std/time.cm.
Run from the repository root:  python3 prototype/tests/time_344/gen_cases.py
It rewrites prototype/tests/testing/std/time_344_{civil,iso,zone,cal}_t.cm. Standard library only.
"""
import datetime as dt
import os
import sys
import zoneinfo

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
OUT = os.path.join(ROOT, "prototype", "tests", "testing", "std")
EPOCH = dt.datetime(1970, 1, 1)
MS_MIN = (dt.date(1, 1, 1) - dt.date(1970, 1, 1)).days * 86400000
MS_MAX = ((dt.date(9999, 12, 31) - dt.date(1970, 1, 1)).days + 1) * 86400000 - 1


def civil(ms, off):
    """(year, month, day, hour, minute, second, milli, weekday 1..7, day of year) or None."""
    try:
        d = EPOCH + dt.timedelta(milliseconds=ms + off * 1000)
    except OverflowError:
        return None
    return (d.year, d.month, d.day, d.hour, d.minute, d.second, d.microsecond // 1000,
            d.isoweekday(), d.timetuple().tm_yday)


def fmt_civil(ms, off):
    c = civil(ms, off)
    if c is None or abs(off) > 64800:
        return "none"
    return "%d-%d-%d %d:%d:%d.%d w%d d%d" % c


def days_of(y, m, d):
    return (dt.date(y, m, d) - dt.date(1970, 1, 1)).days


def add_months(days, n):
    d = dt.date(1970, 1, 1) + dt.timedelta(days=days)
    t = d.year * 12 + (d.month - 1) + n
    y, m = divmod(t, 12)
    m += 1
    if y < 1 or y > 9999:
        return None
    import calendar
    dd = min(d.day, calendar.monthrange(y, m)[1])
    return days_of(y, m, dd)


HEAD_CIVIL = '''// Lane 344 (B-986): std/time.cm civil arithmetic. Written by prototype/tests/time_344/gen_cases.py; the expected values
// come from Python's datetime (the oracle), not from the library. Weekday 1 is Monday, 7 Sunday.
import std.data;
import std.io;
import std.text;
import std.time;

fn bs(s: Str): Bytes {
    bytes_from_str(s)
}

// "year-month-day hour:minute:second.milli wWEEKDAY dDAYOFYEAR" of an instant read at an offset, or "none".
fn cv(ms: Int, off: Int): Bytes {
    var w = io_w_new(64);
    if time_civil(ms, off) is Some(c) {
        io_w_int(w, c.year);
        io_w_text(w, "-");
        io_w_int(w, c.month);
        io_w_text(w, "-");
        io_w_int(w, c.day);
        io_w_text(w, " ");
        io_w_int(w, c.hour);
        io_w_text(w, ":");
        io_w_int(w, c.minute);
        io_w_text(w, ":");
        io_w_int(w, c.second);
        io_w_text(w, ".");
        io_w_int(w, c.milli);
        io_w_text(w, " w");
        io_w_int(w, c.weekday);
        io_w_text(w, " d");
        io_w_int(w, time_day_of_year(time_days(ms + c.offset_sec * 1000)));
    } else {
        io_w_text(w, "none");
    }
    w
}

fn fc(y: Int, mo: Int, d: Int, h: Int, mi: Int, s: Int, ml: Int, off: Int): Option[Int] {
    time_from_civil(y, mo, d, h, mi, s, ml, off)
}
'''

EDGES = [0, -1, 1, 999, 1000, -1000, -86400000, 86399999, 951782400000, 951868799999, -2203977600000,
         -2203891201, 951696000000, 4102444800000, 2145916800000, 2145916799999, 1793376000000,
         MS_MIN, MS_MAX, MS_MIN - 1, MS_MAX + 1, -62135596800000, 253402300799999, 253402300800000]
OFFS = [0, 3600, -16200, 19800, -43200, 50400, 64800, -64800]


def gen_civil():
    o = [HEAD_CIVIL]
    o.append('test "civil breakdown of edge instants at several offsets agrees with datetime" {')
    for ms in EDGES:
        for off in (0, 3600, -16200):
            o.append('    check cv(%d, %d) == bs("%s");' % (ms, off, fmt_civil(ms, off)))
    o.append('}\n')
    o.append('test "civil breakdown at the largest offsets and refused offsets" {')
    for ms in (0, 1793376000000, -1, MS_MIN, MS_MAX):
        for off in OFFS[3:] + [64801, -64801, 90000]:
            o.append('    check cv(%d, %d) == bs("%s");' % (ms, off, fmt_civil(ms, off)))
    o.append('}\n')
    o.append('test "from_civil inverts the breakdown on every in-range edge row" {')
    for ms in EDGES:
        for off in (0, 3600, -16200):
            c = civil(ms, off)
            if c is None:
                continue
            o.append('    check fc(%d, %d, %d, %d, %d, %d, %d, %d) == Some(%d);' % (c[0], c[1], c[2], c[3], c[4], c[5], c[6], off, ms))
    o.append('}\n')
    o.append('test "from_civil refuses invalid fields" {')
    bad = [(2026, 13, 1, 0, 0, 0, 0), (2026, 0, 1, 0, 0, 0, 0), (2026, 2, 30, 0, 0, 0, 0), (2026, 2, 29, 0, 0, 0, 0),
           (2026, 4, 31, 0, 0, 0, 0), (2026, 1, 0, 0, 0, 0, 0), (2026, 1, 32, 0, 0, 0, 0), (2026, 1, 1, 24, 0, 0, 0),
           (2026, 1, 1, -1, 0, 0, 0), (2026, 1, 1, 0, 60, 0, 0), (2026, 1, 1, 0, 0, 60, 0), (2026, 1, 1, 0, 0, 0, 1000),
           (2026, 1, 1, 0, 0, 0, -1), (0, 1, 1, 0, 0, 0, 0), (10000, 1, 1, 0, 0, 0, 0), (-5, 1, 1, 0, 0, 0, 0),
           (1900, 2, 29, 0, 0, 0, 0), (2100, 2, 29, 0, 0, 0, 0), (2026, 6, 31, 0, 0, 0, 0), (2026, 9, 31, 0, 0, 0, 0),
           (2026, 11, 31, 0, 0, 0, 0), (2026, 12, 32, 0, 0, 0, 0), (2026, 1, 1, 0, 0, 0, 0, 64801),
           (2026, 1, 1, 0, 0, 0, 0, -64801)]
    for r in bad:
        r = tuple(r) + (0,) * (8 - len(r)) if len(r) == 7 else r
        o.append('    check fc(%s) is None;' % ", ".join(str(x) for x in r))
    o.append('}\n')
    o.append('test "from_civil accepts leap days and the ends of the range" {')
    good = [(2000, 2, 29), (2024, 2, 29), (1600, 2, 29), (1, 1, 1), (9999, 12, 31), (1970, 1, 1), (2026, 12, 31)]
    for y, m, d in good:
        o.append('    check fc(%d, %d, %d, 0, 0, 0, 0, 0) == Some(%d);' % (y, m, d, days_of(y, m, d) * 86400000))
    o.append('    check fc(2026, 3, 8, 23, 59, 59, 999, 0) == Some(%d);' % (days_of(2026, 3, 8) * 86400000 + 86399999))
    o.append('}\n')
    o.append('test "weekday, day of year, leap years and month lengths" {')
    for y, m, d in [(1970, 1, 1), (2026, 10, 30), (2000, 2, 29), (1, 1, 1), (9999, 12, 31), (2024, 12, 31), (2023, 12, 31),
                    (1900, 3, 1), (2100, 3, 1), (1969, 12, 31), (2026, 3, 8), (2026, 11, 1), (1582, 10, 15)]:
        days = days_of(y, m, d)
        dd = dt.date(y, m, d)
        o.append('    check time_weekday(%d) == %d;' % (days, dd.isoweekday()))
        o.append('    check time_day_of_year(%d) == %d;' % (days, dd.timetuple().tm_yday))
    for y in (1, 4, 100, 400, 1900, 2000, 2023, 2024, 2100, 9999):
        import calendar
        o.append('    check time_is_leap(%d) == %s;' % (y, "true" if calendar.isleap(y) else "false"))
    for y in (2023, 2024, 1900, 2000):
        for m in range(1, 13):
            o.append('    check time_days_in_month(%d, %d) == %d;' % (y, m, calendar.monthrange(y, m)[1]))
    for y, m in [(2024, 0), (2024, 13), (0, 1), (10000, 1), (-1, 5)]:
        o.append('    check time_days_in_month(%d, %d) == 0;' % (y, m))
    o.append('    check time_is_leap(0) == false;')
    o.append('    check time_is_leap(10000) == false;')
    o.append('}\n')
    o.append('test "time_days floors for instants before 1970" {')
    for ms in (0, -1, 1, -86400000, -86400001, 86399999, 86400000, MS_MIN, MS_MAX):
        o.append('    check time_days(%d) == %d;' % (ms, ms // 86400000))
    o.append('}\n')
    o.append('test "add months and years clamp to the end of the month" {')
    rows = []
    for (y, m, d, n) in [(2026, 1, 31, 1), (2026, 1, 31, 2), (2024, 1, 31, 1), (2026, 3, 31, -1), (2026, 5, 31, 1), (2026, 8, 31, 1),
                         (2026, 10, 31, 4), (2026, 12, 31, 2), (2024, 2, 29, 12), (2024, 2, 29, -12), (2024, 2, 29, 48),
                         (2026, 1, 15, 0), (2026, 1, 15, 13), (2026, 1, 15, -13), (2026, 1, 1, -1), (1, 1, 31, -1),
                         (9999, 12, 31, 1), (9999, 11, 30, 1), (1, 2, 1, -1), (1, 1, 1, 0), (9999, 12, 31, 0),
                         (1, 3, 31, -1), (9998, 12, 31, 1), (2000, 1, 31, 25), (2000, 1, 31, -25), (2026, 1, 31, 12000),
                         (2026, 1, 31, -30000), (2026, 6, 30, 6), (2026, 6, 30, -6), (1999, 12, 31, 2)]:
        days = days_of(y, m, d)
        r = add_months(days, n)
        o.append('    check time_add_months(%d, %d) == %s;' % (days, n, "None" if r is None else "Some(%d)" % r))
    for (y, m, d, n) in [(2024, 2, 29, 1), (2024, 2, 29, 4), (2024, 2, 29, -4), (2026, 10, 30, 1), (2026, 10, 30, -30),
                         (1, 1, 1, -1), (9999, 1, 1, 1), (9998, 2, 28, 1), (2000, 2, 29, 100), (2000, 2, 29, 400),
                         (2026, 3, 1, 0), (1600, 2, 29, 1), (1600, 2, 29, 4)]:
        days = days_of(y, m, d)
        r = add_months(days, 12 * n)
        o.append('    check time_add_years(%d, %d) == %s;' % (days, n, "None" if r is None else "Some(%d)" % r))
    o.append('    check time_add_months(-719163, 1) is None;')
    o.append('    check time_add_months(2932897, -1) is None;')
    o.append('    check time_add_years(-719163, 1) is None;')
    o.append('    check time_add_years(2932897, 0) is None;')
    o.append('}\n')
    o.append('test "days between two days" {')
    for a, b in [(0, 0), (0, 1), (1, 0), (-719162, 2932896), (2932896, -719162), (20751, 20752), (-5, 5)]:
        o.append('    check time_days_between(%d, %d) == %d;' % (a, b, b - a))
    for a, b in [(-5, 9223372036854775807), (9223372036854775807, -5), (-9223372036854775808, 5), (-9223372036854775808, 9223372036854775807)]:
        lit = lambda v: "-9223372036854775807 - 1" if v == -9223372036854775808 else str(v)
        o.append('    check time_days_between(%s, %s) == 0;   // beyond 2^62: no overflow, no stop' % (lit(a), lit(b)))
    o.append('}\n')
    return "\n".join(o)


def main():
    which = sys.argv[1:] or ["civil"]
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    gens = {"civil": gen_civil}
    for mod in ("iso", "zone", "cal"):
        try:
            gens[mod] = __import__("gen_" + mod).gen
        except ImportError:
            pass
    for name in which:
        path = os.path.join(OUT, "time_344_%s_t.cm" % name)
        with open(path, "w") as f:
            f.write(gens[name]())
        print("wrote", path)


if __name__ == "__main__":
    main()
