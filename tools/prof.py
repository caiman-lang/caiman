#!/usr/bin/env python3
"""prof.py: reader and exporter for the Caiman profile format v1 (docs/spec/PROFILING.md, section 4).

Standard library only. No network, no external profiler.
Exit codes: 0 ok, 1 usage or IO error, 2 invalid profile.

Subcommands: top, tree, flame, timeline, diff, html, resolve, stamp, export.
"""
import argparse
import bisect
import copy
import datetime
import gzip
import json
import math
import os
import re
import shutil
import struct
import subprocess
import sys
import zlib
from collections import Counter
from xml.sax.saxutils import escape as xesc

FORMAT = "caiman-prof"
VERSION = 1
HEAP_VALUES = ("alloc_objects", "alloc_space", "inuse_objects", "inuse_space")
HEX_RE = re.compile(r"^0x[0-9a-fA-F]+$")
NAME_W = 44
BAR_W = 40
DEFAULT_HZ = 100
STAMP_LABEL = "C via gcc -O2"
UNKNOWN_FRAME = "[unknown]"
NO_FRAMES = "(no frames)"
NO_RIVERFLOW = "(no riverflow)"                # lane 403 (B-1153): t -2, a sample taken while no riverflow was running
PAST_TABLE = "(riverflows past 8191)"          # t -1: a riverflow numbered 8192 or more (they share one record); old profiles also put -2 here
LIVE_WAIT_S = 10.0                             # lane 403: `live` waits this long for a snapshot (--timeout)
LIVE_TIMEOUT_ENV = "CAIMAN_PROF_LIVE_TIMEOUT"
LIVE_STEP_S = 0.02
ENTRY_FRAMES = ("__start_context", "_start", "__libc_start_main", "__libc_start_call_main")  # never below a logical frame
ENTRY_CNAME_RE = re.compile(r"^.+?__main(?:__i[0-9a-f]+)?((?:__body|_step|_new|_drop)?(?:\.[^.]+)*)$")
TYPE_KEYS = (("cpu", "samples"), ("wall", "samples"), ("heap", "alloc_objects"),
             ("heap", "alloc_space"), ("heap", "inuse_objects"), ("heap", "inuse_space"))
TIMELINE_CODES = 9   # lane 402: 0 dispatch, 1 ready, 2 wake, 3 end, 4 block recv, 5 send, 6 join, 7 fd_read, 8 fd_write
TIMELINE_GLYPH = {0: "#", 1: ".", 2: ".", 3: " ", 4: "r", 5: "s", 6: "j", 7: "f", 8: "f"}
TIMELINE_LABEL_W = 24
TIMELINE_LEGEND = ("legend: # running  . queued  r recv  s send  j join  f descriptor  ? earlier events overwritten  "
                   "(blank: not started or finished)")
BLOCK_KINDS = ("recv", "send", "join", "fd_read", "fd_write")
BLOCK_LABELS = {"recv": "(blocked: recv chan %d)", "send": "(blocked: send chan %d)", "join": "(blocked: join)",
                "fd_read": "(blocked: fd read)", "fd_write": "(blocked: fd write)"}
PPROF_TYPES = {
    "cpu": [("samples", "count"), ("cpu", "nanoseconds")],
    "wall": [("samples", "count"), ("wall", "nanoseconds")],
    "block": [("contentions", "count"), ("delay", "nanoseconds")],
    "heap": [("alloc_objects", "count"), ("alloc_space", "bytes"),
             ("inuse_objects", "count"), ("inuse_space", "bytes")],
}


class ProfileError(Exception):
    """Invalid profile content: exit 2."""


class UsageError(Exception):
    """Usage or IO problem: exit 1."""


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.print_usage(sys.stderr)
        sys.stderr.write("prof: %s\n" % message)
        sys.exit(1)


def note(msg):
    sys.stderr.write(msg + "\n")


def isint(x):
    return isinstance(x, int) and not isinstance(x, bool)


def isnum(x):
    return isinstance(x, (int, float)) and not isinstance(x, bool)


# ---------------------------------------------------------------- loading

def validate(raw, path):
    def bad(msg):
        raise ProfileError("%s: %s" % (path, msg))

    if not isinstance(raw, dict):
        bad("top level is not a JSON object")
    if raw.get("format") != FORMAT:
        bad("format is %r, expected %r" % (raw.get("format"), FORMAT))
    if not isint(raw.get("version")) or raw["version"] != VERSION:
        bad("version is %r, this tool reads version %d" % (raw.get("version"), VERSION))
    funcs = raw.get("functions")
    if not isinstance(funcs, list):
        bad("functions must be a list")
    ids = set()
    for i, f in enumerate(funcs):
        if not isinstance(f, dict) or not isint(f.get("id")):
            bad("functions[%d] has no integer id" % i)
        if f["id"] in ids:
            bad("duplicate function id %d" % f["id"])
        ids.add(f["id"])
        if not isinstance(f.get("name"), str):
            bad("functions[%d].name must be a string" % i)
    for key in ("cpu", "wall"):
        check_samples(raw.get(key, []), key, ids, bad, heap=False)
    heap = raw.get("heap", {})
    if not isinstance(heap, dict):
        bad("heap must be an object")
    check_samples(heap.get("samples", []), "heap.samples", ids, bad, heap=True)
    check_block(raw.get("block", []), ids, bad)
    if "timeline" in raw:
        check_timeline(raw["timeline"], bad)
    for key in ("run", "build", "binary", "provenance"):
        if key in raw and not isinstance(raw[key], dict):
            bad("%s must be an object" % key)
    if "riverflows" in raw and not isinstance(raw["riverflows"], list):
        bad("riverflows must be a list")
    if isinstance(raw.get("run"), dict) and "timing" in raw["run"] and not isinstance(raw["run"]["timing"], bool):
        bad("run.timing must be a boolean")
    run = raw.get("run")
    if isinstance(run, dict):   # lane 403: the live snapshot keys (additive; a profile without them is valid)
        if "snapshots" in run and (not isint(run["snapshots"]) or run["snapshots"] < 0):
            bad("run.snapshots must be an integer >= 0")
        for key in ("final", "atomic"):
            if key in run and not isinstance(run[key], bool):
                bad("run.%s must be a boolean" % key)
    return raw


def check_samples(lst, where, ids, bad, heap):
    if not isinstance(lst, list):
        bad("%s must be a list" % where)
    for i, smp in enumerate(lst):
        w = "%s[%d]" % (where, i)
        if not isinstance(smp, dict):
            bad("%s is not an object" % w)
        s = smp.get("s")
        if not isinstance(s, list):
            bad("%s.s must be a list" % w)
        for x in s:
            if not isint(x):
                bad("%s.s holds a non-integer" % w)
            if x not in ids:
                bad("%s.s refers to function %d, which does not exist" % (w, x))
        if heap:
            for k in HEAP_VALUES:
                if not isnum(smp.get(k)) or smp[k] < 0:
                    bad("%s.%s must be a number >= 0" % (w, k))
        else:
            n = smp.get("n")
            if not isint(n) or n < 0:
                bad("%s.n must be an integer >= 0" % w)
        if "t" in smp and not isint(smp["t"]):
            bad("%s.t must be an integer" % w)
        pc = smp.get("pc")
        if pc is not None:
            if not isinstance(pc, list) or not all(isinstance(p, str) and HEX_RE.match(p) for p in pc):
                bad("%s.pc must be a list of hex address strings" % w)


def check_block(lst, ids, bad):
    """The block profile (lane 398): one record per (stack, riverflow, kind, channel) with the count and the delay in ns."""
    if not isinstance(lst, list):
        bad("block must be a list")
    for i, b in enumerate(lst):
        w = "block[%d]" % i
        if not isinstance(b, dict):
            bad("%s is not an object" % w)
        s = b.get("s")
        if not isinstance(s, list):
            bad("%s.s must be a list" % w)
        for x in s:
            if not isint(x):
                bad("%s.s holds a non-integer" % w)
            if x not in ids:
                bad("%s.s refers to function %d, which does not exist" % (w, x))
        if b.get("kind") not in BLOCK_KINDS:
            bad("%s.kind is %r, expected one of %s" % (w, b.get("kind"), ", ".join(BLOCK_KINDS)))
        if not isint(b.get("chan")):
            bad("%s.chan must be an integer" % w)
        for k in ("n", "ns", "max_ns"):
            if not isint(b.get(k)) or b[k] < 0:
                bad("%s.%s must be an integer >= 0" % (w, k))
        if "t" in b and not isint(b["t"]):
            bad("%s.t must be an integer" % w)


def check_timeline(tl, bad):
    """The timeline (lane 402): the newest events of the ring, [t_ns, riverflow number, code 0 to 8, channel number or -1], in time order."""
    if not isinstance(tl, dict):
        bad("timeline must be an object")
    for k in ("capacity", "total", "kept", "dropped"):
        if not isint(tl.get(k)) or tl[k] < 0:
            bad("timeline.%s must be an integer >= 0" % k)
    ev = tl.get("events")
    if not isinstance(ev, list):
        bad("timeline.events must be a list")
    if tl["kept"] != len(ev):
        bad("timeline.kept is %d but events has %d entries" % (tl["kept"], len(ev)))
    if tl["total"] < tl["kept"]:
        bad("timeline.total %d is less than kept %d" % (tl["total"], tl["kept"]))
    if tl["dropped"] != tl["total"] - tl["kept"]:
        bad("timeline.dropped is %d, expected total - kept = %d" % (tl["dropped"], tl["total"] - tl["kept"]))
    if tl["kept"] > tl["capacity"]:
        bad("timeline.kept %d is more than capacity %d" % (tl["kept"], tl["capacity"]))
    last = 0
    for i, e in enumerate(ev):
        if not isinstance(e, list) or len(e) != 4 or not all(isint(x) for x in e):
            bad("timeline.events[%d] holds a non-integer (or is not [t, riverflow, code, channel])" % i)
        if not 0 <= e[2] < TIMELINE_CODES:
            bad("timeline.events[%d] has code %d, expected 0 to %d" % (i, e[2], TIMELINE_CODES - 1))
        if e[0] < last:
            bad("timeline.events[%d] goes back in time (%d after %d)" % (i, e[0], last))
        last = e[0]


def load_raw(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            text = f.read()
    except OSError as e:
        raise UsageError("cannot read %s: %s" % (path, e.strerror))
    except UnicodeDecodeError as e:
        raise ProfileError("%s: not UTF-8 text (%s)" % (path, e))
    try:
        raw = json.loads(text)
    except ValueError as e:
        raise ProfileError("%s: not JSON (%s)" % (path, e))
    return validate(raw, path)


def has_pc(raw):
    for key in ("cpu", "wall"):
        if any("pc" in smp for smp in raw.get(key, [])):
            return True
    return any("pc" in smp for smp in raw.get("heap", {}).get("samples", []))


def find_binary(explicit, raw, profile_path):
    candidates = [explicit] if explicit else []
    recorded = raw.get("binary", {}).get("path")
    if recorded:
        candidates.append(recorded)
        if not os.path.isabs(recorded):
            candidates.append(os.path.join(os.path.dirname(os.path.abspath(profile_path)), recorded))
    for c in candidates:
        if c and os.path.isfile(c):
            return c
    return None


class Prof:
    """A loaded, validated profile. Stacks are tuples of function ids, outer to inner."""

    def __init__(self, raw, path):
        self.raw = raw
        self.path = path
        self.funcs = {f["id"]: f for f in raw["functions"]}
        hz = raw.get("run", {}).get("hz")
        self.hz = hz if isnum(hz) and hz > 0 else DEFAULT_HZ
        self.program = raw.get("program", "")
        self.riverflows = {r["id"]: r for r in raw.get("riverflows", []) if isinstance(r, dict) and isint(r.get("id"))}
        self.block_leaves = {}

    def block_leaf(self, kind, chan):
        """The synthetic leaf of a block record, as wall mode names one: (blocked: recv chan 7). Added to funcs on first use,
        so only the commands that read the block profile see it."""
        key = (kind, chan if kind in ("recv", "send") else -1)
        if key not in self.block_leaves:
            fid = max(self.funcs, default=-1) + 1
            label = BLOCK_LABELS[kind] % chan if kind in ("recv", "send") else BLOCK_LABELS[kind]
            self.funcs[fid] = {"id": fid, "name": label, "cname": "", "file": "", "line": 0, "pkg": "", "kind": "synthetic"}
            self.block_leaves[key] = fid
        return self.block_leaves[key]

    def name(self, fid):
        f = self.funcs.get(fid)
        return f["name"] if f else "?%s" % fid

    def loc(self, fid):
        f = self.funcs.get(fid, {})
        file = f.get("file") or ""
        if file and f.get("line"):
            return "%s:%s" % (file, f["line"])
        return file


def load_profile(path, binary=None):
    raw = load_raw(path)
    if has_pc(raw):
        found = find_binary(binary, raw, path)
        if found:
            raw = resolve_raw(raw, found)
        else:
            note("note: %s has native pc fields but no binary was found; showing logical stacks only "
                 "(pass --binary PATH)" % path)
    return Prof(raw, path)


def records(prof, kind):
    """Flatten samples of one kind to (stack, vals, t, arena). vals keys: 'samples', HEAP_VALUES, or 'ns' and 'count' (block)."""
    out = []
    if kind == "block":
        # vals: ns (the delay, default) and count; the group label of --by channel travels in the arena slot.
        for b in prof.raw.get("block", []):
            leaf = prof.block_leaf(b["kind"], b["chan"])
            out.append((tuple(b["s"]) + (leaf,), {"ns": b["ns"], "count": b["n"]}, b.get("t"), prof.funcs[leaf]["name"]))
        return out
    if kind == "heap":
        for smp in prof.raw.get("heap", {}).get("samples", []):
            out.append((tuple(smp["s"]), {k: smp[k] for k in HEAP_VALUES}, smp.get("t"), smp.get("arena") or ""))
    else:
        for smp in prof.raw.get(kind, []):
            out.append((tuple(smp["s"]), {"samples": smp["n"]}, smp.get("t"), ""))
    return out


def total_of(recs, valkey):
    return sum(vals[valkey] for _, vals, _, _ in recs)


# ---------------------------------------------------------------- ELF symbols and resolve

class Elf:
    """ELF64 little-endian .symtab reader (struct only)."""

    def __init__(self, path):
        try:
            with open(path, "rb") as f:
                data = f.read()
        except OSError as e:
            raise UsageError("cannot read binary %s: %s" % (path, e.strerror))
        if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
            raise ProfileError("%s: not an ELF64 little-endian file" % path)
        self.anchor = None
        self.syms = []
        try:
            shoff = struct.unpack_from("<Q", data, 0x28)[0]
            shentsize, shnum = struct.unpack_from("<HH", data, 0x3A)
            # Elf64_Shdr: name, type, flags, addr, offset, size, link, info, addralign, entsize
            secs = [struct.unpack_from("<IIQQQQIIQQ", data, shoff + i * shentsize) for i in range(shnum)]
            for sec in secs:
                if sec[1] != 2:  # SHT_SYMTAB
                    continue
                off, size, link, ent = sec[4], sec[5], sec[6], sec[9] or 24
                strtab = secs[link][4]
                for k in range(size // ent):
                    st_name, st_info, _, st_shndx, st_value, st_size = struct.unpack_from(
                        "<IBBHQQ", data, off + k * ent)
                    kind = st_info & 0xF
                    if kind not in (1, 2) or st_shndx == 0:  # OBJECT, FUNC, defined only
                        continue
                    name = read_cstr(data, strtab + st_name)
                    if name == "rt_prof_anchor":
                        self.anchor = st_value
                    if st_size and st_value:
                        self.syms.append((st_value, st_value + st_size, name))
        except (struct.error, IndexError) as e:
            raise ProfileError("%s: malformed ELF (%s)" % (path, e))
        self.syms.sort(key=lambda s: (s[0], -(s[1] - s[0])))
        self.starts = [s[0] for s in self.syms]

    def lookup(self, addr):
        i = bisect.bisect_right(self.starts, addr) - 1
        for j in range(i, max(-1, i - 8), -1):
            start, end, name = self.syms[j]
            if start <= addr < end:
                return name
        return None


def read_cstr(data, off):
    end = data.find(b"\0", off)
    if end < 0:
        end = len(data)
    return data[off:end].decode("utf-8", "replace")


def addr2line_map(binary, addrs):
    exe = shutil.which("addr2line")
    if exe is None:
        note("note: addr2line not installed; --lines skipped")
        return {}
    addrs = sorted(addrs)
    if not addrs:
        return {}
    try:
        out = subprocess.run([exe, "-e", binary, "-f", "-C"] + ["0x%x" % a for a in addrs],
                             capture_output=True, text=True, timeout=120, check=False).stdout
    except (OSError, subprocess.TimeoutExpired) as e:
        note("note: addr2line failed (%s); --lines skipped" % e)
        return {}
    lines = out.splitlines()
    res = {}
    for i, a in enumerate(addrs):
        if 2 * i + 1 >= len(lines):
            break
        res["0x%x" % a] = lines[2 * i + 1].strip()
    return res


def resolve_raw(raw, binary, want_lines=False):
    """Return a copy of raw whose pc lists are replaced by runtime/caiman frames (spec section 3)."""
    elf = Elf(binary)
    if elf.anchor is None:
        raise ProfileError("%s: no rt_prof_anchor symbol; cannot find the PIE base" % binary)
    anchor = raw.get("binary", {}).get("anchor")
    if not isinstance(anchor, str) or not HEX_RE.match(anchor):
        raise ProfileError("binary.anchor is missing or not a hex address; cannot resolve pc")
    base = int(anchor, 16) - elf.anchor
    raw = copy.deepcopy(raw)
    funcs = raw["functions"]
    by_cname = {}
    for f in funcs:
        if isinstance(f.get("cname"), str) and f["cname"]:
            by_cname.setdefault(f["cname"], f["id"])
    steps = {c + "_step": fid for c, fid in by_cname.items()}
    fn_by_id = {f["id"]: f for f in funcs}
    cname_of = {f["id"]: f.get("cname") for f in funcs}
    next_id = max([f["id"] for f in funcs] or [-1]) + 1
    added = {}

    def fid_for(sym):
        nonlocal next_id
        if sym in by_cname:
            return by_cname[sym]
        if sym in steps:
            return steps[sym]
        if sym in added:
            return added[sym]
        ctor = re.match(r"^(.+)_(new|drop)$", sym)
        if ctor and ctor.group(1) in by_cname:
            # a frame constructor or destructor of a Caiman function: same file and line, named `<fn>:new|drop`
            base = fn_by_id[by_cname[ctor.group(1)]]
            funcs.append({"id": next_id, "name": "%s:%s" % (base["name"], ctor.group(2)), "cname": sym,
                          "file": base.get("file", ""), "line": base.get("line", 0), "pkg": base.get("pkg", ""),
                          "kind": "caiman", "maxdepth_run": 0, "maxdepth_seen": 0})
            added[sym] = next_id
            next_id += 1
            return added[sym]
        caiman = "__" in sym and not sym.startswith(("_", "rt_"))
        funcs.append({"id": next_id, "name": sym, "cname": sym, "file": "", "line": 0,
                      "pkg": sym.split("__", 1)[0] if caiman else "runtime",
                      "kind": "caiman" if caiman else "runtime", "maxdepth_run": 0, "maxdepth_seen": 0})
        added[sym] = next_id
        next_id += 1
        return added[sym]

    def resolve_pcs(stack, pcs):
        names = [elf.lookup(int(p, 16) - base) or UNKNOWN_FRAME for p in pcs]  # leaf first
        if stack:
            top = cname_of.get(stack[-1])
            if top and top + "_step" in names:
                names = names[:names.index(top + "_step")]
            else:  # no cut symbol: the walk reached the base of the coroutine stack and went on into the process entry
                names = names[:min([names.index(e) for e in ENTRY_FRAMES if e in names] or [len(names)])]
        return list(stack) + [fid_for(n) for n in reversed(names)]

    lines = None
    if want_lines:
        addrs = set()
        for smp in list(raw.get("cpu", [])) + list(raw.get("wall", [])) + raw.get("heap", {}).get("samples", []):
            for p in smp.get("pc", []):
                addrs.add(int(p, 16) - base)
        lines = addr2line_map(binary, addrs)

    def fold(samples, heap):
        acc = {}
        for smp in samples:
            stack = tuple(smp["s"])
            if "pc" in smp:
                stack = tuple(resolve_pcs(stack, smp.pop("pc")))
            t = smp.get("t")
            if heap:
                key = (stack, t, smp.get("site"), smp.get("arena") or "")
                vals = [smp[k] for k in HEAP_VALUES]
            else:
                key = (stack, t, None, "")
                vals = [smp["n"]]
            acc[key] = [a + b for a, b in zip(acc[key], vals)] if key in acc else vals
        out = []
        for (stack, t, site, arena), vals in acc.items():
            item = {"s": list(stack)}
            if t is not None:
                item["t"] = t
            if heap:
                if site is not None:
                    item["site"] = site
                if arena:
                    item["arena"] = arena
                item.update(dict(zip(HEAP_VALUES, vals)))
            else:
                item["n"] = vals[0]
            out.append(item)
        return out

    raw["cpu"] = fold(raw.get("cpu", []), False)
    raw["wall"] = fold(raw.get("wall", []), False)
    if "heap" in raw:
        raw["heap"]["samples"] = fold(raw["heap"].get("samples", []), True)
    if lines is not None:
        raw["lines"] = lines
    return raw


# ---------------------------------------------------------------- sample types and tables

def add_type_args(p, block=True):
    g = p.add_argument_group("sample type (default --cpu)")
    g.add_argument("--cpu", action="store_true", help="CPU samples (default)")
    g.add_argument("--wall", action="store_true", help="wall-clock samples, including blocked riverflows")
    if block:
        g.add_argument("--block", action="store_true", help="block profile (CAIMAN_PROF=block): the delay of every wait, in ns")
        g.add_argument("--block-count", action="store_true", help="block profile, counting waits (implies --block)")
    g.add_argument("--heap", action="store_true", help="heap samples (default value inuse_space)")
    for v in HEAP_VALUES:
        g.add_argument("--" + v, action="store_true", help="heap value %s (implies --heap)" % v)


def sample_type(args):
    block_count = getattr(args, "block_count", False)
    kinds = [k for k in ("cpu", "wall", "block", "heap") if getattr(args, k, False) or (k == "block" and block_count)]
    vals = [v for v in HEAP_VALUES if getattr(args, v)]
    if len(kinds) > 1:
        raise UsageError("choose one of --cpu, --wall, --block, --heap")
    if vals and kinds and kinds[0] != "heap":
        raise UsageError("--%s needs --heap" % vals[0])
    if len(vals) > 1:
        raise UsageError("choose one heap value")
    kind = kinds[0] if kinds else ("heap" if vals else "cpu")
    if kind == "heap":
        return kind, (vals[0] if vals else "inuse_space")
    if kind == "block":
        return kind, ("count" if block_count else "ns")
    return kind, "samples"


def pct(n, total):
    return "%.2f%%" % (100.0 * n / total) if total else "0.00%"


def trunc(s, width=NAME_W):
    return s if len(s) <= width else s[:width - 3] + "..."


def group_key(prof, by, stack, t, arena):
    if by == "arena":
        return arena or "(none)"
    if by == "channel":
        return arena or "(none)"   # a block record carries its (blocked: kind chan N) label in the arena slot
    if by == "riverflow":
        if t is None:
            return "(no task)"
        if t == -2:
            return NO_RIVERFLOW
        if t == -1:
            return PAST_TABLE
        rf = prof.riverflows.get(t, {})
        return "#%d %s" % (t, rf.get("name") or "task %d" % t)
    # package: the innermost Caiman frame of the logical stack
    for fid in reversed(stack):
        f = prof.funcs.get(fid)
        if f and f.get("kind") == "caiman":
            return f.get("pkg") or "(none)"
    if stack:
        return prof.funcs[stack[-1]].get("pkg") or "(none)"
    return NO_FRAMES


def top_rows(prof, recs, valkey, by):
    flat, cum = Counter(), Counter()
    for stack, vals, t, arena in recs:
        v = vals[valkey]
        if by == "function":
            leaf = stack[-1] if stack else None
            flat[leaf] += v
            for fid in (set(stack) or {None}):
                cum[fid] += v
        else:
            key = group_key(prof, by, stack, t, arena)
            flat[key] += v
            cum[key] += v
    rows = []
    for k in set(flat) | set(cum):
        if by == "function":
            lab, loc = (NO_FRAMES, "") if k is None else (prof.name(k), prof.loc(k))
        else:
            lab, loc = k, ""
        rows.append((lab, loc, flat[k], cum[k]))
    rows.sort(key=lambda r: (-r[2], -r[3], r[0]))
    return rows


def header(prof, kind, valkey, total):
    unit = "bytes" if valkey.endswith("space") else ("objects" if valkey.endswith("objects") else "samples")
    if kind == "block":
        unit = "ns" if valkey == "ns" else "waits"
    extra = ""
    if kind in ("cpu", "wall"):
        extra = "  (~%.2f s at %g Hz)" % (total / prof.hz, prof.hz)
    return "# %s  %s:%s  total %s %s%s  [%s]" % (
        prof.program or "profile", kind, valkey, format(total, ",.0f"), unit, extra, os.path.basename(prof.path))


def cmd_top(args):
    prof = load_profile(args.file, args.binary)
    kind, valkey = sample_type(args)
    by = "riverflow" if args.riverflows else args.by
    if by == "channel" and kind != "block":
        raise UsageError("--by channel needs --block")
    recs = records(prof, kind)
    total = total_of(recs, valkey)
    print(header(prof, kind, valkey, total))
    if total <= 0:
        print("no %s samples in this profile" % kind)
        return 0
    label = {"function": "function", "package": "package", "arena": "arena", "riverflow": "riverflow", "channel": "wait (kind, channel)"}[by]
    print("%12s %7s %12s %7s  %-*s  file:line" % ("flat", "flat%", "cum", "cum%", NAME_W, label))
    for lab, loc, flat, cum in top_rows(prof, recs, valkey, by)[:args.n]:
        print("%12s %7s %12s %7s  %-*s  %s" % (format(flat, ",.0f"), pct(flat, total), format(cum, ",.0f"),
                                              pct(cum, total), NAME_W, trunc(lab), loc))
    if by == "riverflow":
        print()
        print_riverflow_table(prof)
    return 0


# ---------------------------------------------------------------- live (lane 403, B-901)

def snapshot_state(path):
    """(run.snapshots, identity) of the profile file: (0, None) when it is absent or not a profile. The identity (mtime, size, inode)
    changes with every snapshot (the runtime renames a new file over the path) and tells a new run from the file of an older one."""
    try:
        st = os.stat(path)
        with open(path, encoding="utf-8") as f:
            raw = json.load(f)
    except (OSError, ValueError):
        return 0, None
    run = raw.get("run") if isinstance(raw, dict) else None
    n = run.get("snapshots") if isinstance(run, dict) else None
    return (n if isint(n) and n >= 0 else 0), (st.st_mtime_ns, st.st_size, st.st_ino)


def wait_for_snapshot(path, before, timeout, step):
    """Waits (a bounded loop of this tool) until the file holds a snapshot newer than `before` (a snapshot_state): a larger
    run.snapshots, or a changed file that says snapshot 1 or more and is not the final write (the program was restarted, so the
    count began again). Returns the count, or None at the timeout. A file that does not parse yet is not a snapshot."""
    import time
    before_n, before_id = before
    deadline = time.monotonic() + timeout
    while True:
        n, ident = snapshot_state(path)
        if ident is not None and (n > before_n or (ident != before_id and n >= 1 and not _is_final(path))):
            return n
        if time.monotonic() >= deadline:
            return None
        time.sleep(step)


def _is_final(path):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f).get("run", {}).get("final") is True
    except (OSError, ValueError, AttributeError):
        return False


def catches_sigusr1(pid, proc_root="/proc"):
    """True when /proc/PID/status says the process has a handler for SIGUSR1 (signal 10): SigCgt bit 9."""
    with open("%s/%d/status" % (proc_root, pid), encoding="utf-8") as f:
        for line in f:
            if line.startswith("SigCgt:"):
                return bool(int(line.split()[1], 16) & (1 << 9))
    return False


def is_profile_process(pid, proc_root="/proc"):
    """True when /proc/PID/environ sets non-empty CAIMAN_PROF or /proc/PID/exe defines rt_prof_anchor."""
    try:
        with open("%s/%d/environ" % (proc_root, pid), "rb") as f:
            for item in f.read().split(b"\0"):
                if item.startswith(b"CAIMAN_PROF=") and len(item) > 12:
                    return True
    except OSError:
        pass
    exe = "%s/%d/exe" % (proc_root, pid)
    if os.path.exists(exe):
        try:
            return Elf(exe).anchor is not None
        except (ProfileError, UsageError, OSError):
            pass
    return False


def live_path(args, pid, proc_root="/proc"):
    """The profile path: --file, else CAIMAN_PROF_OUT of the program (/proc/PID/environ), else caiman.prof.json in its cwd."""
    if args.file:
        return args.file
    try:
        with open("%s/%d/environ" % (proc_root, pid), "rb") as f:
            for item in f.read().split(b"\0"):
                if item.startswith(b"CAIMAN_PROF_OUT=") and len(item) > 16:
                    return os.path.join(os.readlink("%s/%d/cwd" % (proc_root, pid)), os.fsdecode(item[16:]))
        return os.path.join(os.readlink("%s/%d/cwd" % (proc_root, pid)), "caiman.prof.json")
    except OSError as e:
        raise UsageError("cannot read the environment or cwd of PID %d (%s); pass --file" % (pid, e.strerror))


def resolve_live_timeout(cli_timeout, environ=None):
    """Resolve and validate the live snapshot wait timeout (CLI --timeout > env > LIVE_WAIT_S)."""
    env = os.environ if environ is None else environ
    if cli_timeout is not None:
        val, src = cli_timeout, "--timeout"
    else:
        raw = env.get(LIVE_TIMEOUT_ENV)
        if raw is None or raw == "":
            return LIVE_WAIT_S
        src = LIVE_TIMEOUT_ENV
        try:
            val = float(raw)
        except ValueError:
            raise UsageError("%s must be a positive finite number of seconds, got %r" % (src, raw))
    if not math.isfinite(val) or val <= 0:
        raise UsageError("%s must be a positive finite number of seconds, got %r" % (src, val))
    return val


def cmd_live(args):
    """Asks a running profile build for a snapshot (SIGUSR1), waits for the new file and prints the `top` table of it."""
    import signal
    timeout = resolve_live_timeout(args.timeout)
    if not sys.platform.startswith("linux"):
        raise UsageError("live needs /proc and SIGUSR1: Linux only")
    proc_root = getattr(args, "proc_root", "/proc")
    pid = args.pid
    if pid <= 1:
        raise UsageError("refusing PID %d: not a program of yours to signal" % pid)
    try:
        catches = catches_sigusr1(pid, proc_root=proc_root)
    except OSError:
        raise UsageError("no process with PID %d" % pid)
    if not catches:
        # Never send it: the default action of SIGUSR1 ends the process.
        raise UsageError("PID %d does not catch SIGUSR1: not a profile build" % pid)
    if not is_profile_process(pid, proc_root=proc_root):
        raise UsageError("PID %d has no CAIMAN_PROF or profile marker: not a profile build" % pid)
    sample_type(args)   # a bad combination of options fails before any signal is sent
    path = live_path(args, pid, proc_root=proc_root)
    before = snapshot_state(path)
    try:
        os.kill(pid, signal.SIGUSR1)
    except OSError as e:
        raise UsageError("cannot signal PID %d: %s" % (pid, e.strerror))
    if wait_for_snapshot(path, before, timeout, LIVE_STEP_S) is None:
        raise UsageError("no new snapshot in %g s in %s: the program may be blocked in a long non-yielding step, or it writes the "
                         "profile elsewhere (pass --file)" % (timeout, path))
    args.file = path   # the options of `live` are those of `top`
    return cmd_top(args)


def timeline_cells(events, first_code, lo, hi, width, dropped):
    """The cells of one riverflow: `events` are its (t, code) pairs in order. Column c covers [lo + c*span/width, lo + (c+1)*span/width)
    (exact: times are scaled by width); the cell shows the state that covers most of it, a tie going to the later state."""
    span = max(hi - lo, 1)
    pre = "?" if dropped > 0 and first_code != 1 else " "
    starts = [float("-inf")] + [t * width for t, _ in events]
    glyphs = [pre] + [TIMELINE_GLYPH[c] for _, c in events]
    ends = starts[1:] + [float("inf")]
    cells = []
    for c in range(width):
        a, b = lo * width + c * span, lo * width + (c + 1) * span
        j = bisect.bisect_right(starts, a) - 1
        cover = {}
        while j < len(starts) and starts[j] < b:
            ov = min(b, ends[j]) - max(a, starts[j])
            if ov > 0:
                tot = cover.get(glyphs[j], (0, 0))[0]
                cover[glyphs[j]] = (tot + ov, j)
            j += 1
        cells.append(max(cover, key=cover.get))
    return "".join(cells)


def cmd_timeline(args):
    prof = load_profile(args.file)
    tl = prof.raw.get("timeline")
    if tl is None:
        raise UsageError("no timeline in this profile (run the profile build with CAIMAN_PROF=timeline)")
    if args.width < 1 or args.rows < 1:
        raise UsageError("--width and --rows must be at least 1")
    ev = tl["events"]
    lo = args.from_ns if args.from_ns is not None else (ev[0][0] if ev else 0)
    hi = args.to_ns if args.to_ns is not None else (ev[-1][0] if ev else 0)
    if lo > hi:
        raise UsageError("--from %d is after --to %d" % (lo, hi))
    print("timeline %s: window %d..%d ns, %d events kept, %d overwritten, %.1f ns per column"
          % (prof.program or "(unnamed)", lo, hi, tl["kept"], tl["dropped"], (hi - lo) / args.width))
    by = {}   # riverflow number -> its (t, code) pairs; insertion order is the order of the first kept event
    for t, task, code, _chan in ev:
        by.setdefault(task, []).append((t, code))
    tasks = [k for k in by if not args.task or k in args.task][:args.rows]
    labels = {}
    for k in tasks:
        name = prof.riverflows.get(k, {}).get("name")
        labels[k] = trunc(name if name else "#%d" % k, TIMELINE_LABEL_W)
    lw = max((len(v) for v in labels.values()), default=0)
    for k in tasks:
        print("%-*s |%s|" % (lw, labels[k], timeline_cells(by[k], by[k][0][1], lo, hi, args.width, tl["dropped"])))
    print(TIMELINE_LEGEND)
    print("riverflows: %d shown, %d left out" % (len(tasks), len(by) - len(tasks)))
    return 0


def print_riverflow_table(prof):
    cols = ("dispatches", "blocked_ticks", "cpu_samples", "run_ns_max", "queue_wait_ns_max",
            "frame_bytes_peak", "nframes_max")
    if "block" in prof.raw.get("run", {}).get("modes", []):
        cols += ("blocked_n", "blocked_ns_total")   # CAIMAN_PROF=block (lane 398): exact, kept even when an entry was dropped
    # run.timing false (lane 024: no per-dispatch clock unless wall mode or CAIMAN_PROF_TIMING=1): the run_ns and
    # queue_wait columns were not measured, so they are left out rather than shown as 0.
    if prof.raw.get("run", {}).get("timing") is False:
        cols = tuple(c for c in cols if not c.startswith(("run_ns", "queue_wait_ns")))
        print("note: run.timing is false, so run_ns and queue_wait were not measured (set CAIMAN_PROF_TIMING=1)")
    print("riverflows (from the profile run table)")
    print("%5s  %-*s %s" % ("id", NAME_W, "name", " ".join("%16s" % c for c in cols)))
    for rid in sorted(prof.riverflows):
        r = prof.riverflows[rid]
        print("%5d  %-*s %s" % (rid, NAME_W, trunc(r.get("name") or "(unnamed)"),
                                " ".join("%16s" % format(r.get(c, 0), ",") for c in cols)))


class Node:
    __slots__ = ("fid", "self", "cum", "kids")

    def __init__(self, fid):
        self.fid = fid
        self.self = 0
        self.cum = 0
        self.kids = {}


def build_trie(recs, valkey):
    root = Node(None)
    for stack, vals, _, _ in recs:
        v = vals[valkey]
        root.cum += v
        node = root
        for fid in stack:
            child = node.kids.get(fid)
            if child is None:
                child = node.kids[fid] = Node(fid)
            child.cum += v
            node = child
        node.self += v
    return root


def sorted_kids(prof, node):
    return sorted(node.kids.values(), key=lambda k: (-k.cum, prof.name(k.fid), k.fid))


def display_items(prof, root, total, min_pct):
    """Yield (node, indent, run, depth0, depth1, self_sum). Repeated direct recursion collapses to one line."""
    def walk(node, depth, indent):
        for kid in sorted_kids(prof, node):
            if total <= 0 or kid.cum * 100.0 < min_pct * total:
                continue
            chain, cur = [kid], kid
            while len(cur.kids) == 1 and cur.fid in cur.kids:
                cur = cur.kids[cur.fid]
                chain.append(cur)
            run = len(chain)
            yield kid, indent, run, depth + 1, depth + run, sum(c.self for c in chain)
            yield from walk(cur, depth + run, indent + 1)
    yield from walk(root, 0, 0)


def item_label(prof, node, run, d0, d1):
    name = prof.name(node.fid)
    if run > 1:
        return "%s x%d [depth %d-%d]" % (name, run, d0, d1)
    return "%s [depth %d]" % (name, d0)


def cmd_tree(args):
    prof = load_profile(args.file, args.binary)
    kind, valkey = sample_type(args)
    recs = records(prof, kind)
    total = total_of(recs, valkey)
    print(header(prof, kind, valkey, total))
    if total <= 0:
        print("no %s samples in this profile" % kind)
        return 0
    print("%12s %7s %12s %7s  %s" % ("cum", "cum%", "self", "self%", "call tree (indent = caller depth)"))
    root = build_trie(recs, valkey)
    for kid, indent, run, d0, d1, self_sum in display_items(prof, root, total, args.min):
        print("%12s %7s %12s %7s  %s%s  %s" % (format(kid.cum, ",.0f"), pct(kid.cum, total),
                                               format(self_sum, ",.0f"), pct(self_sum, total),
                                               "  " * indent, item_label(prof, kid, run, d0, d1),
                                               prof.loc(kid.fid)))
    return 0


BAR_CHARS = BAR_W


def cmd_flame(args):
    prof = load_profile(args.file, args.binary)
    kind, valkey = sample_type(args)
    recs = records(prof, kind)
    total = total_of(recs, valkey)
    if args.svg:
        write_svg(prof, recs, valkey, total, args.svg)
        print("wrote %s" % args.svg)
        return 0
    print(header(prof, kind, valkey, total))
    if total <= 0:
        print("no %s samples in this profile" % kind)
        return 0
    root = build_trie(recs, valkey)
    for kid, indent, run, d0, d1, self_sum in display_items(prof, root, total, args.min):
        w = int(round(BAR_CHARS * kid.cum / float(total)))
        print("%7s |%-*s| %s%s" % (pct(kid.cum, total), BAR_CHARS, "#" * w, "  " * indent,
                                  item_label(prof, kid, run, d0, d1)))
    return 0


def write_svg(prof, recs, valkey, total, path):
    if total <= 0:
        raise UsageError("no samples to draw")
    width, row = 1200, 18
    root = build_trie(recs, valkey)
    rects = []

    def walk(node, x, depth):
        for kid in sorted_kids(prof, node):
            w = kid.cum / float(total) * width
            if w < 0.2:
                continue
            rects.append((x, depth, w, kid))
            walk(kid, x, depth + 1)
            x += w

    walk(root, 0.0, 0)
    height = (max([d for _, d, _, _ in rects] or [0]) + 1) * row + 4
    parts = ['<svg xmlns="http://www.w3.org/2000/svg" width="%d" height="%d" font-family="monospace" '
             'font-size="11">' % (width, height)]
    for x, depth, w, kid in rects:
        y = height - 4 - (depth + 1) * row
        name = prof.name(kid.fid)
        parts.append('<g><title>%s</title><rect x="%.2f" y="%d" width="%.2f" height="%d" '
                     'fill="hsl(%d,65%%,72%%)" stroke="#fff" stroke-width="0.5"/>'
                     % (xml_attr(name + " " + pct(kid.cum, total)), x, y, w, row - 1, hue(name)))
        if w > 40:
            chars = int((w - 8) / 6.6)
            lab = name if len(name) <= chars else name[:max(0, chars - 2)] + ".."
            parts.append('<text x="%.2f" y="%d">%s</text>' % (x + 3, y + row - 6, xesc(lab)))
        parts.append("</g>")
    parts.append("</svg>\n")
    atomic_write(path, "\n".join(parts))


def xml_attr(s):
    return xesc(s, {'"': "&quot;"})


def hue(s):
    return zlib.crc32(s.encode("utf-8")) % 360


def diff_name(name):
    """Normalize the export-path prefix and path hash on C entry names of `main` so diff merges sides."""
    m = ENTRY_CNAME_RE.match(name)
    return "main" + m.group(1) if m else name


def shares(prof, kind, valkey):
    """Per function name: (self share, cumulative share) as fractions of the total; plus the total."""
    recs = records(prof, kind)
    total = total_of(recs, valkey)
    flat, cum = Counter(), Counter()
    for stack, vals, _, _ in recs:
        v = vals[valkey]
        leaf = diff_name(prof.name(stack[-1])) if stack else NO_FRAMES
        flat[leaf] += v
        for name in ({diff_name(prof.name(f)) for f in stack} or {NO_FRAMES}):
            cum[name] += v
    out = {}
    for k in set(flat) | set(cum):
        out[k] = (flat[k] / float(total), cum[k] / float(total)) if total else (0.0, 0.0)
    return out, total


def diff_rows(sa, sb):
    rows = []
    for name in set(sa) | set(sb):
        a_self, a_cum = sa.get(name, (0.0, 0.0))
        b_self, b_cum = sb.get(name, (0.0, 0.0))
        rows.append((name, a_self, b_self, a_cum, b_cum))
    rows.sort(key=lambda r: (-abs(r[2] - r[1]), -abs(r[4] - r[3]), r[0]))
    return rows


def cmd_diff(args):
    a = load_profile(args.a, args.binary)
    b = load_profile(args.b, args.binary)
    kind, valkey = sample_type(args)
    sa, ta = shares(a, kind, valkey)
    sb, tb = shares(b, kind, valkey)
    print("# diff %s:%s  A=%s (total %s)  B=%s (total %s)  shares of total; delta = B - A in percentage points"
          % (kind, valkey, os.path.basename(a.path), format(ta, ",.0f"),
             os.path.basename(b.path), format(tb, ",.0f")))
    if ta <= 0 or tb <= 0:
        print("no %s samples in one of the profiles" % kind)
        return 0
    print("%8s %8s %9s %8s %8s %9s  %s" % ("self A", "self B", "d self", "cum A", "cum B", "d cum", "function"))
    for name, a_self, b_self, a_cum, b_cum in diff_rows(sa, sb)[:args.n]:
        print("%7.2f%% %7.2f%% %+8.2f %7.2f%% %7.2f%% %+8.2f  %s"
              % (100 * a_self, 100 * b_self, 100 * (b_self - a_self),
                 100 * a_cum, 100 * b_cum, 100 * (b_cum - a_cum), trunc(name)))
    return 0


def node_json(prof, node, label, loc):
    return {"n": label, "f": loc, "v": node.cum, "s": node.self,
            "c": [node_json(prof, k, prof.name(k.fid), prof.loc(k.fid)) for k in sorted_kids(prof, node)]}


def html_data(prof, other):
    types = []
    for kind, valkey in TYPE_KEYS:
        recs = records(prof, kind)
        total = total_of(recs, valkey)
        root = build_trie(recs, valkey)
        types.append({
            "key": "%s:%s" % (kind, valkey), "total": total,
            "tree": node_json(prof, root, "all samples", ""),
            "top": [[lab, loc, flat, cum] for lab, loc, flat, cum in top_rows(prof, recs, valkey, "function")],
        })
    data = {"program": prof.program or os.path.basename(prof.path), "types": types,
            "riverflows": list(prof.raw.get("riverflows", [])), "diff": None}
    if other is not None:
        dtypes = {}
        for kind, valkey in TYPE_KEYS:
            sa, _ = shares(prof, kind, valkey)
            sb, _ = shares(other, kind, valkey)
            dtypes["%s:%s" % (kind, valkey)] = [
                [name, round(100 * a_s, 4), round(100 * b_s, 4), round(100 * a_c, 4), round(100 * b_c, 4)]
                for name, a_s, b_s, a_c, b_c in diff_rows(sa, sb)]
        data["diff"] = {"label": os.path.basename(other.path), "types": dtypes}
    return data


HTML_TEMPLATE = r"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Caiman profile: __TITLE__</title>
<style>
body{font:13px/1.4 system-ui,sans-serif;margin:0;color:#222;background:#fafafa}
header{padding:8px 14px;background:#2d3340;color:#fff}
header h1{font-size:16px;margin:0;font-weight:600}
nav{display:flex;gap:4px;padding:6px 14px;border-bottom:1px solid #ddd;background:#fff}
nav button{border:1px solid #bbb;background:#f4f4f4;padding:4px 10px;cursor:pointer;color:inherit}
nav button.on{background:#2d3340;color:#fff}
section{display:none;padding:10px 14px}
section.on{display:block}
.bar{margin-bottom:8px;display:flex;gap:8px;align-items:center;flex-wrap:wrap}
.note{color:#666}
#tip{position:fixed;pointer-events:none;background:#111;color:#fff;padding:4px 6px;border-radius:3px;
display:none;max-width:70ch;white-space:pre-wrap;font-size:12px;z-index:9}
svg text{font:11px monospace;pointer-events:none}
svg g{cursor:pointer}
svg g:hover rect{stroke:#000;stroke-width:1}
svg g.hit rect{stroke:#d00;stroke-width:2}
table{border-collapse:collapse;width:100%}
th,td{padding:2px 6px;border-bottom:1px solid #e3e3e3;text-align:right;font-variant-numeric:tabular-nums}
th{cursor:pointer;background:#eee}
td.l,th.l{text-align:left;font-family:monospace}
@media (prefers-color-scheme: dark){
body{background:#181a1f;color:#ddd}
nav{background:#20232a;border-color:#333}
nav button{background:#2a2e36;border-color:#444}
th{background:#2a2e36}th,td{border-color:#333}
.note{color:#999}
}
</style></head><body>
<header><h1>Caiman profile: __TITLE__</h1></header>
<nav id="tabs"></nav>
<section id="v-flame"><div class="bar">type <select id="sel-flame"></select>
<input id="q" placeholder="search name" size="24"> <span id="qstat" class="note"></span>
<button id="reset">reset zoom</button> <span class="note">click a frame to zoom</span></div>
<div id="flame"></div></section>
<section id="v-top"><div class="bar">type <select id="sel-top"></select></div><div id="top"></div></section>
<section id="v-rf"><div id="rf"></div></section>
<section id="v-heap"><div class="bar">heap type <select id="sel-heap"></select></div>
<div id="heapflame"></div><div id="heaptop"></div></section>
<section id="v-diff"><div class="bar">type <select id="sel-diff"></select> <span class="note" id="dnote"></span></div>
<div id="diff"></div></section>
<div id="tip"></div>
<script type="application/json" id="prof-data">__DATA__</script>
<script>
(function () {
var D = JSON.parse(document.getElementById('prof-data').textContent);
var ROW = 18, W = 1000;
function esc(s) { return String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'); }
function fmt(n) { return Number(n).toLocaleString('en-US', { maximumFractionDigits: 0 }); }
function pct(n, t) { return t ? (100 * n / t).toFixed(2) + '%' : '0.00%'; }
function unitOf(key) { return /space/.test(key) ? 'bytes' : (/objects/.test(key) ? 'objects' : 'samples'); }
function typeByKey(k) { for (var i = 0; i < D.types.length; i++) if (D.types[i].key === k) return D.types[i]; return null; }
function hue(s) { var h = 0; for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0; return h % 360; }
function fill(sel, keys) {
  sel.innerHTML = '';
  keys.forEach(function (k) { var o = document.createElement('option'); o.value = k; o.textContent = k; sel.appendChild(o); });
}
function sortable(box, cols, rows) {
  var st = { c: -1, asc: false };
  function draw() {
    var rs = rows.slice();
    if (st.c >= 0) {
      var col = cols[st.c];
      rs.sort(function (a, b) {
        var x = col.key(a), y = col.key(b), r = x < y ? -1 : (x > y ? 1 : 0);
        return st.asc ? r : -r;
      });
    }
    var h = '<table><thead><tr>';
    cols.forEach(function (c, i) {
      h += '<th class="' + (c.l ? 'l' : '') + '" data-c="' + i + '">' + esc(c.h) +
        (st.c === i ? (st.asc ? ' ^' : ' v') : '') + '</th>';
    });
    h += '</tr></thead><tbody>';
    rs.forEach(function (r) {
      h += '<tr>';
      cols.forEach(function (c) { h += '<td class="' + (c.l ? 'l' : '') + '">' + esc(c.f(r)) + '</td>'; });
      h += '</tr>';
    });
    box.innerHTML = h + '</tbody></table>';
    box.querySelectorAll('th').forEach(function (th) {
      th.onclick = function () {
        var i = +th.getAttribute('data-c');
        if (st.c === i) st.asc = !st.asc; else { st.c = i; st.asc = false; }
        draw();
      };
    });
  }
  draw();
}
function noSamples(box) { box.innerHTML = '<p class="note">no samples of this type in this profile</p>'; }

function makeFlame(boxId, selId, qId, statId, resetId) {
  var box = document.getElementById(boxId), sel = document.getElementById(selId);
  var st = { zoom: null, key: null, nodes: [], t: null };
  function applySearch() {
    if (!qId) return;
    var q = document.getElementById(qId).value.toLowerCase(), hits = 0;
    box.querySelectorAll('g[data-i]').forEach(function (g) {
      var n = st.nodes[+g.getAttribute('data-i')].n;
      var m = q.length > 0 && n.n.toLowerCase().indexOf(q) >= 0;
      if (m) hits++;
      g.classList.toggle('hit', m);
    });
    document.getElementById(statId).textContent = q ? (hits + ' frames match') : '';
  }
  function render() {
    var key = sel.value, t = typeByKey(key);
    if (key !== st.key) { st.zoom = null; st.key = key; }
    st.t = t;
    if (!t || !t.total) { noSamples(box); st.nodes = []; return; }
    var base = st.zoom || t.tree, scale = W / base.v, nodes = [], maxd = 0;
    (function place(n, x, d) {
      nodes.push({ n: n, x: x, w: n.v * scale, d: d });
      if (d > maxd) maxd = d;
      var cx = x;
      for (var i = 0; i < n.c.length; i++) {
        var cw = n.c[i].v * scale;
        if (cw >= 0.5) place(n.c[i], cx, d + 1);
        cx += cw;
      }
    })(base, 0, 0);
    st.nodes = nodes;
    var H = (maxd + 1) * ROW;
    var parts = ['<svg viewBox="0 0 ' + W + ' ' + H + '" style="display:block;width:100%;height:auto">'];
    nodes.forEach(function (e, i) {
      var y = H - (e.d + 1) * ROW;
      parts.push('<g data-i="' + i + '"><rect x="' + e.x.toFixed(2) + '" y="' + y + '" width="' +
        Math.max(e.w - 0.6, 0.3).toFixed(2) + '" height="' + (ROW - 1) + '" fill="hsl(' + hue(e.n.n) + ',65%,72%)"/>');
      if (e.w > 40) {
        var chars = Math.floor((e.w - 8) / 6.6), lab = e.n.n;
        if (lab.length > chars) lab = lab.slice(0, Math.max(0, chars - 2)) + '..';
        parts.push('<text x="' + (e.x + 3).toFixed(2) + '" y="' + (y + ROW - 5) + '">' + esc(lab) + '</text>');
      }
      parts.push('</g>');
    });
    parts.push('</svg>');
    box.innerHTML = parts.join('');
    applySearch();
  }
  box.onclick = function (e) {
    var g = e.target.closest ? e.target.closest('g[data-i]') : null;
    if (!g) return;
    st.zoom = st.nodes[+g.getAttribute('data-i')].n;
    render();
  };
  box.onmousemove = function (e) {
    var tip = document.getElementById('tip');
    var g = e.target.closest ? e.target.closest('g[data-i]') : null;
    if (!g || !st.t) { tip.style.display = 'none'; return; }
    var n = st.nodes[+g.getAttribute('data-i')].n, u = unitOf(st.key);
    tip.textContent = n.n + (n.f ? '\n' + n.f : '') + '\n' + fmt(n.v) + ' ' + u + ' cum (' + pct(n.v, st.t.total) +
      ')\n' + fmt(n.s) + ' ' + u + ' self (' + pct(n.s, st.t.total) + ')';
    tip.style.display = 'block';
    tip.style.left = (e.clientX + 14) + 'px';
    tip.style.top = (e.clientY + 14) + 'px';
  };
  box.onmouseleave = function () { document.getElementById('tip').style.display = 'none'; };
  sel.addEventListener('change', render);
  if (qId) document.getElementById(qId).oninput = applySearch;
  if (resetId) document.getElementById(resetId).onclick = function () { st.zoom = null; render(); };
  return { render: render };
}

function makeTop(boxId, selId, keys) {
  var box = document.getElementById(boxId), sel = document.getElementById(selId);
  function render() {
    var t = typeByKey(sel.value);
    if (!t || !t.total) { noSamples(box); return; }
    var rows = t.top.map(function (r) { return { n: r[0], f: r[1], flat: r[2], cum: r[3] }; });
    sortable(box, [
      { h: 'function', l: true, key: function (r) { return r.n; }, f: function (r) { return r.n; } },
      { h: 'file:line', l: true, key: function (r) { return r.f; }, f: function (r) { return r.f; } },
      { h: 'flat', key: function (r) { return r.flat; }, f: function (r) { return fmt(r.flat); } },
      { h: 'flat%', key: function (r) { return r.flat; }, f: function (r) { return pct(r.flat, t.total); } },
      { h: 'cum', key: function (r) { return r.cum; }, f: function (r) { return fmt(r.cum); } },
      { h: 'cum%', key: function (r) { return r.cum; }, f: function (r) { return pct(r.cum, t.total); } }
    ], rows);
  }
  sel.addEventListener('change', render);
  return { render: render };
}

function renderRiverflows() {
  var box = document.getElementById('rf');
  if (!D.riverflows.length) { box.innerHTML = '<p class="note">no riverflow table in this profile</p>'; return; }
  var cols = [{ h: 'name', l: true, key: function (r) { return r.name || ''; }, f: function (r) { return r.name || '(unnamed)'; } }];
  Object.keys(D.riverflows[0]).forEach(function (k) {
    if (k === 'name') return;
    cols.push({ h: k, key: function (r) { return Number(r[k]) || 0; }, f: function (r) { return fmt(r[k] || 0); } });
  });
  sortable(box, cols, D.riverflows);
}

function renderDiff() {
  var box = document.getElementById('diff'), sel = document.getElementById('sel-diff');
  var note = document.getElementById('dnote');
  note.textContent = 'A = this profile, B = ' + D.diff.label + '; deltas are B - A in percentage points';
  var rows0 = D.diff.types[sel.value] || [];
  var rows = rows0.map(function (r) {
    return { n: r[0], sa: r[1], sb: r[2], ca: r[3], cb: r[4] };
  });
  sortable(box, [
    { h: 'function', l: true, key: function (r) { return r.n; }, f: function (r) { return r.n; } },
    { h: 'self A %', key: function (r) { return r.sa; }, f: function (r) { return r.sa.toFixed(2); } },
    { h: 'self B %', key: function (r) { return r.sb; }, f: function (r) { return r.sb.toFixed(2); } },
    { h: 'd self pp', key: function (r) { return r.sb - r.sa; }, f: function (r) { return (r.sb - r.sa).toFixed(2); } },
    { h: 'cum A %', key: function (r) { return r.ca; }, f: function (r) { return r.ca.toFixed(2); } },
    { h: 'cum B %', key: function (r) { return r.cb; }, f: function (r) { return r.cb.toFixed(2); } },
    { h: 'd cum pp', key: function (r) { return r.cb - r.ca; }, f: function (r) { return (r.cb - r.ca).toFixed(2); } }
  ], rows);
}

var allKeys = D.types.map(function (t) { return t.key; });
var heapKeys = allKeys.filter(function (k) { return k.indexOf('heap:') === 0; });
fill(document.getElementById('sel-flame'), allKeys);
fill(document.getElementById('sel-top'), allKeys);
fill(document.getElementById('sel-heap'), heapKeys);
document.getElementById('sel-flame').value = 'cpu:samples';
var flameA = makeFlame('flame', 'sel-flame', 'q', 'qstat', 'reset');
var topA = makeTop('top', 'sel-top', allKeys);
var flameH = makeFlame('heapflame', 'sel-heap', null, null, null);
var topH = makeTop('heaptop', 'sel-heap', heapKeys);
var views = [['flame', 'Flame graph', function () { flameA.render(); }],
             ['top', 'Top', function () { topA.render(); }],
             ['rf', 'Riverflows', renderRiverflows],
             ['heap', 'Heap', function () { flameH.render(); topH.render(); }]];
if (D.diff) {
  fill(document.getElementById('sel-diff'), Object.keys(D.diff.types));
  views.push(['diff', 'Diff', renderDiff]);
  document.getElementById('sel-diff').addEventListener('change', renderDiff);
}
var nav = document.getElementById('tabs');
function show(id) {
  views.forEach(function (v) {
    document.getElementById('v-' + v[0]).classList.toggle('on', v[0] === id);
    document.getElementById('tab-' + v[0]).classList.toggle('on', v[0] === id);
  });
}
views.forEach(function (v) {
  var b = document.createElement('button');
  b.id = 'tab-' + v[0];
  b.textContent = v[1];
  b.onclick = function () { show(v[0]); v[2](); };
  nav.appendChild(b);
});
show('flame');
flameA.render();
})();
</script></body></html>
"""


def render_html(data, title):
    payload = json.dumps(data, separators=(",", ":"), sort_keys=False).replace("</", "<\\/")
    return HTML_TEMPLATE.replace("__TITLE__", xesc(title)).replace("__DATA__", payload)


def cmd_html(args):
    prof = load_profile(args.file, args.binary)
    other = load_profile(args.diff, args.binary) if args.diff else None
    data = html_data(prof, other)
    atomic_write(args.o, render_html(data, data["program"]))
    print("wrote %s" % args.o)
    return 0


def atomic_write(path, text):
    tmp = "%s.tmp%d" % (path, os.getpid())
    try:
        with open(tmp, "w", encoding="utf-8") as f:
            f.write(text)
        os.replace(tmp, path)
    except OSError as e:
        raise UsageError("cannot write %s: %s" % (path, e.strerror))


def cmd_resolve(args):
    raw = load_raw(args.file)
    if has_pc(raw):
        binary = find_binary(args.binary, raw, args.file)
        if binary is None:
            raise UsageError("no binary for %s: pass --binary PATH" % args.file)
        raw = resolve_raw(raw, binary, want_lines=args.lines)
    atomic_write(args.o, json.dumps(raw, indent=1) + "\n")
    print("wrote %s (cpu %d stacks, wall %d stacks, heap %d samples)" % (
        args.o, len(raw.get("cpu", [])), len(raw.get("wall", [])), len(raw.get("heap", {}).get("samples", []))))
    return 0


def cmd_stamp(args):
    raw = load_raw(args.file)
    raw["provenance"] = {
        "compiler_commit": args.commit,
        "flags": args.flags,
        "host": args.host,
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "label": STAMP_LABEL,
        "note": args.note,
    }
    atomic_write(args.file, json.dumps(raw, indent=1) + "\n")
    print("stamped %s" % args.file)
    return 0


# ---------------------------------------------------------------- exports

def folded_text(prof, kind, valkey):
    agg = Counter()
    for stack, vals, _, _ in records(prof, kind):
        v = vals[valkey]
        if not v:
            continue
        key = ";".join(prof.name(f).replace(";", ",") for f in stack) or NO_FRAMES
        agg[key] += v
    return "".join("%s %d\n" % (k, round(v)) for k, v in sorted(agg.items()))


def _varint(n):
    if n < 0:
        n += 1 << 64
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def _tag(field, wire):
    return _varint((field << 3) | wire)


def _fint(field, n):
    return _tag(field, 0) + _varint(int(n))


def _fbytes(field, b):
    return _tag(field, 2) + _varint(len(b)) + b


def _packed(field, values):
    return _fbytes(field, b"".join(_varint(int(v)) for v in values))


def build_pprof(prof, kind):
    """profile.proto (public schema) encoded by hand. Returns gzip bytes."""
    strings = [""]
    sidx = {"": 0}

    def sid(x):
        if x not in sidx:
            sidx[x] = len(strings)
            strings.append(x)
        return sidx[x]

    period = 1 if kind == "block" else int(round(1e9 / prof.hz))   # a block record is an exact count: no sampling period
    types = PPROF_TYPES[kind]
    acc = {}
    for stack, vals, _, _ in records(prof, kind):
        if kind == "heap":
            row = [int(round(vals[k])) for k in HEAP_VALUES]
        elif kind == "block":
            row = [int(vals["count"]), int(vals["ns"])]
        else:
            n = int(round(vals["samples"]))
            row = [n, n * period]
        acc[stack] = [a + b for a, b in zip(acc[stack], row)] if stack in acc else row
    loc_of = {}
    loc_msgs, func_msgs = [], []

    def loc_id(fid):
        if fid not in loc_of:
            i = len(loc_of) + 1
            loc_of[fid] = i
            f = prof.funcs[fid]
            line = int(f.get("line") or 0)
            func_msgs.append(_fbytes(5, _fint(1, i) + _fint(2, sid(f["name"])) + _fint(3, sid(f["name"])) +
                                     _fint(4, sid(f.get("file") or "")) + _fint(5, line)))
            loc_msgs.append(_fbytes(4, _fint(1, i) + _fbytes(4, _fint(1, i) + _fint(2, line))))
        return loc_of[fid]

    sample_msgs = []
    for stack, row in acc.items():
        body = _packed(1, [loc_id(f) for f in reversed(stack)]) + _packed(2, row)
        sample_msgs.append(_fbytes(2, body))
    body = b""
    for name, unit in types:
        body += _fbytes(1, _fint(1, sid(name)) + _fint(2, sid(unit)))
    body += b"".join(sample_msgs) + b"".join(loc_msgs) + b"".join(func_msgs)
    pt_name, pt_unit = ("space", "bytes") if kind == "heap" else (("contentions", "count") if kind == "block" else (kind, "nanoseconds"))
    run = prof.raw.get("run", {})
    body += _fbytes(11, _fint(1, sid(pt_name)) + _fint(2, sid(pt_unit)))
    body += _fint(9, run.get("start_ns") if isint(run.get("start_ns")) else 0)
    body += _fint(10, run.get("duration_ns") if isint(run.get("duration_ns")) else 0)
    body += _fint(12, period if kind != "heap" else int(prof.raw.get("heap", {}).get("rate") or 0))
    for s in strings:
        body += _fbytes(6, s.encode("utf-8"))
    return gzip.compress(body, mtime=0)


def cmd_export(args):
    prof = load_profile(args.file, args.binary)
    kind, valkey = sample_type(args)
    if args.folded:
        atomic_write(args.o, folded_text(prof, kind, valkey))
        print("wrote %s (%s:%s)" % (args.o, kind, valkey))
    else:
        data = build_pprof(prof, kind)
        try:
            with open(args.o, "wb") as f:
                f.write(data)
        except OSError as e:
            raise UsageError("cannot write %s: %s" % (args.o, e.strerror))
        print("wrote %s (pprof, %s: %s)" % (args.o, kind, ", ".join(t[0] for t in PPROF_TYPES[kind])))
    return 0


# ---------------------------------------------------------------- CLI

def build_parser():
    p = Parser(prog="prof.py", description="Caiman profile reader (format v1). Stdlib only.")
    sub = p.add_subparsers(dest="cmd", required=True, metavar="COMMAND")

    def binary_arg(sp):
        sp.add_argument("--binary", metavar="PATH", help="binary for resolving native pc fields")

    sp = sub.add_parser("top", help="flat and cumulative table")
    sp.add_argument("file")
    add_type_args(sp)
    sp.add_argument("--by", choices=("function", "package", "arena", "riverflow", "channel"), default="function",
                    help="group by function, package, arena (heap), riverflow, or channel (block: kind and channel number)")
    sp.add_argument("--riverflows", action="store_true", help="alias for --by riverflow")
    sp.add_argument("-n", type=int, default=20, help="rows (default 20)")
    binary_arg(sp)
    sp.set_defaults(func=cmd_top)

    sp = sub.add_parser("live", help="ask a running profile build for a snapshot (SIGUSR1), wait for it and print the top table")
    sp.add_argument("pid", type=int, help="process id of the program (Linux only; it must catch SIGUSR1, as a profile build does)")
    sp.add_argument("--file", metavar="F", help="the profile file (default: CAIMAN_PROF_OUT of the program, else caiman.prof.json in its cwd)")
    sp.add_argument("--timeout", type=float, default=None, metavar="S", help="seconds to wait for the snapshot (default %g, or %s)" % (LIVE_WAIT_S, LIVE_TIMEOUT_ENV))
    add_type_args(sp)
    sp.add_argument("--by", choices=("function", "package", "arena", "riverflow", "channel"), default="function", help="as for top")
    sp.add_argument("--riverflows", action="store_true", help="alias for --by riverflow")
    sp.add_argument("-n", type=int, default=20, help="rows (default 20)")
    binary_arg(sp)
    sp.set_defaults(func=cmd_live)

    sp = sub.add_parser("tree", help="call tree with counts and percent")
    sp.add_argument("file")
    add_type_args(sp)
    sp.add_argument("--min", type=float, default=0.5, help="hide nodes below this percent (default 0.5)")
    binary_arg(sp)
    sp.set_defaults(func=cmd_tree)

    sp = sub.add_parser("flame", help="text flame bars, or an SVG with --svg")
    sp.add_argument("file")
    add_type_args(sp)
    sp.add_argument("--svg", metavar="OUT", help="write an SVG flame graph to OUT")
    sp.add_argument("--min", type=float, default=0.5, help="text mode: hide nodes below this percent")
    binary_arg(sp)
    sp.set_defaults(func=cmd_flame)

    sp = sub.add_parser("timeline", help="one text row per riverflow, a column per slice of time (CAIMAN_PROF=timeline)")
    sp.add_argument("file")
    sp.add_argument("--from", dest="from_ns", type=int, metavar="NS", help="window start in ns (default: the first kept event)")
    sp.add_argument("--to", dest="to_ns", type=int, metavar="NS", help="window end in ns (default: the last kept event)")
    sp.add_argument("--width", type=int, default=80, help="columns (default 80)")
    sp.add_argument("--task", type=int, nargs="+", metavar="ID", help="only these riverflow numbers")
    sp.add_argument("--rows", type=int, default=30, help="rows (default 30; the footer counts the riverflows left out)")
    sp.set_defaults(func=cmd_timeline)

    sp = sub.add_parser("diff", help="per function delta between two profiles")
    sp.add_argument("a")
    sp.add_argument("b")
    add_type_args(sp, block=False)
    sp.add_argument("-n", type=int, default=30, help="rows (default 30)")
    binary_arg(sp)
    sp.set_defaults(func=cmd_diff)

    sp = sub.add_parser("html", help="one self-contained offline HTML viewer")
    sp.add_argument("file")
    sp.add_argument("--diff", metavar="OTHER", help="second profile for the diff tab")
    sp.add_argument("-o", required=True, metavar="OUT.html")
    binary_arg(sp)
    sp.set_defaults(func=cmd_html)

    sp = sub.add_parser("resolve", help="resolve native pc fields into function entries")
    sp.add_argument("file")
    sp.add_argument("-o", required=True, metavar="OUT")
    sp.add_argument("--lines", action="store_true", help="also store addr2line lines in a 'lines' map")
    binary_arg(sp)
    sp.set_defaults(func=cmd_resolve)

    sp = sub.add_parser("stamp", help="add the provenance object (DECISIONS 73.1), in place")
    sp.add_argument("file")
    sp.add_argument("--commit", required=True)
    sp.add_argument("--flags", required=True)
    sp.add_argument("--host", required=True)
    sp.add_argument("--note", default="")
    sp.set_defaults(func=cmd_stamp)

    sp = sub.add_parser("export", help="folded stacks or pprof (gzip profile.proto)")
    sp.add_argument("file")
    grp = sp.add_mutually_exclusive_group(required=True)
    grp.add_argument("--folded", action="store_true", help="one line per stack: a;b;c count")
    grp.add_argument("--pprof", action="store_true", help="gzip profile.proto")
    add_type_args(sp)
    sp.add_argument("-o", required=True, metavar="OUT")
    binary_arg(sp)
    sp.set_defaults(func=cmd_export)
    return p


def main(argv=None):
    args = build_parser().parse_args(argv)
    try:
        return args.func(args)
    except UsageError as e:
        sys.stderr.write("prof: %s\n" % e)
        return 1
    except ProfileError as e:
        sys.stderr.write("prof: invalid profile: %s\n" % e)
        return 2
    except BrokenPipeError:
        return 0
    except OSError as e:
        sys.stderr.write("prof: %s\n" % e)
        return 1


if __name__ == "__main__":
    sys.exit(main())
