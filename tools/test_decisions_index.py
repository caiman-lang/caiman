#!/usr/bin/env python3
"""Tests of tools/decisions_index.py: long bold titles (B-731) are indexed once and cut at a word boundary.

Planted defects: a patched match limit (MAXMATCH back to 140) and a removed cut (MAXTITLE unbounded)
must each make the long-title checks fail; the unpatched code must pass them.
"""
import os
import re
import sys
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)
import decisions_index as di  # noqa: E402

LONG_ID = "115.900"
SHORT_ID = "115.901"
LABEL_ID = "115.902"
# 44 words of 6 characters plus a space: 307 characters, inside the 400 cap and over the 140 print cap.
LONG_TITLE = " ".join("word%02d" % i for i in range(1, 45))


def fixture(*paragraphs):
    return ["## Architect decisions, round 115 (fixture)", ""] + list(paragraphs)


def indexed_lines(src_lines):
    return di.build(src_lines)


def entry_lines(out, dec_id):
    prefix = "- " + dec_id + " "
    return [line for line in out if line.startswith(prefix)]


def check_long_title_indexed():
    src = fixture("**%s %s** (T1) body text." % (LONG_ID, LONG_TITLE))
    found = entry_lines(indexed_lines(src), LONG_ID)
    assert len(found) == 1, "long title entry count: %d (want 1)" % len(found)


def check_line_length(limit=200):
    src = fixture("**%s %s** (T1) body text." % (LONG_ID, LONG_TITLE))
    for line in indexed_lines(src):
        assert len(line) <= limit, "line over %d characters: %d" % (limit, len(line))


class ShortFunctionTests(unittest.TestCase):
    def test_short_title_unchanged(self):
        self.assertEqual(di.short("Short title here."), "Short title here")

    def test_title_over_cap_is_cut(self):
        title = "a" * 139 + " bc"  # 142 characters: over the 140 print cap, so it is cut at the space
        self.assertEqual(di.short(title), "a" * 139 + " ...")

    def test_no_space_hard_cut(self):
        out = di.short("x" * 200)
        self.assertEqual(out, "x" * di.MAXTITLE + " ...")

    def test_cut_is_at_word_boundary(self):
        out = di.short(LONG_TITLE)
        self.assertTrue(out.endswith(" ..."), out)
        core = out[:-4]
        self.assertLessEqual(len(core), di.MAXTITLE)
        self.assertTrue(LONG_TITLE.startswith(core), "cut is not a prefix of the title")
        self.assertEqual(LONG_TITLE[len(core)], " ", "cut splits a word")


class BuildTests(unittest.TestCase):
    def test_short_title_regression(self):
        src = fixture("**%s Short title here** (T1) body." % SHORT_ID)
        self.assertEqual(entry_lines(indexed_lines(src), SHORT_ID), ["- 115.901 Short title here"])

    def test_label_group_still_parses(self):
        src = fixture("**%s (lane 9) Labelled title.** body." % LABEL_ID)
        self.assertEqual(entry_lines(indexed_lines(src), LABEL_ID), ["- 115.902 Labelled title"])

    def test_long_title_indexed_once(self):
        src = fixture("**%s %s** (T1) body text." % (LONG_ID, LONG_TITLE))
        found = entry_lines(indexed_lines(src), LONG_ID)
        self.assertEqual(len(found), 1)
        printed = found[0][len("- " + LONG_ID + " "):]
        self.assertTrue(printed.endswith(" ..."))
        self.assertLessEqual(len(printed) - 4, di.MAXTITLE)

    def test_long_title_line_length(self):
        check_line_length()

    def test_long_title_cut_at_word_boundary(self):
        src = fixture("**%s %s** (T1) body text." % (LONG_ID, LONG_TITLE))
        found = entry_lines(indexed_lines(src), LONG_ID)[0]
        printed = found[len("- " + LONG_ID + " "):-4]
        self.assertTrue(LONG_TITLE.startswith(printed))
        self.assertEqual(LONG_TITLE[len(printed)], " ")

    def test_unpatched_code_passes_planted_checks(self):
        check_long_title_indexed()
        check_line_length()

    def test_planted_match_limit_is_caught(self):
        # MAXMATCH back to 140: the 307-character title never matches, so 0 entries and the check fails.
        with mock.patch.object(di, "MAXMATCH", 140):
            with self.assertRaises(AssertionError):
                check_long_title_indexed()

    def test_planted_missing_cut_is_caught(self):
        # Cut removed (MAXTITLE unbounded): the 307-character title prints over 200 characters.
        with mock.patch.object(di, "MAXTITLE", 10 ** 6):
            with self.assertRaises(AssertionError):
                check_line_length()


class RealFileTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        path = os.path.join(ROOT, "DECISIONS.md")
        if not os.path.exists(path):
            raise unittest.SkipTest("DECISIONS.md is absent")
        with open(path, encoding="utf-8") as f:
            cls.src = f.read().split("\n")
        cls.out = di.build(cls.src)

    def test_no_line_over_200(self):
        long_lines = [line for line in self.out if len(line) > 200]
        self.assertEqual(long_lines, [])

    def test_round_20_plus_ids_appear_once(self):
        # Every bold id at the start of a paragraph in round 20 or later appears exactly once in the index.
        wanted = []
        cur = None
        for line in self.src:
            m = re.match(r"^## Architect decisions, round (\d+)", line)
            if m:
                cur = int(m.group(1))
                continue
            if line.startswith("## "):
                cur = None
                continue
            m = re.match(r"^\*\*(\d+)\.(\d+)", line)
            if m and cur is not None and cur >= 20 and int(m.group(1)) >= 20:
                wanted.append(m.group(1) + "." + m.group(2))
        counts = {}
        for line in self.out:
            m = re.match(r"^- (\d+\.\d+) ", line)
            if m:
                counts[m.group(1)] = counts.get(m.group(1), 0) + 1
        missing = sorted({w for w in wanted if counts.get(w, 0) == 0})
        self.assertEqual(missing, [], "round 20+ ids missing from the index")
        # One line per paragraph: an id is never indexed more often than it is written in bold in the source.
        text = "\n".join(self.src)
        for dec_id, n in counts.items():
            bold = len(re.findall(r"\*\*" + re.escape(dec_id) + r"(?![0-9])", text))
            self.assertLessEqual(n, bold, "id %s indexed %d times, bold %d times" % (dec_id, n, bold))


if __name__ == "__main__":
    unittest.main(verbosity=1)
