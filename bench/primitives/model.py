#!/usr/bin/env python3
"""Cost model of DECISIONS 87.2 (python3 standard library only).

user cycles (or instructions) per Produce request  =  sum over counted events of  count x primitive cost  (+ one constant
'other' term for code that is not a primitive: parsing, builders, scheduler, glue).
Primitive costs come from results.json (bench/primitives/prim.c, minimum over repetitions, hot cache unless stated).
Event counts come from docs/measurements/PROFILE_B1.md, docs/measurements/PROFILE_B2.md (shim, strace, CAIMAN_STATS) and DECISIONS 86.1 (B3 counters).
Measured targets are the perf stat figures of those profiles.

Usage: python3 model.py            prints everything and writes model_output.json
"""
import json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
R = json.load(open(os.path.join(HERE, "results.json")))["cells"]


def cell(group, name, variant=None, size=None):
    for c in R:
        if c["group"] == group and c["name"] == name and (variant is None or c["variant"].startswith(variant)) and (size is None or c["size"] == size):
            return c
    raise KeyError((group, name, variant, size))


def table(group, name, variant):
    """sorted [(size, cyc, ins)] of one primitive"""
    rows = sorted((c["size"], c["cyc_min"], c["ins_min"]) for c in R if c["group"] == group and c["name"] == name and c["variant"].startswith(variant))
    if not rows:
        raise KeyError((group, name, variant))
    return rows


def interp(rows, x):
    """piecewise linear in the byte count; below the first point use the first, above the last extend the last segment"""
    if x <= rows[0][0]:
        return rows[0][1], rows[0][2]
    for (x0, c0, i0), (x1, c1, i1) in zip(rows, rows[1:]):
        if x <= x1:
            t = (x - x0) / (x1 - x0)
            return c0 + t * (c1 - c0), i0 + t * (i1 - i0)
    (x0, c0, i0), (x1, c1, i1) = rows[-2], rows[-1]
    return c1 + (x - x1) * (c1 - c0) / (x1 - x0), i1 + (x - x1) * (i1 - i0) / (x1 - x0)


T_CRC_TABLE = table("crc", "crc_table", "one_byte")
T_CRC_HW = table("crc", "crc_hw", "rt_crc_hw")
T_MEMCPY = table("mem", "memcpy", "hot")
T_MEMSET = table("mem", "memset", "hot")
T_MEMCPY_C = table("mem", "memcpy", "cold")
T_MEMSET_C = table("mem", "memset", "cold")
T_CALLOC = table("alloc", "calloc_free", "glibc")
T_POOL = table("alloc", "pool_alloc_free", "runtime")

# user-side syscall stub (cycles:u, instructions:u), net of the rdtsc-pair overhead of the timing cells
_ts = cell("sys", "ts_overhead_empty")
def stub(name, variant=None, size=None):
    c = cell("sys", name, variant, size)
    return (c["cyc_min"] - _ts["cyc_min"], c["ins_min"] - _ts["ins_min"])
STUB = {
    "read": stub("sock_read_eagain"),          # read(2) wrapper, nothing to copy in user space
    "sendto": stub("sock_read_eagain"),        # same wrapper shape; no separate send cell
    "poll": stub("poll_1fd_ready"),
    "pwrite64": stub("pwrite", "overwrite_page_cache@ext4", 11000),
    "write": stub("write_o_append", "grow_file@ext4", 11000),
    "pread": stub("pread", "page_cache@ext4", 11000),
    "fcntl": stub("fcntl_getfl", "file@ext4"),
    "lseek": stub("lseek_end", "file@ext4"),
    "brk": stub("getppid"),
}


class Events:
    """event counts per request. blocks: allocations as (size, via) with via 'glibc' (calloc+free) or 'pool'."""
    def __init__(self, name, crc_table_B=0, crc_hw_B=0, blocks=(), copies=(), syscalls=None, note=""):
        self.name, self.crc_table_B, self.crc_hw_B = name, crc_table_B, crc_hw_B
        self.blocks, self.copies, self.syscalls, self.note = list(blocks), list(copies), dict(syscalls or {}), note


def many(n, size, via):
    return [(size, via)] * n


# ---- event counts -----------------------------------------------------------------------------------------------
# B1 (PROFILE_B1): CRC table over 11,005 bytes (88,040 instructions / 8.0 per byte); 36 calloc and 36 free per request: 4 blocks of
# about 11 KB (read_exact, sub msg, sub body, do_append copy) plus 32 smaller ones (51.8 KB zeroed in all -> 7.8 KB / 32 = 245 B);
# memcpy 29 calls / 33.5 KB = 3 x 11,000 plus 26 small (19 B); syscalls 6.85: read 2.76 (0.74 EAGAIN), sendto 1, pwrite64 1,
# fcntl 1.05, lseek 1, poll 0.025.
B1 = Events("B1", crc_table_B=11005,
            blocks=many(4, 11000, "glibc") + many(32, 245, "glibc"),
            copies=[(3, 11000), (26, 19)],
            syscalls={"read": 2.76, "sendto": 1, "pwrite64": 1, "fcntl": 1.05, "lseek": 1, "poll": 0.025})
# B2 (PROFILE_B2): hardware CRC over about 11,000 bytes; 35 calloc/free, 30.1 KB requested: 2 x 11,000 + 33 x 245 B;
# memcpy 27 calls / 11,551 B = 1 x 11,000 + 26 small; syscalls 6.96: read 2.77, fcntl 1.05, pwrite64 1, sendto 1, lseek 1, brk 0.08, poll 0.02.
B2 = Events("B2", crc_hw_B=11000,
            blocks=many(2, 11000, "glibc") + many(33, 245, "glibc"),
            copies=[(1, 11000), (26, 19)],
            syscalls={"read": 2.77, "fcntl": 1.05, "pwrite64": 1, "sendto": 1, "lseek": 1, "brk": 0.08, "poll": 0.02})
# B2 with CAIMAN_CRC=table (S3t): same as B2 but the table CRC; used as a CRC-only check, not in the fit
B2T = Events("B2t", crc_table_B=11000, blocks=B2.blocks, copies=B2.copies, syscalls=B2.syscalls)
# B3 (DECISIONS 86.1, counters only, taken BEFORE PROFILE_B3): allocations 35.0 -> 31.0 and bytes zeroed 28,871 -> 16,877 (one 11 KB block
# fewer: the reused request buffer; 16,877 - 11,000 = 5,877 B over 30 small blocks = 196 B); bytes copied unchanged (user memcpy as B2);
# syscalls 6.69 -> 5.0: write replaces pwrite64, lseek and fcntl are gone, one poll remains (read 2, sendto 1, write 1, poll 1);
# the size-class pool serves rt_alloc and rt_bytes_new; frames (about 6 of the 31) still use calloc/free.
B3 = Events("B3", crc_hw_B=11000,
            blocks=many(1, 11000, "pool") + many(24, 196, "pool") + many(6, 196, "glibc"),
            copies=[(1, 11000), (26, 19)],
            syscalls={"read": 2.0, "sendto": 1, "write": 1, "poll": 1.0},
            note="syscall kinds assumed from 86.1's total of 5.0; frames (6) assumed from PROFILE_B1 (36 allocs - 30 Bytes)")
# POST HOC, not part of the held-out test: B3's event counts as PROFILE_B3 measured them (shim, strace, stats): 31 blocks of which the pool serves
# about 27 (1 of 10.8 KB, the rest small) and libc calloc the other 4 (frames); memmove 23 calls / 11.3 KB (one 11 KB copy), memcpy 242 B;
# syscalls 4.15: read 2.03, write 1.00, sendto 1.00, fcntl 0.05, poll 0.03. Used only to split the held-out error into 'wrong event counts'
# and 'model error given the right counts'.
B3P = Events("B3post", crc_hw_B=11000,
             blocks=many(1, 10800, "pool") + many(26, 196, "pool") + many(4, 196, "glibc"),
             copies=[(1, 11000), (22, 19)],
             syscalls={"read": 2.03, "write": 1.0, "sendto": 1.0, "fcntl": 0.05, "poll": 0.03},
             note="post hoc: event counts from PROFILE_B3, not available when the held-out prediction was frozen")
# the tuned twin (out of family, diagnostic only): hardware CRC, no allocation, 3.05 syscalls, 6 B copied
S2 = Events("twin", crc_hw_B=11000, syscalls={"read": 1.02, "sendto": 1, "write": 1, "poll": 0.02},
            note="recvfrom/sendto/write; its CRC loop is the wider unrolled form so the single-chain primitive over-predicts it")

FROZEN = {  # held-out predictions as printed by this script BEFORE docs/measurements/PROFILE_B3.md existed (its absence was checked in the same session)
    "M-hot": {"ins": 15601, "cyc": 40886}, "M-cold": {"ins": 15592, "cyc": 34229}}

MEAS = {  # PROFILE_B1 / PROFILE_B2, perf stat user space per request
    "B1": {"ins": 101818, "cyc": 133100, "misses": 971},
    "B2": {"ins": 17427, "cyc": 38093, "misses": 677},
    "B2t": {"ins": 101786, "cyc": 125189, "misses": 820},
    "twin": {"ins": 3239, "cyc": 9390, "misses": 35},
}


def predict(ev, cold=False):
    """returns dict of per-event (cycles, instructions) and totals. cold=True prices copies, zeroing and the big blocks with the cold-cache cells."""
    parts = {}
    def add(k, c, i):
        pc, pi = parts.get(k, (0.0, 0.0))
        parts[k] = (pc + c, pi + i)
    if ev.crc_table_B:
        c, i = interp(T_CRC_TABLE, ev.crc_table_B); add("crc_table", c, i)
    if ev.crc_hw_B:
        c, i = interp(T_CRC_HW, ev.crc_hw_B); add("crc_hw", c, i)
    for size, via in ev.blocks:
        t = T_POOL if via == "pool" else T_CALLOC
        c, i = interp(t, size)
        if cold and size >= 4096:      # the zeroing of a big block misses the cache: swap the hot memset for the cold one
            c += interp(T_MEMSET_C, size)[0] - interp(T_MEMSET, size)[0]
        add("alloc_" + via, c, i)
    for n, size in ev.copies:
        c, i = interp(T_MEMCPY_C if (cold and size >= 4096) else T_MEMCPY, size); add("memcpy", n * c, n * i)
    for k, n in ev.syscalls.items():
        c, i = STUB[k]; add("syscall_stubs", n * c, n * i)
    tc = sum(v[0] for v in parts.values()); ti = sum(v[1] for v in parts.values())
    return parts, tc, ti


def fit_other(builds, key, cold):
    """constant 'other' = least-squares constant of (measured - primitives) over the fitted builds = their mean"""
    res = []
    for ev in builds:
        _, tc, ti = predict(ev, cold)
        res.append(MEAS[ev.name][key] - (tc if key == "cyc" else ti))
    return sum(res) / len(res), res


def pct(pred, meas):
    return 100.0 * (pred - meas) / meas


def b3_measured():
    """docs/measurements/PROFILE_B3.md if it exists: first 'instructions' and 'cycles' table rows (bold numbers). Returns None when absent or unparsable."""
    p = os.path.join(ROOT, "docs/measurements/PROFILE_B3.md")
    if not os.path.exists(p):
        return None
    out = {}
    for line in open(p):
        for key, tag in (("ins", "instructions"), ("cyc", "cycles")):
            if key not in out and line.lstrip("| ").lower().startswith(tag):
                m = re.search(r"\*\*([\d,]+)\*\*", line)
                if m:
                    out[key] = float(m.group(1).replace(",", ""))
    return out if len(out) == 2 else None


def main():
    out = {"primitive_inputs": {}, "variants": {}}
    print("EVENT COUNTS PER PRODUCE REQUEST")
    for ev in (B1, B2, B3):
        big = sum(1 for s, v in ev.blocks if s >= 4096); small = len(ev.blocks) - big
        pool = sum(1 for s, v in ev.blocks if v == "pool")
        print("  %-3s crc_table %6d B  crc_hw %6d B  alloc+free pairs %2d (big %d, small %2d, via pool %2d, zeroed %6d B)  memcpy %s  syscalls %.2f %s"
              % (ev.name, ev.crc_table_B, ev.crc_hw_B, len(ev.blocks), big, small, pool, sum(s for s, v in ev.blocks),
                 "+".join("%dx%d" % x for x in ev.copies), sum(ev.syscalls.values()), json.dumps(ev.syscalls)))
        if ev.note:
            print("      note:", ev.note)
    print()
    for cold in (False, True):
        tag = "M-hot" if not cold else "M-cold"
        print("=== %s: primitives priced with %s-cache memcpy/memset for blocks of 4 KB or more ===" % (tag, "hot" if not cold else "cold"))
        for key, unit in (("ins", "instructions"), ("cyc", "cycles")):
            fit = [B1, B2]
            other, resid = fit_other(fit, key, cold)
            print("  -- user %s per request --" % unit)
            print("  %-5s %9s | %s | %9s %9s %8s | %9s %8s" % ("build", "measured", "primitive sum by event (cycles/ins)", "M0 pred", "M0 err%", "", "M1 pred", "M1 err%"))
            rows = {}
            for ev in (B1, B2, B2T, B3, B3P, S2):
                parts, tc, ti = predict(ev, cold)
                p0 = tc if key == "cyc" else ti
                m = MEAS.get(ev.name, {}).get(key)
                detail = " ".join("%s=%.0f" % (k, v[0] if key == "cyc" else v[1]) for k, v in sorted(parts.items()))
                p1 = p0 + other if ev.name != "twin" else None   # the twin has its own code; Caiman's 'other' does not apply
                rows[ev.name] = {"M0": p0, "M1": p1, "measured": m, "parts": {k: v[0] if key == "cyc" else v[1] for k, v in parts.items()}}
                if ev.name == "B3post":
                    m3 = (b3_measured() or {}).get(key)
                    print("  %-5s %9s | %s | %9.0f %9s %8s | %9.0f %s  (POST HOC with PROFILE_B3's own event counts)" % (ev.name, "%.0f" % m3 if m3 else "-", detail, p0, "", "", p1, "%+.1f%%" % pct(p1, m3) if m3 else ""))
                elif m is not None and p1 is None:
                    print("  %-5s %9.0f | %s | %9.0f %+8.1f%% %8s | %9s (out of family: M0 only)" % (ev.name, m, detail, p0, pct(p0, m), "", "n/a"))
                elif m is not None:
                    print("  %-5s %9.0f | %s | %9.0f %+8.1f%% %8s | %9.0f %+8.1f%%" % (ev.name, m, detail, p0, pct(p0, m), "", p1, pct(p1, m)))
                else:
                    print("  %-5s %9s | %s | %9.0f %9s %8s | %9.0f  (held out, pending PROFILE_B3)" % (ev.name, "-", detail, p0, "", "", p1))
            sd = (sum((r - other) ** 2 for r in resid) / max(1, len(resid) - 1)) ** 0.5
            print("  fitted 'other' (mean of residuals of B1 and B2) = %.0f, residuals B1 %.0f B2 %.0f (difference %.0f); in-sample error: B1 %+.1f%%, B2 %+.1f%%"
                  % (other, resid[0], resid[1], resid[0] - resid[1], pct(rows["B1"]["M1"], MEAS["B1"][key]), pct(rows["B2"]["M1"], MEAS["B2"][key])))
            print("  (1 fitted parameter on 2 builds: 1 degree of freedom; the two residuals cannot both be zero. A second parameter would fit exactly and say nothing.)")
            # CRC-only check on the B2 table/hardware pair
            dm = MEAS["B2t"][key] - MEAS["B2"][key]
            dp = (rows["B2t"]["M0"] - rows["B2"]["M0"])
            print("  CRC check (same build, table minus hardware): model %.0f, measured %.0f, error %+.1f%%" % (dp, dm, pct(dp, dm)))
            # diagnostic: residual vs cache misses
            if key == "cyc":
                r1, r2 = resid
                mu = (r1 - r2) / (MEAS["B1"]["misses"] - MEAS["B2"]["misses"])
                print("  diagnostic: the B1-B2 difference of the residual (%.0f cycles) over the cache-miss difference (%d) = %.1f cycles per miss "
                      "(unpredictable event, not used for B3)" % (r1 - r2, MEAS["B1"]["misses"] - MEAS["B2"]["misses"], mu))
            out["variants"].setdefault(tag, {})[key] = {"other": other, "residuals": resid, "rows": rows}
            # held-out
            meas3 = b3_measured()
            p3 = rows["B3"]["M1"]
            if abs(p3 - FROZEN[tag][key]) > 2:
                print("  WARNING: B3 prediction %.0f differs from the frozen value %d; the model changed after freezing" % (p3, FROZEN[tag][key]))
            if meas3:
                m3 = meas3[key]
                print("  HELD-OUT B3: predicted %.0f, PROFILE_B3 measured %.0f, error %+.1f%%" % (p3, m3, pct(p3, m3)))
                out["variants"][tag][key]["heldout"] = {"pred": p3, "measured": m3, "err_pct": pct(p3, m3)}
            else:
                print("  HELD-OUT B3: predicted %.0f; docs/measurements/PROFILE_B3.md not present: PENDING" % p3)
                out["variants"][tag][key]["heldout"] = {"pred": p3, "measured": None, "err_pct": None}
            print()
    # ---- post hoc: a cache-miss term, specified AFTER the B3 cycle failure was seen (forking paths: needs B4 to confirm) ----
    print("=== POST HOC (specified after seeing the B3 cycle error; not a held-out result): cycles = primitives + mu x cache misses ===")
    misses = {"B1": 971, "B2": 677, "B3": 266, "twin": 19.6}
    for cold in (True, False):
        r = {ev.name: MEAS[ev.name]["cyc"] - predict(ev, cold)[1] for ev in (B1, B2)}
        mu = sum(r[n] * misses[n] for n in r) / sum(misses[n] ** 2 for n in r)
        p3c = predict(B3, cold)[1]
        b3m = (b3_measured() or {}).get("cyc")
        line = "  %s: mu = %.1f cycles per miss (least squares through the origin on B1, B2); residuals per miss B1 %.1f, B2 %.1f" % ("M-cold" if cold else "M-hot", mu, r["B1"] / misses["B1"], r["B2"] / misses["B2"])
        print(line)
        for lab, mm in (("with PROFILE_B3's 266 misses", 266), ("with the R1 register midpoint 225 misses (knowable before B3)", 225)):
            pr = p3c + mu * mm
            print("    B3 predicted %.0f %s%s" % (pr, lab, "; error %+.1f%%" % pct(pr, b3m) if b3m else ""))
        tw = predict(S2, cold)[1] + mu * misses["twin"]
        print("    out-of-family check, twin: %.0f against measured 7,277 (B3-run load check) / 9,390 (B1 run): %+.0f%% / %+.0f%%" % (tw, pct(tw, 7277), pct(tw, 9390)))
    print()
    # ---- worked examples ----
    print("=== WORKED EXAMPLES ===")
    c_t, i_t = interp(T_CRC_TABLE, 11005); c_h, i_h = interp(T_CRC_HW, 11000)
    print("CRC saving B1->B2 (table CRC at 11,005 B to hardware at 11,000 B):")
    print("  model instructions saved %.0f (measured, same-build table vs hardware: %d; error %+.1f%%)" % (i_t - i_h, 101786 - 17427, pct(i_t - i_h, 101786 - 17427)))
    print("  model cycles saved %.0f (measured %d; error %+.1f%%)" % (c_t - c_h, 125189 - 38093, pct(c_t - c_h, 125189 - 38093)))
    print("  the assumed-constant version (79.2: table about 1 to 1.5 cycles per byte): %.0f to %.0f cycles saved, error %+.0f%% to %+.0f%%"
          % (11005 * 1.0 - c_h, 11005 * 1.5 - c_h, pct(11005 - c_h, 125189 - 38093), pct(11005 * 1.5 - c_h, 125189 - 38093)))
    out["worked_crc"] = {"model_ins_saved": i_t - i_h, "meas_ins_saved": 101786 - 17427, "model_cyc_saved": c_t - c_h, "meas_cyc_saved": 125189 - 38093}
    # Fetch pread change (B2 -> B3): 51.9 -> 2.0 preads; zeroed 567 KB -> 1,126 KB; copied 1.12 MB -> 1.68 MB (DECISIONS 86.1)
    dpread = 51.9 - 2.0
    pc, pi = STUB["pread"]
    ins_save = dpread * pi; cyc_save_stub = dpread * pc
    zero_up = (1126e3 - 567e3)
    # 86.1's 'bytes copied +560 KB' is the kernel's pread copy (the user memcpy volume is 470 B in PROFILE_B2 and B3), so only the zeroing is priced as user work.
    # (A first version of this script priced the 560 KB as user memcpy, +43k to +197k cycles; that was a mistake of the model's input, caught after PROFILE_B3.)
    copy_up = 0
    z_hot = interp(T_MEMSET, 100000)[0] / 100000; z_cold = interp(T_MEMSET_C, 1000000)[0] / 1e6
    c_hot = interp(T_MEMCPY, 100000)[0] / 100000; c_cold = interp(T_MEMCPY_C, 1000000)[0] / 1e6
    print("Fetch pread change B2->B3 (counters of 86.1: preads 51.9 -> 2.0, zeroed +%d KB per fetch; user-copied bytes unchanged at 470 B):" % (zero_up / 1e3))
    print("  user instructions: -%.0f from the removed pread stubs (%.0f per stub), plus the extra copy and zeroing instructions (rep, about 0): "
          "model delta about -%.0f; the register said 18.4k -> 11k to 13k (delta -5.4k to -7.4k)" % (ins_save, pi, ins_save))
    print("  user cycles: -%.0f from stubs, +%.0f to +%.0f for the extra zeroing (hot %.3f to cold %.3f cycles per byte) (no user copying added)"
          % (cyc_save_stub, zero_up * z_hot, zero_up * z_cold, z_hot, z_cold))
    lo = -cyc_save_stub + zero_up * z_hot + copy_up * c_hot; hi = -cyc_save_stub + zero_up * z_cold + copy_up * c_cold
    print("  model net user cycles delta per fetch: %+.0f to %+.0f (B2 measured 125,096 +- 55%% run to run); the saving the register implied was negative cycles" % (lo, hi))
    # measured: PROFILE_B2 s5 and PROFILE_B3 s6 (user space per fetch; the B2 cycle figure varies 96k-151k run to run)
    fi2, fc2, fi3, fc3 = 18363, 125096, 16588, 185473
    print("  measured (PROFILE_B2 s5, PROFILE_B3 s6): instructions %d -> %d (delta %+d); cycles %d -> %d (delta %+d; with B2 at its 96k-151k range: %+d to %+d)"
          % (fi2, fi3, fi3 - fi2, fc2, fc3, fc3 - fc2, fc3 - 151000, fc3 - 96000))
    print("  instruction delta: model %+.0f against measured %+d (the model removes %.0f too many; the callgrind cost of the B2 pread stubs was %d for 51 calls, i.e. 20 each, against the 42 used here)"
          % (-ins_save, fi3 - fi2, abs(fi3 - fi2) and (ins_save - (fi2 - fi3)), 1014))
    print("  the register's instruction delta (-5.4k to -7.4k) was wrong by a factor %.1f to %.1f; the model's by a factor %.2f" % ((fi2 - 11000 - (fi2 - fi3)) / (fi2 - fi3) + 1, (fi2 - 13000 - (fi2 - fi3)) / (fi2 - fi3) + 1, ins_save / (fi2 - fi3)))
    print("  cycle delta: model %+.0f (hot-cache pricing) to %+.0f (cold) against measured %+d: hot pricing %+.0f%%, cold pricing %+.0f%%" % (lo, hi, fc3 - fc2, pct(lo, fc3 - fc2), pct(hi, fc3 - fc2)))
    print("  the register implied fewer syscalls and so fewer cycles; it did not count the extra 559 KB zeroed that 86.1 reported. The sign of the cycle change is the model's one clear call here, and it was right.")
    out["worked_fetch"] = {"ins_delta": -ins_save, "cyc_delta_lo": lo, "cyc_delta_hi": hi}
    # primitive inputs used (for the record)
    out["primitive_inputs"] = {"crc_table_cyc_per_B_10k": interp(T_CRC_TABLE, 10000)[0] / 10000, "crc_hw_cyc_per_B_10k": interp(T_CRC_HW, 10000)[0] / 10000,
                               "stubs": STUB}
    json.dump(out, open(os.path.join(HERE, "model_output.json"), "w"), indent=1)


if __name__ == "__main__":
    main()
