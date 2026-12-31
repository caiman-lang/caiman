#!/usr/bin/env python3
"""Writes the `// core:` comment above every function of the C runtime (runtime/rt_*.h), DECISIONS 103.2.

  rt_core_annotate.py [--hot FILE:ID ...] [--check] [--regenerate] [--accept-estimates]

The comment format is the one tools/core_map.py reads (docs/spec/CORE_MAP_SPEC.md):
  // core: id=runtime.<file>.<fn> cost=<O1|On|syscall|alloc> alloc=<no|yes|bounded> syscalls=<n> hot=<ids|none> tune=<note>
(tests= is derived since lane 040 and is not written; the old --coverage input was removed with it, lane 237.)

The fields are inferred from the function bodies, so they are a static estimate, not a measurement:
  syscalls  the syscall call sites in the body plus the deepest callee path; branches are all counted (an upper bound
            of the common case), the trace/failure/exit path is not (tracing is off in the broker). A `HAND` entry below
            replaces the estimate where the common case is known.
  alloc     yes: the function allocates on every call; bounded: it can allocate only when a buffer grows or a table
            doubles; no: it never does, directly or through the functions it calls.
  cost      syscall if syscalls > 0, else alloc if alloc = yes, else On if the body or a callee loops or copies n bytes,
            else O1.
  hot       callgrind_run.py JSON files (--hot file:id): the id when the function has a row in that file.
Default mode (lane 149, DECISIONS 114.149) keeps every existing `// core:` line and writes one only for a function that has none.
--regenerate overwrites every line with the estimate; it needs at least one --hot input and refuses (exit 2, nothing written)
without one, because every regenerated line would carry hot=none and lose the curated value (lane 237, B-247).
With --check nothing is written and the exit status is 1 when a function lacks the comment (default mode) or a comment differs
from what this tool writes (--regenerate). tools/core_map.py --check runs the default-mode check too (lane 237, B-121).
Estimate snapshot (lane 394, B-127, DECISIONS 117.394): runtime/core_estimates.json holds {cost, alloc, syscalls} per function as this
tool computes them (HAND entries included) when a person last reviewed the function's `// core:` line. The default-mode --check also
fails, with one `stale?` line per function, where the estimate now differs from the snapshot (a body edit changed what the tool sees)
or a function has no entry. --accept-estimates rewrites the snapshot from the current estimates and nothing else; run it after reviewing
the lines. A hand-set field the tool cannot see can still be wrong."""
import json, os, re, sys

# Headers that rt.h does not list by name (the counted-node runtime, lane 120) or lists through the platform selector (rt_os, lane 025).
# Only the linux files: runtime/os/portable and runtime/os/macos define the same functions under the same ids (core_map.py skips both as variants).
EXTRA = ["rt_rc.h", "os/cpu_x86.h", "os/linux/counters.h", "os/linux/io.h", "os/linux/reactor.h", "os/linux/sys.h"]
HERE = os.path.dirname(os.path.abspath(__file__))
RT = os.path.join(os.path.dirname(HERE), "runtime")
SNAPSHOT = "core_estimates.json"

SYSCALLS = {"read", "write", "pread", "close", "open", "fcntl", "fdatasync", "fsync", "ftruncate", "fstat", "socket", "bind",
            "listen", "accept", "accept4", "connect", "setsockopt", "getsockopt", "send", "recv", "sendfile", "epoll_create1",
            "epoll_ctl", "epoll_wait", "poll", "_exit", "signal", "sigaction", "setitimer", "sigprocmask"}
STDIO_OUT = {"fprintf", "fwrite", "putc", "putchar", "fflush"}      # a line-buffered stdout writes once per line
STDIO_FUNCS = {"rt_logbuf", "rt_raw_line", "rt_fail_b"}              # stdio output counts only where it is the function's job
ALLOCS = {"malloc", "calloc", "realloc", "rt_blk_get", "rt_alloc", "rt_frame_alloc"}
COPIES = {"memcpy", "memmove", "memset", "memcmp", "strlen"}
# Functions off the common path: failure, exit and trace output. Their cost is not charged to the caller.
COLD = {"rt_fail_s", "rt_fail_b", "rt_exit", "rt_host_exit", "rt_logbuf", "rt_raw_line", "rt_trace_text", "rt_rf",
        "rt_abandon_log", "rt_stats_line", "rt_stats_report", "rt_stats_json"}
ALWAYS_ALLOC = {"rt_alloc", "rt_frame_alloc", "rt_blk_get", "rt_bytes_new", "rt_bytes_with_cap", "rt_bytes_new_in",
                "rt_bytes_from_str", "rt_str_cat", "rt_int_str", "rt_cstr", "rt_spawn", "rt_arena_new", "rt_chan_new"}

# Hand-set fields where the estimate is wrong or the common case differs from the static count. `tune` is free text.
HAND = {
    "rt_enqueue": dict(cost="O1", tune="amortized O(1): the ring doubles when full"),
    "rt_add_task": dict(cost="O1", tune="amortized O(1): the table doubles when full"),
    "rt_push_frame": dict(cost="O1", tune="amortized O(1): the frame array doubles when full"),
    "rt_slot_push": dict(cost="O1", tune="amortized O(1): the slot array doubles when full"),
    "rt_vec_push": dict(cost="O1", tune="amortized O(1): doubles when full"),
    "rt_b_bytes": dict(cost="On", tune="copies n bytes; the buffer doubles when full"),
    "rt_chan_push": dict(cost="O1", tune="amortized O(1): the ring doubles up to the channel capacity"),
    "rt_poll_fds": dict(syscalls=1, tune="epoll_wait once per wait (epoll_ctl DEL only for a stale event); poll(2) builds two arrays per call and scans every task: O(tasks)"),
    "rt_suspend_fd": dict(syscalls=0, tune="epoll_ctl ADD or MOD only on first use of a descriptor or a direction change; the wait itself is rt_poll_fds"),
    "rt_dispatch": dict(syscalls=1, tune="queue pop is O(1); the one syscall is the descriptor wait when the queue is empty"),
    "rt_tcp_read": dict(syscalls=1, tune="rt_short_fd makes the read after a short read or a write wait first; one read per call otherwise"),
    "rt_tcp_write": dict(syscalls=1, tune="one send, MSG_NOSIGNAL"),
    "rt_tcp_sendfile": dict(syscalls=1, tune="one sendfile(2); the fallback (EINVAL, ENOSYS, EOPNOTSUPP) is pread + send = 2"),
    "rt_tcp_accept": dict(syscalls=2, tune="accept4 and setsockopt(TCP_NODELAY)"),
    "rt_tcp_connect": dict(syscalls=2, tune="socket + connect, then getsockopt on the retry; fcntl x2 in rt_fd_nonblock"),
    "rt_tcp_listen": dict(syscalls=6, tune="socket, setsockopt, bind, listen, fcntl x2: once per listener"),
    "rt_fd_nonblock": dict(syscalls=2, tune="fcntl F_GETFL/F_SETFL/F_SETFD (3 calls when the flags read succeeds)"),
    "rt_file_append": dict(syscalls=1, tune="a loop over partial writes; one write(2) in the common case"),
    "rt_file_read_at": dict(syscalls=1, tune="one pread(2)"),
    "rt_ep_on": dict(syscalls=0, tune="epoll_create1 once per process, on the first call (CAIMAN_EPOLL=1); a getenv otherwise"),
    "rt_suspend_on": dict(syscalls=0, tune="blocks the riverflow and enters rt_dispatch, which waits on descriptors only when the ready queue is empty"),
    "rt_chan_send": dict(syscalls=0, tune="O(1) ring push and wait-list wake; a full channel under Block suspends through rt_suspend_on"),
    "rt_chan_recv": dict(syscalls=0, tune="O(1) ring pop and wait-list wake; an empty channel suspends through rt_suspend_on"),
    "rt_yield": dict(syscalls=0, tune="re-queues the riverflow and enters rt_dispatch"),
    "rt_block_join": dict(syscalls=0, tune="suspends through rt_suspend_on"),
    "rt_race_block": dict(syscalls=0, tune="suspends through rt_suspend_on"),
    "rt_race_step": dict(syscalls=0, tune="a scan over the race branches; suspends through rt_suspend_on"),
    "rt_finish": dict(syscalls=0, tune="wakes joiners with a scan when one waits (rt_wake_done), then enters rt_dispatch"),
    "rt_run_task": dict(syscalls=0, tune="step loop of one riverflow; a pooled frame and a direct step call (R5, R18) remove the dispatch through rt_step_dispatch"),
    "rt_main": dict(syscalls=0, tune="program driver: the syscalls are the program's own; the scheduler waits only through rt_dispatch"),
    "rt_next_unwind": dict(syscalls=0, tune="starts the next on_unwind call of a cancelled riverflow"),
    "rt_exit": dict(syscalls=1, tune="stats line (write) when CAIMAN_STATS=1, then exit(); runs once"),
    "rt_crc32c": dict(tune="SSE4.2 three-chain path from 256 bytes, 4096-byte long blocks; the table path is one lookup per byte (CAIMAN_CRC=table)"),
    "rt_crc_hw": dict(tune="Produce: about 3,279 instructions per 100-record batch (finding 1 of lane 012); a PCLMUL combine is the known next lever"),
    "rt_bytes_new": dict(tune="zeroing dominates Produce user instructions (memset 5,716 of 16,134 per request); unzeroed pooled frames are the lever (R5)"),
    "rt_blk_get": dict(tune="size-class pool, off under AddressSanitizer; a pooled block is cleared over the requested length only"),
    "rt_bytes_grow": dict(tune="doubles to a cap of 2^28; copies [0, len) only"),
    "rt_on_sigterm": dict(syscalls=1, tune="the common case of a plain build; the leak-check path of an AddressSanitizer build also calls rt_os_arm_exit_guard (3 more) and is not counted"),
    "rt_bench_stop": dict(syscalls=3, tune="rt_os_counters_stop, rt_os_counters_close and one write(2) of the @@BENCH line; benchmark build only"),
    "rt_step_dispatch": dict(tune="extern: the generated switch over frame kinds; direct step calls (R18) would bypass it"),
}


def strip_c(text):
    text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    text = re.sub(r"//[^\n]*", " ", text)
    text = re.sub(r'"(\\.|[^"\\])*"', '""', text)
    return text


def functions(path):
    """[(name, sig_line_index, body_text)] for the `static inline` definitions in one header, and its lines."""
    lines = open(path).read().split("\n")
    out = []
    i = 0
    while i < len(lines):
        m = re.match(r"^static inline [^;{]*?\b(rt_\w+)\([^;{]*\)\s*\{\s*$", lines[i])
        if m:
            j = i + 1
            while j < len(lines) and lines[j] != "}":
                j += 1
            out.append((m.group(1), i, "\n".join(lines[i + 1:j])))
            i = j
        i += 1
    return lines, out


def analyse(files, rt=RT):
    funcs = {}
    for f in files:
        lines, fl = functions(os.path.join(rt, f))
        for name, idx, body in fl:
            code = strip_c(body)
            calls = re.findall(r"\b([A-Za-z_]\w*)\s*\(", code)
            funcs[name] = dict(file=f, body=code, calls=calls, sys=sum(c in SYSCALLS for c in calls) + (1 if name in STDIO_FUNCS and any(c in STDIO_OUT for c in calls) else 0),
                               alloc=any(c in ALLOCS for c in calls), loop=bool(re.search(r"\b(for|while)\s*\(", code)) or any(c in COPIES for c in calls))
    return funcs


def closure(funcs):
    """Transitive syscalls (deepest path), allocation and loops over the non-cold callees."""
    memo = {}

    def go(n, stack):
        if n in memo:
            return memo[n]
        if n in stack or n not in funcs:
            return (0, False, False)
        f = funcs[n]
        s, a, lp = f["sys"], f["alloc"], f["loop"]
        deepest = 0
        for c in set(f["calls"]):
            if c in COLD or c == n or c not in funcs:
                continue
            cs, ca, cl = go(c, stack | {n})
            deepest = max(deepest, cs)
            a, lp = a or ca, lp or cl
        total = HAND.get(n, {}).get("syscalls", s + deepest)   # a hand-set count also holds for the callers
        memo[n] = (total, a, lp)
        return memo[n]
    return {n: go(n, frozenset()) for n in funcs}


def core_fields(name, closed):
    """(cost, alloc, syscalls) of one function: the three fields the estimate snapshot records."""
    sysn, alloc_any, loop_any = closed[name]
    hand = HAND.get(name, {})
    syscalls = hand.get("syscalls", sysn)
    if name in ALWAYS_ALLOC:
        alloc = "yes"
    elif alloc_any:
        alloc = "bounded"
    else:
        alloc = "no"
    if "cost" in hand:
        cost = hand["cost"]
    elif syscalls > 0:
        cost = "syscall"
    elif alloc == "yes":
        cost = "alloc"
    elif loop_any:
        cost = "On"
    else:
        cost = "O1"
    return cost, alloc, syscalls


def core_line(name, f, closed, hot):
    cost, alloc, syscalls = core_fields(name, closed)
    stem = os.path.splitext(os.path.basename(f["file"]))[0]
    hots = ",".join(h for h, names in hot if name in names) or "none"
    tune = HAND.get(name, {}).get("tune", "none")
    return "// core: id=runtime.%s.%s cost=%s alloc=%s syscalls=%d hot=%s tune=%s" % (stem, name, cost, alloc, syscalls, hots, tune)


def estimate_text(e):
    return "cost=%s alloc=%s syscalls=%d" % (e["cost"], e["alloc"], e["syscalls"])


def current_estimates(files, funcs, closed, rt):
    """{id: {cost, alloc, syscalls}} for every function the annotator sees (a function defined twice counts once)."""
    out = {}
    for f in files:
        _, fl = functions(os.path.join(rt, f))
        stem = os.path.splitext(os.path.basename(f))[0]
        for name, _, _ in fl:
            cost, alloc, syscalls = core_fields(name, closed)
            out.setdefault("runtime.%s.%s" % (stem, name), dict(cost=cost, alloc=alloc, syscalls=syscalls))
    return out


def read_snapshot(rt):
    path = os.path.join(rt, SNAPSHOT)
    return json.load(open(path)) if os.path.isfile(path) else {}


def write_snapshot(rt, snap):
    with open(os.path.join(rt, SNAPSHOT), "w") as fh:
        fh.write("{\n" + ",\n".join(" %s: %s" % (json.dumps(k), json.dumps(snap[k], sort_keys=True)) for k in sorted(snap)) + "\n}\n")


def stale_lines(snap, now):
    out = []
    for k in sorted(now):
        if k not in snap:
            out.append("stale? %s: no snapshot entry (estimate now %s); review the // core: line, then run rt_core_annotate.py --accept-estimates" % (k, estimate_text(now[k])))
        elif snap[k] != now[k]:
            out.append("stale? %s: estimate was %s, now %s; review the // core: line, then run rt_core_annotate.py --accept-estimates"
                       % (k, estimate_text(snap[k]), estimate_text(now[k])))
    for k in sorted(set(snap) - set(now)):
        out.append("stale? %s: the function is gone; run rt_core_annotate.py --accept-estimates" % k)
    return out


def hot_names(path):
    rows = json.load(open(path))["rows"]
    return {re.sub(r"(\.(constprop|isra|part|cold)\.\d+)+$", "", k) for k in rows}


def curated_hot(rt, files):
    """The existing core lines that carry a hot= value other than none: what a regeneration without --hot input would erase."""
    out = []
    for f in files:
        with open(os.path.join(rt, f)) as fh:
            text = fh.read()
        for l in text.split("\n"):
            m = re.match(r"// core: id=(\S+) .*? hot=(\S+)", l)
            if m and m.group(2) != "none":
                out.append("%s hot=%s" % (m.group(1), m.group(2)))
    return out


def main(argv, rt=RT):
    check = "--check" in argv
    hot = []
    for i, a in enumerate(argv):
        if a == "--hot":
            p, _, ident = argv[i + 1].rpartition(":")
            hot.append((ident, hot_names(p)))
    index = open(os.path.join(rt, "rt.h")).read().split("\n")
    files = [m.group(1) for m in (re.match(r'#include "([^"]+)"', l) for l in index) if m]
    files += [f for f in EXTRA if f not in files and os.path.isfile(os.path.join(rt, f))]
    if "--regenerate" in argv and not check and not hot:
        lost = curated_hot(rt, files)
        print("refused: --regenerate without --hot input sets hot=none on every line; %d curated hot= value(s) would be lost:" % len(lost))
        for l in lost:
            print("  " + l)
        print("nothing was written; pass --hot FILE:ID (callgrind_run.py JSON) or run without --regenerate to keep the curated lines")
        return 2
    funcs = analyse(files, rt)
    closed = closure(funcs)
    now = current_estimates(files, funcs, closed, rt)
    if "--accept-estimates" in argv:
        write_snapshot(rt, now)
        print("%d estimates written to %s" % (len(now), SNAPSHOT))
        return 0
    snap = read_snapshot(rt)
    bad = 0
    stale = 0
    total = 0
    for f in files:
        path = os.path.join(rt, f)
        lines, fl = functions(path)
        want = {idx: core_line(name, funcs[name], closed, hot) for name, idx, _ in fl}
        keep = "--regenerate" not in argv
        if keep:
            # Lane 149 (DECISIONS 114.149): an existing line is hand-curated (hot= from the graph, tune= text, cost classes).
            # It is kept where it stands (a comment may sit between it and the function); a line is generated only for a
            # function that has none. `--regenerate` restores the old overwrite-everything behaviour.
            for idx in list(want):
                j = idx - 1
                while j >= 0 and re.match(r"\s*(//(?! core:)|/\*|\*)", lines[j]):
                    j -= 1
                if j >= 0 and lines[j].startswith("// core:"):
                    del want[idx]
        seen = set()    # a function defined twice (an #if branch) has one entry, on its first definition
        for name, idx, _ in fl:
            if name in seen:
                want.pop(idx, None)
            seen.add(name)
        written = set(want)
        out = []
        for i, line in enumerate(lines):
            if line.startswith("// core:") and not keep:
                continue
            if i in want:
                out.append(want[i])
                total += 1
            out.append(line)
        if check:
            have = [l for l in lines if l.startswith("// core:")]
            if keep and want:
                print("%s: %d function(s) have no core comment" % (f, len(want)))
                bad += 1
            elif not keep and have != [want[i] for i in sorted(want)]:
                print("%s: core comments differ from what the tool writes (%d have, %d wanted)" % (f, len(have), len(want)))
                bad += 1
        elif out != lines:
            open(path, "w").write("\n".join(out))
        if not check:
            # a line written now is a reviewed line: the snapshot takes its estimate
            stem = os.path.splitext(os.path.basename(f))[0]
            for name, idx, _ in fl:
                if idx in written:
                    snap["runtime.%s.%s" % (stem, name)] = now["runtime.%s.%s" % (stem, name)]
    if check and keep:
        problems = stale_lines(snap, now)
        for l in problems:
            print(l)
        stale = len(problems)
        print("estimates: %d functions (%s has %d)" % (len(now), SNAPSHOT, len(snap)))
    elif not check and snap != read_snapshot(rt):
        write_snapshot(rt, snap)
    print("%d runtime functions, %d files%s" % (total, len(files), "; %d files differ" % bad if check else ""))
    return 1 if bad or stale else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
