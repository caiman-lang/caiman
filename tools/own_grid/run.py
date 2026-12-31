#!/usr/bin/env python3
"""Head against base on the ownership-shape grid (lane 575). Selects the cells a change can affect (D3), runs the oracle O1 (D2) on both
binaries, classifies by the rules R1 to R9 (classify.py) and reports. The tool builds nothing, never runs git and writes only under --out.

  run.py --base-bin B --head-bin H [--base-std D] [--head-std D] [--profile fast|full|check] [--slice EXPR] [--cells N] [--jobs N] ...
  run.py rounds FILE                 the round table of a round log and the re-plan verdict (study 5.9, ruling 118.39)
  run.py probe --base-bin B --head-bin H FILE.cm ...     programs of a validator under the same oracle and rules

Exit status: 0 no blocking cell and every selected cell has a verdict; 1 blocking cells; 2 usage, a missing or stale binary;
3 incomplete (an INFRA cell left, or a batch that disagrees with its standalone run). README.md has the rest."""
import sys
sys.dont_write_bytecode = True
import argparse, collections, concurrent.futures as cf, hashlib, itertools, json, os, re, resource, shutil, signal, subprocess, threading, time, traceback

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
import classify  # noqa: E402
import gen       # noqa: E402
import grammar   # noqa: E402

GRAMMAR = getattr(grammar, "GRAMMAR", "G1")
ORACLE = getattr(grammar, "ORACLE", "O1")
CNT = {"a": 200, "b": 400}
BATCH = 50
SAN = ["-fsanitize=address,undefined", "-fno-sanitize-recover=all"]
BUILDS = (("G", "-O0", ["-DRT_FRAME_POISON"]), ("F", "-O2", []))
CPU_COMPILER, CPU_GCC, CPU_PROG = 60, 600, 60
ARG_LINE = 'let n = if arg(0) == "b" { 400 } else { if arg(0) == "a" { 200 } else { 5 } };'
COUNT_RE = re.compile(r"(?m)^(\s+)let n = \d+;")
WALLS = ("WALL", "NOSTART")


def sha(s):
    return hashlib.sha256(s if isinstance(s, bytes) else s.encode()).hexdigest()


def sha_file(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for ch in iter(lambda: f.read(1 << 20), b""):
            h.update(ch)
    return h.hexdigest()


def code_of(err):
    m = re.search(r"error\[(E\d+)\]", err)
    if m:
        return m.group(1)
    if "not lowered to MIR yet" in err:
        return "not lowered to MIR yet"
    m = re.search(r"(cgen: unsupported[^\n]{0,80}|mir-emit: unsupported: [^\s]+|mir: unsupported[^\n]{0,60}|mir verify[^\n]{0,60}|error: [^\n]{0,80})", err)
    return m.group(1) if m else err.strip()[:80]


def kind_of(err):
    m = re.search(r"ERROR: AddressSanitizer: ([\w-]+)", err)
    if m:
        return "asan:" + m.group(1)
    if "ERROR: LeakSanitizer" in err:
        return "lsan"
    m = re.search(r"runtime error: ([^\n]{0,50})", err)
    if m:
        return "ubsan:" + m.group(1)
    return ""


def live_of(err):
    line = next((l for l in err.splitlines() if l.startswith("stats:")), "")
    m = re.search(r" live=(\d+)", line)
    return int(m.group(1)) if m else None


def with_n(src, n):
    new, k = COUNT_RE.subn(lambda m: m.group(1) + "let n = %d;" % n, src, count=1)
    assert k == 1, "no `let n = <digits>;` line"
    return new


def to_arg(src):
    new, k = COUNT_RE.subn(lambda m: m.group(1) + ARG_LINE, src, count=1)
    return new if k else None


def load1():
    try:
        return os.getloadavg()[0]
    except OSError:
        return -1.0


# ----------------------------------------------------------------------------------------------------------------------- children
class Exec:
    """Runs children with a CPU limit and a wall backstop, reads CPU seconds from wait4, counts them by phase."""

    def __init__(self, out, cc, wall_s):
        self.out, self.cc, self.wall_s = out, cc, wall_s
        self.tmp = os.path.join(out, "tmp")
        self.work = os.path.join(out, "work")
        self.progs = os.path.join(out, "progs")
        for d in (self.tmp, self.work, self.progs):
            os.makedirs(d, exist_ok=True)
        self.lock = threading.Lock()
        self.cpu = collections.defaultdict(float)
        self.phase = "selection"
        self.ctr = itertools.count()
        self.env0 = {k: v for k, v in os.environ.items() if not k.startswith("CAIMAN_")}

    def tmpname(self, suffix=""):
        return os.path.join(self.tmp, "t%d_%d%s" % (os.getpid(), next(self.ctr), suffix))

    def run(self, cmd, std, extra=None, cpu=CPU_COMPILER, phase=None):
        e = dict(self.env0, TMPDIR=self.tmp)
        if std:
            e["CAIMAN_STD_ROOT"] = std
        e.update(extra or {})
        fo, fe = self.tmpname(".o"), self.tmpname(".e")
        t0 = time.monotonic()
        killed = []
        try:
            with open(fo, "wb") as o, open(fe, "wb") as er:
                p = subprocess.Popen(cmd, env=e, stdout=o, stderr=er, start_new_session=True,
                                     preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_CPU, (cpu, cpu + 1)))
                tm = threading.Timer(self.wall_s, lambda: (killed.append(1), self._kill(p.pid)))
                tm.start()
                _, status, ru = os.wait4(p.pid, 0)
                p.returncode = 0
                tm.cancel()
                self._kill(p.pid)
            rc = os.waitstatus_to_exitcode(status)
            used = ru.ru_utime + ru.ru_stime
        except OSError:
            rc, used = "NOSTART", 0.0
        if killed:
            rc = "WALL"
        elif isinstance(rc, int) and rc in (-signal.SIGXCPU, -signal.SIGKILL) and used >= cpu - 0.5:
            rc = "CPU"
        out = open(fo, "rb").read().decode("utf-8", "replace") if os.path.exists(fo) else ""
        err = open(fe, "rb").read().decode("utf-8", "replace") if os.path.exists(fe) else ""
        for f in (fo, fe):
            rm(f)
        with self.lock:
            self.cpu[phase or self.phase] += used
        return dict(rc=rc, out=out, err=err, cpu=round(used, 3), wall=round(time.monotonic() - t0, 3))

    @staticmethod
    def _kill(pid):
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass


def rm(*fs):
    for f in fs:
        try:
            os.remove(f)
        except OSError:
            pass


class Side:
    def __init__(self, name, bin_, std, ex):
        self.name, self.bin, self.std, self.ex = name, os.path.abspath(bin_), os.path.abspath(std) if std else "", ex
        self.sha = sha_file(self.bin) if os.path.isfile(self.bin) else ""
        self.reals = [x for x in {self.std, os.path.realpath(self.std)} if x]
        self.outs = list({os.path.abspath(ex.out), os.path.realpath(ex.out)})

    def norm(self, text):
        for p in sorted(self.reals + self.outs, key=len, reverse=True):
            text = text.replace(p, "<STD>" if p in self.reals else "<WORK>")
        return text

    def rr(self, r, keep=400):
        """A run reduced to what is kept: exit, stdout sha and head, refusal form, report kind, live count, CPU."""
        err = self.norm(r["err"])
        return dict(rc=r["rc"], osha=sha(r["out"])[:16], out=r["out"][:keep], code=code_of(err) if r["rc"] != 0 else "", kind=kind_of(r["err"]),
                    live=live_of(r["err"]), cpu=r["cpu"], wall=r["wall"])

    def call(self, args, extra=None, phase=None, cpu=CPU_COMPILER):
        return self.rr(self.ex.run([self.bin] + args, self.std, extra, cpu, phase))

    def emit(self, prog, from_mir=False, phase=None):
        """--emit-c [--from-mir]. -> {"sha": of the normalised C text} or {"refuse": form}; the C text is deleted."""
        c = self.ex.tmpname(".c")
        r = self.ex.run([self.bin, "--emit-c"] + (["--from-mir"] if from_mir else []) + [prog, "-o", c], self.std, None, CPU_COMPILER, phase)
        try:
            if r["rc"] == 0:
                return dict(sha=sha(self.norm(open(c, "rb").read().decode("utf-8", "replace")))[:20])
            return dict(refuse=code_of(self.norm(r["err"])) if isinstance(r["rc"], int) else str(r["rc"]))
        except OSError:
            return dict(refuse="no output")
        finally:
            rm(c)

    def emit_to(self, prog, c, from_mir=False, phase=None):
        r = self.ex.run([self.bin, "--emit-c"] + (["--from-mir"] if from_mir else []) + [prog, "-o", c], self.std, None, CPU_COMPILER, phase)
        if r["rc"] == 0 and os.path.exists(c):
            return None
        rm(c)
        return code_of(self.norm(r["err"])) if isinstance(r["rc"], int) else str(r["rc"])

    def gcc(self, c, exe, build, strict=True, phase=None):
        _, opt, guard = build
        cmd = [self.ex.cc, opt] + guard + SAN + (["-Wall", "-Werror"] if strict else []) + ["-o", exe, c, "-lm"]
        r = self.ex.run(cmd, self.std, None, CPU_GCC, phase)
        return r

    def run_exe(self, exe, args, phase=None):
        return self.rr(self.ex.run([exe] + args, self.std, {"ASAN_OPTIONS": "detect_leaks=1", "CAIMAN_STATS": "1"}, CPU_PROG, phase))


# ----------------------------------------------------------------------------------------------------------------------- units
class Unit:
    """One cell of the grammar or one seed: its id, its programs (written once, in the shared directory) and its axes."""

    def __init__(self, ex, id_, tier, cell7, src, key, twin=None):
        self.ex, self.id, self.tier, self.cell7, self.src, self.key, self.twin = ex, id_, tier, cell7, src, key, twin
        self.axes = dict(gen.axes(cell7), tier=tier) if cell7 else {}
        self.h = sha(id_)[:12]
        self.seed = cell7 is None
        self.literal = False
        self._paths = {}
        self.note = ""

    def path(self, kind):
        """kind: a (count 200), b (count 400), x (the count from arg(0))."""
        with self.ex.lock:
            if kind not in self._paths:
                p = os.path.join(self.ex.progs, "%s.%s.cm" % (self.h, kind))
                txt = {"a": lambda: with_n(self.src, 200), "b": lambda: with_n(self.src, 400), "x": lambda: to_arg(self.src)}[kind]()
                with open(p, "w") as f:
                    f.write(txt)
                self._paths[kind] = p
            return self._paths[kind]

    # the single-cell leg (selection, reference and MIR executor); seeds use the arg(0) form for both counts
    def spec(self, n):
        """-> (program path, args) of the reference and MIR runs at count n (a or b)."""
        if self.seed:
            return (self.path("x"), [] if self.literal else [n])
        return (self.path(n), [])

    def std_spec(self):
        """-> (program path, {n: args}) of the standalone pipeline: the count is read from arg(0)."""
        if self.literal:
            return self.path("x"), {"a": [], "b": []}
        return self.path("x"), {"a": ["a"], "b": ["b"]}


def seed_unit(ex, file_, text, twin, cell_by_id):
    t = to_arg(text)
    u = Unit(ex, "seed:" + file_, "seed", None, text if t else text, "-", twin)
    u.literal = t is None
    if u.literal:
        u.note = "no `let n = <digits>;` line: run at its written count only"
        p = os.path.join(ex.progs, "%s.x.cm" % u.h)
        open(p, "w").write(text)
        u._paths["x"] = p
    if twin and twin in cell_by_id:
        u.key = cell_by_id[twin].key
    return u


# ----------------------------------------------------------------------------------------------------------------------- slices
def parse_slice(expr):
    """`axis=v,v` terms joined by `&`, `!=` to exclude, `id~REGEX`; axes tier owner deliv pay bind wrap cons ckind ctx. -> predicate on a Unit."""
    if not expr:
        return lambda u: True
    terms = []
    for t in expr.split("&"):
        t = t.strip()
        if t.startswith("id~"):
            terms.append(("id", re.compile(t[3:]), False))
        elif "!=" in t:
            k, v = t.split("!=", 1)
            terms.append((k.strip(), set(v.split(",")), True))
        elif "=" in t:
            k, v = t.split("=", 1)
            terms.append((k.strip(), set(v.split(",")), False))
        else:
            raise ValueError("bad slice term %r" % t)
    for k, _, _ in terms:
        if k not in ("id", "tier", "owner", "deliv", "pay", "bind", "wrap", "cons", "ckind", "ctx"):
            raise ValueError("unknown axis %r in the slice" % k)

    def pred(u):
        for k, v, neg in terms:
            if k == "id":
                if not v.search(u.id):
                    return False
            else:
                have = u.axes.get(k)
                if have is None:
                    return False
                if (have in v) == neg:
                    return False
        return True
    return pred


def artifacts_for(changed):
    """The artifacts the change can move (study 5.5 A1). No --changed: all of them."""
    allx = {"chk", "ref", "mira", "astc", "mirc", "emir"}
    if not changed:
        return allx
    out = set()
    for p in changed:
        p = p.replace("\\", "/")
        base = os.path.basename(p)
        if p.startswith("runtime/") or "/runtime/" in p or base == "cgen.rs":
            out |= {"astc"}
        elif base == "cgen_mir.rs":
            out |= {"mirc"}
        elif base in ("mir_lower.rs", "mir_opt.rs", "mir.rs", "mir_hir.rs", "mir_verify.rs"):
            out |= {"mirc", "emir", "mira"}
        elif base == "mir_exec.rs":
            out |= {"mira"}
        else:
            return allx   # the checker and the front end, the interpreter, any other file: everything
    return out | {"chk"}


# ----------------------------------------------------------------------------------------------------------------------- selection
def chk_of(rr):
    if rr["rc"] != 0 and re.fullmatch(r"E\d+", rr["code"] or ""):
        return rr["code"]
    return None


def fill(side, u, rec, need, phase=None):
    """Computes what `need` asks for and `rec` lacks, from the unit's single-cell program at count a (the reference and the checker
    verdict come from one interpreter run). need: mira, astc, mirc, emir."""
    prog, args = u.spec("a")
    if "ref_a" not in rec:
        rr = side.call([prog] + args, phase=phase)
        rec["ref_a"] = rr
        rec["chk"] = chk_of(rr)
    if rec["chk"] or rec["ref_a"]["rc"] in WALLS:
        return
    if "mira" in need and "mira" not in rec:
        rec["mira"] = side.call(["--run-mir", prog] + args, {"CAIMAN_MIR_OPT": "0"}, phase)
    if "astc" in need and "astc" not in rec:
        rec["astc"] = side.emit(prog, False, phase)
    if "mirc" in need and "mirc" not in rec:
        rec["mirc"] = side.emit(prog, True, phase)
    if "emir" in need and "emir" not in rec:
        r = side.ex.run([side.bin, "--emit-mir", prog], side.std, None, CPU_COMPILER, phase)
        rec["emir"] = dict(sha=sha(side.norm(r["out"]))[:20]) if r["rc"] == 0 else dict(refuse=code_of(side.norm(r["err"])))


def sigs(rec):
    s = {"chk": rec["chk"] or "-", "ref": "%s:%s" % (rec["ref_a"]["rc"], rec["ref_a"]["osha"])}
    if "mira" in rec:
        s["mira"] = "%s:%s" % (rec["mira"]["rc"], rec["mira"]["osha"]) if rec["mira"]["rc"] != 2 else "2:" + rec["mira"]["code"]
    for k in ("astc", "mirc", "emir"):
        if k in rec:
            s[k] = rec[k].get("sha") or ("refuse:" + rec[k]["refuse"])
    return s


def differs(sel, u, A):
    """-> the artifacts that differ between the sides for one unit (A2)."""
    hb, bb = sel["head"][u.id], sel["base"][u.id]
    sh, sb = sigs(hb), sigs(bb)
    if sh["chk"] != sb["chk"]:
        return {"chk"}
    if sh["chk"] != "-":
        return set()
    return {k for k in A if k != "chk" and k in sh and k in sb and sh[k] != sb[k]}


def order_cells(units):
    """Rule A3: tier S first, by id; then round-robin over the class keys (keys sorted, inside a key by sha256 of the id) over tiers A to F;
    then the tier-T cells the same way."""
    def rr(us):
        by = collections.defaultdict(list)
        for u in us:
            by[u.key].append(u)
        for k in by:
            by[k].sort(key=lambda u: sha(u.id))
        out, pos = [], {k: 0 for k in by}
        keys = sorted(by)
        while len(out) < len(us):
            for k in keys:
                if pos[k] < len(by[k]):
                    out.append(by[k][pos[k]])
                    pos[k] += 1
        return out
    s = sorted((u for u in units if u.tier == "S"), key=lambda u: u.id)
    mid = [u for u in units if u.tier not in ("S", "T")]
    t = [u for u in units if u.tier == "T"]
    return s + rr(mid) + rr(t)


# ----------------------------------------------------------------------------------------------------------------------- C pipelines
def build_and_run(side, prog, run_args, from_mir=False, phase=None, rebuild=True):
    """Emit once, build G and F (-Wall -Werror; on a failure again without the two flags), run each build at each key of run_args.
    -> {"refuse": form | None, "werr": bool, "cc": bool, "runs": {"G": {key: rr}, "F": {..}}}"""
    g = dict(refuse=None, werr=False, cc=False, runs={"G": {}, "F": {}})
    c = side.ex.tmpname(".c")
    ref = side.emit_to(prog, c, from_mir, phase)
    if ref:
        g["refuse"] = ref
        return g
    try:
        for build in BUILDS:
            exe = side.ex.tmpname("." + build[0])
            r = side.gcc(c, exe, build, True, phase)
            if r["rc"] != 0:
                g["werr"] = True
                r = side.gcc(c, exe, build, False, phase)
                if r["rc"] != 0:
                    g["cc"] = True
                    rm(exe)
                    continue
            try:
                for key, args in run_args.items():
                    rr = side.run_exe(exe, args, phase)
                    g["runs"][build[0]][key] = rr
                    if rr["rc"] in WALLS:
                        break
            finally:
                rm(exe)
    finally:
        rm(c)
    return g


def werr_alone(side, prog, phase=None):
    """The -Wall -Werror verdict of a program built alone, G and F (no run). -> bool"""
    c = side.ex.tmpname(".c")
    try:
        if side.emit_to(prog, c, False, phase):
            return False
        for build in BUILDS:
            exe = side.ex.tmpname("." + build[0])
            r = side.gcc(c, exe, build, True, phase)
            rm(exe)
            if r["rc"] != 0:
                return True
        return False
    finally:
        rm(c)


def standalone_astc(side, u, phase=None):
    prog, ra = u.std_spec()
    g = build_and_run(side, prog, ra, False, phase)
    g["how"] = "standalone"
    return g


def mirc_group(side, u, phase="standalone"):
    """MIR C, standalone with literal counts: one emit per count (the MIR emitter refuses arg)."""
    out = dict(refuse=None, werr=False, cc=False, runs={"G": {}, "F": {}}, how="standalone")
    for n in ("a", "b"):
        g = build_and_run(side, u.path(n), {n: []}, True, phase)
        if g["refuse"]:
            out["refuse"] = g["refuse"]
            return out
        out["werr"] = out["werr"] or g["werr"]
        out["cc"] = out["cc"] or g["cc"]
        for b in ("G", "F"):
            out["runs"][b].update(g["runs"][b])
    return out


def cell_legs(side, u, rec, phase=None):
    """The reference at b and the MIR executor at b (CAIMAN_MIR_OPT=1) on the single-cell program; the first runs came with the selection."""
    prog, args = u.spec("b")
    rec["ref_b"] = side.call([prog] + args, phase=phase)
    m = rec.get("mira")
    if m is not None and not (m["rc"] == 3 or (m["rc"] == 2 and "not lowered" in m["code"]) or m["rc"] in WALLS):
        rec["mirb"] = side.call(["--run-mir", prog] + args, {"CAIMAN_MIR_OPT": "1"}, phase)


def raw_record(rec, astc=None, mirc=None):
    """The raw record classify.side_from_record takes."""
    r = dict(chk=rec.get("chk"), ref={"a": rec.get("ref_a"), "b": rec.get("ref_b")})
    if rec.get("ref_b") is None and rec.get("ref_a") is not None and rec.get("literal"):
        r["ref"]["b"] = rec["ref_a"]
    if "mira" in rec:
        r["mir"] = {"a": rec.get("mira"), "b": rec.get("mirb")}
    r["astc"] = astc if astc is not None else rec.get("astc_run")
    r["mirc"] = mirc if mirc is not None else rec.get("mirc_run")
    return r


# ----------------------------------------------------------------------------------------------------------------------- batches
def batch_groups(units):
    """A5: grouped by owner, riverflow (flow context) cells apart, at most 50 cells a program."""
    groups = collections.defaultdict(list)
    for u in sorted(units, key=lambda u: u.id):
        groups[(u.cell7[6] == "flow", u.cell7[0])].append(u)
    out = []
    for key in sorted(groups):
        us = groups[key]
        for i in range(0, len(us), BATCH):
            out.append(us[i:i + BATCH])
    return out


def parse_werr_cells(stderr, prog, lines):
    """A7: the cells named by the `error:` locations of a gcc run. -> (set of cell indexes, True when an error has no cell line)"""
    cells, loose, seen = set(), False, False
    for m in re.finditer(r"(?m)^(.+?):(\d+):(\d+): (?:fatal )?error:", stderr):
        seen = True
        if os.path.basename(m.group(1)) != os.path.basename(prog):
            loose = True
            continue
        i = int(m.group(2)) - 1
        k = lines[i] if 0 <= i < len(lines) else None
        if k is None:
            loose = True
        else:
            cells.add(k)
    return cells, (loose or not seen)


class Batch:
    def __init__(self, side, name, units):
        self.side, self.name, self.units = side, name, units
        self.cells7 = [u.cell7 for u in units]
        self.prog = os.path.join(side.ex.work, name + ".cm")
        self.exe = {}
        self.werr = {u.id: False for u in units}
        self.cc = False
        self.refuse = None
        self.flag = {}      # build -> (set of cell indexes, all)


def batch_build(b):
    side, ex = b.side, b.side.ex
    with open(b.prog, "w") as f:
        f.write(gen.batch_program(b.cells7))
    lines = gen.batch_lines(b.cells7)
    c = ex.tmpname(".c")
    ref = side.emit_to(b.prog, c, False, "batches")
    if ref:
        b.refuse = ref
        return
    try:
        for build in BUILDS:
            exe = ex.tmpname("." + build[0])
            r = side.gcc(c, exe, build, True, "batches")
            if r["rc"] != 0:
                b.flag[build[0]] = parse_werr_cells(r["err"], b.prog, lines)
                r = side.gcc(c, exe, build, False, "batches")
                if r["rc"] != 0:
                    b.cc = True
                    rm(exe)
                    continue
            b.exe[build[0]] = exe
    finally:
        rm(c)


def batch_run_cell(b, k, rec):
    """One cell of a built batch: each build at a and at b, in its own process."""
    g = dict(refuse=None, werr=False, cc=b.cc, runs={"G": {}, "F": {}}, how="batch")
    for build in ("G", "F"):
        exe = b.exe.get(build)
        if not exe:
            continue
        for n in ("a", "b"):
            rr = b.side.run_exe(exe, ["c%d" % k, n], "batches")
            g["runs"][build][n] = rr
            if rr["rc"] in WALLS:
                break
    rec["astc_run"] = g


# ----------------------------------------------------------------------------------------------------------------------- the run
def validate_bins(a):
    for what, b, s in (("base", a.base_bin, a.base_std), ("head", a.head_bin, a.head_std)):
        if not (b and os.path.isfile(b) and os.access(b, os.X_OK)):
            return "missing binary: --%s-bin %s" % (what, b)
        if s is not None and not os.path.isdir(s):
            return "missing std root: --%s-std %s" % (what, s)
    return None


def default_std(binp):
    """The std/ next to a repository build: BIN is .../prototype/target/release/caiman-proto."""
    d = os.path.dirname(os.path.abspath(binp))
    for _ in range(4):
        cand = os.path.join(d, "std")
        if os.path.isdir(cand) and os.path.isdir(os.path.join(d, "prototype")):
            return cand
        d = os.path.dirname(d)
    return None


def tree_sha(root):
    h = hashlib.sha256()
    for sub in ("prototype/src", "runtime"):
        base = os.path.join(root, sub)
        for dp, dn, fn in sorted(os.walk(base)):
            dn.sort()
            for f in sorted(fn):
                p = os.path.join(dp, f)
                h.update(os.path.relpath(p, root).encode() + b"\0")
                h.update(open(p, "rb").read())
    return h.hexdigest()


def newest_mtime(root):
    best = 0
    for dp, _, fn in os.walk(os.path.join(root, "prototype", "src")):
        for f in fn:
            best = max(best, os.path.getmtime(os.path.join(dp, f)))
    return best


def load_seeds(tsv):
    rows = []
    d = os.path.dirname(os.path.abspath(tsv))
    for i, l in enumerate(open(tsv).read().splitlines()):
        if i == 0 or not l.strip():
            continue
        f = l.split("\t")
        path = os.path.join(REPO, f[0]) if f[0].startswith("lanes/") else os.path.join(d, f[0])
        rows.append((f[0], path, f[1] if len(f) > 1 else "", f[2] if len(f) > 2 and f[2] != "none" else None))
    return rows


def main_run(a):
    err = validate_bins(a)
    if err:
        print("run.py: " + err, file=sys.stderr)
        return 2
    if a.jobs > 6 or a.jobs < 1:
        print("run.py: --jobs is refused above 6 (and below 1)", file=sys.stderr)
        return 2
    if a.grammar not in gen.VERSIONS:
        print("run.py: unknown grammar %s" % a.grammar, file=sys.stderr)
        return 2
    a.base_std = a.base_std or default_std(a.base_bin)
    a.head_std = a.head_std or default_std(a.head_bin)
    if not a.base_std or not a.head_std:
        print("run.py: no std root: pass --base-std and --head-std", file=sys.stderr)
        return 2
    for p in (a.base_std, a.head_std):
        if not os.path.isdir(p):
            print("run.py: missing std root %s" % p, file=sys.stderr)
            return 2
    if a.head_src and os.path.getmtime(a.head_bin) < newest_mtime(a.head_src):
        print("run.py: the head binary is older than the newest file under %s/prototype/src" % a.head_src, file=sys.stderr)
        return 2
    try:
        in_slice = parse_slice(a.slice)
        in_class = parse_slice(a.class_slice) if a.class_slice else (lambda u: False)
        expects = []
        for e in a.expect or []:
            cls, _, sl = e.partition(":")
            expects.append((cls, parse_slice(sl), e))
    except (ValueError, re.error) as e:
        print("run.py: %s" % e, file=sys.stderr)
        return 2
    if a.round_log and a.round is None:
        print("run.py: --round-log needs --round", file=sys.stderr)
        return 2

    run_id = time.strftime("%Y%m%d-%H%M%S") + "-%d" % os.getpid()
    out = os.path.abspath(a.out or os.path.join(REPO, "scratch", "own_grid", run_id))
    os.makedirs(out, exist_ok=True)
    wall_s = float(os.environ.get("OWN_GRID_WALL_S", "1200"))
    ex = Exec(out, a.cc, wall_s)
    sides = {"base": Side("base", a.base_bin, a.base_std, ex), "head": Side("head", a.head_bin, a.head_std, ex)}
    load0 = load1()
    pool = cf.ThreadPoolExecutor(a.jobs)

    def pmap(fn, items):
        return list(pool.map(fn, items))

    rows, by_tier = gen.grid(a.grammar)
    units = [Unit(ex, id_, tier, cell7, src, gen.class_key(cell7)) for id_, tier, cell7, src in rows]
    uni = [u for u in units if in_slice(u)]
    K = [u for u in uni if in_class(u)]
    byid = {u.id: u for u in units}
    A = {"chk"} if a.profile == "check" else artifacts_for(a.changed)
    need = A - {"chk", "ref"}
    sel = {"base": {}, "head": {}}
    recs = {"base": {}, "head": {}}
    ex.phase = "selection"
    for s in sel:
        for u in uni:
            sel[s][u.id] = recs[s][u.id] = {}
    # seeds join the selection with the standalone program
    seed_units = []
    if a.profile == "full" and not a.no_seeds and os.path.exists(a.seeds_tsv):
        ids = {u.id for u in uni}
        for f, path, review, twin in load_seeds(a.seeds_tsv):
            if a.slice and not (twin and twin in ids):
                continue
            if not os.path.exists(path):
                continue
            seed_units.append(seed_unit(ex, f, open(path).read(), twin, byid))
        for s in sel:
            for u in seed_units:
                sel[s][u.id] = recs[s][u.id] = {}
    sunits = uni + seed_units
    # ------------------------------------------------------------------------------------------------ selection
    tasks = [(s, u) for u in sunits for s in ("base", "head")]
    pmap(lambda t: fill(sides[t[0]], t[1], recs[t[0]][t[1].id], need if a.profile != "check" else set()), tasks)
    diff = {u.id: differs(sel, u, A) for u in sunits}
    affected = [u for u in sunits if diff[u.id]]
    by_art = collections.Counter(x for u in affected for x in diff[u.id])
    aff_cells = [u for u in affected if not u.seed]
    ordered = order_cells(aff_cells)
    limit = a.cells if a.cells is not None else (400 if a.profile == "fast" else None)
    selected = ordered[:limit] if limit is not None else list(ordered)
    sel_ids = {u.id for u in selected}
    for u in K:
        if u.id not in sel_ids:
            selected.append(u)
            sel_ids.add(u.id)
    seeds_run = [u for u in seed_units if diff[u.id]]
    work_units = selected + seeds_run
    wset = {u.id: u for u in work_units}
    not_run = [u for u in ordered if u.id not in sel_ids]

    def accepts(side, u):
        return not recs[side][u.id].get("chk") and recs[side][u.id].get("ref_a", {}).get("rc") not in WALLS

    def oracle_sides(u):
        if u.id not in wset:
            return []
        ba, ha = accepts("base", u), accepts("head", u)
        if ba and ha:
            return ["base", "head"]
        if ha and not ba and recs["base"][u.id].get("chk"):
            return ["head"]
        return []

    # ------------------------------------------------------------------------------------------------ the run phase
    disagree = []
    if True:
        ex.phase = "batches"
        pmap(lambda t: fill(sides[t[0]], t[1], recs[t[0]][t[1].id], {"mira", "astc", "mirc"} if (a.profile != "check" and not t[1].seed) else {"mira", "astc"},
                            "batches"),
             [(s, u) for u in work_units for s in oracle_sides(u)])
        legs = [(s, u) for u in work_units for s in oracle_sides(u)]
        pmap(lambda t: cell_legs(sides[t[0]], t[1], recs[t[0]][t[1].id], "batches"), legs)
        for s, u in legs:
            recs[s][u.id]["literal"] = u.literal
        # the MIR C leg: cells whose MIR C text differs between the sides, standalone with literal counts
        mirc_cells = [u for u in selected if oracle_sides(u) == ["base", "head"] and "mirc" in recs["head"][u.id] and "mirc" in recs["base"][u.id]
                      and recs["head"][u.id]["mirc"] != recs["base"][u.id]["mirc"]]
        pmap(lambda t: recs[t[0]][t[1].id].__setitem__("mirc_run", mirc_group(sides[t[0]], t[1])), [(s, u) for u in mirc_cells for s in ("base", "head")])
        # batches, a side's batch holds only the cells that side emits alone
        batches, fallback = [], []
        for s in ("base", "head"):
            elig = []
            for u in selected:
                if s in oracle_sides(u):
                    ast = recs[s][u.id].get("astc")
                    if ast and ast.get("refuse"):
                        recs[s][u.id]["astc_run"] = dict(refuse=ast["refuse"], werr=False, cc=False, runs={"G": {}, "F": {}}, how="refused")
                    elif ast and ast.get("sha") is not None:
                        elig.append(u)
            for i, g in enumerate(batch_groups(elig)):
                batches.append(Batch(sides[s], "%s_b%03d" % (s, i), g))
        pmap(batch_build, batches)
        runs = []
        for b in batches:
            if b.refuse:
                fallback += [(b.side.name, u) for u in b.units]
                continue
            runs += [(b, k, recs[b.side.name][u.id]) for k, u in enumerate(b.units)]
        pmap(lambda t: batch_run_cell(*t), runs)
        # a -Werror failure is a verdict of one cell: map it, then build the named cells alone
        alone = []
        for b in batches:
            for build, (cells, loose) in b.flag.items():
                for k, u in enumerate(b.units):
                    if loose or k in cells:
                        alone.append((b.side.name, u))
        alone = sorted(set((s, u.id) for s, u in alone))
        pmap(lambda t: recs[t[0]][t[1]].__setitem__("werr_alone", werr_alone(sides[t[0]], wset[t[1]].path("x"), "batches")), alone)
        for s, i in alone:
            recs[s][i]["astc_run"]["werr"] = recs[s][i].pop("werr_alone")
        for b in batches:
            for e in b.exe.values():
                rm(e)
        pmap(lambda t: recs[t[0]][t[1].id].__setitem__("astc_run", standalone_astc(sides[t[0]], t[1], "standalone")), fallback)
        # seeds: the standalone pipeline
        ex.phase = "standalone"
        pmap(lambda t: recs[t[0]][t[1].id].__setitem__("astc_run", standalone_astc(sides[t[0]], t[1])),
             [(s, u) for u in seeds_run for s in oracle_sides(u) if recs[s][u.id].get("astc") and not recs[s][u.id]["astc"].get("refuse")])
        for s, u in [(s, u) for u in seeds_run for s in oracle_sides(u)]:
            ast = recs[s][u.id].get("astc")
            if ast and ast.get("refuse"):
                recs[s][u.id]["astc_run"] = dict(refuse=ast["refuse"], werr=False, cc=False, runs={"G": {}, "F": {}}, how="refused")

    # ------------------------------------------------------------------------------------------------ classes
    def side_of(s, u):
        return classify.side_from_record(raw_record(recs[s][u.id]))

    def classify_unit(u):
        if u.id not in wset:
            return None
        h, b = side_of("head", u), side_of("base", u)
        if a.profile == "check" and h["chk"] is None and b["chk"] is None:
            return "OK", {}
        return classify.cell_class(h, b)

    classes = {}
    for u in work_units:
        classes[u.id] = classify_unit(u)

    # ------------------------------------------------------------------------------------------------ confirmation (A6)
    ex.phase = "confirmation"
    if a.profile != "check":
        blocking = [u for u in selected if classes[u.id][0] in classify.BLOCKING and any(recs[s][u.id].get("astc_run", {}).get("how") == "batch" for s in ("base", "head"))]
        pick, per_key = [], collections.Counter()
        for u in sorted(blocking, key=lambda u: (u.key, sha(u.id))):
            if per_key[u.key] < 2 and len(pick) < 24:
                per_key[u.key] += 1
                pick.append(u)
        chosen = {u.id for u in pick}
        rest = [u for u in selected if u.id not in chosen and any(recs[s][u.id].get("astc_run", {}).get("how") == "batch" for s in ("base", "head"))]
        rest.sort(key=lambda u: sha("own_grid-confirm|" + u.id))
        pick += rest[:12]
        conf = [(s, u) for u in pick for s in oracle_sides(u) if recs[s][u.id].get("astc_run", {}).get("how") == "batch"]
        res = pmap(lambda t: standalone_astc(sides[t[0]], t[1], "confirmation"), conf)
        for (s, u), g in zip(conf, res):
            old = recs[s][u.id]["astc_run"]
            d = run_disagreement(old, g)
            if d:
                disagree.append((u.id, s, d))
            recs[s][u.id]["astc_run"] = g
            recs[s][u.id]["confirmed"] = True
        for i, u in enumerate(pick):
            classes[u.id] = classify_unit(u)
    for x in sorted(disagree):
        print("BATCH-DISAGREES %s %s %s" % x)

    # ------------------------------------------------------------------------------------------------ INFRA: run again alone (R8)
    ex.phase = "standalone"
    infra = [u for u in work_units if classes[u.id] and classes[u.id][0] == "INFRA"]
    if infra:
        for u in infra:
            for s in oracle_sides(u):
                rc = recs[s][u.id]
                cell_legs(sides[s], u, rc, "standalone")
                rc["astc_run"] = standalone_astc(sides[s], u, "standalone")
            classes[u.id] = classify_unit(u)
    pool.shutdown()

    # ------------------------------------------------------------------------------------------------ reports
    return report(a, out, run_id, sides, ex, load0, uni, K, sunits, affected, by_art, selected, seeds_run, not_run, work_units, classes, recs, diff, sel,
                  expects, disagree, by_tier, in_class, side_of, oracle_sides)


def run_disagreement(old, new):
    """A run-time disagreement between a batch result and the standalone run of the same cell: exit, stdout, report kind or live count."""
    if old.get("refuse") or new.get("refuse"):
        return "" if old.get("refuse") == new.get("refuse") else "emit: %s against %s" % (old.get("refuse"), new.get("refuse"))
    for b in ("G", "F"):
        for n in ("a", "b"):
            x, y = old["runs"][b].get(n), new["runs"][b].get(n)
            if x is None and y is None:
                continue
            if x is None or y is None:
                return "%s %s: a run is missing" % (b, n)
            for f in ("rc", "osha", "kind", "live"):
                if b == "G" and f == "live":
                    continue
                if x[f] != y[f]:
                    return "%s at %s: %s %s against %s" % (b, n, f, x[f], y[f])
    return ""


def fmt_live(l):
    return "%d/%d" % l if l else "-"


def report(a, out, run_id, sides, ex, load0, uni, K, sunits, affected, by_art, selected, seeds_run, not_run, work_units, classes, recs, diff, sel, expects,
           disagree, by_tier, in_class, side_of, oracle_sides):
    HDR = ["id", "class", "status", "head_chk", "head_kind", "head_live", "base_chk", "base_kind", "base_live", "werr", "groups", "class_key",
           "tier", "owner", "deliv", "pay", "bind", "wrap", "cons", "ckind", "ctx"]
    rows, blocking, expected = [], [], []
    for u in sorted(work_units, key=lambda u: u.id):
        c = classes[u.id]
        if c is None:
            continue
        cls, per = c
        status = ""
        if cls in classify.BLOCKING:
            if any(e[0] == cls and e[1](u) for e in expects):
                status = "EXPECTED"
                expected.append(u)
            else:
                status = "BLOCKING"
                blocking.append(u)
        hk, hl = classify.group_summary(recs["head"][u.id].get("astc_run"))
        bk, bl = classify.group_summary(recs["base"][u.id].get("astc_run"))
        hw = bool((recs["head"][u.id].get("astc_run") or {}).get("werr"))
        bw = bool((recs["base"][u.id].get("astc_run") or {}).get("werr"))
        groups = ";".join("%s=%s:%s" % (g, pc, r.replace("\t", " ").replace("\n", " ")) for g, (pc, r) in sorted(per.items()))
        ax = u.axes
        rows.append([u.id, cls, status, recs["head"][u.id].get("chk") or "-", hk or "-", fmt_live(hl), recs["base"][u.id].get("chk") or "-", bk or "-",
                     fmt_live(bl), "both" if hw and bw else "head" if hw else "base" if bw else "-", groups or "-", u.key, u.tier] +
                    [ax.get(k, "-") for k in ("owner", "deliv", "pay", "bind", "wrap", "cons", "ckind", "ctx")])
    with open(os.path.join(out, "classes.tsv"), "w") as f:
        f.write("\n".join("\t".join(r) for r in [HDR] + rows) + "\n")
    with open(os.path.join(out, "results.jsonl"), "w") as f:
        wids = {x.id for x in work_units}
        for u in sorted(sunits, key=lambda u: u.id):
            for s in ("base", "head"):
                r = recs[s][u.id]
                f.write(json.dumps(dict(id=u.id, side=s, bin=sides[s].sha, sel=sigs(r) if "ref_a" in r else None, chk=r.get("chk"),
                                        ref={"a": r.get("ref_a"), "b": r.get("ref_b")}, mir={"a": r.get("mira"), "b": r.get("mirb")},
                                        astc=r.get("astc_run"), mirc=r.get("mirc_run"), emit={k: r.get(k) for k in ("astc", "mirc", "emir") if k in r},
                                        note=u.note, selected=u.id in wids), sort_keys=True) + "\n")
    open(os.path.join(out, "run_ids.txt"), "w").write("".join(u.id + "\n" for u in sorted(work_units, key=lambda u: u.id)))
    cnt = collections.Counter(r[1] for r in rows)
    infra_left = [r[0] for r in rows if r[1] == "INFRA"]
    # table.md and rows.md
    tm = ["# Blocking and BASE-KEPT cells", "", "| id | class | class key | head kind | head live | base kind | base live | head chk | base chk | statement |", "|---|---|---|---|---|---|---|---|---|---|"]
    for r in rows:
        if r[1] in classify.BLOCKING or r[1] == "BASE-KEPT":
            u = next(x for x in work_units if x.id == r[0])
            stmt = loop_statement(u.src) if u.src else ""
            tm.append("| %s | %s%s | %s | %s | %s | %s | %s | %s | %s | `%s`%s |" % (r[0], r[1], " (EXPECTED)" if r[2] == "EXPECTED" else "", r[11].replace("|", "\\|"), r[4], r[5], r[7], r[8], r[3], r[6],
                                                                              stmt.replace("|", "\\|"), (" (" + u.note + ")") if u.note else ""))
    open(os.path.join(out, "table.md"), "w").write("\n".join(tm) + "\n")
    kept = collections.defaultdict(list)
    for r in rows:
        if r[1] == "BASE-KEPT":
            kept[r[11]].append(r)
    rw = ["# BASE-KEPT cells by class key (FINDING-line drafts)", ""]
    for k in sorted(kept):
        rs = kept[k]
        rw.append("FINDING: base %s keeps a defect on %d cell(s) of class key %s, for example %s (%s); head kind %s, live %s against %s. Ids: %s" %
                  (sides["base"].sha[:12], len(rs), k, rs[0][0], rs[0][10].split(";")[0] if rs[0][10] != "-" else "", rs[0][4], rs[0][5], rs[0][8], ", ".join(r[0] for r in rs[:20])))
    open(os.path.join(out, "rows.md"), "w").write("\n".join(rw) + "\n")
    # summary
    reach = []
    for ax in ("owner", "deliv", "pay", "bind", "wrap", "cons", "ckind", "ctx"):
        tot, aff = collections.Counter(), collections.Counter()
        for u in uni:
            tot[u.axes[ax]] += 1
        for u in affected:
            if not u.seed:
                aff[u.axes[ax]] += 1
        reach.append("REACH %s %s" % (ax, " ".join("%s=%d/%d" % (v, aff[v], tot[v]) for v in sorted(tot))))
    cpu = dict(ex.cpu)
    tot_cpu = sum(cpu.values())
    s = []
    s.append("GRAMMAR %s" % a.grammar)
    s.append("ORACLE %s" % ORACLE)
    s.append("BASE %s %s" % (sides["base"].sha, a.base_bin))
    s.append("HEAD %s %s" % (sides["head"].sha, a.head_bin))
    s.append("PROFILE %s" % a.profile)
    s.append("CELLS %d (slice: %s)" % (len(uni), a.slice or "all"))
    s.append("AFFECTED %d (cells %d, seeds %d) by artifact: %s" % (len(affected), len([u for u in affected if not u.seed]), len([u for u in affected if u.seed]),
                                                                   " ".join("%s=%d" % (k, by_art.get(k, 0)) for k in ("chk", "ref", "mira", "astc", "mirc", "emir"))))
    s += reach
    s.append("RUN %d (ids in run_ids.txt)" % len(work_units))
    s.append("NOT-RUN %d" % len(not_run))
    s.append("SEEDS %d run of %d selected" % (len(seeds_run), len([u for u in sunits if u.seed])))
    s.append("CLASSES " + " ".join("%s=%d" % (k, cnt[k]) for k in sorted(cnt)))
    s.append("BLOCKING %d" % len(blocking))
    s.append("EXPECTED %d" % len(expected))
    s.append("DISAGREEMENTS %d" % len(disagree))
    s.append("INFRA %d" % len(infra_left))
    s.append("CPU-S selection %.1f batches %.1f confirmation %.1f standalone %.1f total %.1f" % (cpu.get("selection", 0), cpu.get("batches", 0), cpu.get("confirmation", 0),
                                                                                                cpu.get("standalone", 0), tot_cpu))
    s.append("LOAD start %.2f end %.2f" % (load0, load1()))
    s.append("JOBS %d" % a.jobs)
    text = "\n".join(s) + "\n"
    open(os.path.join(out, "summary.txt"), "w").write(text)
    print(text, end="")
    for u in blocking:
        r = next(x for x in rows if x[0] == u.id)
        print("BLOCKING-CELL %s %s %s" % (u.id, r[1], r[10]))
    for u in expected:
        r = next(x for x in rows if x[0] == u.id)
        print("EXPECTED %s %s %s" % (u.id, r[1], r[10]))
    for i in infra_left:
        print("INFRA %s" % i)
    # the round log
    if a.round_log:
        append_round(a, sides, classes, recs, K, blocking, side_of, uni)
    shutil.rmtree(ex.tmp, True)
    shutil.rmtree(ex.work, True)
    shutil.rmtree(ex.progs, True)
    if infra_left or disagree:
        return 3
    return 1 if blocking else 0


def loop_statement(src):
    t = " ".join(src.split())
    m = re.search(r"while i < n \{ (.*) i = i \+ 1; \}", t)
    own = re.findall(r"fn [fgw]\(.*?\}(?= (?:fn |pub fn ))", t)
    return (" ".join(own) + " " if own else "") + (m.group(1) if m else t)[:300]


def append_round(a, sides, classes, recs, K, blocking, side_of, uni):
    right_ids, notright, wrong, refused = [], [], 0, 0
    for u in K:
        if u.id not in classes or classes[u.id] is None:
            notright.append(u.id)
            continue
        hs = side_of("head", u)
        r = classify.right(hs)
        if r:
            right_ids.append(u.id)
        else:
            notright.append(u.id)
            if r is False:
                wrong += 1
            elif hs["chk"] is None and (hs["eng"].get("astc") or {}).get("refuse"):
                refused += 1
    n = len(right_ids)
    rec = dict(kind="round", round=a.round, head=sides["head"].sha, base=sides["base"].sha, grammar=a.grammar, oracle=ORACLE, profile=a.profile,
               slice=a.slice or "", class_slice=a.class_slice or "", block=len(blocking), head_only=sum(1 for u in blocking if classes[u.id][0] == "HEAD-ONLY"),
               head_worse=sum(1 for u in blocking if classes[u.id][0] == "HEAD-WORSE"),
               eng_new_refusal=sum(1 for u in blocking if classes[u.id][0] == "ENG-NEW-REFUSAL"), right=n, wrong=wrong, refused=refused,
               rho=round(n / (n + wrong), 3) if n + wrong else 0.0, blocking={u.id: classes[u.id][0] for u in blocking},
               right_ids=sorted(right_ids), notright_ids=sorted(notright))
    if a.head_src:
        rec["src_sha"] = tree_sha(a.head_src)
    with open(a.round_log, "a") as f:
        f.write(json.dumps(rec, sort_keys=True) + "\n")


# ----------------------------------------------------------------------------------------------------------------------- rounds
def read_log(path):
    rs = []
    for l in open(path):
        l = l.strip()
        if l:
            try:
                rs.append(json.loads(l))
            except ValueError:
                pass
    return rs


def main_rounds(a):
    recs = read_log(a.file)
    rounds = [r for r in recs if r.get("kind", "round") == "round"]
    esc = collections.Counter(r["round"] for r in recs if r.get("kind") == "escape")
    if not rounds:
        print("rounds: no round record in %s" % a.file, file=sys.stderr)
        return 2
    print("%5s %6s %6s %6s %8s %6s %4s %5s %4s" % ("round", "BLOCK", "RIGHT", "WRONG", "REFUSED", "rho", "NEW", "FLIP", "ESC"))
    rows = []
    for i, r in enumerate(rounds):
        prev = rounds[i - 1] if i else None
        new = len(set(r.get("blocking", {})) - set(prev.get("blocking", {}))) if prev else 0
        flip = len(set(prev.get("right_ids", [])) - set(r.get("right_ids", []))) if prev else 0
        e = esc.get(r["round"], 0)
        rows.append(dict(round=r["round"], block=r["block"], new=new, flip=flip, esc=e))
        print("%5d %6d %6d %6d %8d %6.3f %4d %5d %4d" % (r["round"], r["block"], r["right"], r["wrong"], r["refused"], r.get("rho", 0.0), new, flip, e))
    idx = next((i for i, r in enumerate(rows) if r["round"] >= 2), None)
    verdict = None
    if idx is not None:
        r2 = rows[idx]
        r1 = rows[idx - 1] if idx >= 1 else dict(block=0, new=0, flip=0, esc=0)
        why = []
        if r1["flip"] + r2["flip"] > 0 or r1["new"] + r2["new"] > 0:
            if r2["block"] > 0:
                why.append("T1 the hole moved: FLIP %d+%d, NEW %d+%d, BLOCK_2 %d" % (r1["flip"], r2["flip"], r1["new"], r2["new"], r2["block"]))
        if r2["block"] >= r1["block"] > 0:
            why.append("T2 no progress: BLOCK_2 %d >= BLOCK_1 %d" % (r2["block"], r1["block"]))
        if r1["esc"] > 0 and r2["esc"] > 0:
            why.append("T3 the class has no closure in the grammar: ESC_1 %d, ESC_2 %d" % (r1["esc"], r2["esc"]))
        if why:
            verdict = "STOP: re-plan (%s)" % "; ".join(why)
    last = rows[-1]
    if verdict is None:
        if last["block"] == 0 and last["esc"] == 0:
            verdict = "done: BLOCK 0 at round %d" % last["round"]
        elif last["round"] >= 3:
            verdict = "STOP: re-plan (round 3 is the last round and BLOCK is %d)" % last["block"]
        else:
            verdict = "one more round allowed (round 3 is the last)"
    print(verdict)
    return 0


# ----------------------------------------------------------------------------------------------------------------------- probe
def fingerprint(text):
    """The cell's statement as text: the loop body of main and the functions the cell wrote, whitespace and the count line normalised."""
    t = " ".join(text.split())
    t = re.sub(r"let n = [^;]*;", "let n = N;", t)
    acc = re.search(r"var (\w+) = 0; while i < n", t)
    if acc and acc.group(1) != "s":
        t = re.sub(r"\b%s\b" % acc.group(1), "s", t)       # the accumulator's name is no part of the statement
    m = re.search(r"while i < n \{ (.*?) i = i \+ 1; \}", t)
    own = sorted(re.findall(r"fn [fgw]\([^{]*\{.*?\}(?= (?:fn |pub fn |unique |impl ))", t))
    return (tuple(x.lower() for x in own), (m.group(1) if m else t).lower())


def main_probe(a):
    err = validate_bins(a)
    if err:
        print("run.py: " + err, file=sys.stderr)
        return 2
    a.base_std = a.base_std or default_std(a.base_bin)
    a.head_std = a.head_std or default_std(a.head_bin)
    if not a.base_std or not a.head_std:
        print("run.py: no std root: pass --base-std and --head-std", file=sys.stderr)
        return 2
    run_id = time.strftime("%Y%m%d-%H%M%S") + "-%d" % os.getpid()
    out = os.path.abspath(a.out or os.path.join(REPO, "scratch", "own_grid", "probe-" + run_id))
    os.makedirs(out, exist_ok=True)
    ex = Exec(out, a.cc, float(os.environ.get("OWN_GRID_WALL_S", "1200")))
    ex.phase = "standalone"
    sides = {"base": Side("base", a.base_bin, a.base_std, ex), "head": Side("head", a.head_bin, a.head_std, ex)}
    rows, _ = gen.grid("G1")
    fp = {}
    for id_, tier, cell7, src in rows:
        fp.setdefault(fingerprint(src), cell7)
    rc = 0
    for f in a.files:
        text = open(f).read()
        u = seed_unit(ex, os.path.basename(f), text, None, {})
        recs = {"base": {}, "head": {}}
        for s in ("base", "head"):
            r = recs[s]
            fill(sides[s], u, r, {"mira", "astc"})
            if not r["chk"] and r["ref_a"]["rc"] not in WALLS:
                cell_legs(sides[s], u, r)
                r["literal"] = u.literal
                if r["astc"].get("refuse"):
                    r["astc_run"] = dict(refuse=r["astc"]["refuse"], werr=False, cc=False, runs={"G": {}, "F": {}})
                else:
                    r["astc_run"] = standalone_astc(sides[s], u)
        hs = classify.side_from_record(raw_record(recs["head"]))
        bs = classify.side_from_record(raw_record(recs["base"]))
        cls, per = classify.cell_class(hs, bs)
        cell7 = fp.get(fingerprint(text))
        key = gen.class_key(cell7) if cell7 else "ESCAPE"
        print("%s: %s %s" % (f, cls, ";".join("%s=%s:%s" % (g, c, r) for g, (c, r) in sorted(per.items()))))
        print("class: %s" % key)
        if key == "ESCAPE" and cls in classify.BLOCKING and a.round_log:
            with open(a.round_log, "a") as lf:
                lf.write(json.dumps(dict(kind="escape", round=a.round if a.round is not None else 0, file=os.path.basename(f), cls=cls), sort_keys=True) + "\n")
    if not a.out:
        shutil.rmtree(out, True)
    return rc


# ----------------------------------------------------------------------------------------------------------------------- CLI
def parser():
    p = argparse.ArgumentParser(prog="run.py", description=__doc__.split("\n\n")[0])
    p.add_argument("--base-bin")
    p.add_argument("--head-bin")
    p.add_argument("--base-std")
    p.add_argument("--head-std")
    p.add_argument("--cc", default="gcc", help="the C compiler command (the tests pass the stub)")
    p.add_argument("--out")
    return p


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] == "rounds":
        p = argparse.ArgumentParser(prog="run.py rounds")
        p.add_argument("file")
        return main_rounds(p.parse_args(argv[1:]))
    if argv and argv[0] == "probe":
        p = parser()
        p.add_argument("--round-log")
        p.add_argument("--round", type=int)
        p.add_argument("files", nargs="+")
        return main_probe(p.parse_args(argv[1:]))
    p = parser()
    p.add_argument("--grammar", default=GRAMMAR)
    p.add_argument("--slice")
    p.add_argument("--profile", choices=("fast", "full", "check"), default="fast")
    p.add_argument("--cells", type=int)
    p.add_argument("--jobs", type=int, default=4)
    p.add_argument("--changed", nargs="+")
    p.add_argument("--expect", action="append")
    p.add_argument("--head-src")
    p.add_argument("--round-log")
    p.add_argument("--round", type=int)
    p.add_argument("--class-slice")
    p.add_argument("--no-seeds", action="store_true")
    p.add_argument("--seeds-tsv", default=os.path.join(HERE, "seeds", "seeds.tsv"))
    a = p.parse_args(argv)
    try:
        return main_run(a)
    except KeyboardInterrupt:
        return 2
    except Exception:
        traceback.print_exc()
        return 2


if __name__ == "__main__":
    sys.exit(main())
