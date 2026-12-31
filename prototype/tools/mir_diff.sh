#!/bin/bash
# Lane 017 / B-885 (DECISIONS 117.291, 117.329): AST interpreter vs MIR executor (and MIR-O0) on every .cm file the front end accepts, bench/ included.
# Usage: prototype/tools/mir_diff.sh [path-prefix]   (builds the release binary first; a prefix such as bench/ limits the files.
# The three kernels bench/kernels/k1, k1 std and k2 run for minutes on the interpreter, so the full run takes about 20 minutes)
# Enforces 3 GiB address-space/footprint limit and core size limit 1 (no core file), and classifies Capped, Killed, and Exit per prototype/tests/mir_diff.rs.
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
if [ -n "${CAIMAN_BIN:-}" ]; then
  BIN="$CAIMAN_BIN"
else
  cd "$ROOT/prototype" && cargo build --release >/dev/null 2>&1 || exit 2
  BIN="${CARGO_TARGET_DIR:-$ROOT/prototype/target}/release/caiman-proto"
fi
cd "$ROOT"
export CAIMAN_OPS=1
TMP="$(mktemp -d "${TMPDIR:-/tmp}/mir_diff_XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/judge.py" <<'PY'
import ctypes, os, resource, signal, struct, subprocess, sys, time

AS_LIMIT = 3 << 30
CORE_LIMIT = 1
RUSAGE_INFO_V2 = 2
PHYS_FOOTPRINT_OFF = 72
DARWIN = sys.platform == "darwin"

libproc = None
if DARWIN:
    libproc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")
    libproc.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    libproc.proc_pid_rusage.restype = ctypes.c_int

def preexec():
    resource.setrlimit(resource.RLIMIT_CORE, (CORE_LIMIT, CORE_LIMIT))
    if not DARWIN:
        resource.setrlimit(resource.RLIMIT_AS, (AS_LIMIT, AS_LIMIT))

def footprint_bytes(pid):
    buf = (ctypes.c_uint8 * 256)()
    if libproc.proc_pid_rusage(pid, RUSAGE_INFO_V2, ctypes.byref(buf)) != 0:
        return None
    return struct.unpack_from("<Q", buf, PHYS_FOOTPRINT_OFF)[0]

def run_one(bin_path, file_path, extra_args, extra_env, tag, out_dir):
    env = os.environ.copy()
    env.pop("CAIMAN_MIR_OPT", None)
    env.pop("CAIMAN_STACK_MB", None)
    env["CAIMAN_OPS"] = "1"
    env.update(extra_env)
    out_p = os.path.join(out_dir, f"{tag}.out")
    err_p = os.path.join(out_dir, f"{tag}.err")
    with open(out_p, "wb") as fout, open(err_p, "wb") as ferr:
        p = subprocess.Popen(
            [bin_path] + extra_args + [file_path],
            stdin=subprocess.DEVNULL,
            stdout=fout,
            stderr=ferr,
            env=env,
            preexec_fn=preexec,
        )
        over_cap = False
        if DARWIN:
            while p.poll() is None:
                fp = footprint_bytes(p.pid)
                if fp is not None and fp > AS_LIMIT:
                    over_cap = True
                    p.kill()
                    break
                time.sleep(0.05)
        rc = p.wait()
    with open(out_p, "rb") as f:
        out_b = f.read()
    with open(err_p, "rb") as f:
        err_b = f.read()
    if over_cap:
        cls = "Capped"
    elif rc >= 0:
        cls = "Exit"
    else:
        sig = -rc
        err_s = err_b.decode("utf-8", errors="replace")
        if sig == signal.SIGABRT and "memory allocation of " in err_s and " bytes failed" in err_s:
            cls = "Capped"
        else:
            cls = "Killed"
    return (cls, rc, out_b, err_b)

def main():
    bin_path, fpath, out_dir = sys.argv[1], sys.argv[2], sys.argv[3]
    runs = [
        ("AST", run_one(bin_path, fpath, [], {}, "ast", out_dir)),
        ("MIR", run_one(bin_path, fpath, ["--run-mir"], {}, "mir", out_dir)),
        ("MIR-O0", run_one(bin_path, fpath, ["--run-mir"], {"CAIMAN_MIR_OPT": "1"}, "o0", out_dir)),
    ]
    classes = [r[1][0] for r in runs]
    if "Killed" in classes:
        print(f"FAIL KILLED {fpath} classes={classes}")
        sys.exit(1)
    if all(c == "Capped" for c in classes):
        print(f"CAPPED {fpath}")
        sys.exit(10)
    if "Capped" in classes:
        print(f"FAIL MIXED_CAPPED {fpath} classes={classes}")
        sys.exit(1)
    ref = runs[0][1]
    for name, r in runs[1:]:
        if r[1] != ref[1] or r[2] != ref[2] or r[3] != ref[3]:
            print(f"FAIL {name} {fpath}")
            sys.exit(1)
    sys.exit(0)

if __name__ == "__main__":
    main()
PY

pass=0; capped=0; fail=0; rej=0
for f in $(git ls-files '*.cm' | grep "^${1:-}"); do
  "$BIN" --mir-stats "$f" >/dev/null 2>&1 </dev/null || { rej=$((rej+1)); continue; }
  python3 "$TMP/judge.py" "$BIN" "$f" "$TMP"
  case $? in
    0) pass=$((pass+1)) ;;
    10) capped=$((capped+1)) ;;
    *) fail=$((fail+1)) ;;
  esac
done
echo "compared=$pass capped=$capped failed=$fail rejected_by_front_end=$rej"
[ "$fail" = 0 ]
