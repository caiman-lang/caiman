#!/usr/bin/env python3
"""Host-wide leases for gates run from several worktrees on one Mac. Stdlib only. Lane 893.

Several agent sessions share one host: one Colima VM and the macOS checks, on an 18-CPU Mac that also runs other
projects. One host-wide gate slot (capacity 1) is held by every run, whatever its resource, so a macOS check and a
VM gate never overlap: the timing-sensitive runtime tests failed under that overlap (lane 893 diagnoses). This tool
queues the runs and reuses a finished gate run of the same worktree and HEAD instead of running it twice.

usage:
  host_lease.py run --gate NAME --resource vm|macos_check [--worktree DIR] [--force] [--] COMMAND...
      Runs COMMAND under a lease on the resource. Its output goes to the run's log, not to the terminal.
      Prints exactly one status line first:
        WAIT gate held by <worktree> <head>        another gate runs on the host; blocks until it ends (no polling)
        ATTACH <log>                                the same key is already running; waits for it, then exits
                                                    with its exit code
        REUSE <PASS|FAIL> <log>                     a finished run of the same key and a clean tree; exits with
                                                    its stored code without running (--force runs again)
        RUN <id> <log>                              starts the command; exits with its exit code

environment:
  CAIMAN_LEASE_DIR     lease folder (default ~/.cache/caiman/leases); tests use a temp folder

key: sha256 of (worktree path, HEAD, gate). A dirty worktree (tracked files changed) is never reused.
Locks are fcntl.flock locks on files: the kernel drops them when the holder dies, so a kill -9 leaves no stale lease.
The command inherits the locked file descriptors, so the lease lives as long as the command: a kill -9 of this
wrapper leaves the lease held until the command (and any descendant keeping the descriptors) ends.
"""
import argparse
import fcntl
import hashlib
import json
import os
import subprocess
import sys
import threading
import time

RESOURCES = ("vm", "macos_check")
GATE = "gate"  # one host-wide slot, held by every run; fixed at 1 so no two gates ever overlap


def lease_dir():
    return os.environ.get("CAIMAN_LEASE_DIR") or os.path.join(os.path.expanduser("~"), ".cache", "caiman", "leases")


def git(worktree, *args):
    r = subprocess.run(["git", "-C", worktree, *args], capture_output=True, text=True)
    return r.returncode, r.stdout.strip()


def worktree_state(worktree):
    """(HEAD, dirty). Not a git worktree: HEAD 'no-git' and dirty, so nothing is ever reused there."""
    rc, head = git(worktree, "rev-parse", "HEAD")
    if rc != 0:
        return "no-git", True
    rc, status = git(worktree, "status", "--porcelain", "--untracked-files=no")
    return head, rc != 0 or bool(status)


def atomic_write_json(path, data):
    tmp = f"{path}.tmp{os.getpid()}"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(data, f, sort_keys=True, indent=1)
        f.write("\n")
    os.replace(tmp, path)


def read_json(path):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def open_lock(path):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    return os.open(path, os.O_RDWR | os.O_CREAT, 0o644)


def try_lock(path):
    """A non-blocking exclusive lock on path: the fd if taken, None if another holder has it."""
    fd = open_lock(path)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return fd
    except BlockingIOError:
        os.close(fd)
        return None


def slot_path(resource, i):
    return os.path.join(lease_dir(), "slots", f"{resource}.{i}.lock")


def holder_path(resource, i):
    return os.path.join(lease_dir(), "slots", f"{resource}.{i}.holder.json")


def take_slot(resource, cap, who, wait_stream=None):
    """Blocks until one of the cap slots of resource is ours. Returns (fd, index). Prints WAIT first if full."""
    if wait_stream is None:
        wait_stream = sys.stdout
    busy = []
    for i in range(cap):
        fd = try_lock(slot_path(resource, i))
        if fd is not None:
            return claim(resource, fd, i, who)
        busy.append(i)
    holder = read_json(holder_path(resource, busy[0])) or {}
    print(f"WAIT {resource} held by {holder.get('worktree', '?')} {holder.get('head', '?')}", file=wait_stream, flush=True)
    # One blocking waiter per slot; the first to get a lock wins, the others give theirs back at once.
    won, guard, result = threading.Event(), threading.Lock(), {}

    def waiter(i):
        try:
            fd = open_lock(slot_path(resource, i))
            fcntl.flock(fd, fcntl.LOCK_EX)
        except OSError as e:
            with guard:
                if "fd" not in result and "err" not in result:
                    result["err"] = e
                    won.set()
            return
        with guard:
            if "fd" not in result and "err" not in result:
                result["fd"], result["i"] = fd, i
                won.set()
                return
        fcntl.flock(fd, fcntl.LOCK_UN)
        os.close(fd)

    for i in range(cap):
        threading.Thread(target=waiter, args=(i,), daemon=True).start()
    won.wait()
    if "err" in result:
        raise result["err"]
    return claim(resource, result["fd"], result["i"], who)


def claim(resource, fd, i, who):
    atomic_write_json(holder_path(resource, i), {**who, "since": time.time(), "pid": os.getpid()})
    return fd, i


def release_slot(resource, fd, i):
    try:
        os.unlink(holder_path(resource, i))
    except OSError:
        pass
    os.close(fd)  # no LOCK_UN: a flock is shared with the child's copy of the fd and ends with the last copy


def pid_alive(pid):
    try:
        os.kill(int(pid), 0)
    except (OSError, ValueError, TypeError):
        return False
    return True


def run_key(worktree, head, gate):
    return hashlib.sha256(f"{worktree}\0{head}\0{gate}".encode("utf-8")).hexdigest()


def attach_or_lock(run_dir):
    """Returns the lock fd of the run key once it is ours. Blocks, printing ATTACH once, while another run holds it.
    When that run ends without a stored exit code (its process died), this takes over."""
    lock = os.path.join(run_dir, "run.lock")
    printed = False
    while True:
        fd = try_lock(lock)
        if fd is not None:
            return fd
        rec = read_json(os.path.join(run_dir, "run.json")) or {}
        if not printed:
            print(f"ATTACH {rec.get('log', '?')}", flush=True)
            printed = True
        fd = open_lock(lock)
        fcntl.flock(fd, fcntl.LOCK_EX)  # blocks until the running process ends
        fcntl.flock(fd, fcntl.LOCK_UN)
        os.close(fd)
        rec = read_json(os.path.join(run_dir, "run.json")) or {}
        if rec.get("status") == "done":
            return rec
        # The run died before it stored an exit code: try to take the key over.


def cmd_run(a):
    command = a.command[1:] if a.command[:1] == ["--"] else a.command
    if not command:
        sys.exit("host_lease: no command after --")
    worktree = os.path.realpath(a.worktree)
    head, dirty = worktree_state(worktree)
    key = run_key(worktree, head, a.gate)
    run_dir = os.path.join(lease_dir(), "runs", key)
    os.makedirs(run_dir, exist_ok=True)
    log = os.path.join(run_dir, "output.log")
    got = attach_or_lock(run_dir)
    if isinstance(got, dict):  # ATTACH: the run we waited for finished; its stored code is ours
        return int(got.get("exit", 1))
    run_fd = got
    try:
        rec = read_json(os.path.join(run_dir, "run.json")) or {}
        if not a.force and rec.get("status") == "done" and not dirty and not rec.get("dirty"):
            rc = int(rec.get("exit", 1))
            print(f"REUSE {'PASS' if rc == 0 else 'FAIL'} {rec.get('log', log)}", flush=True)
            return rc
        who = {"worktree": worktree, "head": head, "gate": a.gate, "resource": a.resource}
        slot_fd, slot_i = take_slot(GATE, 1, who)
        try:
            state = {"id": key[:12], "status": "running", "pid": os.getpid(), "resource": a.resource,
                     "worktree": worktree, "head": head, "gate": a.gate, "log": log, "dirty": dirty,
                     "started": time.time()}
            with open(log, "wb") as lf:
                try:
                    # The child inherits the two locked fds: the kernel keeps both locks until the wrapper AND the
                    # child (and any descendant that keeps the fds) are gone, so a kill -9 of this wrapper does not
                    # free the resource while the command still runs.
                    child_env = dict(os.environ, CAIMAN_HOST_LEASE_HELD="1")
                    child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=lf, stderr=subprocess.STDOUT,
                                             cwd=worktree, env=child_env, pass_fds=(slot_fd, run_fd))
                except OSError as e:
                    child = None
                    lf.write(f"host_lease: cannot run {command[0]!r}: {e}\n".encode())
                # The record names the child before RUN is printed, so a reader that saw RUN finds the child pid.
                if child is not None:
                    state["child"] = child.pid
                atomic_write_json(os.path.join(run_dir, "run.json"), state)
                print(f"RUN {key[:12]} {log}", flush=True)
                rc = child.wait() if child is not None else 127
            if rc < 0:
                rc = 128 - rc
            end_dirty = worktree_state(worktree)[1]
            state.update(status="done", exit=rc, dirty=dirty or end_dirty, finished=time.time())
            state.pop("child", None)
            atomic_write_json(os.path.join(run_dir, "run.json"), state)
        finally:
            release_slot(GATE, slot_fd, slot_i)
        return rc
    finally:
        os.close(run_fd)  # the lock ends with the last copy of the fd (the child's, if the wrapper died first)


def cmd_hold(a):
    """Acquire only the host gate slot (no log redirection or REUSE) for direct macos_check.sh / container/run.sh runs (B-2179)."""
    command = a.command[1:] if a.command[:1] == ["--"] else a.command
    if not command:
        sys.exit("host_lease: no command after --")
    child_env = dict(os.environ, CAIMAN_HOST_LEASE_HELD="1")
    if os.environ.get("CAIMAN_HOST_LEASE_HELD") == "1":
        child = subprocess.Popen(command, env=child_env)
        rc = child.wait()
        return 128 - rc if rc < 0 else rc
    worktree = os.path.realpath(a.worktree)
    head, _dirty = worktree_state(worktree)
    who = {"worktree": worktree, "head": head, "gate": a.resource, "resource": a.resource}
    slot_fd, slot_i = take_slot(GATE, 1, who, wait_stream=sys.stderr)
    try:
        try:
            child = subprocess.Popen(command, env=child_env, pass_fds=(slot_fd,))
            rc = child.wait()
        except OSError as e:
            print(f"host_lease: cannot run {command[0]!r}: {e}", file=sys.stderr)
            rc = 127
        return 128 - rc if rc < 0 else rc
    finally:
        release_slot(GATE, slot_fd, slot_i)


def main(argv=None):
    p = argparse.ArgumentParser(description="Host-wide leases for gates (lane 893).")
    sub = p.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run", help="run a command under a host lease")
    r.add_argument("--gate", required=True, help="gate name, part of the run key")
    r.add_argument("--resource", required=True, choices=RESOURCES,
                   help="what the gate uses; recorded in the holder file (every gate takes the one host gate slot)")
    r.add_argument("--worktree", default=os.getcwd(), help="worktree the run belongs to (default: the current folder)")
    r.add_argument("--force", action="store_true", help="run again even when a finished run can be reused")
    r.add_argument("command", nargs=argparse.REMAINDER)
    r.set_defaults(func=cmd_run)
    h = sub.add_parser("hold", help="hold the host gate slot while running a command directly (no log capture or reuse)")
    h.add_argument("--resource", required=True, choices=RESOURCES,
                   help="what the gate uses; recorded in the holder file (every gate takes the one host gate slot)")
    h.add_argument("--worktree", default=os.getcwd(), help="worktree the run belongs to (default: the current folder)")
    h.add_argument("command", nargs=argparse.REMAINDER)
    h.set_defaults(func=cmd_hold)
    a = p.parse_args(argv)
    try:
        return a.func(a)
    except OSError as e:
        path = e.filename or lease_dir()
        err = e.strerror or str(e)
        print(f"host_lease: cannot access lease path {path}: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
