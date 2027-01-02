#!/usr/bin/env bash
set -euo pipefail

# Each entry point supplies one Python workload on stdin. Keep the measurement
# code shared so the three programs use the same clock, RSS units and schema.
run_benchmark() {
    local root
    root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
    if [[ $(uname -s) == Darwin ]]; then
        export PATH="$root/tools/macos/bin:$PATH"
    fi
    {
        cat <<'PYTHON'
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import shlex
import statistics
import subprocess
import sys
import tempfile
import time

root = Path(sys.argv[1])
kind = sys.argv[2]
mac = sys.platform == "darwin"
# A caller's profiling or unchecked-build settings must not change the run.
for key in list(os.environ):
    if key.startswith("CAIMAN_") and key not in ("CAIMAN_PROTO", "CAIMAN_MACOS_CLANG"):
        del os.environ[key]


def run(*args, cwd=root, **kwargs):
    return subprocess.check_output(args, cwd=cwd, text=True, **kwargs).strip()


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def compiler():
    if "CAIMAN_PROTO" in os.environ:
        return Path(os.environ["CAIMAN_PROTO"]).resolve(strict=True)
    messages = run("cargo", "build", "--locked", "--release", "--manifest-path",
                   "prototype/Cargo.toml", "--bin", "caiman-proto", "--message-format=json")
    return next(Path(m["executable"]) for m in map(json.loads, messages.splitlines())
                if m.get("executable") and m["target"]["name"] == "caiman-proto")


def host_cpu():
    if mac:
        return run("sysctl", "-n", "machdep.cpu.brand_string")
    for line in Path("/proc/cpuinfo").read_text().splitlines():
        if line.startswith(("model name", "Hardware", "CPU part")):
            return line.partition(":")[2].strip()
    return platform.machine()


class Harness:
    def __init__(self, tmp, args):
        self.tmp, self.root = tmp, root
        self.quick, self.rows = args.quick, getattr(args, "rows", None)
        self.proto = compiler()
        self.cc = shlex.split(os.environ.get("CC", "cc"))
        self.flags = ["-std=c11", "-O2", "-ffp-contract=off"]
        self.source = tmp / "main.cm"
        self.extra = {}
        self.runs = 9 if self.quick else 17

    def build(self, source):
        self.source.write_text(source)
        run(self.proto, "--emit-c", "main.cm", "-o", "main.c", cwd=self.tmp)
        run(*self.cc, *self.flags, "main.c", "-o", "main", "-lm", "-pthread", cwd=self.tmp)
        return self.tmp / "main"

    def interpret(self, args=()):
        return run(self.proto, "main.cm", *args, cwd=self.tmp)

    def once(self, exe, args):
        # wait4 gives the high-water mark of this child alone, excluding the
        # compiler, interpreter and every previous sample.
        stats = self.tmp / "stats.json"
        stats.unlink(missing_ok=True)
        env = dict(os.environ, CAIMAN_STATS_JSON=str(stats))
        with tempfile.TemporaryFile(dir=self.tmp) as out:
            actions = [(os.POSIX_SPAWN_DUP2, out.fileno(), 1)]
            start = time.monotonic_ns()
            pid = os.posix_spawn(str(exe), [str(exe), *args], env, file_actions=actions)
            _, status, usage = os.wait4(pid, 0)
            elapsed = (time.monotonic_ns() - start) / 1e6
            if status:
                raise RuntimeError(f"{exe.name} failed (wait status {status})")
            out.seek(0)
            result = out.read().decode().strip()
        record = json.loads(stats.read_text())
        if record["schema"] != "caiman-stats/1" or "unchecked" in record:
            raise RuntimeError("expected checked runtime statistics")
        rss = usage.ru_maxrss // (1024 if mac else 1)
        grow = record["alloc_grow"]
        if type(grow) is not int or grow != 0 or rss <= 0:
            raise RuntimeError(f"alloc_grow={grow}, peak RSS={rss} KiB")
        return result, rss, elapsed, grow

    def measure(self, exe, args=(), *, expected):
        times, peak = [], 0
        self.binary_time = exe.stat().st_mtime
        for _ in range(self.runs):
            result, rss, elapsed, grow = self.once(exe, args)
            if result != expected:
                raise RuntimeError(f"checksum {result!r}, expected {expected!r}")
            times.append(elapsed)
            peak = max(peak, rss)
        # Distribution-free order-statistic intervals for the population
        # median. Binomial coverage is 96.09% (9) or 95.10% (17).
        ordered = sorted(times)
        k = 1 if self.quick else 4
        self.extra.update(checksum=result, alloc_grow=grow, peak_rss_kb=peak,
                          samples_ms=times, median_ms=statistics.median(times),
                          ci95_ms=[ordered[k], ordered[-1-k]], binary_sha256=sha(exe))
        return result

    def report(self):
        host = f"{platform.system()} {platform.release()} {platform.machine()}"
        record = dict(benchmark=kind, quick=self.quick, runs=self.runs,
                      compiler_commit=run("git", "rev-parse", "HEAD"),
                      compiler_sha256=sha(self.proto), source_sha256=sha(self.source),
                      broker_sha256=sha(root / "broker/broker.cm"),
                      build_utc=datetime.datetime.fromtimestamp(
                          self.binary_time, datetime.timezone.utc).isoformat(),
                      image_ids=[], runtime_flags=["CAIMAN_STATS_JSON=PATH"],
                      cc=Path(self.cc[0]).name, cc_version=run(*self.cc, "--version").splitlines()[0],
                      cflags=shlex.join(self.cc[1:] + self.flags),
                      host=host, host_os_arch=host, host_cpu=host_cpu(), **self.extra)
        if self.rows:
            record["rows_per_second"] = self.rows * 1000 / record["median_ms"]
        return record


def main():
    parser = argparse.ArgumentParser(prog=kind, allow_abbrev=False)
    parser.add_argument("--quick", action="store_true")
    parser.add_argument("--json", type=Path, metavar="FILE")
    if kind == "1brc":
        parser.add_argument("--rows", type=int)
    args = parser.parse_args(sys.argv[3:])
    if kind == "1brc":
        if args.rows is not None and (args.quick or not 1 <= args.rows <= 1_000_000_000):
            parser.error("--rows requires full mode and 1..1000000000 rows")
        if args.rows is None:
            args.rows = 50_000 if args.quick else 1_000_000
    with tempfile.TemporaryDirectory(prefix="caiman-repro-") as directory:
        h = Harness(Path(directory), args)
        workload(h)
        record = h.report()
    if args.json:
        args.json.write_text(json.dumps(record, indent=2, allow_nan=False) + "\n")
    print(f"## {kind}\n\n| Field | Value |\n|---|---|")
    for key, value in record.items():
        print("|", key, "|", json.dumps(value).replace("|", "&#124;"), "|")


PYTHON
        cat
        echo 'main()'
    } | python3 - "$root" "$@"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    run_benchmark clib "$@" <<'END_PYTHON'
SOURCE = """
@export(symbol: "cm_score")
pub fn score(x: Int): Int {
    if x < 0 { 0 } else { x * 3 + 7 }
}
"""

HOST = r"""
#include "score.h"
#include <inttypes.h>
#include <stdio.h>
int main(void) {
    cm_runtime_init();
    if (cm_score(-1) != 0 || cm_score(0) != 7) return 1;
    int64_t total = 0;
    for (int i = 0; i < 100000; ++i) total += cm_score(i);
    cm_runtime_shutdown();
    printf("%" PRId64 "\n", total);
    return 0;
}
"""


def workload(h):
    def local(*args, **kwargs):
        return run(*args, cwd=h.tmp, **kwargs)

    h.source = h.tmp / "score.cm"
    h.source.write_text(SOURCE)
    (h.tmp / "host.c").write_text(HOST)
    local(h.proto, "--emit-c-lib", ".", "score.cm")
    cc = h.cc + h.flags
    local(*cc, "-c", "score.c", "-o", "score.o")
    local("strip", "-x" if mac else "--strip-unneeded", "score.o")
    local("ar", "rcs", "score.a", "score.o")
    nm = local("nm", "-gU" if mac else "-g", *([] if mac else ["--defined-only"]), "score.a")
    exports = sorted(line.split()[-1][int(mac):] for line in nm.splitlines()
                     if line.strip() and not line.endswith(":"))
    if exports != ["cm_runtime_init", "cm_runtime_shutdown", "cm_score"]:
        raise RuntimeError(f"unexpected archive symbols: {exports}")
    local(*cc, "host.c", "score.a", "-o", "host", "-lm")
    local("strip", "host")
    expected = str(3 * 99999 * 100000 // 2 + 7 * 100000)
    # Instrument both translation units separately from the footprint build.
    local(*cc, "-fsanitize=address,undefined", "-fno-sanitize-recover=all",
          "score.c", "host.c", "-o", "checked", "-lm")
    if local("./checked", env=dict(os.environ, ASAN_OPTIONS="detect_leaks=1",
                                    LSAN_OPTIONS="exitcode=23")) != expected:
        raise RuntimeError("sanitized host checksum mismatch")
    h.measure(h.tmp / "host", expected=expected)
    h.extra.update(archive_bytes=(h.tmp / "score.a").stat().st_size,
                   binary_bytes=(h.tmp / "host").stat().st_size,
                   host_sha256=sha(h.tmp / "host.c"), exports=exports, leak_check="passed")
END_PYTHON
fi
