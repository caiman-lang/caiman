#!/usr/bin/env python3
"""Unit test for tools/changelog.py on a small temporary git repository. Run: python3 tools/test_changelog.py"""
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import changelog  # noqa: E402

ENV = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t",
           GIT_AUTHOR_DATE="2026-10-01T12:00:00", GIT_COMMITTER_DATE="2026-10-01T12:00:00",
           GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")


class Fixture:
    def __init__(self, root):
        self.root = root
        self.git("init", "-q", "-b", "main")

    def git(self, *a):
        return subprocess.run(["git", "-C", self.root, *a], check=True, capture_output=True, text=True, env=ENV).stdout

    def write(self, path, text, append=False):
        full = os.path.join(self.root, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "a" if append else "w", encoding="utf-8") as fh:
            fh.write(text)

    def commit(self, msg, *paths):
        self.git("add", *paths)
        self.git("commit", "-q", "-m", msg)


def build_repo(root):
    f = Fixture(root)
    f.write("DECISIONS.md", "## Architect decisions, round 20\n- **20.1 First rule.**\n")
    f.write("BACKLOG.md", "| B-001 | one | s | low | open | F | x | P2 | 000 |\n")
    f.commit("docs: start", "DECISIONS.md", "BACKLOG.md")
    f.git("checkout", "-q", "-b", "lane/001")
    f.write("lanes/done/001-HANDOFF.md", "# Lane 001 HANDOFF: widget parser, branch lane/001\n")
    f.write("lanes/done/001a-VALIDATION.md", "# v\n\n**allMet: true** (no blocking items)\n")
    f.write("DECISIONS.md", "- **20.2 Second rule.**\n", append=True)
    f.write("BACKLOG.md", "".join("| B-%03d | n | s | low | open | F | x | P2 | 001 |\n" % i for i in (2, 3, 4)), append=True)
    f.write("src.txt", "a\n")
    f.commit("feat: widget parser", "lanes/done/001-HANDOFF.md", "lanes/done/001a-VALIDATION.md", "DECISIONS.md", "BACKLOG.md", "src.txt")
    f.write("src.txt", "b\n")
    f.commit("fix: widget off by one", "src.txt")
    f.git("checkout", "-q", "main")
    f.git("merge", "-q", "--no-ff", "lane/001", "-m",
          "merge: train T1 widgets (lane 001; validator allMet 001a; fast gate PASS)\n\nProtected paths allowed: tools/gate.sh, src.txt")
    f.git("checkout", "-q", "-b", "lane/002")
    f.write("two.txt", "x\n")
    f.commit("docs: lane two", "two.txt")
    f.git("checkout", "-q", "main")
    f.git("merge", "-q", "--no-ff", "lane/002", "-m", "merge: lane 002 gadget docs (validator allMet)")
    f.write("direct.txt", "d\n")
    f.commit("fix: direct fix on main", "direct.txt")
    f.write("direct2.txt", "d\n")
    f.commit("docs: direct note", "direct2.txt")
    return f


class ChangelogTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.f = build_repo(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def text(self, **kw):
        return changelog.build(self.tmp.name, **kw)

    def test_entries_newest_first_with_header(self):
        t = self.text()
        self.assertIn("## Unversioned (pre-0.1, no tags yet)", t)
        self.assertLess(t.index("### Lane 002"), t.index("### Train T1"))
        self.assertLess(t.index("### Unreleased"), t.index("### Lane 002"))

    def test_train_fields(self):
        t = self.text()
        self.assertIn("### Train T1: widgets - 2026-10-01", t)
        self.assertIn("  - 001: widget parser", t)
        self.assertIn("- Decisions added: 20.2", t)
        self.assertIn("- Backlog added: B-002..B-004 (3)", t)
        self.assertIn("001a-VALIDATION.md allMet true", t)
        self.assertIn("- Gate: fast gate PASS", t)
        self.assertIn("- Protected paths allowed: tools/gate.sh, src.txt", t)
        self.assertIn("- Added (1):\n  - feat: widget parser", t)
        self.assertIn("- Fixed (1):\n  - fix: widget off by one", t)

    def test_lane_entry_and_unreleased(self):
        t = self.text()
        self.assertIn("### Lane 002: gadget docs", t)
        self.assertIn("- Validator: merge message: validator allMet", t)
        self.assertIn("- 2 commits on main after the last merge (docs 1, fix 1)", t)
        self.assertIn("  - fix: direct fix on main", t)

    def test_direct_commits_attach_to_older_merge(self):
        self.f.git("checkout", "-q", "-b", "lane/003")
        self.f.write("three.txt", "x\n")
        self.f.commit("feat: three", "three.txt")
        self.f.git("checkout", "-q", "main")
        self.f.git("merge", "-q", "--no-ff", "lane/003", "-m", "merge: lane 003 third")
        t = self.text()
        self.assertIn("### Lane 003: third", t)
        self.assertIn("- Nothing since the last merge.", t)
        self.assertIn("- Direct commits after this merge: 2 (docs 1, fix 1)", t)

    def merge_decisions(self, branch, text, subject):
        """Merge a lane branch that appends `text` to DECISIONS.md; return the text of the log."""
        self.f.git("checkout", "-q", "-b", branch)
        self.f.write("DECISIONS.md", text, append=True)
        self.f.commit("docs: decisions", "DECISIONS.md")
        self.f.git("checkout", "-q", "main")
        self.f.git("merge", "-q", "--no-ff", branch, "-m", subject)
        return self.text()

    def test_decisions_added_long_titles_suffix_and_bare_id(self):
        """B-1059: every header the index lists is listed; the 140 character limit of the old pattern dropped long titles."""
        long_title = "Long ruling " + "word " * 70          # about 350 characters
        paren_title = "Ruling with a parenthesis " + "more " * 40 + "(and an aside) end."
        text = ("- **20.3 " + long_title.strip() + ".** Body one.\n"
                "- **20.4 (train T9) " + paren_title + "** Body two.\n"
                "- **20.5b Suffixed rule.** Body three.\n"
                "**20.6** A paragraph that starts with a bare bold id.\n")
        self.assertGreater(len(long_title), 300)
        t = self.merge_decisions("lane/003", text, "merge: train T3 decisions (lane 003)")
        entry = t[t.index("### Train T3"):]
        entry = entry[:entry.index("\n### ")] if "\n### " in entry else entry
        self.assertIn("- Decisions added: 20.3, 20.4, 20.5b, 20.6\n", entry)

    def test_merge_that_adds_no_decision_has_no_line(self):
        t = self.merge_decisions("lane/003", "plain prose, no decision header\n", "merge: train T3 prose (lane 003)")
        entry = t[t.index("### Train T3"):]
        entry = entry[:entry.index("\n### ")] if "\n### " in entry else entry
        self.assertNotIn("Decisions added", entry)

    def test_bold_prose_like_version_or_multiplier_is_not_decision_id(self):
        """B-1639: bold prose mid-line like **1.5 times faster** is not a decision id."""
        text = ("- **20.3 Real decision.** The path is **1.5 times faster** and **2.0x smaller** in prose.\n"
                "Prose with **3.14 ratio** inside a sentence.\n")
        t = self.merge_decisions("lane/003", text, "merge: train T3 prose numbers (lane 003)")
        entry = entry_of(t, "### Train T3")
        self.assertIn("- Decisions added: 20.3\n", entry)
        self.assertNotIn("1.5", entry)
        self.assertNotIn("3.14", entry)

    def test_header_over_400_chars_or_with_star_is_reported(self):
        """B-1641: headers over MAXMATCH (400) chars or containing '*' in the title are reported, not silently dropped."""
        import contextlib
        import io
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import decisions_index  # noqa: E402

        over400 = "Long header " + "word " * 85  # > 400 chars
        text = ("- **20.7 " + over400.strip() + "** Body.\n"
                "- **20.8 Title with a * star inside.** Body.\n")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            t = self.merge_decisions("lane/003", text, "merge: train T3 long star (lane 003)")
        # Either listed in Decisions added or reported on stderr (never silently dropped)
        reported = err.getvalue()
        entry = entry_of(t, "### Train T3")
        self.assertTrue("20.7" in entry or "20.7" in reported, f"20.7 silently dropped: entry={entry!r} stderr={reported!r}")
        self.assertTrue("20.8" in entry or "20.8" in reported, f"20.8 silently dropped: entry={entry!r} stderr={reported!r}")

        # decisions_index.py must also report them on stderr (not silently drop)
        src_lines = ["## Architect decisions, round 20 (2026-10-10)", *text.splitlines()]
        idx_err = io.StringIO()
        with contextlib.redirect_stderr(idx_err):
            idx_out = "\n".join(decisions_index.build(src_lines))
        self.assertTrue("20.7" in idx_out or "20.7" in idx_err.getvalue(), f"index silently dropped 20.7: stderr={idx_err.getvalue()!r}")
        self.assertTrue("20.8" in idx_out or "20.8" in idx_err.getvalue(), f"index silently dropped 20.8: stderr={idx_err.getvalue()!r}")

    def test_plus_separated_trains_lists_both_trains(self):
        """B-1972: subject `merge: trains T56+T57` lists both trains."""
        self.assertEqual(changelog.split_title("merge: trains T56+T57"), ("Trains T56 and T57", True))
        self.f.git("checkout", "-q", "-b", "lane/008")
        self.f.write("lanes/done/008-HANDOFF.md", "# Lane 008 HANDOFF: alpha, branch lane/008\n")
        self.f.write("lanes/done/009-HANDOFF.md", "# Lane 009 HANDOFF: beta, branch lane/009\n")
        self.f.commit("docs: lanes 008 and 009", "lanes/done/008-HANDOFF.md", "lanes/done/009-HANDOFF.md")
        self.f.git("checkout", "-q", "main")
        self.f.git("merge", "-q", "--no-ff", "lane/008", "-m", "merge: trains T56+T57 (lanes 008, 009)")
        t = self.text()
        e = entry_of(t, "### Trains T56 and T57")
        self.assertIn("008: alpha", e)
        self.assertIn("009: beta", e)

    def test_collapse_and_deterministic(self):
        t = self.text(max_entries=1)
        self.assertIn("### Earlier history - ", t)
        self.assertNotIn("### Train T1", t)
        self.assertEqual(t, self.text(max_entries=1))

    def test_check_and_write_modes(self):
        script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "changelog.py")
        run = lambda *a: subprocess.run([sys.executable, script, "--root", self.tmp.name, *a], capture_output=True, text=True)
        self.assertEqual(run("--check").returncode, 1)
        self.assertEqual(run("--write").returncode, 0)
        self.assertEqual(run("--check").returncode, 0)
        # committing only CHANGELOG.md must not make it stale
        self.f.commit("docs: regenerate CHANGELOG.md", "CHANGELOG.md")
        self.assertEqual(run("--check").returncode, 0)
        self.f.write("more.txt", "m\n")
        self.f.commit("feat: more", "more.txt")
        self.assertEqual(run("--check").returncode, 1)


def entry_of(text, heading):
    """The entry whose heading line starts with `heading`, up to the next heading."""
    i = text.index(heading)
    j = text.find("\n### ", i)
    return text[i:j] if j >= 0 else text[i:]


class CombinedMergeTest(unittest.TestCase):
    """B-1967: a merge of several trains (`merge: trains T2 and T3 ...`) is one train entry. One shared fixture: base repository,
    then combined merges, three subjects that are not entries, one more combined merge and a direct commit on top."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.f = f = build_repo(cls.tmp.name)

        def merge(branch, subject, lane=None):
            f.git("checkout", "-q", "-b", branch)
            for n in (lane or []):
                f.write("lanes/done/%s-HANDOFF.md" % n, "# Lane %s HANDOFF: thing %s, branch lane/%s\n" % (n, n, n))
            f.write(branch.replace("/", "_") + ".txt", "x\n")
            f.commit("docs: " + branch, ".")
            f.git("checkout", "-q", "main")
            f.git("merge", "-q", "--no-ff", branch, "-m", subject)

        merge("lane/003", "merge: trains T2 and T3 gizmos (lane 003; validator allMet 003a)", ["003"])
        merge("lane/004", "merge: trains T4, T5 and T6 (lanes 004, 005)", ["004", "005"])
        merge("n/1", "merge: trainsX T9 not an entry")
        merge("n/2", "merge: train")
        merge("n/3", "merge: trains")
        merge("lane/007", "merge: trains T7, T8, and T9 oxford (lane 007)", ["007"])
        f.write("after.txt", "a\n")
        f.commit("docs: after the last combined merge", "after.txt")
        cls.text = changelog.build(cls.tmp.name)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_two_trains_with_lane_list(self):
        e = entry_of(self.text, "### Trains T2 and T3: gizmos - ")
        self.assertIn("- Lanes (1):\n  - 003: thing 003\n", e)

    def test_three_trains_with_and_without_oxford_comma(self):
        e = entry_of(self.text, "### Trains T4, T5 and T6 - ")
        self.assertIn("- Lanes (2):\n  - 004: thing 004\n  - 005: thing 005\n", e)
        e = entry_of(self.text, "### Trains T7, T8 and T9: oxford - ")
        self.assertIn("- Lanes (1):\n  - 007: thing 007\n", e)

    def test_direct_commits_attach_to_the_combined_merge(self):
        # the newest entry is a combined merge: the commit made after it is unreleased, not a direct commit of an older entry
        self.assertIn("### Unreleased\n\n- 1 commits on main after the last merge (docs 1)", self.text)
        self.assertNotIn("Direct commits", entry_of(self.text, "### Trains T7, T8 and T9"))
        # the three subjects that are not entries are direct commits of the combined merge below them, merges counted as such
        self.assertIn("- Direct commits after this merge: 3 (merge 3)", entry_of(self.text, "### Trains T4, T5 and T6"))
        # the older entry does not count the combined merge commit as a direct commit
        self.assertIn("- Direct commits after this merge: 2 (docs 1, fix 1)", entry_of(self.text, "### Lane 002"))

    def test_other_subjects_are_not_entries_and_old_forms_unchanged(self):
        headings = [l for l in self.text.split("\n") if l.startswith("### ")]
        self.assertEqual([h.split(" - ")[0] for h in headings],
                         ["### Unreleased", "### Trains T7, T8 and T9: oxford", "### Trains T4, T5 and T6",
                          "### Trains T2 and T3: gizmos", "### Lane 002: gadget docs", "### Train T1: widgets"])
        self.assertNotIn("trainsX", "\n".join(headings))


class PullRequestMergeTest(unittest.TestCase):
    """GitHub PR merges are entries (main moves by PR since 2026-11-29); a PR that only regenerates CHANGELOG.md is not, so the file stays current."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.f = f = build_repo(cls.tmp.name)
        for branch, path, title in (("lane/804-trailers", "t804.txt", "V5: commit trailers"),
                                    ("integrate/local-main", "tint.txt", "Local main: lanes 801 and 802")):
            f.git("checkout", "-q", "-b", branch)
            f.write(path, "x\n")
            f.commit("feat: " + path, path)
            f.git("checkout", "-q", "main")
            n = 4 if branch.startswith("lane/") else 5
            f.git("merge", "-q", "--no-ff", branch, "-m", "Merge pull request #%d from owner/%s\n\n%s" % (n, branch, title))
        with open(os.path.join(cls.tmp.name, changelog.OUT), "w", encoding="utf-8") as fh:
            fh.write(changelog.build(cls.tmp.name))
        f.git("checkout", "-q", "-b", "docs/changelog")
        f.commit("docs: CHANGELOG.md after PR 4 and PR 5", changelog.OUT)
        f.git("checkout", "-q", "main")
        f.git("merge", "-q", "--no-ff", "docs/changelog", "-m", "Merge pull request #6 from owner/docs/changelog\n\ndocs: CHANGELOG.md after PR 4 and PR 5")
        cls.text = changelog.build(cls.tmp.name)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_pr_merges_are_entries(self):
        headings = [l.split(" - ")[0] for l in self.text.split("\n") if l.startswith("### ")]
        self.assertEqual(headings[:3], ["### Unreleased", "### PR #5: Local main: lanes 801 and 802", "### PR #4: V5: commit trailers (lane 804)"])
        self.assertIn("### Unreleased\n\n- Nothing since the last merge.", self.text)

    def test_changelog_only_pr_is_not_an_entry_and_file_stays_current(self):
        self.assertNotIn("PR #6", self.text)
        with open(os.path.join(self.tmp.name, changelog.OUT), encoding="utf-8") as fh:
            self.assertEqual(fh.read(), self.text)

    def test_other_merge_subjects_unchanged(self):
        self.assertEqual(changelog.pr_subject("merge: lane 002 x", ""), "merge: lane 002 x")
        self.assertEqual(changelog.pr_subject("Merge pull request #1 from o/lanes/queue/812-mac", "fix: mac (lane 812)"), "merge: PR #1 fix: mac (lane 812)")
        self.assertEqual(changelog.pr_subject("Merge pull request #3 from o/lane/851-audit", "feat: audit"), "merge: PR #3 feat: audit (lane 851)")


if __name__ == "__main__":
    unittest.main()
