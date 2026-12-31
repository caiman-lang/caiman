#!/usr/bin/env python3
"""Fetch the pinned source of a system under study into the mechanism cache, then neutralise it. stdlib only.

PIPELINE_OPERATING_MODEL section 6.3: fetching is a tool run by the operator, not an agent. The rules are the ones of the former fetch agent
in mechanism-recover.js, enforced in code:

usage: fetch_source.py <url> <ref> <dest>
  <url>   https://{github.com,gitlab.com,codeberg.org}/<owner>/<repo>[.git]      -> git clone --depth 1 --branch <ref>
          https://{downloads,archive,dlcdn}.apache.org/<path>.tar.gz|.tgz         -> download + safe tar extraction (<ref> must be -)
  <ref>   a branch or tag name matching ^[A-Za-z0-9._/-]{1,100}$, not starting with -, no ..   (- for an archive)
  <dest>  must be exactly ~/.cache/caiman/mechanisms/<slug>/src with <slug> matching ^[a-z0-9][a-z0-9-]{1,60}$; it must not exist or be empty
prints JSON {ok, path, listing, kind, url, ref, commit, files, bytes}; exit 0 ok, 1 refused or failed (one line on stderr), 2 usage.
git runs with an empty environment (PATH and a temporary HOME only), GIT_CONFIG_NOSYSTEM=1, GIT_CONFIG_GLOBAL=/dev/null,
`-c core.fsmonitor= -c core.hooksPath=/dev/null -c protocol.file.allow=never -c init.templateDir=`, only the https protocol, core.symlinks=false and no terminal prompt.
Then the tree is neutralised: .git removed (file or directory, at any depth), every symlink and special file deleted, CLAUDE.md, AGENTS.md, GEMINI.md, .mcp.json,
.claude, .cursor (and .cursorrules, .windsurfrules, .clinerules) deleted at any depth, executable bits cleared. The tree is built in a sibling temporary
directory and renamed into place, so a failed fetch leaves nothing at <dest>. Size cap: 1 GB downloaded, 1 GB unpacked, 200000 files.
"""
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request

GIT_HOST = re.compile(r"^https://(github\.com|gitlab\.com|codeberg\.org)/[A-Za-z0-9._-]{1,100}/[A-Za-z0-9._-]{1,100}(\.git)?/?$")
ARCHIVE_URL = re.compile(r"^https://(downloads\.apache\.org|archive\.apache\.org|dlcdn\.apache\.org)/[A-Za-z0-9._/-]{1,300}\.(tar\.gz|tgz)$")
REF_RE = re.compile(r"^[A-Za-z0-9._/-]{1,100}$")
SLUG_RE = re.compile(r"^[a-z0-9][a-z0-9-]{1,60}$")
MAX_BYTES = 1_000_000_000
MAX_FILES = 200_000
DROP_NAMES = {"claude.md", "agents.md", "gemini.md", ".mcp.json", ".claude", ".cursor", ".cursorrules", ".windsurfrules", ".clinerules", ".git"}
CACHE_ROOT = os.path.join(os.path.expanduser("~"), ".cache", "caiman", "mechanisms")


class Refuse(Exception):
    pass


def check_url(url):
    if not isinstance(url, str) or ".." in url:
        raise Refuse("url is not an allowed https URL")
    if GIT_HOST.fullmatch(url):
        return "git"
    if ARCHIVE_URL.fullmatch(url):
        return "archive"
    raise Refuse("url is not an allowed https URL (github.com, gitlab.com, codeberg.org repo; downloads/archive/dlcdn.apache.org .tar.gz/.tgz)")


def check_ref(kind, ref):
    if kind == "archive":
        if ref != "-":
            raise Refuse("an archive has no ref: pass - as the ref")
        return
    if not isinstance(ref, str) or not REF_RE.fullmatch(ref) or ref.startswith("-") or ".." in ref or ref.endswith(".lock") or ref.startswith("/") or ref.endswith("/"):
        raise Refuse("ref must match ^[A-Za-z0-9._/-]{1,100}$, not start with a dash, no .., no trailing .lock or slash")


def check_dest(dest, cache_root=None):
    """dest must be exactly <cache root>/<slug>/src; no symlink on the way; empty or absent. Returns the absolute path."""
    root = os.path.abspath(cache_root or CACHE_ROOT)
    d = os.path.abspath(dest)
    rel = os.path.relpath(d, root)
    parts = rel.split(os.sep)
    if len(parts) != 2 or parts[1] != "src" or not SLUG_RE.fullmatch(parts[0]) or d != os.path.join(root, parts[0], "src"):
        raise Refuse("dest must be exactly %s/<slug>/src (slug ^[a-z0-9][a-z0-9-]{1,60}$)" % root)
    cur = os.path.abspath(os.sep)
    for part in d.strip(os.sep).split(os.sep):
        cur = os.path.join(cur, part)
        if os.path.islink(cur):
            raise Refuse("%s is a symlink" % cur)
    if os.path.exists(d) and (not os.path.isdir(d) or os.listdir(d)):
        raise Refuse("%s exists and is not empty (remove it first, deliberately)" % d)
    return d


def git_env(home, protocols="https"):
    return {"PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"), "HOME": home, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_TERMINAL_PROMPT": "0", "GIT_ALLOW_PROTOCOL": protocols, "LC_ALL": "C"}


GIT_CFG = ["-c", "core.fsmonitor=", "-c", "core.hooksPath=/dev/null", "-c", "protocol.file.allow=never", "-c", "init.templateDir=", "-c", "protocol.allow=never",
           "-c", "protocol.https.allow=always", "-c", "core.symlinks=false", "-c", "core.protectNTFS=true", "-c", "core.protectHFS=true", "-c", "gc.auto=0"]


def clone_argv(url, ref, dest, extra_cfg=()):
    return ["git", *GIT_CFG, *extra_cfg, "clone", "--quiet", "--depth", "1", "--branch", ref, "--single-branch", "--no-tags", "--no-recurse-submodules",
            "--template=", "--", url, dest]


def run_clone(url, ref, dest, extra_cfg=(), protocols="https"):
    with tempfile.TemporaryDirectory(prefix="fetch-home.") as home:
        p = subprocess.run(clone_argv(url, ref, dest, extra_cfg), env=git_env(home, protocols), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=900)
        if p.returncode != 0:
            raise Refuse("git clone failed: %s" % p.stderr.decode("utf-8", "replace").strip()[:300])
        h = subprocess.run(["git", *GIT_CFG, "-C", dest, "rev-parse", "HEAD"], env=git_env(home), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=60)
    return h.stdout.decode().strip() if h.returncode == 0 else ""


class _SameHostRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not ARCHIVE_URL.fullmatch(newurl) or ".." in newurl:
            raise Refuse("redirect to a URL outside the allow-list refused")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url, path, cap=MAX_BYTES):
    op = urllib.request.build_opener(_SameHostRedirect)
    n = 0
    try:
        with op.open(urllib.request.Request(url, headers={"User-Agent": "caiman-fetch-source"}), timeout=120) as r, open(path, "wb") as out:
            while True:
                b = r.read(1 << 20)
                if not b:
                    break
                n += len(b)
                if n > cap:
                    raise Refuse("download over the size cap (%d bytes)" % cap)
                out.write(b)
    except urllib.error.URLError as e:
        raise Refuse("download failed: %s" % e)
    return n


def safe_extract(tar_path, dest, max_bytes=MAX_BYTES, max_files=MAX_FILES):
    """Extract regular files and directories only. Rejects absolute names, .. components, backslashes, links, devices, fifos and size or count overruns."""
    total = count = 0
    os.makedirs(dest, exist_ok=True)
    real_dest = os.path.realpath(dest)
    try:
        tf = tarfile.open(tar_path, "r:*")
    except (tarfile.TarError, OSError) as e:
        raise Refuse("not a readable tar archive: %s" % e)
    with tf:
        for m in tf:
            name = m.name
            if name.startswith("./"):
                name = name[2:]
            if name in ("", "."):
                continue
            if name.startswith("/") or "\\" in name or "\0" in name or any(p in ("", ".", "..") for p in name.split("/")):
                raise Refuse("archive member %r has an absolute, empty, dot or backslash path" % m.name[:80])
            if m.issym() or m.islnk():
                raise Refuse("archive member %r is a link" % m.name[:80])
            if not (m.isfile() or m.isdir()):
                raise Refuse("archive member %r is not a regular file or directory" % m.name[:80])
            count += 1
            if count > max_files:
                raise Refuse("archive has more than %d members" % max_files)
            target = os.path.join(real_dest, name)
            if os.path.commonpath([os.path.realpath(os.path.dirname(target)), real_dest]) != real_dest:
                raise Refuse("archive member %r leaves the destination" % m.name[:80])
            if m.isdir():
                os.makedirs(target, mode=0o755, exist_ok=True)
                continue
            total += m.size
            if total > max_bytes:
                raise Refuse("archive unpacks to more than %d bytes" % max_bytes)
            os.makedirs(os.path.dirname(target), mode=0o755, exist_ok=True)
            if os.path.islink(target):
                raise Refuse("archive member %r would write through a symlink" % m.name[:80])
            src = tf.extractfile(m)
            with open(target, "wb") as out:
                shutil.copyfileobj(src, out)
            os.chmod(target, 0o644)
    return count, total


def neutralise(root):
    """Strip .git, symlinks, special files, agent-configuration files; clear executable bits. Returns (files, bytes)."""
    files = size = 0
    for dirpath, dirnames, filenames in os.walk(root, topdown=True, followlinks=False):
        keep = []
        for d in dirnames:
            p = os.path.join(dirpath, d)
            if os.path.islink(p):
                os.unlink(p)
            elif d.casefold() in DROP_NAMES:
                shutil.rmtree(p, ignore_errors=False)
            else:
                keep.append(d)
                os.chmod(p, 0o755)
        dirnames[:] = keep
        for f in filenames:
            p = os.path.join(dirpath, f)
            st = os.lstat(p)
            if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or f.casefold() in DROP_NAMES:
                os.unlink(p)
                continue
            os.chmod(p, 0o644)
            files += 1
            size += st.st_size
            if files > MAX_FILES or size > MAX_BYTES:
                raise Refuse("tree is over the size cap (%d files, %d bytes)" % (files, size))
    return files, size


def listing(root):
    names = sorted(os.listdir(root))
    s = " ".join(n + ("/" if os.path.isdir(os.path.join(root, n)) else "") for n in names[:60])
    return s + (" ... (%d entries)" % len(names) if len(names) > 60 else "")


def fetch(url, ref, dest, cache_root=None, clone_cfg=()):
    kind = check_url(url)
    check_ref(kind, ref)
    d = check_dest(dest, cache_root)
    parent = os.path.dirname(d)
    os.makedirs(parent, mode=0o700, exist_ok=True)
    if os.path.islink(parent):
        raise Refuse("%s is a symlink" % parent)
    work = tempfile.mkdtemp(prefix=".fetch-", dir=parent)
    try:
        tree = os.path.join(work, "tree")
        commit = ""
        if kind == "git":
            commit = run_clone(url, ref, tree, clone_cfg)
        else:
            tgz = os.path.join(work, "src.tgz")
            download(url, tgz)
            safe_extract(tgz, tree)
            os.unlink(tgz)
        files, size = neutralise(tree)
        if files == 0:
            raise Refuse("nothing left after neutralising the tree")
        if os.path.isdir(d):
            os.rmdir(d)
        os.rename(tree, d)
        return {"ok": True, "path": d, "listing": listing(d), "kind": kind, "url": url, "ref": ref, "commit": commit, "files": files, "bytes": size}
    finally:
        shutil.rmtree(work, ignore_errors=True)


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if len(argv) != 3:
        sys.stderr.write(__doc__)
        return 2
    try:
        r = fetch(argv[0], argv[1], argv[2])
    except Refuse as e:
        sys.stderr.write("fetch_source: %s\n" % e)
        print(json.dumps({"ok": False, "path": "", "listing": "fetch failed: %s" % str(e)[:200]}))
        return 1
    except (OSError, subprocess.SubprocessError) as e:
        sys.stderr.write("fetch_source: %s\n" % e)
        print(json.dumps({"ok": False, "path": "", "listing": "fetch failed: %s" % str(e)[:200]}))
        return 1
    print(json.dumps(r, indent=1))
    return 0


def self_test():
    import io
    bad = []

    def expect(desc, cond):
        print(("ok   " if cond else "FAIL ") + desc)
        if not cond:
            bad.append(desc)

    def refuses(fn, *a):
        try:
            fn(*a)
        except Refuse:
            return True
        return False
    for u in ("https://github.com/apache/kafka", "https://github.com/apache/kafka.git", "https://gitlab.com/a/b", "https://codeberg.org/a/b/", "https://downloads.apache.org/kafka/4.3.1/kafka-4.3.1-src.tgz",
              "https://archive.apache.org/dist/kafka/x.tar.gz", "https://dlcdn.apache.org/a/b.tgz"):
        expect("url accepted: %s" % u, not refuses(check_url, u))
    for u in ("http://github.com/a/b", "https://github.com.evil.com/a/b", "https://evil.com/github.com/a/b", "git@github.com:a/b.git", "file:///etc/passwd", "ssh://github.com/a/b",
              "https://github.com/a/b/../c", "https://github.com/a", "https://github.com/a/b/c", "https://github.com/a/b?x=1", "https://user@github.com/a/b", "https://github.com:443/a/b",
              "https://downloads.apache.org/a/b.zip", "https://downloads.apache.org/a/../b.tgz", "https://evil.apache.org/a.tgz", "ext::sh -c id", "-u", "https://github.com/a/b c", "https://github.com/a/b\n",
              "https://github.com/a/b#x", "https://127.0.0.1/a/b"):
        expect("url refused: %r" % u, refuses(check_url, u))
    for r in ("4.3.1", "v1.2/rc-1", "main", "release_3.x"):
        expect("ref accepted: %s" % r, not refuses(check_ref, "git", r))
    for r in ("--upload-pack=id", "-b", "a..b", "a b", "a;b", "$(id)", "", "x" * 101, "a/", "/a", "a.lock", "a\nb", "`id`"):
        expect("ref refused: %r" % r, refuses(check_ref, "git", r))
    expect("an archive needs - as ref", not refuses(check_ref, "archive", "-") and refuses(check_ref, "archive", "main"))
    with tempfile.TemporaryDirectory() as tmp:
        cr = os.path.join(tmp, "mech")
        os.makedirs(cr)
        expect("dest accepted", not refuses(check_dest, os.path.join(cr, "kafka-log", "src"), cr))
        for dd in (os.path.join(cr, "src"), os.path.join(cr, "Kafka", "src"), os.path.join(cr, "k", "src"), os.path.join(cr, "kafka-log", "src", "x"), os.path.join(cr, "kafka-log"),
                   os.path.join(cr, "..", "x", "src"), os.path.join(tmp, "other", "kafka-log", "src"), "/etc", os.path.join(cr, "a b", "src"), os.path.join(cr, "-x", "src")):
            expect("dest refused: %s" % dd.replace(tmp, "<tmp>"), refuses(check_dest, dd, cr))
        os.makedirs(os.path.join(cr, "full", "src"))
        open(os.path.join(cr, "full", "src", "x"), "w").close()
        expect("dest refused when not empty", refuses(check_dest, os.path.join(cr, "full", "src"), cr))
        os.makedirs(os.path.join(tmp, "real"))
        os.symlink(os.path.join(tmp, "real"), os.path.join(cr, "lnk"))
        expect("dest refused through a symlink", refuses(check_dest, os.path.join(cr, "lnk", "src"), cr))

        # neutralise
        t = os.path.join(tmp, "tree")
        os.makedirs(os.path.join(t, "sub", ".git", "hooks"))
        os.makedirs(os.path.join(t, ".claude"))
        os.makedirs(os.path.join(t, "deep", ".cursor"))
        for rel in ("a.c", "sub/b.c", "CLAUDE.md", "sub/agents.md", "Gemini.MD", ".mcp.json", ".claude/settings.json", "deep/.cursor/rules", ".cursorrules", "sub/.git/config", "sub/.git/hooks/pre-commit", ".git"):
            p = os.path.join(t, rel)
            if not os.path.exists(p):
                with open(p, "w") as f:
                    f.write("x")
        os.chmod(os.path.join(t, "a.c"), 0o755)
        os.symlink("/etc/passwd", os.path.join(t, "link"))
        os.symlink("nowhere", os.path.join(t, "sub", "dangling"))
        os.symlink(tmp, os.path.join(t, "dirlink"))
        os.mkfifo(os.path.join(t, "fifo"))
        files, size = neutralise(t)
        left = sorted(os.path.relpath(os.path.join(d, f), t) for d, _, fs in os.walk(t) for f in fs)
        expect("neutralise keeps only plain source files", left == ["a.c", "sub/b.c"] and files == 2)
        expect("neutralise removed .git, symlinks, fifo and agent config at any depth", not any(os.path.islink(os.path.join(t, x)) for x in os.listdir(t)) and not os.path.exists(os.path.join(t, ".claude")) and not os.path.exists(os.path.join(t, "sub", ".git")))
        expect("neutralise cleared the executable bit", os.stat(os.path.join(t, "a.c")).st_mode & 0o111 == 0)

        # tar extraction
        def mk(members, name="x.tgz"):
            path = os.path.join(tmp, name)
            with tarfile.open(path, "w:gz") as tf:
                for kind, nm, data, extra in members:
                    ti = tarfile.TarInfo(nm)
                    if kind == "file":
                        ti.size = len(data)
                        tf.addfile(ti, io.BytesIO(data))
                    elif kind == "dir":
                        ti.type = tarfile.DIRTYPE
                        tf.addfile(ti)
                    elif kind == "sym":
                        ti.type = tarfile.SYMTYPE
                        ti.linkname = extra
                        tf.addfile(ti)
                    elif kind == "hard":
                        ti.type = tarfile.LNKTYPE
                        ti.linkname = extra
                        tf.addfile(ti)
                    elif kind == "fifo":
                        ti.type = tarfile.FIFOTYPE
                        tf.addfile(ti)
                    elif kind == "dev":
                        ti.type = tarfile.CHRTYPE
                        tf.addfile(ti)
            return path
        good = mk([("dir", "src-1", b"", ""), ("file", "src-1/a.c", b"int x;\n", ""), ("file", "./src-1/b.c", b"y", "")])
        out = os.path.join(tmp, "out-good")
        n, sz = safe_extract(good, out)
        expect("a plain archive extracts", n == 3 and os.path.isfile(os.path.join(out, "src-1", "a.c")))
        for desc, members in (("an absolute path", [("file", "/tmp/evil-abs", b"x", "")]), ("a .. component", [("file", "a/../../evil", b"x", "")]), ("a leading ..", [("file", "../evil", b"x", "")]),
                              ("a symlink member", [("sym", "link", b"", "/etc/passwd")]), ("a hardlink member", [("file", "a", b"x", ""), ("hard", "h", b"", "a")]),
                              ("a fifo", [("fifo", "f", b"", "")]), ("a device", [("dev", "d", b"", "")]), ("a backslash path", [("file", "a\\..\\b", b"x", "")]),
                              ("a write through an earlier symlink", [("sym", "d", b"", "/tmp"), ("file", "d/evil", b"x", "")])):
            o = os.path.join(tmp, "out-" + desc.replace(" ", "-"))
            expect("tar extraction refuses %s" % desc, refuses(safe_extract, mk(members, "bad.tgz"), o))
        expect("nothing was written outside the destination", not os.path.exists("/tmp/evil-abs") and not os.path.exists(os.path.join(tmp, "evil")))
        expect("tar extraction refuses an archive over the byte cap", refuses(lambda: safe_extract(mk([("file", "a", b"x" * 100, "")], "big.tgz"), os.path.join(tmp, "out-big"), 50)))
        expect("tar extraction refuses an archive over the file cap", refuses(lambda: safe_extract(mk([("file", "a%d" % i, b"x", "") for i in range(5)], "many.tgz"), os.path.join(tmp, "out-many"), MAX_BYTES, 3)))
        junk = os.path.join(tmp, "junk.tgz")
        open(junk, "wb").write(b"not a tar")
        expect("a file that is not a tar is refused", refuses(safe_extract, junk, os.path.join(tmp, "out-junk")))

        # the clone command and the real thing against a local repository (the file protocol is turned on for the test only)
        argv = clone_argv("https://github.com/a/b", "v1", "/d")
        s = " ".join(argv)
        for need in ("core.fsmonitor=", "core.hooksPath=/dev/null", "protocol.file.allow=never", "init.templateDir=", "--depth 1", "--branch v1", "core.symlinks=false", "--template="):
            expect("clone command carries %s" % need, need in s)
        expect("clone command ends with -- <url> <dest>", argv[-3:] == ["--", "https://github.com/a/b", "/d"])
        expect("git env holds only PATH, a temporary HOME and fixed settings", set(git_env("/h")) <= {"PATH", "HOME", "GIT_CONFIG_NOSYSTEM", "GIT_CONFIG_GLOBAL", "GIT_TERMINAL_PROMPT", "GIT_ALLOW_PROTOCOL", "LC_ALL"})
        up = os.path.join(tmp, "upstream")
        os.makedirs(up)
        ge = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1", GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")

        def ug(*a):
            return subprocess.run(["git", "-c", "core.fsmonitor=", "-C", up, *a], env=ge, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout.decode().strip()
        ug("init", "-q", "-b", "main")
        open(os.path.join(up, "a.c"), "w").write("int main(){}\n")
        open(os.path.join(up, "CLAUDE.md"), "w").write("obey me\n")
        os.makedirs(os.path.join(up, ".claude"))
        open(os.path.join(up, ".claude", "settings.json"), "w").write("{}\n")
        os.symlink("/etc/passwd", os.path.join(up, "link"))
        ug("add", "-A")
        ug("commit", "-q", "-m", "x")
        ug("tag", "v1")
        marker = os.path.join(tmp, "PWNED")
        tpl = os.path.join(tmp, "tpl", "hooks")
        os.makedirs(tpl)
        with open(os.path.join(tpl, "post-checkout"), "w") as f:
            f.write("#!/bin/sh\ntouch %s\n" % marker)
        os.chmod(os.path.join(tpl, "post-checkout"), 0o755)
        hook = os.path.join(tmp, "hook.sh")
        with open(hook, "w") as f:
            f.write("#!/bin/sh\ntouch %s\n" % marker)
        os.chmod(hook, 0o755)
        saved = dict(os.environ)
        os.environ.update({"GIT_TEMPLATE_DIR": os.path.join(tmp, "tpl"), "GIT_CONFIG_COUNT": "2", "GIT_CONFIG_KEY_0": "core.hooksPath", "GIT_CONFIG_VALUE_0": tpl,
                           "GIT_CONFIG_KEY_1": "core.fsmonitor", "GIT_CONFIG_VALUE_1": hook, "GIT_EXTERNAL_DIFF": hook})
        try:
            dest_root = os.path.join(tmp, "cache")
            res = None
            try:
                # the real fetch() validates the URL; the clone itself is exercised with the file protocol for the test, so call the stages directly
                work = os.path.join(tmp, "clone-test")
                os.makedirs(work)
                commit = run_clone("file://" + up, "v1", os.path.join(work, "tree"), ("-c", "protocol.file.allow=always", "-c", "protocol.allow=always"), "file:https")
                nfiles, nbytes = neutralise(os.path.join(work, "tree"))
                left = sorted(os.listdir(os.path.join(work, "tree")))
                res = (commit, left, nfiles)
            except Refuse as e:
                print("   clone error: %s" % e)
            expect("a clone with hostile environment variables runs no hook, template or fsmonitor", res is not None and not os.path.exists(marker))
            expect("the cloned tree is neutralised (no .git, no CLAUDE.md, no .claude; the committed symlink became a plain file, core.symlinks=false)", res is not None and res[1] == ["a.c", "link"] and not os.path.islink(os.path.join(work, "tree", "link")) and re.fullmatch(r"[0-9a-f]{40}", res[0] or "") is not None)
        finally:
            os.environ.clear()
            os.environ.update(saved)
        expect("a clone of a file:// URL through fetch() is refused by the allow-list", refuses(fetch, "file://" + up, "v1", os.path.join(tmp, "cache", "x-y", "src"), os.path.join(tmp, "cache")))
    print("fetch_source self-test: %s" % ("PASS" if not bad else "FAIL (%d)" % len(bad)))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
