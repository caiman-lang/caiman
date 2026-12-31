"""Lane 344: business-day calendar rows (hand-chosen calendars and dates, expected values from plain Python loops).
Imported by gen_cases.py. No real holiday list is written here: every holiday below is a synthetic test date."""
import datetime as dt

EPOCH = dt.date(1970, 1, 1)


def D(s):
    return dt.date.fromisoformat(s)


def num(d):
    return (d - EPOCH).days


class Cal:
    def __init__(self, mask, hols):
        self.mask = mask
        self.hols = sorted(set(num(D(h)) for h in hols))

    def business(self, n):
        d = EPOCH + dt.timedelta(days=n)
        return not (self.mask >> (d.isoweekday() - 1)) & 1 and n not in self.hols

    def ok(self):
        return self.mask & 127 != 127

    def nxt(self, n):
        if not self.ok():
            return n
        while not self.business(n):
            n += 1
        return n

    def add(self, n, k):
        if not self.ok():
            return n
        while k > 0:
            n += 1
            while not self.business(n):
                n += 1
            k -= 1
        while k < 0:
            n -= 1
            while not self.business(n):
                n -= 1
            k += 1
        return n

    def between(self, a, b):
        if b >= a:
            return sum(1 for n in range(a, b) if self.business(n))
        return -sum(1 for n in range(b, a) if self.business(n))


SAT_SUN = 96
FRI_SAT = 48
CALS = {
    # name: (mask, holidays as synthetic test dates)
    "ss": (SAT_SUN, ["2026-01-01", "2026-05-04", "2026-12-24", "2026-12-25", "2026-12-26", "2026-12-28", "2026-12-31", "2027-01-01"]),
    "fs": (FRI_SAT, ["2026-04-16", "2026-04-19", "2026-12-31", "2027-01-01", "2027-01-02"]),
    "none": (0, []),
    "all": (127, []),
    "mon": (126, ["2026-11-02"]),
    "empty": (SAT_SUN, []),
}

TEXT12 = (
    "# synthetic holidays for a test\n"
    "2026-01-01\n"
    "\n"
    "2026-05-04   \n"
    "# a comment between dates\n"
    "2026-12-25\n"
    "2026-12-25\n"
    "\t2026-12-24\r\n"
    "2026-12-28\n"
    "\n"
    "2027-01-01\n"
    "2026-02-14"
)
# 12 lines: comments on 1 and 5, blanks on 3 and 10, a duplicate on line 7, unsorted 8 and 12; 7 distinct holidays
TEXT_BAD7 = (
    "2026-01-01\n"
    "2026-05-04\n"
    "# comment\n"
    "2026-12-25\n"
    "\n"
    "2026-12-24\n"
    "2026-13-45\n"
    "2026-12-28\n"
    "2027-01-01\n"
)


def esc(t):
    return t.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t")


HEAD = '''// Lane 344 (B-986): std/time.cm business-day calendars as data: a weekend mask and sorted holidays. Every holiday here is a
// synthetic test date, no real list is shipped. Written by prototype/tests/time_344/gen_cases.py; expected values come from plain
// Python loops, and 500 generated ranges are compared with plain loops written below.
import std.data;
import std.io;
import std.text;
import std.time;

fn bs(s: Str): Bytes {
    bytes_from_str(s)
}

fn d(s: Str): Int {
    let b = bytes_from_str(s);
    if time_parse_date(b, 0, bytes_len(b)) is Some(n) {
        n
    } else {
        -99999999
    }
}

// A calendar from a weekend mask and a text of holiday lines; stops the test when the text is bad.
fn mk(mask: Int, text: Str): Bytes {
    var c = time_cal_new(mask);
    let b = bytes_from_str(text);
    let r = time_cal_load_text(c, b, 0, bytes_len(b));
    if r != -1 {
        bytes_new(0)
    } else {
        c
    }
}

fn plain_business(c: borrow Bytes, n: Int): Bool {
    time_cal_is_business(c, n)
}

// The plain loops the library is compared with: one day at a time.
fn loop_add(c: borrow Bytes, start: Int, k: Int): Int {
    var n = start;
    var left = k;
    while left > 0 {
        n = n + 1;
        while !time_cal_is_business(c, n) {
            n = n + 1;
        }
        left = left - 1;
    }
    while left < 0 {
        n = n - 1;
        while !time_cal_is_business(c, n) {
            n = n - 1;
        }
        left = left + 1;
    }
    n
}

fn loop_between(c: borrow Bytes, a: Int, b: Int): Int {
    var n = a;
    var k = 0;
    if b >= a {
        while n < b {
            if time_cal_is_business(c, n) {
                k = k + 1;
            }
            n = n + 1;
        }
        k
    } else {
        n = b;
        while n < a {
            if time_cal_is_business(c, n) {
                k = k + 1;
            }
            n = n + 1;
        }
        0 - k
    }
}

fn next(x: Int): Int {
    (x * 1103515245 + 12345) % 2147483648
}
'''


def mk_call(name):
    mask, hols = CALS[name]
    text = "".join(h + "\n" for h in hols)
    return 'let c_%s = mk(%d, "%s");' % (name, mask, esc(text))


def gen():
    o = [HEAD]
    rows = 0
    o.append('test "hand-written calendar rows: business days, next, add, between" {')
    for name in CALS:
        o.append("    " + mk_call(name))
    for name, dates in [
        ("ss", ["2026-10-30", "2026-10-31", "2026-11-01", "2026-11-02", "2026-12-24", "2026-12-25", "2026-12-26", "2026-12-27",
                "2026-12-28", "2026-12-29", "2026-12-31", "2027-01-01", "2027-01-02", "2027-01-04", "2026-05-04", "2026-01-01",
                "2024-02-29", "1970-01-01", "1969-12-31"]),
        ("fs", ["2026-04-15", "2026-04-16", "2026-04-17", "2026-04-18", "2026-04-19", "2026-04-20", "2026-12-30", "2026-12-31",
                "2027-01-01", "2027-01-02", "2027-01-03", "2027-01-04"]),
        ("none", ["2026-10-31", "2026-11-01", "2026-11-02"]),
        ("all", ["2026-10-30", "2026-10-31"]),
        ("mon", ["2026-10-26", "2026-11-02", "2026-11-09", "2026-11-03", "2026-11-08"]),
        ("empty", ["2026-10-30", "2026-10-31", "2026-11-01"]),
    ]:
        cal = Cal(*CALS[name])
        for s in dates:
            n = num(D(s))
            o.append('    check time_cal_is_business(c_%s, d("%s")) == %s;' % (name, s, "true" if cal.business(n) else "false"))
            nx = cal.nxt(n)
            o.append('    check time_cal_next_business(c_%s, d("%s")) == d("%s");' % (name, s, (EPOCH + dt.timedelta(days=nx)).isoformat()))
            rows += 2
            for k in (1, 2, 5, 0, -3):
                r = cal.add(n, k)
                o.append('    check time_cal_add_business_days(c_%s, d("%s"), %d) == d("%s");' % (name, s, k, (EPOCH + dt.timedelta(days=r)).isoformat()))
                rows += 1
    for name, a, b in [("ss", "2026-12-21", "2027-01-05"), ("ss", "2027-01-05", "2026-12-21"), ("ss", "2026-10-30", "2026-10-30"),
                       ("ss", "2026-10-30", "2026-10-31"), ("ss", "2026-10-31", "2026-11-02"), ("ss", "2026-01-01", "2027-01-01"),
                       ("fs", "2026-12-28", "2027-01-05"), ("fs", "2027-01-05", "2026-12-28"), ("none", "2026-10-01", "2026-11-01"),
                       ("all", "2026-10-01", "2026-11-01"), ("mon", "2026-10-26", "2026-11-30"), ("empty", "2026-10-01", "2026-11-01"),
                       ("empty", "2026-11-01", "2026-10-01")]:
        cal = Cal(*CALS[name])
        o.append('    check time_cal_business_between(c_%s, d("%s"), d("%s")) == %d;' % (name, a, b, cal.between(num(D(a)), num(D(b)))))
        rows += 1
    o.append('    check time_cal_ok(c_ss);')
    o.append('    check time_cal_ok(c_fs);')
    o.append('    check time_cal_ok(c_none);')
    o.append('    check time_cal_ok(c_empty);')
    o.append('    check time_cal_ok(c_mon);')
    o.append('    check !time_cal_ok(c_all);')
    o.append('    check time_cal_holidays(c_ss) == 8;')
    o.append('    check time_cal_holidays(c_fs) == 5;')
    o.append('    check time_cal_holidays(c_none) == 0;')
    o.append('}\n')
    assert rows >= 60, rows

    o.append('''test "add_holiday keeps the list sorted and unique and refuses days outside the range" {
    var c = time_cal_new(96);
    check time_cal_add_holiday(c, d("2026-12-25"));
    check time_cal_add_holiday(c, d("2026-01-01"));
    check time_cal_add_holiday(c, d("2026-12-25"));
    check time_cal_add_holiday(c, d("2026-06-15"));
    check time_cal_add_holiday(c, d("0001-01-01"));
    check time_cal_add_holiday(c, d("9999-12-31"));
    check time_cal_holidays(c) == 5;
    check !time_cal_add_holiday(c, -719163);
    check !time_cal_add_holiday(c, 2932897);
    check time_cal_holidays(c) == 5;
    check !time_cal_is_business(c, d("2026-06-15"));
    check time_cal_is_business(c, d("2026-06-16"));
    check !time_cal_is_business(c, d("0001-01-01"));
    check !time_cal_is_business(c, d("9999-12-31"));
    check time_cal_next_business(c, d("2026-01-01")) == d("2026-01-02");
    check time_cal_next_business(c, d("2026-12-25")) == d("2026-12-28");
}
''')
    o.append('test "load_text: 12 lines with comments, blanks, a duplicate, tabs and CRLF" {')
    o.append('    var c = time_cal_new(96);')
    o.append('    let b = bs("%s");' % esc(TEXT12))
    o.append('    check time_cal_load_text(c, b, 0, bytes_len(b)) == -1;')
    o.append('    check time_cal_holidays(c) == 7;')
    o.append('    check !time_cal_is_business(c, d("2026-02-14"));   // a Saturday anyway')
    o.append('    check !time_cal_is_business(c, d("2026-12-24"));')
    o.append('    check !time_cal_is_business(c, d("2026-05-04"));')
    o.append('    check time_cal_is_business(c, d("2026-05-05"));')
    o.append('    check time_cal_load_text(c, b, 0, bytes_len(b)) == -1;   // loading again changes nothing')
    o.append('    check time_cal_holidays(c) == 7;')
    o.append('}\n')
    o.append('test "load_text: the first bad line is named and nothing after it is loaded" {')
    o.append('    var c = time_cal_new(96);')
    o.append('    let b = bs("%s");' % esc(TEXT_BAD7))
    o.append('    check time_cal_load_text(c, b, 0, bytes_len(b)) == 7;')
    o.append('    check time_cal_holidays(c) == 4;')
    o.append('    check !time_cal_is_business(c, d("2026-12-24"));')
    o.append('    check time_cal_is_business(c, d("2026-12-28"));')
    o.append('    check time_cal_is_business(c, d("2027-01-01"));')
    for idx, (t, line) in enumerate([("2026-01-01\\n2026-1-1\\n", 2), ("x\\n", 1), ("2026-01-01 junk\\n", 1), ("2026-02-30\\n", 1),
                    ("\\n\\n# c\\n2026-01-01\\n20260101\\n", 5), ("2026-01-01\\n0000-01-01\\n", 2), ("2026-01-01\\n10000-01-01\\n", 2),
                    ("2026-01-01\\n#ok\\n  \\n2026-01-02\\n2026-01-03#c\\n", 5), ("2026-01-01T00:00:00Z\\n", 1)]):
        o.append('    var b%d = time_cal_new(96);' % idx)
        o.append('    check time_cal_load_text(b%d, bs("%s"), 0, %d) == %d;' % (idx, t, len(t.replace("\\n", "\n")), line))
    o.append('    // an empty text, a text of only comments, and a range inside a longer buffer')
    o.append('    var e = time_cal_new(96);')
    o.append('    check time_cal_load_text(e, bs(""), 0, 0) == -1;')
    o.append('    check time_cal_load_text(e, bs("# only\\n\\n"), 0, 8) == -1;')
    o.append('    check time_cal_holidays(e) == 0;')
    o.append('    let w = bs("xx2026-01-01\\nyy");')
    o.append('    check time_cal_load_text(e, w, 2, 11) == -1;')
    o.append('    check time_cal_holidays(e) == 1;')
    o.append('    check time_cal_load_text(e, w, 2, 99) == 0;   // a bad range answers line 0')
    o.append('    check time_cal_load_text(e, w, -1, 5) == 0;')
    o.append('    check time_cal_holidays(e) == 1;')
    o.append('}\n')
    o.append('''test "a calendar with no business day, an empty Bytes and big counts do not stop or loop" {
    let c_all2 = time_cal_new(127);
    check !time_cal_ok(c_all2);
    check !time_cal_is_business(c_all2, 0);
    check time_cal_next_business(c_all2, 100) == 100;
    check time_cal_add_business_days(c_all2, 100, 5) == 100;
    check time_cal_add_business_days(c_all2, 100, -5) == 100;
    check time_cal_business_between(c_all2, 0, 1000) == 0;
    let junk = bytes_new(0);
    check !time_cal_ok(junk);
    check !time_cal_is_business(junk, 0);
    check time_cal_next_business(junk, 7) == 7;
    check time_cal_add_business_days(junk, 7, 3) == 7;
    check time_cal_business_between(junk, 0, 10) == 0;
    check time_cal_holidays(junk) == 0;
    var j = bytes_new(0);
    check !time_cal_add_holiday(j, 5);
    check !time_cal_ok(bs("abc"));
    // the walk is bounded by the supported range: a huge count answers the day it started from
    let c = time_cal_new(96);
    check time_cal_add_business_days(c, 0, 4000000) == 0;
    check time_cal_add_business_days(c, 0, -4000000) == 0;
    check time_cal_add_business_days(c, 2932896, 1) == 2932896;
    check time_cal_add_business_days(c, -719162, -1) == -719162;
    check time_cal_add_business_days(c, 5000000, 1) == 5000000;
    check time_cal_business_between(c, -719162, 2932897) == %d;
    check time_cal_business_between(c, 5000000, 5000100) == 0;
}
''' % sum(1 for n in range(-719162, 2932897) if (EPOCH + dt.timedelta(days=n)).isoweekday() < 6))

    o.append('''test "500 generated ranges: business_between and add_business_days equal the plain loops" {
    var x = 344;
    var i = 0;
    var bad_between = 0;
    var bad_add = 0;
    var bad_next = 0;
    var t = 0;
    while t < 3 {
        var c = time_cal_new(96);
        if t == 1 {
            c = time_cal_new(48);
        }
        if t == 2 {
            c = time_cal_new(126);
        }
        // synthetic holidays: every 17th day from 2025-12-01 for 120 days, a few on weekends, kept sorted by the library
        var h = 0;
        while h < 120 {
            discard time_cal_add_holiday(c, d("2025-12-01") + h * 17 % 400);
            h = h + 1;
        }
        i = 0;
        while i < 170 {
            x = next(x);
            let a = d("2026-01-01") + x % 700 - 200;
            x = next(x);
            let span = x % 801 - 400;
            x = next(x);
            let k = x % 81 - 40;
            if time_cal_business_between(c, a, a + span) != loop_between(c, a, a + span) {
                bad_between = bad_between + 1;
            }
            if time_cal_add_business_days(c, a, k) != loop_add(c, a, k) {
                bad_add = bad_add + 1;
            }
            var nb = a;
            while !time_cal_is_business(c, nb) {
                nb = nb + 1;
            }
            if time_cal_next_business(c, a) != nb {
                bad_next = bad_next + 1;
            }
            i = i + 1;
        }
        t = t + 1;
    }
    check bad_between == 0;
    check bad_add == 0;
    check bad_next == 0;
}
''')
    return "\n".join(o)
