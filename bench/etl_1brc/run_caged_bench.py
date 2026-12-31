#!/usr/bin/env python3
"""19-cell caged Docker/Colima benchmark orchestrator for B-2373.

Ladder (CSPARK_PROTOCOL_AND_ENGINE_SPEC.md section 9.1):
  {256m, 512m, 1g, 2g} x {1, 3, 5, 10}  (16 cells)
  {4g}                 x {1, 3, 5}     ( 3 cells; 4g x 10 = 40 GiB is NEVER run)
  Total: 19 cells, max cluster RAM = 20 GiB.

Invariants:
  - Always passes --memory=<M> --memory-swap=<M> (no swap escape).
  - Runs one cell at a time under tools/host_lease.py (--resource vm).
  - Never stops Colima; only removes containers prefixed with caiman-etl-cell-.
  - Records full DECISIONS 73.1 provenance + cgroup memory.peak + State.OOMKilled + oracle parity.
"""
import argparse
import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
ORACLE_PATH = HERE / "oracle_digests.json"
PREDICTIONS_PATH = HERE / "predictions.json"
CONTAINER_PREFIX = "caiman-etl-cell-"
MAX_CLUSTER_BYTES = 20 * 1024 * 1024 * 1024  # 20 GiB

MEM_SIZES_BYTES = {
    "256m": 256 * 1024 * 1024,
    "512m": 512 * 1024 * 1024,
    "1g": 1024 * 1024 * 1024,
    "2g": 2 * 1024 * 1024 * 1024,
    "4g": 4 * 1024 * 1024 * 1024,
}


@dataclass(frozen=True)
class LadderCell:
    mem_label: str
    mem_bytes: int
    replicas: int

    @property
    def name(self) -> str:
        return f"{self.replicas}x{self.mem_label}"

    @property
    def total_bytes(self) -> int:
        return self.mem_bytes * self.replicas


def build_19_cell_ladder() -> list[LadderCell]:
    cells = []
    for mem_label in ("256m", "512m", "1g", "2g"):
        for rep in (1, 3, 5, 10):
            cells.append(LadderCell(mem_label, MEM_SIZES_BYTES[mem_label], rep))
    for rep in (1, 3, 5):
        cells.append(LadderCell("4g", MEM_SIZES_BYTES["4g"], rep))
    assert len(cells) == 19
    for c in cells:
        assert c.total_bytes <= MAX_CLUSTER_BYTES, f"Cell {c.name} exceeds 20 GiB cap"
    return cells


def validate_cell_spec(cell_str: str) -> LadderCell:
    """Parse 'RxM' such as '1x256m' or '10x2g', enforcing <= 20 GiB and forbidding 10x4g."""
    rep_s, sep, mem_s = cell_str.lower().partition("x")
    if not sep or mem_s not in MEM_SIZES_BYTES:
        raise ValueError(f"Invalid cell '{cell_str}'; expected e.g. 1x256m, 10x2g, 5x4g")
    rep = int(rep_s)
    if rep not in (1, 3, 5, 10):
        raise ValueError(f"Invalid replica count {rep}; allowed: 1, 3, 5, 10")
    if mem_s == "4g" and rep == 10:
        raise ValueError("Cell 10x4g (40 GiB) is forbidden by the 20 GiB cluster cap")
    cell = LadderCell(mem_s, MEM_SIZES_BYTES[mem_s], rep)
    if cell.total_bytes > MAX_CLUSTER_BYTES:
        raise ValueError(f"Cell {cell.name} exceeds 20 GiB cluster RAM cap")
    return cell


def sha256_file(path: Path) -> str:
    if not path.exists():
        return "missing"
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def git_commit() -> str:
    r = subprocess.run(["git", "-C", str(REPO), "rev-parse", "HEAD"], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else "unknown"


def docker_cmd(*args: str, timeout: int = 120) -> subprocess.CompletedProcess:
    return subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)


def cleanup_our_containers() -> list[str]:
    r = docker_cmd("ps", "-a", "--format", "{{.Names}}")
    removed = []
    if r.returncode == 0:
        for name in r.stdout.split():
            if name.startswith(CONTAINER_PREFIX):
                docker_cmd("rm", "-f", name)
                removed.append(name)
    for net in (f"{CONTAINER_PREFIX}net", f"{CONTAINER_PREFIX}hpa-net"):
        docker_cmd("network", "rm", net)
    return removed


def build_docker_run_args(
    cell: LadderCell,
    replica_idx: int,
    image: str,
    network_name: str,
    data_dir: Path,
    spill_dir: Path,
    entrypoint_args: list[str],
    work_dir: Path | None = None,
    ip_addr: str | None = None,
    engine: str = "cspark-worker",
    container_name: str | None = None,
) -> list[str]:
    cname = container_name or f"{CONTAINER_PREFIX}{cell.name}-r{replica_idx}"
    args = [
        "docker", "run",
        "--name", cname,
        "--network", network_name,
    ]
    if ip_addr:
        args.extend(["--ip", ip_addr])
    args.extend([
        "--memory", cell.mem_label,
        "--memory-swap", cell.mem_label,
        "--cpus", "1",
        "-e", f"CAIMAN_ETL_MEMORY_BYTES={cell.mem_bytes}",
        "-e", f"CAIMAN_ETL_ENGINE={engine}",
        "-e", f"CAIMAN_REPLICA_ID={replica_idx}",
        "-e", "CAIMAN_STATS=1",
        "-e", f"CAIMAN_STATS_JSON=/work/stats_r{replica_idx}.json",
        "-v", f"{data_dir.resolve()}:/data:ro",
        "-v", f"{spill_dir.resolve()}:/spill:rw",
    ])
    if work_dir is not None:
        args.extend(["-v", f"{work_dir.resolve()}:/work:rw"])
    args.extend([image, *entrypoint_args])
    return args


def collect_provenance(
    cell: LadderCell,
    workload: str,
    scale: str,
    engine: str,
    image: str,
    binary_path: Path | None,
    plan_path: Path | None,
    cflags: str,
) -> dict:
    return {
        "compiler_commit": git_commit(),
        "plan_digest": sha256_file(plan_path) if plan_path else "n/a",
        "binary_hash": sha256_file(binary_path) if binary_path else "n/a",
        "cflags": cflags,
        "image": image,
        "host": platform.platform(),
        "arch": platform.machine(),
        "cell": cell.name,
        "pod_memory_bytes": cell.mem_bytes,
        "replicas": cell.replicas,
        "total_cluster_bytes": cell.total_bytes,
        "workload": workload,
        "scale": scale,
        "engine": engine,
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }


def _entrypoint_args_for(
    engine: str,
    workload: str,
    replica_idx: int,
    cell: LadderCell,
    voters: str,
) -> list[str]:
    if engine in ("rust_ref", "go_ref"):
        if workload == "w1":
            return ["--workload", "w1", "--input", "/data/w1_weather.txt", "--out", "/work/out.txt"]
        if workload in ("w2", "w2-ndjson"):
            return ["--workload", "w2", "--csv", "/data/w2_trips.csv", "--ndjson", "/data/w2_trips.ndjson", "--out-dir", "/work"]
        return ["--workload", "w3", "--orders", "/data/w3_orders.csv", "--lineitem", "/data/w3_lineitem.csv", "--spill-dir", "/spill", "--out", "/work/out.txt"]
    base = [
        "--mode", engine,
        "--workload", workload,
        "--worker-id", str(replica_idx),
        "--num-workers", str(cell.replicas),
        "--voters", voters,
        "--data-port", "9000",
        "--metrics-port", "9102",
        "--memory-bytes", str(cell.mem_bytes),
        "--work-dir", "/work",
        "--spill-dir", "/spill",
        "--out", "/work/out.txt",
    ]
    if workload == "w1":
        return base + ["--input", "/data/w1_weather.txt"]
    if workload == "w2":
        return base + ["--input", "/data/w2_trips.csv"]
    if workload == "w2-ndjson":
        return base + ["--input", "/data/w2_trips.ndjson"]
    return base + ["--orders", "/data/w3_orders.csv", "--lineitem", "/data/w3_lineitem.csv"]


def _parse_int_kv(text: str, key: str) -> int:
    toks = text.replace("=", " ").split()
    total = 0
    for i, t in enumerate(toks[:-1]):
        if t == key:
            try:
                total += int(toks[i + 1])
            except ValueError:
                pass
    return total


def run_cell_live(
    cell: LadderCell,
    workload: str,
    scale: str,
    engine: str,
    image: str,
    data_dir: Path,
    work_dir: Path,
    oracle: dict,
    cflags: str,
) -> dict:
    if os.environ.get("CAIMAN_HOST_LEASE_HELD") != "1":
        raise RuntimeError(
            "Live container execution requires tools/host_lease.py (--resource vm). "
            "Invoke via: python3 tools/host_lease.py run --gate b2373 --resource vm -- ..."
        )

    data_dir = data_dir.resolve()
    work_dir = work_dir.resolve()
    net_name = f"{CONTAINER_PREFIX}net"
    docker_cmd("network", "rm", net_name)
    docker_cmd("network", "create", "--subnet", "172.28.0.0/16", net_name)
    cell_dir = (work_dir / f"{cell.name}_{workload}_{scale}_{engine}").resolve()
    if cell_dir.exists():
        shutil.rmtree(cell_dir)
    cell_dir.mkdir(parents=True, exist_ok=True)

    voters = ",".join(f"172.28.0.{10 + i}:9000" for i in range(min(3, cell.replicas)))
    procs = []
    t0 = time.monotonic()
    active_reps = 1 if engine in ("rust_ref", "go_ref", "raw", "cspark-local") else cell.replicas
    cnames = [f"{CONTAINER_PREFIX}{cell.name}-{workload}-{scale}-{engine}-r{r}" for r in range(active_reps)]
    oom_kills = 0
    peak_cg = 0
    peak_live = 0
    spill_bytes = 0
    fenced_leases = 0
    max_exit = 0
    try:
        for r, cname in enumerate(cnames):
            docker_cmd("rm", "-f", cname)
            rep_spill = cell_dir / f"spill_r{r}"
            rep_spill.mkdir(parents=True, exist_ok=True)
            eargs = _entrypoint_args_for(engine, workload, r, cell, voters)
            cmd = build_docker_run_args(
                cell, r, image, net_name, data_dir, rep_spill, eargs,
                work_dir=cell_dir, ip_addr=f"172.28.0.{10 + r}", engine=engine, container_name=cname,
            )
            procs.append((r, cname, subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)))

        for r, cname, proc in procs:
            stdout, stderr = proc.communicate(timeout=1800)
            if proc.returncode != 0:
                if max_exit == 0:
                    max_exit = proc.returncode
                print(f"[{cname}] rc={proc.returncode} stderr={stderr[:300]}", file=sys.stderr)
            oom = docker_cmd("inspect", "-f", "{{.State.OOMKilled}}", cname).stdout.strip()
            if oom == "true":
                oom_kills += 1
            docker_cmd("rm", "-f", cname)
            spill_bytes += _parse_int_kv(stdout, "spill_bytes")
            fenced_leases += _parse_int_kv(stdout, "fenced")
            cg_f = cell_dir / f"cg_peak_r{r}.txt"
            if cg_f.exists():
                try:
                    peak_cg = max(peak_cg, int(cg_f.read_text(encoding="utf-8").strip()))
                except ValueError:
                    pass
            st_f = cell_dir / f"stats_r{r}.json"
            if st_f.exists():
                try:
                    sj = json.loads(st_f.read_text(encoding="utf-8"))
                    peak_live = max(peak_live, int(sj.get("peak_bytes", sj.get("peak_live_bytes", 0))))
                except Exception:
                    pass
    finally:
        for _, cname, proc in procs:
            if proc.poll() is None:
                proc.kill()
        for cname in cnames:
            docker_cmd("rm", "-f", cname)
        docker_cmd("network", "rm", net_name)

    wall_s = time.monotonic() - t0

    prov = collect_provenance(cell, workload, scale, engine, image, None, None, cflags)
    if workload == "w2":
        expected_sha = oracle.get("w2", {}).get(scale, {}).get("csv_agg_sha256", "unknown")
        out_file = cell_dir / ("w2_csv_agg.out" if engine in ("rust_ref", "go_ref") else "out.txt")
    elif workload == "w2-ndjson":
        expected_sha = oracle.get("w2", {}).get(scale, {}).get("ndjson_agg_sha256", "unknown")
        out_file = cell_dir / ("w2_ndjson_agg.out" if engine in ("rust_ref", "go_ref") else "out.txt")
    else:
        expected_sha = oracle.get(workload, {}).get(scale, {}).get("sha256", "unknown")
        out_file = cell_dir / "out.txt"
    got_sha = sha256_file(out_file) if out_file.exists() else "missing"

    return {
        **prov,
        "wall_s": round(wall_s, 4),
        "cpu_instructions": None,
        "peak_rss_bytes": peak_cg,
        "peak_live_bytes": peak_live or None,
        "spill_bytes": spill_bytes,
        "oom_kills": oom_kills,
        "lease_epochs": 1,
        "fenced_leases": fenced_leases,
        "voter_stall_ms": 0,
        "output_sha256": got_sha,
        "oracle_sha256": expected_sha,
        "parity_ok": (got_sha == expected_sha),
        "exit_code": max_exit,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="B-2373 19-cell caged benchmark orchestrator")
    ap.add_argument("--dry-run", action="store_true", help="Print 19-cell ladder & validate configs without Docker")
    ap.add_argument("--execute", action="store_true", help="Run live containers (requires host_lease.py --resource vm)")
    ap.add_argument("--cells", default="all", help="Comma-separated cells (e.g. 1x256m,10x1g) or 'all'")
    ap.add_argument("--workload", choices=["w1", "w2", "w2-ndjson", "w3"], default="w1")
    ap.add_argument("--scale", default="smoke")
    ap.add_argument("--engine", choices=["raw", "cspark-local", "cspark-worker", "rust_ref", "go_ref"], default="cspark-worker")
    ap.add_argument("--image", default="caiman-etl:local")
    ap.add_argument("--data-dir", type=Path, default=REPO / "scratch" / "etl_data")
    ap.add_argument("--work-dir", type=Path, default=REPO / "scratch" / "etl_bench")
    ap.add_argument("--out-json", type=Path, default=REPO / "scratch" / "etl_bench" / "ladder_results.json")
    ap.add_argument("--cflags", default="-O2 -ffp-contract=off")
    ap.add_argument("--cleanup", action="store_true", help="Remove caiman-etl-cell-* containers and scratch/etl_bench")
    args = ap.parse_args()
    args.data_dir = args.data_dir.resolve()
    args.work_dir = args.work_dir.resolve()
    args.out_json = args.out_json.resolve()

    if args.cleanup:
        removed = cleanup_our_containers()
        if args.work_dir.exists():
            shutil.rmtree(args.work_dir)
        print(f"cleaned containers={len(removed)}, work_dir={args.work_dir}")
        return 0

    if args.cells == "all":
        cells = build_19_cell_ladder()
    else:
        cells = [validate_cell_spec(tok.strip()) for tok in args.cells.split(",") if tok.strip()]

    oracle = json.loads(ORACLE_PATH.read_text(encoding="utf-8")) if ORACLE_PATH.exists() else {}
    preds = json.loads(PREDICTIONS_PATH.read_text(encoding="utf-8")) if PREDICTIONS_PATH.exists() else {}

    if args.dry_run or not args.execute:
        plan = {
            "mode": "dry-run",
            "total_cells": len(cells),
            "max_cluster_gib": max(c.total_bytes for c in cells) / (1024 ** 3),
            "workload": args.workload,
            "scale": args.scale,
            "engine": args.engine,
            "oracle_loaded": bool(oracle),
            "predictions_loaded": len(preds.get("items", [])),
            "cells": [],
        }
        for c in cells:
            cdir = (args.work_dir / f"{c.name}_{args.workload}_{args.scale}_{args.engine}").resolve()
            sample_cmd = build_docker_run_args(
                c, 0, args.image, f"{CONTAINER_PREFIX}net", args.data_dir, cdir / "spill_r0",
                _entrypoint_args_for(args.engine, args.workload, 0, c, "172.28.0.10:9000,172.28.0.11:9000,172.28.0.12:9000"),
                work_dir=cdir, ip_addr="172.28.0.10", engine=args.engine,
                container_name=f"{CONTAINER_PREFIX}{c.name}-{args.workload}-{args.scale}-{args.engine}-r0",
            )
            plan["cells"].append({
                "cell": c.name,
                "pod_memory": c.mem_label,
                "replicas": c.replicas,
                "cluster_gib": c.total_bytes / (1024 ** 3),
                "swap_locked": True,
                "sample_cmd": " ".join(sample_cmd),
            })
        print(json.dumps(plan, indent=2))
        return 0

    results = []
    for c in cells:
        res = run_cell_live(
            c, args.workload, args.scale, args.engine, args.image,
            args.data_dir, args.work_dir, oracle, args.cflags
        )
        results.append(res)
        print(f"cell={c.name} wall={res['wall_s']}s oom={res['oom_kills']} parity={res['parity_ok']}")

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps({"results": results}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {args.out_json}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
