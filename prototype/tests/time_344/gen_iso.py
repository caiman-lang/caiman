"""Lane 344: the ISO 8601 test file (60 valid and 60 malformed texts, the date parser, the writer).
Imported by gen_cases.py. Expected values come from an independent Python parser and datetime."""
import datetime as dt
import re

from gen_cases import EPOCH, MS_MIN, MS_MAX, days_of

ISO_VALID = [
    "1970-01-01T00:00:00Z", "1970-01-01T00:00:00.000Z", "1970-01-01T00:00:00.5Z", "1970-01-01T00:00:00.123456789Z",
    "1970-01-01T00:00:00.9999999Z", "1970-01-01T00:00:00.0009Z", "2026-10-30T12:00:00-04:00", "2026-10-30T12:00:00+00:00",
    "2026-10-30T12:00:00-00:00", "2026-10-30T12:00:00+05:45", "2026-10-30T12:00:00-04:30", "2026-10-30T12:00:00+14:00",
    "2026-10-30T12:00:00-12:00", "2026-10-30T12:00:00+18:00", "2026-10-30T12:00:00-18:00", "2026-10-30T23:59:59.999Z",
    "2026-10-30T23:59:59.999+01:00", "2000-02-29T12:00:00Z",
    "2024-02-29T23:59:59Z", "1600-02-29T00:00:00Z", "1900-02-28T23:59:59Z", "2100-02-28T23:59:59Z", "0001-01-01T00:00:00Z",
    "0001-01-01T00:00:00.000Z", "9999-12-31T23:59:59.999Z", "9999-12-31T23:59:59Z", "9999-12-31T23:59:59-05:00",
    "0001-01-01T05:00:00+05:00", "0001-01-01T00:00:00+01:00", "0001-01-01T00:00:00+18:00", "1969-12-31T23:59:59.999Z",
    "1969-12-31T23:59:59.001Z", "1969-12-31T23:59:59.1Z", "2038-01-19T03:14:07Z", "2038-01-19T03:14:08Z",
    "2016-05-01T03:00:00-04:00", "2016-05-01T02:30:00-04:30", "2007-12-09T02:59:59-04:00", "2007-12-09T02:30:00-04:30",
    "2026-03-08T02:30:00-05:00", "2026-03-08T03:30:00-04:00", "2026-11-01T01:30:00-04:00", "2026-11-01T01:30:00-05:00",
    "2026-12-31T23:59:59Z", "2026-01-01T00:00:00.01Z", "2026-01-01T00:00:00.10Z",
    "2026-01-01T00:00:00.100000Z", "2026-01-01T00:00:00.999999999+02:00", "2026-06-15T08:30:00+09:00",
    "2026-06-15T08:30:00.250-03:30", "1999-12-31T23:59:59Z", "2000-01-01T00:00:00Z", "2020-02-29T00:00:00+00:00",
    "2023-07-04T16:20:00.5-07:00", "1970-01-01T00:00:00+17:59", "1970-01-01T00:00:00-17:59",
    "2026-10-30T12:00:00.000+05:30", "2026-10-30T12:00:00.001-05:30", "0004-02-29T10:00:00Z", "1582-10-15T00:00:00Z",
    "1000-01-01T00:00:00Z",
]

ISO_BAD = [
    "2026-10-30t12:00:00Z", "2026-10-30T12:00:00z", "2026-10-30 12:00:00Z", "2026-10-30T12:00:00+0100",
    "2026-10-30T12:00:00+01", "2026-10-30T12:00:00+1:00", "2026-10-30T12:00:00+01:0", "2026-10-30T12:00:00+01-00",
    "2026-10-30T24:00:00Z", "2026-10-30T12:60:00Z", "2026-10-30T12:00:60Z", "2026-10-30T12:00:61Z",
    "2026-10-30T25:00:00Z", "12026-10-30T12:00:00Z", "1234567890-10-30T12:00:00Z", "026-10-30T12:00:00Z",
    "2026-10-30T12:00:00.1234567890Z", "2026-10-30T12:00:00.Z", "2026-10-30T12:00:00Zx", "2026-10-30T12:00:00Z ",
    "2026-10-30T12:00:00Z\n", " 2026-10-30T12:00:00Z", "2026-10-30T12:00:00+18:01", "2026-10-30T12:00:00-18:01",
    "2026-10-30T12:00:00+19:00", "2026-10-30T12:00:00+23:59", "2026-10-30T12:00:00+00:60", "2026-10-30T12:00:00+00:99",
    "2026-10-30", "2026-10-30T", "2026-10-30T12", "2026-10-30T12:00", "2026-10-30T12:00Z", "2026-10-30T12:00:00",
    "2026-10-30T12:00:00.5", "2026-10-30T12:00:00+01:00Z", "2026-10-30T12:00:00ZZ", "2026-10-30T12:00:00+01:00:00",
    "2026-13-01T00:00:00Z", "2026-00-10T00:00:00Z", "2026-01-32T00:00:00Z", "2026-01-00T00:00:00Z",
    "2026-02-30T00:00:00Z", "2026-02-29T00:00:00Z", "1900-02-29T00:00:00Z", "2100-02-29T00:00:00Z",
    "0000-01-01T00:00:00Z", "2026-1-1T00:00:00Z", "2026/10/30T12:00:00Z", "2026-10-30T12-00-00Z",
    "", "Z", "T", "not a time", "2026-10-30T12:00:00\u221204:00", "2026-10-30T1:00:00Z",
    "2026-10-30T12:0:00Z", "2026-10-30T12:00:0Z", "-001-10-30T12:00:00Z", "2026-10-30T12:00:00+0a:00",
    "2026-10-30T12:00:00.5.5Z", "2026-10-30T12:00:00,5Z", "2026-W44-5T12:00:00Z",
]

PATTERN = re.compile(r"(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})")


def iso_oracle(t):
    """(ms, offset_sec) for a text of the RFC 3339 profile of the lane, or None. Independent of the library."""
    m = PATTERN.fullmatch(t)
    if not m or not t.isascii():
        return None
    y, mo, d, h, mi, s = (int(m.group(i)) for i in range(1, 7))
    if y < 1 or h > 23 or mi > 59 or s > 59:
        return None
    milli = int(((m.group(7) or "") + "000")[:3])
    z = m.group(8)
    if z == "Z":
        off = 0
    else:
        oh, om = int(z[1:3]), int(z[4:6])
        if om > 59 or oh * 60 + om > 18 * 60:
            return None
        off = (oh * 3600 + om * 60) * (-1 if z[0] == "-" else 1)
    try:
        day = dt.date(y, mo, d)
    except ValueError:
        return None
    days = (day - dt.date(1970, 1, 1)).days
    return days * 86400000 + (h * 3600 + mi * 60 + s) * 1000 + milli - off * 1000, off


def esc(t):
    return t.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")


def w_iso_expected(ms, off):
    """The text of time_w_iso, or None when it must refuse."""
    if abs(off) > 64800 or off % 60 != 0:
        return None
    try:
        d = EPOCH + dt.timedelta(milliseconds=ms + off * 1000)
    except OverflowError:
        return None
    base = "%04d-%02d-%02dT%02d:%02d:%02d.%03d" % (d.year, d.month, d.day, d.hour, d.minute, d.second, d.microsecond // 1000)
    if off == 0:
        return base + "Z"
    a = abs(off) // 60
    return base + ("+" if off > 0 else "-") + "%02d:%02d" % (a // 60, a % 60)


HEAD = '''// Lane 344 (B-986): std/time.cm ISO 8601 text with an offset: 60 valid and 60 malformed parse rows, the date-only parser,
// and the writer. Written by prototype/tests/time_344/gen_cases.py; expected values come from a Python parser and datetime.
import std.data;
import std.io;
import std.text;
import std.time;

fn bs(s: Str): Bytes {
    bytes_from_str(s)
}

// "ms offset" of a parsed text, or "none".
fn pi(s: Str): Bytes {
    let b = bytes_from_str(s);
    var w = io_w_new(40);
    if time_parse_iso(b, 0, bytes_len(b)) is Some(st) {
        io_w_int(w, st.ms);
        io_w_text(w, " ");
        io_w_int(w, st.offset_sec);
    } else {
        io_w_text(w, "none");
    }
    w
}

// true when the parser keeps exactly the instant that text_ts_parse answers, for a text both accept.
fn same(s: Str): Bool {
    let b = bytes_from_str(s);
    if time_parse_iso(b, 0, bytes_len(b)) is Some(st) {
        text_ts_parse(b, 0, bytes_len(b)) == Some(st.ms)
    } else {
        false
    }
}

fn pd(s: Str): Option[Int] {
    let b = bytes_from_str(s);
    time_parse_date(b, 0, bytes_len(b))
}

// The written text of an instant and offset, or "false" (and the writer must have written nothing).
fn wi(ms: Int, off: Int): Bytes {
    var w = io_w_new(8);
    if time_w_iso(w, ms, off) {
        w
    } else if bytes_len(w) == 0 {
        bytes_from_str("false")
    } else {
        bytes_from_str("false-but-wrote")
    }
}
'''

RANGES = '''test "the parser reads a range inside a longer buffer and refuses bad ranges" {
    let b = bs("at 2026-10-30T12:00:00-04:00!");
    check time_parse_iso(b, 3, 25) is Some(_);
    check time_parse_iso(b, 3, 24) is None;
    check time_parse_iso(b, 3, 26) is None;
    check time_parse_iso(b, 2, 25) is None;
    check time_parse_iso(b, -1, 25) is None;
    check time_parse_iso(b, 3, -25) is None;
    check time_parse_iso(b, 0, 9223372036854775807) is None;
    check time_parse_iso(bs(""), 0, 0) is None;
    check time_parse_iso(bs(""), 0, 25) is None;
}
'''

APPEND = '''test "the writer appends to what the caller already wrote" {
    var w = io_w_new(8);
    io_w_text(w, "at ");
    check time_w_iso(w, 0, 3600);
    check w == bs("at 1970-01-01T01:00:00.000+01:00");
    check !time_w_iso(w, 0, 64860);
    check w == bs("at 1970-01-01T01:00:00.000+01:00");
}
'''


def gen():
    assert len(ISO_VALID) >= 60 and len(ISO_BAD) >= 60, (len(ISO_VALID), len(ISO_BAD))
    o = [HEAD]
    o.append('test "60 valid texts give the expected instant and keep the offset" {')
    for t in ISO_VALID:
        r = iso_oracle(t)
        assert r is not None, t
        o.append('    check pi("%s") == bs("%d %d");' % (esc(t), r[0], r[1]))
    o.append('}\n')
    o.append('test "the instant equals text_ts_parse for every valid text" {')
    for t in ISO_VALID:
        o.append('    check same("%s");' % esc(t))
    o.append('}\n')
    o.append('test "60 malformed texts give None" {')
    for t in ISO_BAD:
        assert iso_oracle(t) is None, t
        o.append('    check pi("%s") == bs("none");' % esc(t))
    o.append('}\n')
    o.append(RANGES)
    o.append('test "date-only parser" {')
    for t, ok in [("1970-01-01", True), ("2026-10-30", True), ("0001-01-01", True), ("9999-12-31", True), ("2024-02-29", True),
                  ("2023-02-29", False), ("2026-13-01", False), ("2026-10-30T", False), ("2026-10-3", False), ("", False),
                  ("0000-01-01", False), ("2026/10/30", False), ("2026-10-30Z", False), (" 2026-10-30", False),
                  ("1900-02-29", False)]:
        if ok:
            o.append('    check pd("%s") == Some(%d);' % (t, (dt.date.fromisoformat(t) - dt.date(1970, 1, 1)).days))
        else:
            o.append('    check pd("%s") is None;' % t)
    o.append('    check time_parse_date(bs("x2026-10-30"), 1, 10) == Some(%d);' % days_of(2026, 10, 30))
    o.append('    check time_parse_date(bs("x2026-10-30"), 0, 10) is None;')
    o.append('    check time_parse_date(bs("2026-10-30"), 0, 11) is None;')
    o.append('    check time_parse_date(bs("2026-10-30"), -1, 10) is None;')
    o.append('}\n')
    o.append('test "the writer: offset forms, refusals and nothing written on a refusal" {')
    rows = [(0, 0), (0, 3600), (0, -16200), (0, 20700), (0, 50400), (0, -43200), (0, 64800), (0, -64800),
            (1793376000000, -14400), (1793376000000, 0), (-1, 0), (-1, 19800), (999, -60), (123456789, 60), (MS_MIN, 0),
            (MS_MAX, 0), (MS_MIN, 3600), (MS_MAX, -3600), (MS_MIN, -3600), (MS_MAX, 3600), (MS_MIN - 1, 0),
            (MS_MAX + 1, 0), (0, 64860), (0, -64860), (0, 3601), (0, 30), (0, 1), (0, 90000), (951782400000, 0),
            (1793376000000, 17940)]
    for ms, off in rows:
        e = w_iso_expected(ms, off)
        o.append('    check wi(%d, %d) == bs("%s");' % (ms, off, "false" if e is None else e))
    o.append('}\n')
    o.append(APPEND)
    return "\n".join(o)
