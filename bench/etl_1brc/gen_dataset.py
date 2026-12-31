#!/usr/bin/env python3
"""Seed-deterministic dataset generator and analytical SHA-256 oracle for B-2373.

Workloads:
  W1 (1BRC-shaped):     <station>;<temp_tenths> lines (413 stations s000..s412, -99.9..99.9)
                        Output sorted by station: <station>=<min>/<mean>/<max>
                        where mean is exact integer half-away-from-zero tenths:
                          sum >= 0: (sum * 2 + count) // (2 * count)
                          sum <  0: -((-sum * 2 + count) // (2 * count))
  W2 (Taxi-shaped):     Skewed Zipf-like zone_id (1..256) CSV and NDJSON with deterministic
                        malformed/corrupt rows.
                        Valid agg sorted by zone_id:
                          <zone_id>,<count>,<sum_fare_cents>,<sum_tip_cents>,<min_fare_cents>,<max_fare_cents>
                        DLQ sorted by 1-based line_no:
                          <line_no>|<raw_line>
  W3 (TPC-H-shaped):    lineitem JOIN orders ON orderkey, order-level rollup sorted by orderkey:
                          <orderkey>,<orderstatus>,<count>,<sum_extprice>,<min_extprice>,<max_extprice>
                        Scales: smoke (1.5k orders), small (150k), sf1 (1.5M), sf3 (4.5M), sf10 (15M, ~9.4 GB).

Peak disk budget guard: refuses to exceed 10,000,000,000 bytes (10 GB) in --out-dir.
"""
import argparse
import hashlib
import json
import math
import os
import shutil
import sys
from pathlib import Path

MAX_DISK_BYTES = 10_000_000_000
DEFAULT_SEED = 20261228
ORACLE_PATH = Path(__file__).resolve().parent / "oracle_digests.json"

# ---------- deterministic 64-bit mixing ----------

MASK64 = 0xFFFFFFFFFFFFFFFF


def mix64(x: int) -> int:
    x = (x + 0x9E3779B97F4A7C15) & MASK64
    x = ((x ^ (x >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
    x = ((x ^ (x >> 27)) * 0x94D049BB133111EB) & MASK64
    return (x ^ (x >> 31)) & MASK64


def splitmix_seq(seed: int, index: int) -> int:
    return mix64((seed & MASK64) ^ ((index * 0x9E3779B97F4A7C15) & MASK64))


def coprime_stride(n: int, seed: int) -> int:
    if n <= 1:
        return 1
    cand = (mix64(seed ^ n) % max(1, n - 1)) | 1
    if cand == 0:
        cand = 1
    while math.gcd(cand, n) != 1:
        cand += 2
        if cand >= n:
            cand = 1
    return cand


def fmt_tenths(t: int) -> str:
    if t == 0:
        return "0.0"
    if t < 0:
        a = -t
        return f"-{a // 10}.{a % 10}"
    return f"{t // 10}.{t % 10}"


def mean_tenths_exact(total: int, count: int) -> int:
    if total >= 0:
        return (total * 2 + count) // (2 * count)
    return -((-total * 2 + count) // (2 * count))


def dir_size_bytes(path: Path) -> int:
    if not path.exists():
        return 0
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            try:
                total += os.path.getsize(os.path.join(root, f))
            except OSError:
                pass
    return total


def check_disk_budget(out_dir: Path, projected_add: int) -> None:
    cur = dir_size_bytes(out_dir)
    if cur + projected_add > MAX_DISK_BYTES:
        raise RuntimeError(
            f"Projected disk usage {cur + projected_add} bytes exceeds 10 GB cap ({MAX_DISK_BYTES} bytes). "
            f"Run with --cleanup or generate one workload at a time."
        )


# ---------- W1: 1BRC-shaped weather ----------

W1_STATIONS = 413
W1_BLOCK_ROWS = 10_000
W1_SCALES = {
    "smoke": 10_000,
    "small": 1_000_000,
    "10m": 10_000_000,
    "100m": 100_000_000,
    "1b": 1_000_000_000,
}


def _w1_base_block(seed: int):
    """Deterministic base block of W1_BLOCK_ROWS rows with temps in [-899, 899] tenths."""
    rows = []
    # Pre-assign per-station base mean in [-250, 350] tenths so distribution looks weather-like
    station_means = [((mix64(seed ^ (s + 1)) % 601) - 250) for s in range(W1_STATIONS)]
    for j in range(W1_BLOCK_ROWS):
        r = splitmix_seq(seed ^ 0x1B8C, j)
        st = r % W1_STATIONS
        spread = ((r >> 16) % 401) - 200  # [-20.0, +20.0]
        temp = station_means[st] + spread
        if temp < -899:
            temp = -899
        elif temp > 899:
            temp = 899
        rows.append((st, temp))
    return rows


def w1_oracle(seed: int, total_rows: int) -> dict:
    base = _w1_base_block(seed)
    # Per-block stats over base block
    b_cnt = [0] * W1_STATIONS
    b_sum = [0] * W1_STATIONS
    b_min = [10**9] * W1_STATIONS
    b_max = [-(10**9)] * W1_STATIONS
    for st, t in base:
        b_cnt[st] += 1
        b_sum[st] += t
        if t < b_min[st]:
            b_min[st] = t
        if t > b_max[st]:
            b_max[st] = t

    g_cnt = [0] * W1_STATIONS
    g_sum = [0] * W1_STATIONS
    g_min = [10**9] * W1_STATIONS
    g_max = [-(10**9)] * W1_STATIONS

    full_blocks = total_rows // W1_BLOCK_ROWS
    rem = total_rows % W1_BLOCK_ROWS

    for blk in range(full_blocks):
        st_shift = (blk * 7) % W1_STATIONS
        t_delta = (((blk * 13) % 19) - 9) * 10  # [-90, +90] -> temps stay in [-989, 989]
        for s in range(W1_STATIONS):
            c = b_cnt[s]
            if c == 0:
                continue
            ds = (s + st_shift) % W1_STATIONS
            g_cnt[ds] += c
            g_sum[ds] += b_sum[s] + c * t_delta
            mn = b_min[s] + t_delta
            mx = b_max[s] + t_delta
            if mn < g_min[ds]:
                g_min[ds] = mn
            if mx > g_max[ds]:
                g_max[ds] = mx

    if rem > 0:
        blk = full_blocks
        st_shift = (blk * 7) % W1_STATIONS
        t_delta = (((blk * 13) % 19) - 9) * 10
        for j in range(rem):
            s, t = base[j]
            ds = (s + st_shift) % W1_STATIONS
            vt = t + t_delta
            g_cnt[ds] += 1
            g_sum[ds] += vt
            if vt < g_min[ds]:
                g_min[ds] = vt
            if vt > g_max[ds]:
                g_max[ds] = vt

    h = hashlib.sha256()
    stations_present = 0
    for s in range(W1_STATIONS):
        c = g_cnt[s]
        if c == 0:
            continue
        stations_present += 1
        mn_s = fmt_tenths(g_min[s])
        mean_s = fmt_tenths(mean_tenths_exact(g_sum[s], c))
        mx_s = fmt_tenths(g_max[s])
        line = f"s{s:03d}={mn_s}/{mean_s}/{mx_s}\n".encode("utf-8")
        h.update(line)

    return {
        "rows": total_rows,
        "stations": stations_present,
        "sha256": h.hexdigest(),
    }


def w1_generate(out_dir: Path, seed: int, scale: str) -> Path:
    total_rows = W1_SCALES[scale]
    check_disk_budget(out_dir, total_rows * 11)
    out_path = out_dir / "w1_weather.txt"
    base = _w1_base_block(seed)
    # Pre-format station strings and temp strings? Even faster: pre-format per block only when needed;
    # for 1B rows (100,000 blocks of 10k rows), there are only 413 * 19 distinct (st_shift, t_delta) combos,
    # Wait: st_shift takes 413 values and t_delta takes 19 values -> 7847 block variants max;
    # formatting a 10k-row block in Python takes ~2ms, or caching by (st_shift, t_delta) is instant!
    # For 1B rows we write 100,000 blocks. Caching by (st_shift, t_delta) uses at most 7847 * 100KB (~780MB if all cached, so use a small LRU of 64 entries).
    from functools import lru_cache

    @lru_cache(maxsize=64)
    def render_block(st_shift: int, t_delta: int) -> bytes:
        lines = [
            f"s{(s + st_shift) % W1_STATIONS:03d};{fmt_tenths(t + t_delta)}\n"
            for s, t in base
        ]
        return "".join(lines).encode("utf-8")

    full_blocks = total_rows // W1_BLOCK_ROWS
    rem = total_rows % W1_BLOCK_ROWS
    with open(out_path, "wb") as fh:
        for blk in range(full_blocks):
            st_shift = (blk * 7) % W1_STATIONS
            t_delta = (((blk * 13) % 19) - 9) * 10
            fh.write(render_block(st_shift, t_delta))
        if rem > 0:
            blk = full_blocks
            st_shift = (blk * 7) % W1_STATIONS
            t_delta = (((blk * 13) % 19) - 9) * 10
            lines = [
                f"s{(base[j][0] + st_shift) % W1_STATIONS:03d};{fmt_tenths(base[j][1] + t_delta)}\n"
                for j in range(rem)
            ]
            fh.write("".join(lines).encode("utf-8"))
    return out_path


# ---------- W2: skewed & dirty NYC-Taxi-shaped CSV + NDJSON ----------

W2_ZONES = 256
W2_BLOCK_ROWS = 5_000
W2_SCALES = {
    "smoke": 5_000,
    "small": 500_000,
    "10m": 10_000_000,
    "100m": 50_000_000,
}


def _w2_pick_zone(r: int) -> int:
    p = r % 100
    if p < 70:
        return 1 + ((r >> 8) % 5)        # hot zones 1..5 (70% skew)
    if p < 90:
        return 6 + ((r >> 8) % 27)       # warm zones 6..32 (20%)
    return 33 + ((r >> 8) % (W2_ZONES - 32))  # tail zones 33..256 (10%)


def _w2_base_block(seed: int):
    """Returns list of tuples: (is_valid, zone, vendor, fare, tip, dist, bad_csv, bad_json)."""
    rows = []
    for j in range(W2_BLOCK_ROWS):
        r = splitmix_seq(seed ^ 0x2FAC, j)
        bad_kind = r % 100
        if bad_kind < 5:
            # 5% deterministic corrupt rows (5 distinct failure shapes)
            mode = j % 5
            if mode == 0:
                bad_csv = f"1,{1 + (j % 5)},500,50"  # missing column
                bad_json = '{"vendor_id":1,"zone_id":3,"fare_cents":'  # truncated JSON
            elif mode == 1:
                bad_csv = "2,12,bad_fare,50,1200"  # non-numeric fare
                bad_json = '{"vendor_id":1,"zone_id":"bad","fare_cents":1250,"tip_cents":200,"distance_m":3400}'
            elif mode == 2:
                bad_csv = "1,12,-100,50,1200"  # negative fare
                bad_json = '{"vendor_id":1,"zone_id":3,"fare_cents":-50,"tip_cents":200,"distance_m":3400}'
            elif mode == 3:
                bad_csv = "1,999,500,50,1200"  # zone out of range (>256)
                bad_json = '{"vendor_id":1,"zone_id":999,"fare_cents":1250,"tip_cents":200,"distance_m":3400}'
            else:
                bad_csv = "1,zoneX,500,50,1200"  # non-numeric zone
                bad_json = '{"vendor_id":1,"zone_id":3,"tip_cents":200,"distance_m":3400}'  # missing fare_cents
            rows.append((False, 0, 0, 0, 0, 0, bad_csv, bad_json))
        else:
            vendor = 1 + ((r >> 4) % 4)
            zone = _w2_pick_zone(r >> 6)
            fare = 300 + ((r >> 20) % 24000)   # [300, 24299]
            tip = (r >> 36) % 4000             # [0, 3999]
            dist = 100 + ((r >> 48) % 45000)   # [100, 45099]
            rows.append((True, zone, vendor, fare, tip, dist, "", ""))
    return rows


def w2_oracle(seed: int, total_rows: int) -> dict:
    base = _w2_base_block(seed)
    b_cnt = [0] * (W2_ZONES + 1)
    b_fare = [0] * (W2_ZONES + 1)
    b_tip = [0] * (W2_ZONES + 1)
    b_min = [10**9] * (W2_ZONES + 1)
    b_max = [-(10**9)] * (W2_ZONES + 1)
    corrupt_offsets = []  # (offset_in_block, bad_csv, bad_json)
    for j, row in enumerate(base):
        valid, zone, _, fare, tip, _, bad_csv, bad_json = row
        if valid:
            b_cnt[zone] += 1
            b_fare[zone] += fare
            b_tip[zone] += tip
            if fare < b_min[zone]:
                b_min[zone] = fare
            if fare > b_max[zone]:
                b_max[zone] = fare
        else:
            corrupt_offsets.append((j, bad_csv, bad_json))

    g_cnt = [0] * (W2_ZONES + 1)
    g_fare = [0] * (W2_ZONES + 1)
    g_tip = [0] * (W2_ZONES + 1)
    g_min = [10**9] * (W2_ZONES + 1)
    g_max = [-(10**9)] * (W2_ZONES + 1)

    h_csv_dlq = hashlib.sha256()
    h_json_dlq = hashlib.sha256()
    dlq_count = 0
    valid_count = 0

    full_blocks = total_rows // W2_BLOCK_ROWS
    rem = total_rows % W2_BLOCK_ROWS

    for blk in range(full_blocks):
        fare_delta = ((blk * 7) % 50)  # always >= 0, keeps fare >= 300
        for z in range(1, W2_ZONES + 1):
            c = b_cnt[z]
            if c == 0:
                continue
            valid_count += c
            g_cnt[z] += c
            g_fare[z] += b_fare[z] + c * fare_delta
            g_tip[z] += b_tip[z]
            mn = b_min[z] + fare_delta
            mx = b_max[z] + fare_delta
            if mn < g_min[z]:
                g_min[z] = mn
            if mx > g_max[z]:
                g_max[z] = mx
        row_base = blk * W2_BLOCK_ROWS
        for j, bad_csv, bad_json in corrupt_offsets:
            dlq_count += 1
            csv_lno = 2 + row_base + j   # CSV has 1 header line
            json_lno = 1 + row_base + j  # NDJSON has no header
            h_csv_dlq.update(f"{csv_lno}|{bad_csv}\n".encode("utf-8"))
            h_json_dlq.update(f"{json_lno}|{bad_json}\n".encode("utf-8"))

    if rem > 0:
        blk = full_blocks
        fare_delta = ((blk * 7) % 50)
        row_base = blk * W2_BLOCK_ROWS
        for j in range(rem):
            valid, zone, _, fare, tip, _, bad_csv, bad_json = base[j]
            if valid:
                valid_count += 1
                f = fare + fare_delta
                g_cnt[zone] += 1
                g_fare[zone] += f
                g_tip[zone] += tip
                if f < g_min[zone]:
                    g_min[zone] = f
                if f > g_max[zone]:
                    g_max[zone] = f
            else:
                dlq_count += 1
                h_csv_dlq.update(f"{2 + row_base + j}|{bad_csv}\n".encode("utf-8"))
                h_json_dlq.update(f"{1 + row_base + j}|{bad_json}\n".encode("utf-8"))

    h_agg = hashlib.sha256()
    zones_present = 0
    for z in range(1, W2_ZONES + 1):
        c = g_cnt[z]
        if c == 0:
            continue
        zones_present += 1
        line = f"{z},{c},{g_fare[z]},{g_tip[z]},{g_min[z]},{g_max[z]}\n".encode("utf-8")
        h_agg.update(line)

    agg_hex = h_agg.hexdigest()
    return {
        "rows": total_rows,
        "valid_rows": valid_count,
        "dlq_count": dlq_count,
        "zones": zones_present,
        "csv_agg_sha256": agg_hex,
        "csv_dlq_sha256": h_csv_dlq.hexdigest(),
        "ndjson_agg_sha256": agg_hex,
        "ndjson_dlq_sha256": h_json_dlq.hexdigest(),
    }


def w2_generate(out_dir: Path, seed: int, scale: str):
    total_rows = W2_SCALES[scale]
    check_disk_budget(out_dir, total_rows * 110)
    csv_path = out_dir / "w2_trips.csv"
    json_path = out_dir / "w2_trips.ndjson"
    base = _w2_base_block(seed)

    from functools import lru_cache

    @lru_cache(maxsize=64)
    def render_csv_block(fare_delta: int) -> bytes:
        lines = []
        for valid, zone, vendor, fare, tip, dist, bad_csv, _ in base:
            if valid:
                lines.append(f"{vendor},{zone},{fare + fare_delta},{tip},{dist}\n")
            else:
                lines.append(f"{bad_csv}\n")
        return "".join(lines).encode("utf-8")

    @lru_cache(maxsize=64)
    def render_json_block(fare_delta: int) -> bytes:
        lines = []
        for valid, zone, vendor, fare, tip, dist, _, bad_json in base:
            if valid:
                lines.append(
                    f'{{"vendor_id":{vendor},"zone_id":{zone},"fare_cents":{fare + fare_delta},'
                    f'"tip_cents":{tip},"distance_m":{dist}}}\n'
                )
            else:
                lines.append(f"{bad_json}\n")
        return "".join(lines).encode("utf-8")

    full_blocks = total_rows // W2_BLOCK_ROWS
    rem = total_rows % W2_BLOCK_ROWS

    with open(csv_path, "wb") as fcsv, open(json_path, "wb") as fjson:
        fcsv.write(b"vendor_id,zone_id,fare_cents,tip_cents,distance_m\n")
        for blk in range(full_blocks):
            fd = (blk * 7) % 50
            fcsv.write(render_csv_block(fd))
            fjson.write(render_json_block(fd))
        if rem > 0:
            fd = (full_blocks * 7) % 50
            csv_lines = []
            json_lines = []
            for j in range(rem):
                valid, zone, vendor, fare, tip, dist, bad_csv, bad_json = base[j]
                if valid:
                    csv_lines.append(f"{vendor},{zone},{fare + fd},{tip},{dist}\n")
                    json_lines.append(
                        f'{{"vendor_id":{vendor},"zone_id":{zone},"fare_cents":{fare + fd},'
                        f'"tip_cents":{tip},"distance_m":{dist}}}\n'
                    )
                else:
                    csv_lines.append(f"{bad_csv}\n")
                    json_lines.append(f"{bad_json}\n")
            fcsv.write("".join(csv_lines).encode("utf-8"))
            fjson.write("".join(json_lines).encode("utf-8"))
    return csv_path, json_path


# ---------- W3: TPC-H-shaped lineitem JOIN orders ----------

W3_SCALES = {
    "smoke": 1_500,
    "small": 150_000,
    "sf1": 1_500_000,
    "sf3": 4_500_000,
    "sf10": 15_000_000,
}

W3_STATUSES = ("F", "O", "P")
W3_RFLAGS = ("A", "N", "R")
W3_INSTRUCTS = ("DELIVER IN PERSON", "COLLECT COD      ", "NONE             ", "TAKE BACK RETURN ")
W3_MODES = ("AIR    ", "MAIL   ", "RAIL   ", "SHIP   ", "TRUCK  ", "FOB    ", "REG AIR")


def _w3_order_fields(seed: int, orderkey: int):
    r = mix64((seed & MASK64) ^ (orderkey * 0x9E3779B97F4A7C15 & MASK64))
    status = W3_STATUSES[r % 3]
    custkey = 1 + ((r >> 4) % 150000)
    totalprice = 1000 + ((r >> 24) % 40000000)
    day_off = (r >> 48) % 2400
    yr = 1992 + (day_off // 360)
    mo = 1 + ((day_off % 360) // 30)
    dy = 1 + (day_off % 28)
    lc = 1 + ((r >> 8) % 7)  # 1..7 lineitems, avg 4.0
    return custkey, status, totalprice, f"{yr:04d}-{mo:02d}-{dy:02d}", lc


def _w3_lineitem_price(seed: int, orderkey: int, linenum: int) -> int:
    r = mix64((seed & MASK64) ^ ((orderkey * 8 + linenum) * 0xBF58476D1CE4E5B9 & MASK64))
    qty = 1 + (r % 50)
    unit_price = 9000 + ((r >> 8) % 100000)
    return qty * unit_price


def w3_oracle(seed: int, n_orders: int) -> dict:
    h = hashlib.sha256()
    total_lineitems = 0
    for k in range(1, n_orders + 1):
        r = mix64((seed & MASK64) ^ (k * 0x9E3779B97F4A7C15 & MASK64))
        status = W3_STATUSES[r % 3]
        lc = 1 + ((r >> 8) % 7)
        total_lineitems += lc
        s_price = 0
        mn = 10**18
        mx = -(10**18)
        for ln in range(1, lc + 1):
            p = _w3_lineitem_price(seed, k, ln)
            s_price += p
            if p < mn:
                mn = p
            if p > mx:
                mx = p
        h.update(f"{k},{status},{lc},{s_price},{mn},{mx}\n".encode("utf-8"))
    return {
        "orders": n_orders,
        "lineitems": total_lineitems,
        "sha256": h.hexdigest(),
    }


def w3_generate(out_dir: Path, seed: int, scale: str):
    n_orders = W3_SCALES[scale]
    est_bytes = n_orders * 650  # ~42B/order + 4 * ~150B/lineitem
    check_disk_budget(out_dir, est_bytes)

    orders_path = out_dir / "w3_orders.csv"
    lineitem_path = out_dir / "w3_lineitem.csv"

    stride_o = coprime_stride(n_orders, seed ^ 0x3A11)
    off_o = mix64(seed ^ 0x3A12) % n_orders
    with open(orders_path, "wb") as fo:
        fo.write(b"orderkey,custkey,orderstatus,totalprice_cents,orderdate\n")
        buf = []
        for idx in range(n_orders):
            k = 1 + ((idx * stride_o + off_o) % n_orders)
            custkey, status, totalprice, odate, _ = _w3_order_fields(seed, k)
            buf.append(f"{k},{custkey},{status},{totalprice},{odate}\n")
            if len(buf) >= 16384:
                fo.write("".join(buf).encode("utf-8"))
                buf.clear()
        if buf:
            fo.write("".join(buf).encode("utf-8"))

    # Affine permutation over the 7 * n_orders slot space so lineitems are shuffled in O(1) RAM.
    slots = 7 * n_orders
    stride_l = coprime_stride(slots, seed ^ 0x4B21)
    off_l = mix64(seed ^ 0x4B22) % slots
    with open(lineitem_path, "wb") as fl:
        fl.write(
            b"orderkey,partkey,suppkey,linenumber,quantity,extendedprice_cents,"
            b"discount_bp,tax_bp,returnflag,linestatus,shipdate,commitdate,"
            b"receiptdate,shipinstruct,shipmode,comment\n"
        )
        buf = []
        for pos in range(slots):
            g = (pos * stride_l + off_l) % slots
            k = 1 + (g // 7)
            ln = 1 + (g % 7)
            r_o = mix64((seed & MASK64) ^ (k * 0x9E3779B97F4A7C15 & MASK64))
            lc = 1 + ((r_o >> 8) % 7)
            if ln > lc:
                continue
            r = mix64((seed & MASK64) ^ ((k * 8 + ln) * 0xBF58476D1CE4E5B9 & MASK64))
            qty = 1 + (r % 50)
            unit_price = 9000 + ((r >> 8) % 100000)
            extprice = qty * unit_price
            partkey = 1 + ((r >> 25) % 200000)
            suppkey = 1 + ((r >> 43) % 10000)
            disc = (r >> 52) % 11 * 100
            tax = (r >> 56) % 9 * 100
            rflag = W3_RFLAGS[(r >> 18) % 3]
            lstat = "O" if (r >> 20) & 1 else "F"
            inst = W3_INSTRUCTS[(r >> 21) & 3]
            mode = W3_MODES[(r >> 23) % 7]
            buf.append(
                f"{k},{partkey},{suppkey},{ln},{qty},{extprice},{disc},{tax},"
                f"{rflag},{lstat},1995-04-01,1995-05-01,1995-05-15,{inst},{mode},caiman-tpch-row\n"
            )
            if len(buf) >= 16384:
                fl.write("".join(buf).encode("utf-8"))
                buf.clear()
        if buf:
            fl.write("".join(buf).encode("utf-8"))

    return orders_path, lineitem_path


# ---------- direct brute-force verifier on generated files (for smoke/small) ----------

def verify_generated_files(out_dir: Path, workload: str, expected: dict) -> None:
    if workload in ("w1", "all") and (out_dir / "w1_weather.txt").exists():
        stats = {}
        with open(out_dir / "w1_weather.txt", "r", encoding="utf-8") as fh:
            for line in fh:
                st, val = line.rstrip("\n").split(";")
                neg = val.startswith("-")
                whole, frac = (val[1:] if neg else val).split(".")
                t = int(whole) * 10 + int(frac)
                if neg:
                    t = -t
                rec = stats.get(st)
                if rec is None:
                    stats[st] = [t, t, t, 1]
                else:
                    if t < rec[0]:
                        rec[0] = t
                    if t > rec[1]:
                        rec[1] = t
                    rec[2] += t
                    rec[3] += 1
        h = hashlib.sha256()
        for st in sorted(stats.keys()):
            mn, mx, s, c = stats[st]
            h.update(f"{st}={fmt_tenths(mn)}/{fmt_tenths(mean_tenths_exact(s, c))}/{fmt_tenths(mx)}\n".encode("utf-8"))
        got = h.hexdigest()
        exp = expected["sha256"]
        if got != exp:
            raise AssertionError(f"W1 file verification mismatch: got {got}, expected {exp}")

    if workload in ("w2", "all") and (out_dir / "w2_trips.csv").exists():
        stats = {}
        h_dlq = hashlib.sha256()
        dlq = 0
        with open(out_dir / "w2_trips.csv", "r", encoding="utf-8") as fh:
            for lno, raw in enumerate(fh, start=1):
                line = raw.rstrip("\n")
                if lno == 1:
                    continue
                parts = line.split(",")
                ok = False
                if len(parts) == 5:
                    try:
                        v = int(parts[0])
                        z = int(parts[1])
                        f = int(parts[2])
                        t = int(parts[3])
                        d = int(parts[4])
                        if 1 <= v <= 4 and 1 <= z <= W2_ZONES and f >= 0 and t >= 0 and d >= 0:
                            ok = True
                    except ValueError:
                        ok = False
                if ok:
                    rec = stats.get(z)
                    if rec is None:
                        stats[z] = [1, f, t, f, f]
                    else:
                        rec[0] += 1
                        rec[1] += f
                        rec[2] += t
                        if f < rec[3]:
                            rec[3] = f
                        if f > rec[4]:
                            rec[4] = f
                else:
                    dlq += 1
                    h_dlq.update(f"{lno}|{line}\n".encode("utf-8"))
        h_agg = hashlib.sha256()
        for z in sorted(stats.keys()):
            c, sf, st, mn, mx = stats[z]
            h_agg.update(f"{z},{c},{sf},{st},{mn},{mx}\n".encode("utf-8"))
        if h_agg.hexdigest() != expected["csv_agg_sha256"]:
            raise AssertionError("W2 CSV agg mismatch")
        if h_dlq.hexdigest() != expected["csv_dlq_sha256"]:
            raise AssertionError("W2 CSV DLQ mismatch")
        if dlq != expected["dlq_count"]:
            raise AssertionError(f"W2 DLQ count mismatch: {dlq} != {expected['dlq_count']}")

        # NDJSON verify
        stats_j = {}
        h_dlq_j = hashlib.sha256()
        dlq_j = 0
        with open(out_dir / "w2_trips.ndjson", "r", encoding="utf-8") as fh:
            for lno, raw in enumerate(fh, start=1):
                line = raw.rstrip("\n")
                ok = False
                try:
                    obj = json.loads(line)
                    if isinstance(obj, dict) and all(k in obj for k in ("vendor_id", "zone_id", "fare_cents", "tip_cents", "distance_m")):
                        v = obj["vendor_id"]
                        z = obj["zone_id"]
                        f = obj["fare_cents"]
                        t = obj["tip_cents"]
                        d = obj["distance_m"]
                        if all(isinstance(x, int) and not isinstance(x, bool) for x in (v, z, f, t, d)):
                            if 1 <= v <= 4 and 1 <= z <= W2_ZONES and f >= 0 and t >= 0 and d >= 0:
                                ok = True
                except Exception:
                    ok = False
                if ok:
                    rec = stats_j.get(z)
                    if rec is None:
                        stats_j[z] = [1, f, t, f, f]
                    else:
                        rec[0] += 1
                        rec[1] += f
                        rec[2] += t
                        if f < rec[3]:
                            rec[3] = f
                        if f > rec[4]:
                            rec[4] = f
                else:
                    dlq_j += 1
                    h_dlq_j.update(f"{lno}|{line}\n".encode("utf-8"))
        h_agg_j = hashlib.sha256()
        for z in sorted(stats_j.keys()):
            c, sf, st, mn, mx = stats_j[z]
            h_agg_j.update(f"{z},{c},{sf},{st},{mn},{mx}\n".encode("utf-8"))
        if h_agg_j.hexdigest() != expected["ndjson_agg_sha256"]:
            raise AssertionError("W2 NDJSON agg mismatch")
        if h_dlq_j.hexdigest() != expected["ndjson_dlq_sha256"]:
            raise AssertionError("W2 NDJSON DLQ mismatch")

    if workload in ("w3", "all") and (out_dir / "w3_orders.csv").exists():
        orders = {}
        with open(out_dir / "w3_orders.csv", "r", encoding="utf-8") as fo:
            next(fo)
            for raw in fo:
                parts = raw.rstrip("\n").split(",")
                orders[int(parts[0])] = parts[2]
        rollup = {}
        with open(out_dir / "w3_lineitem.csv", "r", encoding="utf-8") as fl:
            next(fl)
            for raw in fl:
                parts = raw.rstrip("\n").split(",")
                k = int(parts[0])
                p = int(parts[5])
                if k not in orders:
                    continue
                rec = rollup.get(k)
                if rec is None:
                    rollup[k] = [1, p, p, p]
                else:
                    rec[0] += 1
                    rec[1] += p
                    if p < rec[2]:
                        rec[2] = p
                    if p > rec[3]:
                        rec[3] = p
        h = hashlib.sha256()
        for k in sorted(rollup.keys()):
            c, s, mn, mx = rollup[k]
            h.update(f"{k},{orders[k]},{c},{s},{mn},{mx}\n".encode("utf-8"))
        if h.hexdigest() != expected["sha256"]:
            raise AssertionError(f"W3 file verification mismatch: {h.hexdigest()} != {expected['sha256']}")


def build_oracle_doc(seed: int, include_heavy: bool = False) -> dict:
    doc = {
        "schema_version": 1,
        "seed": seed,
        "w1": {},
        "w2": {},
        "w3": {},
    }
    w1_scales = ["smoke", "small", "10m", "100m", "1b"]
    for sc in w1_scales:
        doc["w1"][sc] = w1_oracle(seed, W1_SCALES[sc])
    w2_scales = ["smoke", "small", "10m", "100m"]
    for sc in w2_scales:
        doc["w2"][sc] = w2_oracle(seed, W2_SCALES[sc])
    w3_scales = ["smoke", "small", "sf1"] + (["sf3", "sf10"] if include_heavy else [])
    for sc in w3_scales:
        doc["w3"][sc] = w3_oracle(seed, W3_SCALES[sc])
    return doc


def main() -> int:
    ap = argparse.ArgumentParser(description="Deterministic B-2373 dataset generator and analytical oracle")
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--out-dir", type=Path, default=Path("scratch/etl_data"))
    ap.add_argument("--workload", choices=["w1", "w2", "w3", "all"], default="all")
    ap.add_argument("--scale", default="smoke", help="smoke|small|10m|100m|1b|sf1|sf3|sf10")
    ap.add_argument("--verify-oracle", action="store_true", help="Verify generated data / analytical oracle against oracle_digests.json")
    ap.add_argument("--write-oracle", action="store_true", help="Compute and write oracle_digests.json")
    ap.add_argument("--include-heavy-oracle", action="store_true", help="Include sf3 and sf10 in --write-oracle")
    ap.add_argument("--cleanup", action="store_true", help="Remove generated files in --out-dir")
    args = ap.parse_args()

    if args.write_oracle:
        doc = build_oracle_doc(args.seed, include_heavy=args.include_heavy_oracle)
        ORACLE_PATH.write_text(json.dumps(doc, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"wrote {ORACLE_PATH} (seed={args.seed})")
        return 0

    if args.cleanup and not args.verify_oracle:
        if args.out_dir.exists():
            shutil.rmtree(args.out_dir)
            print(f"cleaned {args.out_dir}")
        return 0

    args.out_dir.mkdir(parents=True, exist_ok=True)
    oracle = json.loads(ORACLE_PATH.read_text(encoding="utf-8")) if ORACLE_PATH.exists() else None

    if args.workload in ("w1", "all"):
        sc = args.scale if args.scale in W1_SCALES else "smoke"
        p = w1_generate(args.out_dir, args.seed, sc)
        o = w1_oracle(args.seed, W1_SCALES[sc])
        print(f"W1 ({sc}, rows={o['rows']}): {p} sha256={o['sha256']}")
        if args.verify_oracle:
            if oracle and sc in oracle.get("w1", {}) and oracle["seed"] == args.seed:
                assert o == oracle["w1"][sc], f"W1 oracle mismatch vs {ORACLE_PATH}"
            if W1_SCALES[sc] <= 1_000_000:
                verify_generated_files(args.out_dir, "w1", o)
                print(f"W1 ({sc}) brute-force file verification: OK")

    if args.workload in ("w2", "all"):
        sc = args.scale if args.scale in W2_SCALES else "smoke"
        cpath, jpath = w2_generate(args.out_dir, args.seed, sc)
        o = w2_oracle(args.seed, W2_SCALES[sc])
        print(f"W2 ({sc}, rows={o['rows']}, dlq={o['dlq_count']}): {cpath}, {jpath} agg_sha256={o['csv_agg_sha256']}")
        if args.verify_oracle:
            if oracle and sc in oracle.get("w2", {}) and oracle["seed"] == args.seed:
                assert o == oracle["w2"][sc], f"W2 oracle mismatch vs {ORACLE_PATH}"
            if W2_SCALES[sc] <= 500_000:
                verify_generated_files(args.out_dir, "w2", o)
                print(f"W2 ({sc}) brute-force file verification: OK")

    if args.workload in ("w3", "all"):
        sc = args.scale if args.scale in W3_SCALES else "smoke"
        opath, lpath = w3_generate(args.out_dir, args.seed, sc)
        o = w3_oracle(args.seed, W3_SCALES[sc])
        print(f"W3 ({sc}, orders={o['orders']}, lineitems={o['lineitems']}): {opath}, {lpath} sha256={o['sha256']}")
        if args.verify_oracle:
            if oracle and sc in oracle.get("w3", {}) and oracle["seed"] == args.seed:
                assert o == oracle["w3"][sc], f"W3 oracle mismatch vs {ORACLE_PATH}"
            if W3_SCALES[sc] <= 150_000:
                verify_generated_files(args.out_dir, "w3", o)
                print(f"W3 ({sc}) brute-force file verification: OK")

    total = dir_size_bytes(args.out_dir)
    print(f"Total disk in {args.out_dir}: {total} bytes (cap {MAX_DISK_BYTES})")
    if args.cleanup:
        shutil.rmtree(args.out_dir)
        print(f"cleaned {args.out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
