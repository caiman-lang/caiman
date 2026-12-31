#!/usr/bin/env python3
"""Lane 066 check C1: tools/caiman/backlog.cm against the oracle tools/backlog.py, byte for byte. Stdlib only.

For every command, on 10 fixture files (tools/caiman/fixtures/backlog_NN.backlog) and on the real BACKLOG.md, the
standard output and the exit status of both tools are compared; for `set` the rewritten BACKLOG.md is compared too.

  python3 tools/caiman/test_backlog_cm.py                 C binary (built with --run-c) on fixtures and the real file
  python3 tools/caiman/test_backlog_cm.py --interp        interpreter, text passed with --inline (no real file is read)
  python3 tools/caiman/test_backlog_cm.py --fixtures-only
Environment: CAIMAN_PROTO overrides prototype/target/release/caiman-proto.
"""
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
PROTO = os.environ.get("CAIMAN_PROTO", os.path.join(REPO, "prototype", "target", "release", "caiman-proto"))
CM = os.path.join(HERE, "backlog.cm")
PY = os.path.join(REPO, "tools", "backlog.py")
EXTS = ("md", "txt", "json", "py", "sh", "rs", "c", "h", "cm", "tsv", "toml")

# commands that need no row id: (label, argv)
READ_CASES = [
    ("list", ["list"]),
    ("list-stream-F", ["list", "--stream", "F"]),
    ("list-stream=O", ["list", "--stream=O"]),
    ("list-cat", ["list", "--cat", "runtime"]),
    ("list-pri-P1", ["list", "--pri", "P1"]),
    ("list-pri-P0-stream-F", ["list", "--pri", "P0", "--stream", "F"]),
    ("list-state-open", ["list", "--state", "open"]),
    ("list-state-Done", ["list", "--state", "Done"]),
    ("list-state-sched", ["list", "--state", "scheduled"]),
    ("list-text", ["list", "--text", "item"]),
    ("list-text-upper", ["list", "--text", "NOTE"]),
    ("list-text-none", ["list", "--text", "zzzzzz-not-there"]),
    ("list-all-filters", ["list", "--stream", "F", "--cat", "language-core", "--pri", "P1", "--state", "open", "--text", "a"]),
    ("next", ["next"]),
    ("next-n3", ["next", "-n", "3"]),
    ("next-n0", ["next", "-n", "0"]),
    ("next-n-2", ["next", "-n", "-2"]),
    ("next-n1000", ["next", "-n", "1000"]),
    ("next-stream-B", ["next", "--stream", "B", "-n", "5"]),
    ("next-stream-F", ["next", "--stream", "F"]),
    ("check", ["check"]),
]
# argument errors: argparse prints to stderr and exits 2; Caiman has no stderr writer, so only the exit status is compared
ERROR_CASES = [
    ("err-no-command", []),
    ("err-bad-command", ["frobnicate"]),
    ("err-bad-stream", ["list", "--stream", "Z"]),
    ("err-bad-cat", ["list", "--cat", "nope"]),
    ("err-bad-pri", ["list", "--pri", "P7"]),
    ("err-bad-n", ["next", "-n", "x"]),
    ("err-extra", ["list", "extra"]),
]


def set_cases(ids):
    a, b, c = ids
    return [
        ("set-pri", ["set", a, "Pri", "P3"]),
        ("set-pri-lower-field", ["set", a, "pri", " P0 "]),
        ("set-stream", ["set", b, "Stream", "O"]),
        ("set-category", ["set", b, "Category", "testing"]),
        ("set-note", ["set", c, "Note", "a new note"]),
        ("set-note-empty", ["set", c, "Note", ""]),
        ("set-state-open", ["set", a, "State", "open"]),
        ("set-state-done", ["set", a, "State", "done"]),
        ("set-state-rejected", ["set", b, "state", "rejected"]),
        ("set-state-parked-no-note", ["set", a, "State", "parked"]),
        ("set-state-scheduled-ok", ["set", a, "State", "scheduled in lane 050"]),
        ("set-state-scheduled-missing", ["set", a, "State", "scheduled in lane 999"]),
        ("set-state-scheduled-bad", ["set", a, "State", "scheduled in lane 50"]),
        ("set-state-bad", ["set", a, "State", "Open"]),
        ("set-state-quote", ["set", a, "State", "it's"]),
        ("set-note-bar", ["set", a, "Note", "a | b"]),
        ("set-note-newline", ["set", a, "Note", "a\nb"]),
        ("set-bad-stream", ["set", a, "Stream", "Z"]),
        ("set-bad-category", ["set", a, "Category", "made-up"]),
        ("set-bad-pri", ["set", a, "Pri", "P9"]),
        ("set-fixed-id", ["set", a, "ID", "B-999"]),
        ("set-fixed-item", ["set", a, "Item", "new"]),
        ("set-fixed-severity", ["set", a, "severity", "low"]),
        ("set-bad-field", ["set", a, "Colour", "red"]),
        ("set-no-such-id", ["set", "B-99999", "Pri", "P1"]),
        ("set-id-text", ["set", "nope", "Pri", "P1"]),
    ]


def all_files(root):
    out = []
    for d, ds, fs in os.walk(root):
        ds[:] = [x for x in ds if x not in (".git", "target", "scratch")]
        for f in fs:
            if f.rsplit(".", 1)[-1] in EXTS or "HANDOFF" in f or f.endswith(".md"):
                out.append(os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/"))
    return out


def run(argv, cwd=None):
    r = subprocess.run(argv, capture_output=True, cwd=cwd)
    return r.returncode, r.stdout


def make_tree(backlog_bytes, real):
    """A scratch root: its BACKLOG.md, a few lane files, and (real tree) links to everything the sources name."""
    root = tempfile.mkdtemp(prefix="bl066_")
    os.makedirs(os.path.join(root, "lanes", "done"))
    os.makedirs(os.path.join(root, "lanes", "queue"))
    for f in ("lanes/done/001-HANDOFF.md", "lanes/queue/050-runtime.md"):
        open(os.path.join(root, f), "w").close()
    if real:
        for e in os.listdir(REPO):
            if e in (".git", "BACKLOG.md", "scratch"):
                continue
            try:
                os.symlink(os.path.join(REPO, e), os.path.join(root, e)) if not os.path.exists(os.path.join(root, e)) else None
            except OSError:
                pass
        # lanes/ is real in the repo: use its files, not the two empty ones
        shutil.rmtree(os.path.join(root, "lanes"), ignore_errors=True)
        os.symlink(os.path.join(REPO, "lanes"), os.path.join(root, "lanes"))
    with open(os.path.join(root, "BACKLOG.md"), "wb") as fh:
        fh.write(backlog_bytes)
    return root


def chunks(data, limit=90000):
    """Split data into pieces of at most limit bytes, each cut after a newline."""
    out = []
    i = 0
    while i < len(data):
        j = min(len(data), i + limit)
        if j < len(data):
            k = data.rfind(b"\n", i, j)
            j = k + 1 if k > i else j
        out.append(data[i:j])
        i = j
    return out


class Runner:
    def __init__(self, interp, binary):
        self.interp = interp
        self.binary = binary
        self.fails = 0
        self.n = 0

    def cm_cmd(self, root, files, text, argv):
        if not self.interp:
            return [self.binary, "--root", root, "--files", files] + argv
        parts = chunks(text)
        listing = "\n".join(all_files(REPO if os.path.islink(os.path.join(root, "lanes")) else root))
        # One argument may not exceed 128 KiB (Linux MAX_ARG_STRLEN) and the real listing is larger (lane 163): the listing
        # goes in pieces cut after a newline, one `--files-text` each, which backlog.cm joins back into the same text.
        files = []
        for p in chunks(listing.encode("utf-8", "surrogateescape")) or [b""]:
            files += ["--files-text", p.decode("utf-8", "surrogateescape")]
        return [PROTO, CM, "--root", root] + files + ["--inline", str(len(parts))] + [p.decode("utf-8", "surrogateescape") for p in parts] + argv

    def case(self, label, text, argv, real, exit_only=False, readonly_root=None):
        self.n += 1
        # two scratch roots (same content) so that the set of one tool does not disturb the other
        r1 = readonly_root or make_tree(text, real)
        r2 = readonly_root or make_tree(text, real)
        try:
            listing = os.path.join(tempfile.gettempdir(), "bl066_files_%d.txt" % os.getpid())
            with open(listing, "w") as fh:
                fh.write("\n".join(all_files(REPO if real else r2)))
            pcode, pout = run([sys.executable, PY, "--root", r1] + argv)
            ccode, cout = run(self.cm_cmd(r2, listing, text, argv))
            msg = None
            if exit_only:
                if ccode != pcode:
                    msg = "exit %d vs %d" % (ccode, pcode)
            else:
                if self.interp and argv and argv[0] == "set" and ccode == 0:
                    # inline mode prints the new file after the message line
                    head, _, rest = cout.partition(b"\n")
                    new = rest[:-1] if rest.endswith(b"\n") else rest
                    cout = head + b"\n"
                    with open(os.path.join(r2, "BACKLOG.md"), "wb") as fh:
                        fh.write(new)
                if ccode != pcode:
                    msg = "exit %d vs %d" % (ccode, pcode)
                elif cout != pout:
                    msg = "stdout differs"
                elif argv and argv[0] == "set" and readonly_root is None:
                    if open(os.path.join(r1, "BACKLOG.md"), "rb").read() != open(os.path.join(r2, "BACKLOG.md"), "rb").read():
                        msg = "rewritten BACKLOG.md differs"
            if msg:
                self.fails += 1
                print("FAIL %s: %s" % (label, msg))
                print("  python : rc=%d %r" % (pcode, pout[:300]))
                print("  caiman : rc=%d %r" % (ccode, cout[:300]))
        finally:
            if readonly_root is None:
                shutil.rmtree(r1, ignore_errors=True)
                shutil.rmtree(r2, ignore_errors=True)


def first_ids(text):
    ids = []
    for ln in text.decode("utf-8", "replace").splitlines():
        if ln.startswith("| B-"):
            ids.append(ln.split("|")[1].strip())
    return ids


def main(argv):
    interp = "--interp" in argv
    fixtures_only = "--fixtures-only" in argv
    binary = os.path.join(REPO, "scratch", "run_c", "backlog")
    if not interp:
        # builds scratch/run_c/backlog (exit 2: no command); --run-c keeps its files only when asked (B-734)
        env = dict(os.environ, CAIMAN_SCRATCH=os.path.join(REPO, "scratch", "run_c"), CAIMAN_KEEP_C="1")
        subprocess.run([PROTO, "--run-c", CM], capture_output=True, env=env)
    run_ = Runner(interp, binary)
    fdir = os.path.join(HERE, "fixtures")
    for name in sorted(os.listdir(fdir)):
        text = open(os.path.join(fdir, name), "rb").read()
        if name == "backlog_08.backlog":
            text = text.replace(b"\n", b"\r\n")  # git stores LF: the CRLF variant is made here
        ids = first_ids(text) or ["B-001"]
        trio = (ids[0], ids[min(1, len(ids) - 1)], ids[-1])
        for label, a in READ_CASES + set_cases(trio):
            run_.case("%s %s" % (name, label), text, a, False)
        for label, a in ERROR_CASES:
            run_.case("%s %s" % (name, label), text, a, False, exit_only=True)
    if not fixtures_only:
        real = open(os.path.join(REPO, "BACKLOG.md"), "rb").read()
        ids = first_ids(real)
        trio = (ids[11], ids[200], ids[-1])
        # the real file with every source in place: read-only commands run on the repository itself
        for label, a in READ_CASES:
            run_.case("real " + label, real, a, True)
        for label, a in set_cases(trio):
            run_.case("real " + label, real, a, True)
        for label, a in ERROR_CASES[:3]:
            run_.case("real " + label, real, a, True, exit_only=True)
    print("%d cases, %d failed (%s)" % (run_.n, run_.fails, "interpreter" if interp else "C via gcc"))
    return 1 if run_.fails else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
