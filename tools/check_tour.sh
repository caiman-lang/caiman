#!/usr/bin/env bash
# Checks the Caiman programs that the documents show.
#
# Part 1 (ten recorded rows): runs the ten tour programs with the release `caiman` SDK binary from the repository root and
#   compares stdout+stderr with docs/tour_expected/NN.out. Each row has the same 60 s timeout as a marked block: the process
#   group is killed and a timeout is a FAIL (`--update` records nothing for a timed-out row and exits 1).
# Part 2 (recorded output): compares each recorded-output block of the tour document (the lines after the first `$ ` line of
#   the fenced block that follows its marker, up to the closing fence) with the same NN.out.
# Part 3 (marked blocks): verifies every fenced block of README.md, docs/TOUR.md and docs/runbooks/*.md whose info string is
#   `caiman` or `cm` in any letter case, at any indentation. The contract:
#     * a line `<!-- caiman-check: <mode> [args...] -->` directly above the opening fence marks the block as a program block;
#     * mode `run`: the command must exit 0;
#     * mode `fail CODE...`: the command must exit non-zero and its stdout+stderr must contain every CODE (for example
#       `fail E0107`); the CODE list ends at the first argument that contains `$`, and a `fail` marker with no CODE is a FAIL
#       (ref: without a code a parse error passed silently);
#     * `$PROG` is a temporary `.cm` file holding the block, `$OUT` a fresh temporary directory, `$CAIMAN` is
#       prototype/target/release/caiman and `$PROTO` prototype/target/release/caiman-proto; the command runs from the
#       repository root with CAIMAN_TRACE=on, LC_ALL=C, the test hooks CAIMAN_TEST_CLOCK, CAIMAN_CLOSE_FAIL, CAIMAN_ALLOC and
#       CAIMAN_SEED removed, CAIMAN_STATE_DIR and CAIMAN_CACHE_DIR pointing inside the block's temporary directory (see
#       side effects below), and a 60 s timeout (a timeout is a FAIL);
#     * a `run` or `fail` marker whose arguments never name `$PROG` is a FAIL (ref: such a marker compiled nothing, so the
#       block was never checked);
#     * a `caiman` or `cm` block with no marker line directly above it is a FAIL (file:line); a block with no info string, or
#       with `text`, `bash` and the like, is ignored, so a partial snippet must be fenced as ```text.
#   Fences: the scan accepts three backticks at any indentation and any letter case of the info string. A tilde
#   fence (`~~~caiman`) and a fence of four or more backticks whose info string is `caiman` or `cm` are a FAIL with file:line
#   (`unsupported fence form`); the scan pairs every fence with a closing fence of the same character and at least as many
#   of them, so a four-backtick fence can no longer desynchronise the count and silently skip a later block. The number of
#   marker lines outside a block and the number of checked blocks are printed and must be equal.
#   Marker arguments are split with shell quoting rules, so a CODE may be quoted: `fail "integer overflow" $CAIMAN run $PROG`.
#   A block that needs a seed passes it in its marker (`run $CAIMAN sim --seed 1 $PROG`).
# Side effects: none in the repository. A marked block runs with the repository root as its working directory, so
#   `caiman test` would otherwise write the git-ignored `.caiman/` of the repository (`times.tsv` grows a line per dead
#   temporary path and `failed.txt` is truncated, which wipes a developer's `--failed` selection) and `caiman build --lib`
#   or `caiman run --c` would write `.caiman-cache/`. Every marked-block run therefore gets CAIMAN_STATE_DIR and
#   CAIMAN_CACHE_DIR set to a directory inside its own temporary directory, unless the marker arguments set that variable
#   themselves (a marker token `CAIMAN_STATE_DIR=...` or `CAIMAN_CACHE_DIR=...`). The script still removes a `.caiman-cache/`
#   in the repository root when the run created it.
#
# TOUR_MD overrides the tour document (default docs/TOUR.md), so a test can point at a mutated copy.
# CAIMAN_CHECK_DOCS overrides the documents of part 3: one path per line (the self-test uses it).
# Usage: tools/check_tour.sh [--update | --self-test]
#   (--update rewrites docs/tour_expected/NN.out from the ten rows and checks nothing else; --self-test builds a temporary
#   tree with one good marked block and one seeded breakage per rule of part 3, prints `seeded fail ok: <name>` for each
#   breakage the checker catches and exits non-zero when one is missed; it runs no tour row).
# Builds prototype/target/release/{caiman,caiman-proto} if they are missing. Exit 0 only if every check passed; the last line
# is `ok N checked, M failed`.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
CAIMAN="$REPO/prototype/target/release/caiman"
PROTO="$REPO/prototype/target/release/caiman-proto"
if [ ! -x "$CAIMAN" ] || [ ! -x "$PROTO" ]; then
  (cd "$REPO/prototype" && cargo build --release --bins >/dev/null 2>&1) || { echo "FAIL build"; exit 1; }
fi
UPDATE=0; SELFTEST=0
case "${1:-}" in
  --update) UPDATE=1 ;;
  --self-test) SELFTEST=1 ;;
  "") ;;
  *) echo "usage: tools/check_tour.sh [--update | --self-test]" >&2; exit 2 ;;
esac
TOUR_MD="${TOUR_MD:-$REPO/docs/TOUR.md}"
# The recorded outputs were made with the scheduler trace and the compile notes on (CAIMAN_TRACE=on, as
# docs/spec/LANGUAGE_GUIDE.md section 0 describes); without it the interpreter prints only the plain lines.
export CAIMAN_TRACE=on
# id | tool | extra flags | program (relative to the repo)
TOUR=(
"01|caiman|run|prototype/tests/programs/rule_tests_mat_2_ok_all_variants_no_wild.cm"
"02|caiman|run|prototype/tests/programs/width_int8_add_overflow.cm"
"03|caiman|run|prototype/examples/result_try.cm"
"04|caiman|check|prototype/examples/undeclared_net.cm"
"05|caiman|run|prototype/examples/producer_consumer.cm"
"06|caiman|run|prototype/tests/programs/bytes_2_ok_big_endian_round_trip.cm"
"07|caiman|run|prototype/tests/programs/bytes_9_ok_send_moves_the_buffer.cm"
"08|caiman|run|prototype/tests/programs/arena_budget_3_run_one_byte_over.cm"
"09|caiman|run|prototype/examples/disk_write.cm"
"10|caiman|sim --seed 1|lang-value/class4_scheduling_dependent_test/faulty.cm"
)
# Prints the recorded output block of TOUR_MD for one id (without its `$ ` command line). Exit 3 if the
# marker is missing; exit 0 otherwise.
md_block() {
  awk -v marker="Command and recorded output (\`docs/tour_expected/$1.out\`):" '
    index($0, marker) { want = 1; next }
    want == 1 && /^```/ { want = 2; next }
    want == 2 && /^```/ { found = 1; exit }
    want == 2 && !cmd && /^\$ / { cmd = 1; next }
    want == 2 { print }
    END { exit (found ? 0 : 3) }
  ' "$TOUR_MD"
}
# Runs one command with the same per-run timeout as a marked block: a new session, and the process group killed on
# timeout. Prints the command's stdout+stderr; exit 0 when it ran (whatever its own status), 124 on timeout (nothing
# printed), 127 when it cannot be started.
TIMEOUT_S=60
run_row() {
  python3 - "$TIMEOUT_S" "$@" <<'PY'
import os
import signal
import subprocess
import sys

timeout = float(sys.argv[1])
argv = sys.argv[2:]
try:
    proc = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
except OSError as exc:
    sys.stderr.write("cannot run %s: %s\n" % (argv[0], exc))
    sys.exit(127)
try:
    raw = proc.communicate(timeout=timeout)[0]
except subprocess.TimeoutExpired:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except OSError:
        pass
    proc.communicate()
    sys.exit(124)
sys.stdout.buffer.write(raw)
sys.exit(0)
PY
}
# Part 3: the marked blocks of the documents named by $1 (one path per line; empty for the default set). Prints one line
# per block and the last line `blocks checked=N markers=M failed=F`; exit 1 when a block failed.
blocks_check() {
  CAIMAN_CHECK_DOCS="$1" python3 - "$REPO" "$TOUR_MD" <<'PY'
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

repo = sys.argv[1]
tour_md = sys.argv[2]
caiman = os.path.join(repo, "prototype/target/release/caiman")
proto = os.path.join(repo, "prototype/target/release/caiman-proto")
tmp_root = os.environ.get("CAIMAN_CHECK_TMPDIR") or None
TIMEOUT = 60
MARK = re.compile(r"^\s*<!--\s*caiman-check:\s*(.*?)\s*-->\s*$")
FENCE = re.compile(r"^(\s*)(`{3,}|~{3,})(.*)$")
UNSET = ("CAIMAN_TEST_CLOCK", "CAIMAN_CLOSE_FAIL", "CAIMAN_ALLOC", "CAIMAN_SEED")

checked = 0
failed = 0
markers = 0


def fail(where, why, out=""):
    global failed
    failed += 1
    print("FAIL %s %s" % (where, why))
    tail = out.strip().split("\n")[-8:]
    for line in tail if out.strip() else []:
        print("     | %s" % line)


def rel(path):
    """The path as shown: relative to the repository when it is inside it."""
    try:
        shown = os.path.relpath(path, repo)
    except ValueError:
        return path
    return path if shown.startswith("..") else shown


def scan(path):
    """Every fenced block of path as (lineno, fence, info, body, marker, closed), and the number of marker lines.

    A fence is a run of three or more backticks or tildes, indented by any amount. The block ends at the first closing
    fence of the same character with at least as many of them, so a body line of fewer backticks cannot close a
    four-backtick fence and desynchronise the scan. Marker lines are counted only outside a block."""
    with open(path, encoding="utf-8", errors="replace") as fh:
        lines = fh.read().split("\n")
    blocks = []
    marker_count = 0
    i = 0
    while i < len(lines):
        mm = MARK.match(lines[i])
        if mm:
            marker_count += 1
        fm = FENCE.match(lines[i])
        if not fm:
            i += 1
            continue
        fence = fm.group(2)
        info = fm.group(3).strip()
        marker = None
        if i > 0:
            above = MARK.match(lines[i - 1])
            if above:
                marker = above.group(1)
        close = re.compile(r"^\s*%s{%d,}\s*$" % (re.escape(fence[0]), len(fence)))
        body = []
        j = i + 1
        while j < len(lines) and not close.match(lines[j]):
            body.append(lines[j])
            j += 1
        blocks.append((i + 1, fence, info, body, marker, j < len(lines)))
        i = j + 1
    return blocks, marker_count


def scrub(text, work):
    """Keep absolute paths out of the printed output: the work directory and the repository root."""
    return text.replace(work, "$WORK").replace(repo, "$REPO")


def run_block(path, lineno, body, marker):
    where = "%s:%d" % (rel(path), lineno)
    try:
        toks = shlex.split(marker)
    except ValueError as exc:
        fail(where, "marker is not shell-quotable: %s" % exc)
        return
    if not toks:
        fail(where, "empty marker")
        return
    mode, rest = toks[0], toks[1:]
    if mode == "run":
        codes, cmd = [], rest
    elif mode == "fail":
        k = 0
        while k < len(rest) and "$" not in rest[k]:
            k += 1
        codes, cmd = rest[:k], rest[k:]
        if not codes:
            fail(where, "a `fail` marker needs at least one CODE before the command")
            return
    else:
        fail(where, "unknown mode `%s` (want `run` or `fail CODE...`)" % mode)
        return
    if not cmd:
        fail(where, "no command in the marker (name $CAIMAN, $PROTO, $PROG or $OUT)")
        return
    if not any("$PROG" in t for t in cmd):
        fail(where, "marker does not compile the block: no argument names $PROG (%s)" % " ".join(cmd))
        return
    shown = " ".join(cmd)
    work = tempfile.mkdtemp(prefix="caiman_check_", dir=tmp_root)
    try:
        prog = os.path.join(work, "block.cm")
        out_dir = os.path.join(work, "out")
        os.mkdir(out_dir)
        # The block runs from the repository root, so `caiman test` and the C cache would write the repository's own
        # `.caiman/` and `.caiman-cache/`; both directories live inside this block's temporary directory instead.
        state_dir = os.path.join(work, "state")
        cache_dir = os.path.join(work, "cache")
        os.mkdir(state_dir)
        os.mkdir(cache_dir)
        with open(prog, "w", encoding="utf-8") as fh:
            fh.write("".join(line + "\n" for line in body))
        argv = [
            t.replace("$PROG", prog).replace("$OUT", out_dir).replace("$CAIMAN", caiman).replace("$PROTO", proto)
            for t in cmd
        ]
        env = dict(os.environ)
        env["CAIMAN_TRACE"] = "on"
        env["LC_ALL"] = "C"
        for name in UNSET:
            env.pop(name, None)
        for name, path in (("CAIMAN_STATE_DIR", state_dir), ("CAIMAN_CACHE_DIR", cache_dir)):
            if not any(t.startswith(name + "=") for t in cmd):
                env[name] = path
        try:
            proc = subprocess.Popen(
                argv,
                cwd=repo,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        except OSError as exc:
            fail(where, "cannot run %s: %s" % (cmd[0], exc))
            return
        try:
            raw = proc.communicate(timeout=TIMEOUT)[0]
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            proc.communicate()
            fail(where, "timeout after %d s: %s" % (TIMEOUT, shown))
            return
        out = scrub(raw.decode("utf-8", "replace"), work)
        if mode == "run":
            if proc.returncode == 0:
                print("ok   %s run %s" % (where, shown))
            else:
                fail(where, "exit %d, wanted 0: %s" % (proc.returncode, shown), out)
            return
        missing = [c for c in codes if c not in out]
        if proc.returncode == 0:
            fail(where, "exit 0, wanted non-zero: %s" % shown, out)
        elif missing:
            fail(where, "output lacks %s: %s" % (", ".join(repr(c) for c in missing), shown), out)
        else:
            print("ok   %s fail %s" % (where, shown))
    finally:
        shutil.rmtree(work, ignore_errors=True)


def documents():
    """The documents of part 3: CAIMAN_CHECK_DOCS (one path per line) or README.md, the tour document and the runbooks."""
    listed = [p for p in os.environ.get("CAIMAN_CHECK_DOCS", "").split("\n") if p.strip()]
    if listed:
        return [(os.path.basename(p), p) for p in listed]
    targets = [("README.md", os.path.join(repo, "README.md")), ("TOUR.md", tour_md)]
    runbooks = os.path.join(repo, "docs", "runbooks")
    names = sorted(n for n in os.listdir(runbooks) if n.endswith(".md")) if os.path.isdir(runbooks) else []
    if not names:
        print("note: docs/runbooks has no .md file; no runbook block checked")
    for name in names:
        targets.append((name, os.path.join(runbooks, name)))
    return targets


def main():
    global checked, failed, markers
    for label, path in documents():
        if not os.path.isfile(path):
            fail(label, "missing document %s" % path)
            continue
        blocks, marker_count = scan(path)
        markers += marker_count
        for lineno, fence, info, body, marker, closed in blocks:
            kind = info.split()[0].lower() if info.split() else ""
            if kind not in ("caiman", "cm"):
                continue
            where = "%s:%d" % (rel(path), lineno)
            checked += 1
            if fence[0] == "~" or len(fence) >= 4:
                fail(where, "unsupported fence form (%s%s): use three backticks" % (fence, info))
                continue
            if not closed:
                fail(where, "```%s block has no closing fence" % kind)
                continue
            if marker is None:
                fail(where, "```%s block without a <!-- caiman-check: ... --> line directly above it" % kind)
                continue
            run_block(path, lineno, body, marker)
    if markers != checked:
        fail("documents", "%d marker line(s) and %d checked block(s): they must be equal" % (markers, checked))
    print("blocks checked=%d markers=%d failed=%d" % (checked, markers, failed))
    return 1 if failed else 0


sys.exit(main())
PY
}
TMP="$(mktemp -d "${CAIMAN_CHECK_TMPDIR:-${TMPDIR:-/tmp}}/check_tour.XXXXXX")" || { echo "FAIL temp dir"; exit 1; }
trap 'rm -rf "$TMP"' EXIT
CACHE="$REPO/.caiman-cache"
had_cache=0; [ -e "$CACHE" ] && had_cache=1

# --self-test: one good document, then one document per rule with one good marked block and one seeded breakage. Every
# breakage must make the checker of part 3 fail for the stated reason; a missed one exits non-zero.
if [ $SELFTEST -eq 1 ]; then
  ST="$TMP/selftest"; mkdir -p "$ST" || { echo "FAIL temp dir"; exit 1; }
  GOOD='<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
pub fn main() {
    print(1);
}
```'
  missed=0
  # $1 = name, $2 = the reason the checker must print, $3 = the document, $4 = an extra line the output must hold ("" for none)
  seeded() {
    out="$(blocks_check "$3" 2>&1)"; rc=$?
    if [ $rc -ne 0 ] && printf '%s\n' "$out" | grep -qF -- "$2" &&
       { [ -z "${4:-}" ] || printf '%s\n' "$out" | grep -qE -- "$4"; }; then
      echo "seeded fail ok: $1"
    else
      echo "seeded fail MISSED: $1 (rc=$rc; wanted a failure naming: $2${4:+ and $4})"
      printf '%s\n' "$out" | sed 's/^/     | /'
      missed=1
    fi
  }
  { printf '%s\n\n' '# good'; printf '%s\n' "$GOOD"; } >"$ST/good.md"
  out="$(blocks_check "$ST/good.md" 2>&1)"; rc=$?
  if [ $rc -eq 0 ]; then
    echo "good tree ok"
  else
    echo "self-test: the good tree fails (rc=$rc)"
    printf '%s\n' "$out" | sed 's/^/     | /'
    missed=1
  fi
  { printf '%s\n\n' '# tilde fence'; printf '%s\n' "$GOOD"; cat <<'EOF'

<!-- caiman-check: run $CAIMAN check $PROG -->
~~~caiman
pub fn main() {
    print(2);
}
~~~
EOF
  } >"$ST/tilde.md"
  seeded tilde-fence "unsupported fence form" "$ST/tilde.md" ""
  { printf '%s\n\n' '# four backticks'; cat <<'EOF'
<!-- caiman-check: run $CAIMAN check $PROG -->
````caiman
```
pub fn main() {
    print(2);
}
```
````

EOF
    printf '%s\n' "$GOOD"; } >"$ST/four.md"
  seeded four-backtick-fence "unsupported fence form" "$ST/four.md" '^ok '
  { printf '%s\n\n' '# case'; printf '%s\n' "$GOOD"; cat <<'EOF'

```Caiman
pub fn main() {
    print(2);
}
```
EOF
  } >"$ST/case.md"
  seeded case-insensitive-info-string "without a <!-- caiman-check" "$ST/case.md" ""
  { printf '%s\n\n' '# indented'; printf '%s\n' "$GOOD"; cat <<'EOF'

   ```caiman
pub fn main() {
    print(2);
}
   ```
EOF
  } >"$ST/indented.md"
  seeded indented-fence "without a <!-- caiman-check" "$ST/indented.md" ""
  { printf '%s\n\n' '# no prog'; printf '%s\n' "$GOOD"; cat <<'EOF'

<!-- caiman-check: run $CAIMAN --version -->
```caiman
pub fn main() {
    print(2);
}
```
EOF
  } >"$ST/noprog.md"
  seeded marker-without-prog "marker does not compile the block" "$ST/noprog.md" ""
  { printf '%s\n\n' '# fail without a code'; printf '%s\n' "$GOOD"; cat <<'EOF'

<!-- caiman-check: fail $CAIMAN run $PROG -->
```caiman
pub fn main() {
    let x = ;
}
```
EOF
  } >"$ST/nocode.md"
  seeded fail-without-code "needs at least one CODE" "$ST/nocode.md" ""
  { printf '%s\n\n' '# marker count'; printf '%s\n' "$GOOD"; cat <<'EOF'

<!-- caiman-check: run $CAIMAN check $PROG -->
```text
not a program
```
EOF
  } >"$ST/count.md"
  seeded marker-count-mismatch "they must be equal" "$ST/count.md" ""
  { printf '%s\n\n' '# block without a marker'; printf '%s\n' "$GOOD"; cat <<'EOF'

```caiman
pub fn main() {
    print(2);
}
```
EOF
  } >"$ST/nomarker.md"
  seeded block-without-marker "without a <!-- caiman-check" "$ST/nomarker.md" ""
  if [ $had_cache -eq 0 ] && [ -e "$CACHE" ]; then rm -rf "$CACHE"; fi
  [ $missed -eq 0 ] || exit 1
  exit 0
fi

checked=0; failed=0
for row in "${TOUR[@]}"; do
  IFS='|' read -r id tool flags prog <<<"$row"
  got="$(cd "$REPO" && run_row "$REPO/prototype/target/release/$tool" $flags "$prog")"; rc=$?
  exp="$REPO/docs/tour_expected/$id.out"
  if [ $rc -ne 0 ]; then
    why="cannot run"; [ $rc -eq 124 ] && why="timeout after $TIMEOUT_S s"
    echo "FAIL $id $tool $flags $prog ($why)"
    if [ $UPDATE -eq 1 ]; then exit 1; fi
    checked=$((checked + 1)); failed=$((failed + 1)); continue
  fi
  if [ $UPDATE -eq 1 ]; then printf '%s\n' "$got" >"$exp"; echo "updated $id"; continue; fi
  checked=$((checked + 1))
  if [ "$got" == "$(cat "$exp" 2>/dev/null)" ]; then echo "ok   $id $tool $flags $prog"; else echo "FAIL $id $tool $flags $prog"; failed=$((failed + 1)); fi
done
[ $UPDATE -eq 1 ] && exit 0
for row in "${TOUR[@]}"; do
  IFS='|' read -r id tool flags prog <<<"$row"
  exp="$REPO/docs/tour_expected/$id.out"
  block="$(md_block "$id")"; rc=$?
  checked=$((checked + 1))
  if [ $rc -eq 0 ] && [ "$block" == "$(cat "$exp" 2>/dev/null)" ]; then echo "ok   md $id $prog"; else echo "FAIL md $id $prog"; failed=$((failed + 1)); fi
done

# Part 3: the marked blocks of README.md, the tour document and docs/runbooks/*.md.
blocks_check "${CAIMAN_CHECK_DOCS:-}" >"$TMP/blocks.log" 2>&1
blocks_rc=$?
cat "$TMP/blocks.log"
if [ $had_cache -eq 0 ] && [ -e "$CACHE" ]; then rm -rf "$CACHE"; fi
blocks_line="$(tail -n 1 "$TMP/blocks.log")"
b_checked="$(printf '%s' "$blocks_line" | sed -n 's/^blocks checked=\([0-9]*\) markers=.*/\1/p')"
b_failed="$(printf '%s' "$blocks_line" | sed -n 's/^blocks checked=[0-9]* markers=[0-9]* failed=\([0-9]*\)$/\1/p')"
[ -n "$b_checked" ] || b_checked=0
[ -n "$b_failed" ] || b_failed=1
checked=$((checked + b_checked))
failed=$((failed + b_failed))
[ "$blocks_rc" -eq 0 ] || failed=$((failed > 0 ? failed : 1))
echo "ok $checked checked, $failed failed"
[ "$failed" -eq 0 ] || exit 1
exit 0
