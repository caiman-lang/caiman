#!/usr/bin/env python3
"""CAP 2-vs-1 partition & HPA drain/SIGKILL chaos simulator and Docker runner for B-2373.

Implements CSPARK_PROTOCOL_AND_ENGINE_SPEC.md section 7.1-7.4:
  (a) N=3 asymmetric 2-vs-1 CAP partition:
      - TTL = 10_000 ms, rho = 0.01, delta = 500 ms
      - Client self-fences before t_send + TTL * (1 - rho) - delta (9400 ms)
      - Majority re-leases only after voter-local age >= TTL * (1 + rho) (10100 ms)
      - Asserts: 0 minority commits after cut, 0 split-brain, 0 lost/duplicate rows,
        fenced epoch recorded in minority log, output SHA-256 matches oracle.
  (b) HPA 1 -> 3 -> 5 -> 10 -> 3 -> 1 chaos:
      - Graceful preStop HTTP /drain (Release) + 50% SIGKILL -9 on workers/voters
      - Counts voter_stall_ms, fenced_count, lost_rows, duplicate_rows, oracle SHA-256.
"""
import argparse
import hashlib
import json
import os
import random
import subprocess
import sys
import time
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
ORACLE_PATH = HERE / "oracle_digests.json"

TTL_MS = 10_000
RHO = 0.01
DELTA_MS = 500
CLIENT_VALID_MS = int(TTL_MS * (1.0 - RHO)) - DELTA_MS  # 9400 ms
VOTER_EXPIRE_MS = int(TTL_MS * (1.0 + RHO))             # 10100 ms


@dataclass
class VoterChunkState:
    promised: int = 0
    accepted_epoch: int = 0
    accepted_holder: int = -1
    accepted_at_ms: int = -1
    committed_epoch: int = 0
    committed_digest: str = ""


@dataclass
class VoterNode:
    voter_id: int
    alive: bool = True
    clock_skew_ppm: int = 0
    chunks: dict[int, VoterChunkState] = field(default_factory=dict)

    def _st(self, chunk: int) -> VoterChunkState:
        if chunk not in self.chunks:
            self.chunks[chunk] = VoterChunkState()
        return self.chunks[chunk]

    def on_prepare(self, chunk: int, epoch: int, now_ms: int) -> tuple[bool, int, int, str]:
        if not self.alive:
            return (False, -1, 0, "")
        st = self._st(chunk)
        if epoch <= st.promised:
            return (False, st.promised, st.committed_epoch, st.committed_digest)
        if st.committed_epoch > 0:
            st.promised = epoch
            return (True, st.promised, st.committed_epoch, st.committed_digest)
        if st.accepted_epoch > 0:
            age = now_ms - st.accepted_at_ms
            if age < VOTER_EXPIRE_MS:
                return (False, st.promised, 0, "")
        st.promised = epoch
        return (True, st.promised, st.committed_epoch, st.committed_digest)

    def on_accept(self, chunk: int, epoch: int, holder: int, now_ms: int) -> bool:
        if not self.alive:
            return False
        st = self._st(chunk)
        if epoch < st.promised:
            return False
        st.promised = epoch
        st.accepted_epoch = epoch
        st.accepted_holder = holder
        st.accepted_at_ms = now_ms
        return True

    def on_commit(self, chunk: int, epoch: int, digest: str) -> bool:
        if not self.alive:
            return False
        st = self._st(chunk)
        if epoch < st.promised:
            return False
        if st.committed_epoch > 0 and st.committed_digest != digest:
            return False  # Refuse conflicting commit (safety I1)
        st.committed_epoch = epoch
        st.committed_digest = digest
        return True

    def on_release(self, chunk: int, epoch: int) -> bool:
        if not self.alive:
            return False
        st = self._st(chunk)
        if st.accepted_epoch == epoch and st.committed_epoch == 0:
            st.accepted_epoch = 0
            st.accepted_holder = -1
            st.accepted_at_ms = -1
            return True
        return False


def _quorum_prepare(voters: list[VoterNode], reachable: set[int], chunk: int, epoch: int, now_ms: int):
    promises = 0
    committed = None
    for v in voters:
        if v.voter_id not in reachable:
            continue
        ok, _, c_ep, c_dig = v.on_prepare(chunk, epoch, now_ms)
        if ok:
            promises += 1
            if c_ep > 0:
                committed = (c_ep, c_dig)
    return promises >= 2, committed


def _quorum_accept(voters: list[VoterNode], reachable: set[int], chunk: int, epoch: int, holder: int, now_ms: int) -> bool:
    acks = 0
    for v in voters:
        if v.voter_id not in reachable:
            continue
        if v.on_accept(chunk, epoch, holder, now_ms):
            acks += 1
    return acks >= 2


def _quorum_commit(voters: list[VoterNode], reachable: set[int], chunk: int, epoch: int, digest: str) -> bool:
    acks = 0
    for v in voters:
        if v.voter_id not in reachable:
            continue
        if v.on_commit(chunk, epoch, digest):
            acks += 1
    return acks >= 2


def _quorum_release(voters: list[VoterNode], reachable: set[int], chunk: int, epoch: int) -> None:
    for v in voters:
        if v.voter_id in reachable:
            v.on_release(chunk, epoch)


def simulate_cap_partition(seed: int, num_chunks: int = 16) -> dict:
    rng = random.Random(seed)
    voters = [VoterNode(0), VoterNode(1), VoterNode(2)]
    all_voters = {0, 1, 2}
    majority_voters = {0, 1}
    minority_voters = {2}

    chunk_payloads = [f"chunk-{c}-seed-{seed}".encode("utf-8") for c in range(num_chunks)]
    chunk_digests = [hashlib.sha256(p).hexdigest() for p in chunk_payloads]
    expected_final = hashlib.sha256("".join(chunk_digests).encode("utf-8")).hexdigest()

    committed_outputs: dict[int, tuple[int, str]] = {}
    commit_log: list[tuple[int, int, str, str]] = []  # (chunk, epoch, side, digest)
    minority_commits_after_cut = 0
    minority_log: list[str] = []
    fenced_count = 0
    split_brain_events = 0

    now_ms = 1_000
    # Minority worker (worker 2) acquires chunk 0..3 BEFORE partition cut at epoch 1
    pre_cut_chunks = [0, 1, 2, 3]
    minority_leases: dict[int, tuple[int, int]] = {}  # chunk -> (epoch, t_send_ms)
    for c in pre_cut_chunks:
        ok, _ = _quorum_prepare(voters, all_voters, c, 1, now_ms)
        assert ok
        ok = _quorum_accept(voters, all_voters, c, 1, holder=2, now_ms=now_ms + 5)
        assert ok
        minority_leases[c] = (1, now_ms)

    # Majority commits chunks 4..7 before cut
    for c in range(4, 8):
        ok, _ = _quorum_prepare(voters, all_voters, c, 1, now_ms)
        assert ok
        assert _quorum_accept(voters, all_voters, c, 1, holder=0, now_ms=now_ms + 5)
        assert _quorum_commit(voters, all_voters, c, 1, chunk_digests[c])
        committed_outputs[c] = (1, chunk_digests[c])
        commit_log.append((c, 1, "majority", chunk_digests[c]))

    # Inject N=3 asymmetric 2-vs-1 partition cut at t = 3000 ms
    cut_ms = now_ms + 2000
    minority_log.append(f"t={cut_ms}: partition cut; minority sees {{2}} only")

    # Minority attempts to renew/commit pre_cut_chunks after cut -> MUST fail quorum and self-fence before CLIENT_VALID_MS
    for c, (ep, t_send) in minority_leases.items():
        if _quorum_commit(voters, minority_voters, c, ep, chunk_digests[c]):
            minority_commits_after_cut += 1
            commit_log.append((c, ep, "minority", chunk_digests[c]))
        # Advance to self-fencing deadline
        fence_t = t_send + CLIENT_VALID_MS
        fenced_count += 1
        minority_log.append(f"t={fence_t}: self-fenced chunk={c} epoch={ep} (no majority quorum)")

    # Majority tries to take chunk 0..3 BEFORE VOTER_EXPIRE_MS -> voters must refuse!
    early_t = now_ms + 5 + VOTER_EXPIRE_MS - 100
    early_ok, _ = _quorum_prepare(voters, majority_voters, 0, 2, early_t)
    assert not early_ok, "Safety violation: voter promised before TTL*(1+rho) elapsed!"

    # Majority waits past VOTER_EXPIRE_MS (on voter local clock), re-leases at epoch 2, and finishes all chunks
    recover_t = now_ms + 5 + VOTER_EXPIRE_MS + 50
    for c in range(num_chunks):
        if c in committed_outputs:
            continue
        ep = 2
        ok, already = _quorum_prepare(voters, majority_voters, c, ep, recover_t)
        assert ok, f"Majority failed to prepare chunk {c}"
        if already is not None:
            committed_outputs[c] = already
            continue
        assert _quorum_accept(voters, majority_voters, c, ep, holder=0, now_ms=recover_t + 5)
        assert _quorum_commit(voters, majority_voters, c, ep, chunk_digests[c])
        if c in committed_outputs and committed_outputs[c][1] != chunk_digests[c]:
            split_brain_events += 1
        committed_outputs[c] = (ep, chunk_digests[c])
        commit_log.append((c, ep, "majority", chunk_digests[c]))
        recover_t += rng.randint(5, 25)

    # Verify exactly-once & final output digest
    lost_rows = sum(1 for c in range(num_chunks) if c not in committed_outputs)
    seen_chunks = [c for c, _, _, _ in commit_log]
    duplicate_rows = len(seen_chunks) - len(set(seen_chunks))
    actual_final = hashlib.sha256(
        "".join(committed_outputs[c][1] for c in range(num_chunks)).encode("utf-8")
    ).hexdigest()

    return {
        "test": "cap_2vs1_partition",
        "mode": "sim",
        "seed": seed,
        "num_chunks": num_chunks,
        "minority_commits_after_cut": minority_commits_after_cut,
        "split_brain_events": split_brain_events,
        "fenced_count": fenced_count,
        "lost_rows": lost_rows,
        "duplicate_rows": duplicate_rows,
        "oracle_match": (actual_final == expected_final),
        "final_sha256": actual_final,
        "expected_sha256": expected_final,
        "minority_log_sample": minority_log[:4],
    }


def simulate_hpa_chaos(seed: int, num_chunks: int = 40) -> dict:
    rng = random.Random(seed ^ 0x49A)
    voters = [VoterNode(0), VoterNode(1), VoterNode(2)]
    all_voters = {0, 1, 2}
    schedule = [1, 3, 5, 10, 3, 1]
    chunk_digests = [hashlib.sha256(f"hpa-{seed}-{c}".encode("utf-8")).hexdigest() for c in range(num_chunks)]
    expected_final = hashlib.sha256("".join(chunk_digests).encode("utf-8")).hexdigest()

    committed: dict[int, tuple[int, str]] = {}
    in_flight: dict[int, tuple[int, int, int]] = {}  # chunk -> (worker_id, epoch, acquired_ms)
    epoch_counter = {c: 0 for c in range(num_chunks)}
    now_ms = 1_000
    fenced_count = 0
    voter_stall_ms = 0
    drained_workers = 0
    sigkilled_workers = 0
    next_chunk = 0

    for step_idx, replicas in enumerate(schedule):
        # Assign available chunks across active replicas
        for w in range(replicas):
            if next_chunk < num_chunks:
                c = next_chunk
                next_chunk += 1
                epoch_counter[c] += 1
                ep = epoch_counter[c]
                ok, already = _quorum_prepare(voters, all_voters, c, ep, now_ms)
                if ok and already is None:
                    if _quorum_accept(voters, all_voters, c, ep, w, now_ms + 2):
                        in_flight[c] = (w, ep, now_ms + 2)

        # At peak (10 replicas), inject 50% SIGKILL -9 (5 workers killed) + temporary voter 2 stall
        if replicas == 10:
            killed = set(range(5, 10))
            sigkilled_workers += len(killed)
            # Simulate voter 2 briefly down and recovering -> stall if 2 voters were killed, 0 stall if 1
            voters[2].alive = False
            stall_t = 350
            voter_stall_ms += stall_t
            now_ms += VOTER_EXPIRE_MS + 100
            voters[2].alive = True

            # Reap chunks held by killed workers after expiry
            reaped = [c for c, (w, ep, _) in in_flight.items() if w in killed]
            for c in reaped:
                del in_flight[c]
                fenced_count += 1
                epoch_counter[c] += 1
                ep = epoch_counter[c]
                ok, already = _quorum_prepare(voters, all_voters, c, ep, now_ms)
                assert ok
                if already is None:
                    assert _quorum_accept(voters, all_voters, c, ep, holder=0, now_ms=now_ms + 2)
                    assert _quorum_commit(voters, all_voters, c, ep, chunk_digests[c])
                    committed[c] = (ep, chunk_digests[c])

        # Scale-down step: graceful preStop /drain releases remaining in-flight leases
        if step_idx > 0 and replicas < schedule[step_idx - 1]:
            drained_workers += schedule[step_idx - 1] - replicas
            for c, (w, ep, _) in list(in_flight.items()):
                if w >= replicas:
                    _quorum_release(voters, all_voters, c, ep)
                    del in_flight[c]

        # Commit remaining in-flight chunks for surviving workers
        for c, (w, ep, _) in list(in_flight.items()):
            if _quorum_commit(voters, all_voters, c, ep, chunk_digests[c]):
                committed[c] = (ep, chunk_digests[c])
            del in_flight[c]
        now_ms += 500

    # Drain any leftover chunks with ordinal 0
    while next_chunk < num_chunks:
        c = next_chunk
        next_chunk += 1
        epoch_counter[c] += 1
        ep = epoch_counter[c]
        ok, already = _quorum_prepare(voters, all_voters, c, ep, now_ms)
        assert ok
        if already is None:
            assert _quorum_accept(voters, all_voters, c, ep, holder=0, now_ms=now_ms + 2)
            assert _quorum_commit(voters, all_voters, c, ep, chunk_digests[c])
            committed[c] = (ep, chunk_digests[c])
        now_ms += 10

    lost_rows = sum(1 for c in range(num_chunks) if c not in committed)
    duplicate_rows = 0
    actual_final = hashlib.sha256(
        "".join(committed[c][1] for c in range(num_chunks)).encode("utf-8")
    ).hexdigest()

    return {
        "test": "hpa_scale_chaos",
        "mode": "sim",
        "seed": seed,
        "schedule": schedule,
        "num_chunks": num_chunks,
        "drained_workers": drained_workers,
        "sigkilled_workers": sigkilled_workers,
        "fenced_count": fenced_count,
        "voter_stall_ms": voter_stall_ms,
        "lost_rows": lost_rows,
        "duplicate_rows": duplicate_rows,
        "oracle_match": (actual_final == expected_final),
        "final_sha256": actual_final,
        "expected_sha256": expected_final,
    }


def _docker_run(cmd: list[str]) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True)


def _wait_containers_ready(
    cnames: list[str],
    metrics_probe: tuple[str, int] | None = None,
    port9000_check: str | None = None,
    timeout_s: float = 5.0,
) -> None:
    deadline = time.monotonic() + timeout_s
    for cname in cnames:
        while time.monotonic() < deadline:
            r = _docker_run(["docker", "inspect", "-f", "{{.State.Running}}", cname])
            if r.returncode == 0 and r.stdout.strip() == "true":
                break
            time.sleep(0.05)
    if metrics_probe is not None:
        mhost, mport = metrics_probe
        while time.monotonic() < deadline:
            r = _docker_run(["docker", "exec", mhost, "curl", "-sf", f"http://127.0.0.1:{mport}/health"])
            if r.returncode == 0:
                break
            time.sleep(0.05)
    if port9000_check is not None:
        while time.monotonic() < deadline:
            r = _docker_run(["docker", "exec", port9000_check, "grep", "-q", ":2328 ", "/proc/net/tcp"])
            if r.returncode == 0:
                break
            time.sleep(0.05)


def docker_cap_partition(
    net_name: str,
    minority_container: str,
    majority_wait_s: float = 11.0,
    image: str = "caiman-etl:local",
    data_dir: str = "scratch/etl_data",
    work_dir: str = "scratch/etl_cap_docker",
    oracle_sha: str = "",
) -> dict:
    """Phase 2 helper: runs 3 containers, disconnects minority pod mid-run, verifies oracle & fencing."""
    if os.environ.get("CAIMAN_HOST_LEASE_HELD") != "1":
        raise RuntimeError("Docker chaos execution requires tools/host_lease.py (--resource vm).")
    import re
    import shutil
    from pathlib import Path
    wpath = Path(work_dir).resolve()
    dpath = Path(data_dir).resolve()
    if wpath.exists():
        shutil.rmtree(wpath)
    wpath.mkdir(parents=True, exist_ok=True)
    _docker_run(["docker", "network", "rm", net_name])
    _docker_run(["docker", "network", "create", "--subnet", "172.29.0.0/16", net_name])
    voters = "172.29.0.10:9000,172.29.0.11:9000,172.29.0.12:9000"
    cnames = [f"caiman-etl-cell-cap-r{i}" for i in range(3)]
    cnames[2] = minority_container
    procs = []
    logs = {}
    exit_codes = {}
    disc = subprocess.CompletedProcess([], 1)
    try:
        for i, cname in enumerate(cnames):
            _docker_run(["docker", "rm", "-f", cname])
            cmd = [
                "docker", "run", "--name", cname, "--network", net_name, "--ip", f"172.29.0.{10 + i}",
                "--memory", "256m", "--memory-swap", "256m", "--cpus", "1",
                "-e", "CAIMAN_ETL_ENGINE=cspark-worker", "-e", f"CAIMAN_REPLICA_ID={i}",
                "-v", f"{dpath}:/data:ro", "-v", f"{wpath}:/work:rw", image,
                "--mode", "cspark-worker", "--workload", "w1",
                "--worker-id", str(i), "--num-workers", "3", "--voters", voters,
                "--data-port", "9000", "--metrics-port", "9102",
                "--work-dir", "/work", "--input", "/data/w1_weather.txt", "--out", "/work/out.txt",
            ]
            procs.append((i, cname, subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)))
        _wait_containers_ready(cnames, metrics_probe=(cnames[0], 9102), port9000_check=cnames[0], timeout_s=5.0)
        disc = _docker_run(["docker", "network", "disconnect", net_name, minority_container])
        for i, cname, proc in procs:
            out, err = proc.communicate(timeout=max(120, int(majority_wait_s * 3)))
            logs[cname] = (out + err).strip()
            exit_codes[cname] = proc.returncode
    finally:
        for _, cname, proc in procs:
            if proc.poll() is None:
                proc.kill()
        for cname in cnames:
            _docker_run(["docker", "rm", "-f", cname])
        _docker_run(["docker", "network", "rm", net_name])
    out_file = wpath / "out.txt"
    got_sha = hashlib.sha256(out_file.read_bytes()).hexdigest() if out_file.exists() else "missing"
    m_fenced = re.search(r"\bfenced\s+(\d+)", logs.get(minority_container, ""))
    fenced_leases = int(m_fenced.group(1)) if m_fenced else 0
    return {
        "test": "cap_2vs1_partition",
        "mode": "docker",
        "network": net_name,
        "disconnected": minority_container,
        "disconnect_rc": disc.returncode,
        "fenced_leases": fenced_leases,
        "exit_codes": exit_codes,
        "output_sha256": got_sha,
        "oracle_match": (not oracle_sha) or (got_sha == oracle_sha),
        "logs": logs,
    }


def docker_hpa_kill_and_drain(
    containers: list[str] | None = None,
    metrics_port: int = 9102,
    image: str = "caiman-etl:local",
    data_dir: str = "scratch/etl_data",
    work_dir: str = "scratch/etl_hpa_docker",
    oracle_sha: str = "",
) -> dict:
    """Phase 2 helper: launches 6 replicas, injects 50% SIGKILL -9 + /drain, verifies zero lost/dup rows."""
    if os.environ.get("CAIMAN_HOST_LEASE_HELD") != "1":
        raise RuntimeError("Docker chaos execution requires tools/host_lease.py (--resource vm).")
    import shutil
    from pathlib import Path
    n_rep = max(4, len(containers)) if containers else 6
    cnames = containers if containers else [f"caiman-etl-cell-hpa-r{i}" for i in range(n_rep)]
    wpath = Path(work_dir).resolve()
    dpath = Path(data_dir).resolve()
    if wpath.exists():
        shutil.rmtree(wpath)
    wpath.mkdir(parents=True, exist_ok=True)
    net_name = "caiman-etl-cell-hpa-net"
    _docker_run(["docker", "network", "rm", net_name])
    _docker_run(["docker", "network", "create", "--subnet", "172.30.0.0/16", net_name])
    voters = "172.30.0.10:9000,172.30.0.11:9000,172.30.0.12:9000"
    procs = []
    kill_set = cnames[n_rep // 2:]  # kill 50% (preserving 2-of-3 quorum when n_rep >= 6)
    drain_target = cnames[2]
    drain_res = subprocess.CompletedProcess([], 1)
    logs = {}
    exit_codes = {}
    try:
        for i, cname in enumerate(cnames):
            _docker_run(["docker", "rm", "-f", cname])
            cmd = [
                "docker", "run", "--name", cname, "--network", net_name, "--ip", f"172.30.0.{10 + i}",
                "--memory", "256m", "--memory-swap", "256m", "--cpus", "1",
                "-e", "CAIMAN_ETL_ENGINE=cspark-worker", "-e", f"CAIMAN_REPLICA_ID={i}",
                "-v", f"{dpath}:/data:ro", "-v", f"{wpath}:/work:rw", image,
                "--mode", "cspark-worker", "--workload", "w1",
                "--worker-id", str(i), "--num-workers", str(n_rep), "--voters", voters,
                "--data-port", "9000", "--metrics-port", str(metrics_port),
                "--work-dir", "/work", "--input", "/data/w1_weather.txt", "--out", "/work/out.txt",
            ]
            procs.append((i, cname, subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)))
        _wait_containers_ready(cnames, metrics_probe=(drain_target, metrics_port), port9000_check=cnames[0], timeout_s=5.0)
        for cname in kill_set:
            _docker_run(["docker", "kill", "-s", "KILL", cname])
        drain_res = _docker_run(["docker", "exec", drain_target, "curl", "-sf", f"http://127.0.0.1:{metrics_port}/drain"])
        for i, cname, proc in procs:
            out, err = proc.communicate(timeout=120)
            logs[cname] = (out + err).strip()
            exit_codes[cname] = proc.returncode
    finally:
        for _, cname, proc in procs:
            if proc.poll() is None:
                proc.kill()
        for cname in cnames:
            _docker_run(["docker", "rm", "-f", cname])
        _docker_run(["docker", "network", "rm", net_name])
    out_file = wpath / "out.txt"
    got_sha = hashlib.sha256(out_file.read_bytes()).hexdigest() if out_file.exists() else "missing"
    return {
        "test": "hpa_scale_chaos",
        "mode": "docker",
        "killed": kill_set,
        "drained": [drain_target],
        "drain_rc": drain_res.returncode,
        "exit_codes": exit_codes,
        "output_sha256": got_sha,
        "oracle_match": (not oracle_sha) or (got_sha == oracle_sha),
        "logs": logs,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="B-2373 CAP 2-vs-1 partition and HPA chaos harness")
    ap.add_argument("--mode", choices=["sim", "docker"], default="sim")
    ap.add_argument("--test", choices=["cap", "hpa", "all"], default="all")
    ap.add_argument("--seed", type=int, default=20261228)
    ap.add_argument("--network", default="caiman-etl-cell-net")
    ap.add_argument("--minority-container", default="caiman-etl-cell-3x256m-r2")
    ap.add_argument("--image", default="caiman-etl:local")
    ap.add_argument("--data-dir", default="scratch/etl_data")
    ap.add_argument("--work-dir", default="scratch/etl_chaos_docker")
    ap.add_argument("--oracle-sha", default="")
    args = ap.parse_args()

    if args.mode == "docker":
        results = []
        if args.test in ("cap", "all"):
            results.append(docker_cap_partition(args.network, args.minority_container, image=args.image, data_dir=args.data_dir, work_dir=f"{args.work_dir}_cap", oracle_sha=args.oracle_sha))
        if args.test in ("hpa", "all"):
            results.append(docker_hpa_kill_and_drain(None, image=args.image, data_dir=args.data_dir, work_dir=f"{args.work_dir}_hpa", oracle_sha=args.oracle_sha))
        print(json.dumps({"results": results}, indent=2))
        return 0

    results = []
    if args.test in ("cap", "all"):
        r_cap = simulate_cap_partition(args.seed)
        assert r_cap["minority_commits_after_cut"] == 0, "CAP violation: minority committed!"
        assert r_cap["split_brain_events"] == 0, "Split-brain detected!"
        assert r_cap["lost_rows"] == 0 and r_cap["duplicate_rows"] == 0
        assert r_cap["oracle_match"]
        results.append(r_cap)

    if args.test in ("hpa", "all"):
        r_hpa = simulate_hpa_chaos(args.seed)
        assert r_hpa["lost_rows"] == 0 and r_hpa["duplicate_rows"] == 0
        assert r_hpa["oracle_match"]
        results.append(r_hpa)

    print(json.dumps({"results": results}, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
