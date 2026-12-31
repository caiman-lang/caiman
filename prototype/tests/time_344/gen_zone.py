"""Lane 344: the explicit zone rows of the std/time tests (Caracas 2007 and 2016, gaps and overlaps, last Sundays, Sao Paulo
2019). Imported by gen_cases.py. The oracle is Python's zoneinfo, which reads the host's tzdata (version recorded in the
handoff); the generated text is a snapshot, so a host with another tzdata must not regenerate without re-checking."""
import datetime as dt
import zoneinfo

ZONES = ["UTC", "America/Caracas", "America/Bogota", "America/Mexico_City", "America/New_York", "America/Sao_Paulo",
         "Europe/London", "Europe/Madrid", "Asia/Tokyo"]
UTC = dt.timezone.utc
EPOCH = dt.datetime(1970, 1, 1, tzinfo=UTC)
END_2037 = 2145916800  # 2038-01-01T00:00:00Z in seconds


def offset_at(zone, sec):
    t = EPOCH + dt.timedelta(seconds=sec)
    return int(t.astimezone(zoneinfo.ZoneInfo(zone)).utcoffset().total_seconds())


def utc_sec(y, mo, d, h=0, mi=0, s=0):
    return int((dt.datetime(y, mo, d, h, mi, s, tzinfo=UTC) - EPOCH).total_seconds())


def local_oracle(zone, local_sec):
    """Instants (UTC seconds, sorted) whose local reading is local_sec: [] for a gap, one, or two for an overlap."""
    cands = set()
    for probe in (local_sec - 129600, local_sec - 43200, local_sec, local_sec + 43200, local_sec + 129600):
        cands.add(offset_at(zone, probe))
    out = []
    for off in cands:
        u = local_sec - off
        if offset_at(zone, u) == off:
            out.append(u)
    return sorted(set(out))


def transitions(zone, lo=0, hi=END_2037):
    """UTC seconds of every offset change in [lo, hi), found by bisection of zoneinfo (independent of zdump)."""
    res = []
    step = 86400 * 3
    t = lo
    prev = offset_at(zone, t)
    while t < hi:
        nxt = min(t + step, hi)
        cur = offset_at(zone, nxt - 1) if nxt == hi else offset_at(zone, nxt)
        if cur != prev:
            a, b = t, nxt  # offset(a) == prev, offset(b) == cur (b is after one change; steps are short)
            while b - a > 1:
                m = (a + b) // 2
                if offset_at(zone, m) == prev:
                    a = m
                else:
                    b = m
            res.append(b)
            prev = offset_at(zone, b)
            t = b
            continue
        t = nxt
    return res


HEAD = '''// Lane 344 (B-986): std/time.cm time zones from the vendored rules of std/timedata.cm: offsets at explicit instants (Caracas 2007
// and 2016, the last Sundays of Madrid and London, Sao Paulo before and after 2019, New York), gaps and overlaps, the limits and the
// names. Written by prototype/tests/time_344/gen_cases.py; expected values come from Python's zoneinfo (tzdata 2026e on the
// laptop that wrote this file). Seconds are written as milliseconds in the calls.
import std.data;
import std.io;
import std.text;
import std.time;

fn bs(s: Str): Bytes {
    bytes_from_str(s)
}

fn zn(name: Str): Bytes {
    if time_zone_by_name(name) is Some(z) {
        z
    } else {
        bytes_new(0)
    }
}

fn off(name: Str, sec: Int): Int {
    let z = zn(name);
    time_zone_offset(z, sec * 1000)
}

// The UTC instant in seconds of a local reading given in seconds (read as if it were UTC), or None for a gap.
fn l2u(name: Str, local_sec: Int, later: Bool): Option[Int] {
    let z = zn(name);
    if time_local_to_utc(z, local_sec * 1000, later) is Some(u) {
        Some(u / 1000)
    } else {
        None
    }
}
'''


def gen():
    o = [HEAD]
    o.append('test "Caracas moved to -04:30 on 2007-12-09 and back to -04:00 on 2016-05-01" {')
    for tag, t, want in [("before 2007-12-09T07:00:00Z", utc_sec(2007, 12, 9, 6, 59, 59), -14400),
                         ("from it", utc_sec(2007, 12, 9, 7), -16200), ("mid 2010", utc_sec(2010, 6, 1), -16200),
                         ("the second before 2016-05-01T07:00:00Z", utc_sec(2016, 5, 1, 6, 59, 59), -16200),
                         ("from it", utc_sec(2016, 5, 1, 7), -14400), ("2026-10-30", utc_sec(2026, 10, 30, 16), -14400),
                         ("1970", 0, -14400), ("1999", utc_sec(1999, 7, 1), -14400)]:
        assert offset_at("America/Caracas", t) == want, (tag, t)
        o.append('    check off("America/Caracas", %d) == %d;   // %s' % (t, want, tag))
    o.append('}\n')
    o.append('test "Madrid and London change on the last Sunday of March and October (01:00 UTC)" {')
    for zone in ("Europe/Madrid", "Europe/London"):
        for (y, mo, d) in [(2026, 3, 29), (2026, 10, 25), (2025, 3, 30), (2025, 10, 26), (2030, 3, 31), (2030, 10, 27)]:
            t = utc_sec(y, mo, d, 1)
            a, b = offset_at(zone, t - 1), offset_at(zone, t)
            assert a != b, (zone, y, mo, d)
            o.append('    check off("%s", %d) == %d;' % (zone, t - 1, a))
            o.append('    check off("%s", %d) == %d;' % (zone, t, b))
    o.append('}\n')
    o.append('test "Sao Paulo before and after the end of daylight saving in 2019" {')
    for t in [utc_sec(2018, 11, 4, 2, 59, 59), utc_sec(2018, 11, 4, 3), utc_sec(2019, 2, 17, 1, 59, 59), utc_sec(2019, 2, 17, 2),
              utc_sec(2019, 11, 3, 3), utc_sec(2020, 1, 15), utc_sec(2026, 10, 30), utc_sec(1990, 1, 15), utc_sec(2010, 6, 1)]:
        o.append('    check off("America/Sao_Paulo", %d) == %d;' % (t, offset_at("America/Sao_Paulo", t)))
    o.append('}\n')
    o.append('test "other zones at fixed instants" {')
    for zone in ZONES:
        for t in [0, utc_sec(1985, 7, 4, 12), utc_sec(2000, 1, 1), utc_sec(2012, 3, 11, 12), utc_sec(2024, 12, 25, 18),
                  utc_sec(2026, 7, 1), utc_sec(2030, 1, 1), utc_sec(2037, 12, 31, 23, 59, 59)]:
            o.append('    check off("%s", %d) == %d;' % (zone, t, offset_at(zone, t)))
    o.append('}\n')
    o.append('test "gaps and overlaps in local time over six zones" {')
    rows = 0
    for zone in ("America/New_York", "Europe/Madrid", "Europe/London", "America/Sao_Paulo", "America/Mexico_City", "America/Caracas"):
        lo = {"America/Caracas": utc_sec(2007, 1, 1), "America/Sao_Paulo": utc_sec(2015, 1, 1), "America/Mexico_City": utc_sec(2015, 1, 1)}.get(zone, utc_sec(2020, 1, 1))
        hi = {"America/Caracas": utc_sec(2017, 1, 1), "America/Sao_Paulo": utc_sec(2020, 1, 1), "America/Mexico_City": utc_sec(2023, 1, 1)}.get(zone, utc_sec(2028, 1, 1))
        tr = transitions(zone, lo, hi)
        assert tr, zone
        for k, t in enumerate(tr[:8]):
            before, after = offset_at(zone, t - 1), offset_at(zone, t)
            if after > before:  # clocks jump forward: the local readings [t + before, t + after) do not exist
                mid = t + before + (after - before) // 2
                assert local_oracle(zone, mid) == [], (zone, t)
                o.append('    check l2u("%s", %d, false) is None;   // gap %s' % (zone, mid, (EPOCH + dt.timedelta(seconds=mid)).isoformat()))
                o.append('    check l2u("%s", %d, true) is None;' % (zone, mid))
                first = t + before  # first nonexistent reading
                o.append('    check l2u("%s", %d, false) is None;' % (zone, first))
                o.append('    check l2u("%s", %d, false) == Some(%d);   // the reading before the gap' % (zone, first - 1, first - 1 - before))
                o.append('    check l2u("%s", %d, false) == Some(%d);   // the first reading after the gap' % (zone, t + after, t))
                rows += 4
            else:  # clocks go back: the readings [t + after, t + before) happen twice
                mid = t + after + (before - after) // 2
                got = local_oracle(zone, mid)
                assert len(got) == 2, (zone, t, got)
                o.append('    check l2u("%s", %d, false) == Some(%d);   // overlap, earlier %s' % (zone, mid, got[0], (EPOCH + dt.timedelta(seconds=mid)).isoformat()))
                o.append('    check l2u("%s", %d, true) == Some(%d);   // overlap, later' % (zone, mid, got[1]))
                first = t + after
                g1 = local_oracle(zone, first)
                o.append('    check l2u("%s", %d, false) == Some(%d);' % (zone, first, g1[0]))
                o.append('    check l2u("%s", %d, true) == Some(%d);' % (zone, first, g1[1]))
                rows += 4
    assert rows >= 20
    o.append('}\n')
    ny = utc_sec(2026, 3, 8, 2, 30)
    o.append('test "the named New York 2026 gap and overlap" {')
    o.append('    check l2u("America/New_York", %d, false) is None;   // 2026-03-08T02:30:00 does not exist' % ny)
    o.append('    check l2u("America/New_York", %d, true) is None;' % ny)
    ov = utc_sec(2026, 11, 1, 1, 30)
    o.append('    check l2u("America/New_York", %d, false) == Some(%d);   // earlier: 05:30Z (EDT)' % (ov, utc_sec(2026, 11, 1, 5, 30)))
    o.append('    check l2u("America/New_York", %d, true) == Some(%d);    // later: 06:30Z (EST)' % (ov, utc_sec(2026, 11, 1, 6, 30)))
    o.append('    check l2u("America/New_York", %d, false) == Some(%d);' % (utc_sec(2026, 7, 4, 12), utc_sec(2026, 7, 4, 16)))
    o.append('    check l2u("America/New_York", %d, true) == Some(%d);' % (utc_sec(2026, 1, 15, 9), utc_sec(2026, 1, 15, 14)))
    o.append('    check l2u("UTC", %d, false) == Some(%d);' % (utc_sec(2026, 1, 15, 9), utc_sec(2026, 1, 15, 9)))
    o.append('    check l2u("Asia/Tokyo", %d, true) == Some(%d);' % (utc_sec(2026, 1, 15, 9), utc_sec(2026, 1, 15, 0)))
    o.append('}\n')
    o.append('''test "limits: before 1970 and after 2037, valid_to, covers" {
    let ny = zn("America/New_York");
    check time_zone_valid_to(ny) == 2145916800000;
    check time_zone_covers(ny, 0);
    check time_zone_covers(ny, 2145916799999);
    check !time_zone_covers(ny, 2145916800000);
    check !time_zone_covers(ny, -1);
    check !time_zone_covers(ny, 4102444800000);
    // after 2037 the last offset is used (New York ends the year on -05:00); before 1970 the first row is used
    check time_zone_offset(ny, 2145916800000) == -18000;
    check time_zone_offset(ny, 4102444800000 + 15552000000) == -18000;
    check time_zone_offset(ny, -1) == -18000;
    check time_zone_offset(ny, -1000000000000) == -18000;
    let ut = zn("UTC");
    check time_zone_offset(ut, 4102444800000) == 0;
    check time_zone_offset(ut, -4102444800000) == 0;
    check time_zone_valid_to(ut) == 2145916800000;
    let tk = zn("Asia/Tokyo");
    check time_zone_offset(tk, 0) == 32400;
    check time_zone_offset(tk, 4102444800000) == 32400;
    // an empty or damaged zone answers 0, covers nothing and converts nothing
    let none = bytes_new(0);
    check time_zone_offset(none, 0) == 0;
    check !time_zone_covers(none, 0);
    check time_zone_valid_to(none) == 0;
    check time_local_to_utc(none, 0, false) is None;
    check time_local_to_utc(bs("junk bytes here, not a zone"), 0, false) is None;
}

test "names: the nine shipped zones, case-sensitive, anything else is None" {
    check time_zone_by_name("UTC") is Some(_);
    check time_zone_by_name("America/Caracas") is Some(_);
    check time_zone_by_name("America/Bogota") is Some(_);
    check time_zone_by_name("America/Mexico_City") is Some(_);
    check time_zone_by_name("America/New_York") is Some(_);
    check time_zone_by_name("America/Sao_Paulo") is Some(_);
    check time_zone_by_name("Europe/London") is Some(_);
    check time_zone_by_name("Europe/Madrid") is Some(_);
    check time_zone_by_name("Asia/Tokyo") is Some(_);
    check time_zone_by_name("america/new_york") is None;
    check time_zone_by_name("utc") is None;
    check time_zone_by_name("Etc/UTC") is None;
    check time_zone_by_name("Europe/Paris") is None;
    check time_zone_by_name("") is None;
    check time_zone_by_name("America/New_York ") is None;
    check time_zone_by_name("EST") is None;
}

test "an instant in a zone gives the civil time of its offset" {
    let z = zn("America/Caracas");
    if time_civil_in_zone(z, 1793376000000) is Some(c) {
        check c.year == 2026 && c.month == 10 && c.day == 30 && c.hour == 12 && c.minute == 0 && c.offset_sec == -14400;
    } else {
        check false;
    }
    if time_civil_in_zone(z, %d) is Some(c) {
        check c.year == 2007 && c.month == 12 && c.day == 9 && c.hour == 2 && c.minute == 30 && c.offset_sec == -16200;
    } else {
        check false;
    }
    check time_civil_in_zone(z, -62135596800000) is None;
}
''' % (utc_sec(2007, 12, 9, 7) * 1000))
    return "\n".join(o)
