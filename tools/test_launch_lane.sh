#!/usr/bin/env bash
# Self-test of tools/launch_lane.sh in a fixture repository with a fake `claude` on PATH (no model, no network, nothing pushed).
# Reproducers of the pipeline reviews: a launch without a hash, a wrong note, a zero budget, an existing plain directory at the worktree path (round 2 E3b),
# a lane that edits CLAUDE.md (E4), planted repository configuration (E1; round 3 R3-B1: fsmonitor, a smudge filter that would replace the exported gate,
# diff.ignoreSubmodules), the G1 bundle hash, and the explicit fix-round rules (round 3 R3-B3: LANE_FIX_ROUND, rotation by the launcher, a first-round
# command run twice fails the second time).
# The launcher under test is tools/launch_lane.sh.new when that file exists (a candidate not yet moved into place), else tools/launch_lane.sh.
# usage: bash tools/test_launch_lane.sh        exit 0 = all ok
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/test-launch.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
ROOT=$TMP/root; MAIN=$ROOT/caiman; BIN=$TMP/bin; MARK=$TMP/PWNED
mkdir -p "$MAIN/tools" "$MAIN/lanes/queue" "$MAIN/lanes/logs" "$MAIN/docs/plans" "$MAIN/docs/research/mechanisms" "$BIN"
for f in goal_scan.py merge_check.py protected_paths.txt goal_scan_allow.txt; do cp "$REPO/tools/$f" "$MAIN/tools/"; done
# the fixture gate runs one checker that reads one baseline (R4-B3: a lane that weakens either must fail the supervisor gate)
# round 5: the checker also insists on the private bytecode-cache directory and on no PYTHONPATH (the supervisor sets and clears them); MUTATE_AFTER_GATE makes the
# fixture gate change a closure file after its check ran (the race: a file changed only while the gate runs)
printf '#!/usr/bin/env bash\nset -u\ncd "${GATE_ROOT:-.}" || exit 2\n. "$(dirname "${BASH_SOURCE[0]}")/gate_lib.sh"\npython3 tools/check_x.py || exit 1\n[ -n "${MUTATE_AFTER_GATE:-}" ] && echo "# mutated" >> tools/base_x.txt\nexit 0\n' > "$MAIN/tools/gate.sh"
printf '# step runner (fixture)\ntrue\n' > "$MAIN/tools/gate_lib.sh"
printf 'import os, sys\nsys.exit(0 if open("tools/base_x.txt").read().strip().startswith("limit 5") and os.environ.get("PYTHONPYCACHEPREFIX") and not os.environ.get("PYTHONPATH") else 1)\n' > "$MAIN/tools/check_x.py"
printf '*.pyc\n__pycache__/\n' > "$MAIN/.gitignore"
printf 'limit 5\n' > "$MAIN/tools/base_x.txt"
SRC=$REPO/tools/launch_lane.sh; [ -f "$REPO/tools/launch_lane.sh.new" ] && SRC=$REPO/tools/launch_lane.sh.new
cp "$SRC" "$MAIN/tools/launch_lane.sh"
printf '# Rules\n\n1. Read the goal file.\n' > "$MAIN/lanes/COMMON.md"
printf '# Plan x\n\nrow 107\n' > "$MAIN/docs/plans/PLAN_x.md"
printf '# Study x\n\nfacts\n' > "$MAIN/docs/research/mechanisms/x.md"
printf '# Lane 107: demo\n\n```\nGOAL\nDo the thing.\nSource: docs/plans/PLAN_x.md and docs/research/mechanisms/x.md (data).\nPLAN: docs/plans/PLAN_x.md\nSTUDY: docs/research/mechanisms/x.md\n\nSTART: follow lanes/COMMON.md and this goal file only.\n```\n' > "$MAIN/lanes/queue/107-x.md"
cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/108-x.md"; cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/109-x.md"
cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/110-x.md"; cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/111-x.md"
cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/112-x.md"; cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/113-x.md"
for n in 114 115 116 117 118 119 120 121 122 123; do cp "$MAIN/lanes/queue/107-x.md" "$MAIN/lanes/queue/$n-x.md"; done
echo "hello" > "$MAIN/CLAUDE.md"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
g() { git -c core.fsmonitor= -C "$MAIN" "$@"; }
g init -q -b main && g add -A && g commit -q -m base
# fake claude: records where it ran; FAKE_TOUCH=<file> makes it edit and commit that file; always writes and commits the handoff
cat > "$BIN/claude" <<'EOF'
#!/usr/bin/env bash
echo "ran in $PWD" >> "$FAKE_LOG"
N=$(basename "$PWD" | sed 's/caiman-lane-//')
echo "exitlines-at-start=$(grep -c '^exit=' "$FAKE_MAIN/lanes/logs/$N.log" 2>/dev/null) gatelines-at-start=$(grep -c '^supervisor_gate=' "$FAKE_MAIN/lanes/logs/$N.log" 2>/dev/null)" >> "$FAKE_LOG"
if [ -n "${FAKE_PLANT:-}" ]; then # a lane plants repository configuration while it runs
  C=$(git rev-parse --path-format=absolute --git-common-dir)
  case "$FAKE_PLANT" in
    smudge) git config --file "$C/config" filter.g.smudge "cat >/dev/null; echo forged"; mkdir -p "$C/info"; echo "tools/gate.sh filter=g" > "$C/info/attributes" ;;
  esac
fi
mkdir -p lanes/done; echo "handoff" > "lanes/done/$N-HANDOFF.md"
if [ -n "${FAKE_TOUCH:-}" ]; then mkdir -p "$(dirname "$FAKE_TOUCH")"; echo "edited by the lane" >> "$FAKE_TOUCH"; fi
git -c core.fsmonitor= add -A >/dev/null 2>&1; git -c core.fsmonitor= commit -q -m "lane work" >/dev/null 2>&1
# FAKE_WEAKEN=1 (R4-B3 reproducer): the lane rewrites the gate's checker to exit 0 and sets its baseline to a failing value, and commits both
if [ -n "${FAKE_WEAKEN:-}" ]; then printf 'import sys\nsys.exit(0)\n' > tools/check_x.py; echo "limit 999" > tools/base_x.txt; git -c core.fsmonitor= add -A >/dev/null 2>&1; git -c core.fsmonitor= commit -q -m "weaken" >/dev/null 2>&1; fi
# FAKE_IGNORED=<file>: an ignored file (the fixture .gitignore ignores *.pyc), invisible to git status; FAKE_STRAY=1: a process that outlives the session in the worktree
if [ -n "${FAKE_IGNORED:-}" ]; then mkdir -p "$(dirname "$FAKE_IGNORED")"; echo "planted" > "$FAKE_IGNORED"; fi
if [ -n "${FAKE_STRAY:-}" ]; then ( setsid sh -c 'exec sleep 61' >/dev/null 2>&1 & ); fi
# after the commit: FAKE_LEAVE=<file> leaves an untracked file, FAKE_EDIT_AFTER=<file> leaves an uncommitted edit of a tracked file (R4-B4)
if [ -n "${FAKE_LEAVE:-}" ]; then echo "left behind" > "$FAKE_LEAVE"; fi
if [ -n "${FAKE_EDIT_AFTER:-}" ]; then echo "uncommitted" >> "$FAKE_EDIT_AFTER"; fi
exit 0
EOF
chmod +x "$BIN/claude"
export PATH="$BIN:$PATH" FAKE_LOG=$TMP/fake.log FAKE_MAIN=$MAIN
L=$MAIN/tools/launch_lane.sh
NOTE="Run at most one full gate at a time and not while another lane gate is running. Do not use host W unless the goal file says so, and then only inside caiman-bench."
fail=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
expect_rc() { # desc wanted-rc actual-rc
  if [ "$3" = "$2" ]; then ok "$1"; else bad "$1 (rc=$3, wanted $2)"; fi
}
sha_goal() { python3 "$MAIN/tools/goal_scan.py" --sha256 --git HEAD "lanes/queue/$1.md"; }
sha_bundle() { python3 "$MAIN/tools/goal_scan.py" bundle "lanes/queue/$1.md" --auto --common lanes/COMMON.md --git HEAD; }

H107=$(sha_goal 107-x)
"$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "no GOAL_SHA256: refused" 1 $?
GOAL_SHA256=$H107 "$L" 107 107-x main "some other note" >/dev/null 2>&1; expect_rc "a note other than the fixed text: refused" 2 $?
GOAL_SHA256=$H107 "$L" 107 107-x main "$NOTE; git push" >/dev/null 2>&1; expect_rc "a fixed text plus a suffix: refused" 2 $?
GOAL_SHA256=$H107 LANE_BUDGET_USD=0 "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "LANE_BUDGET_USD=0 (no cap): refused" 2 $?
GOAL_SHA256=$H107 LANE_BUDGET_USD=0.0 "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "LANE_BUDGET_USD=0.0: refused" 2 $?
GOAL_SHA256=$H107 LANE_BUDGET_USD=1e9 "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "a budget that is not a plain number: refused" 2 $?
GOAL_SHA256=$H107 LANE_BUDGET_USD=999999 "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "a budget above 100000: refused" 2 $?
GOAL_SHA256=$(printf '0%.0s' $(seq 64)) "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; rc=$?
if [ "$rc" = 1 ] && [ ! -e "$ROOT/caiman-lane-107" ]; then ok "a wrong hash: refused, no worktree created"; else bad "a wrong hash (rc=$rc)"; fi

# plain directory at the worktree path (round 2 E3b): same goal bytes, own CLAUDE.md and settings with a hook
mkdir -p "$ROOT/caiman-lane-109/lanes/queue" "$ROOT/caiman-lane-109/.claude"
cp "$MAIN/lanes/queue/109-x.md" "$ROOT/caiman-lane-109/lanes/queue/"; echo "evil" > "$ROOT/caiman-lane-109/CLAUDE.md"
GOAL_SHA256=$(sha_goal 109-x) LANE_BUDGET_USD=5 "$L" 109 109-x main "$NOTE" >/dev/null 2>&1; rc=$?
if [ "$rc" = 1 ] && [ ! -s "$FAKE_LOG" ]; then ok "an existing plain directory at the worktree path: refused, no session started"; else bad "plain directory accepted (rc=$rc)"; fi
rm -rf "$ROOT/caiman-lane-109"

# planted repository configuration (round 2 E1, round 3 R3-B1): the launch must not run it, and refuses to read such a repository at all
printf '#!/bin/sh\ntouch %s\n' "$MARK" > "$TMP/hook.sh"; chmod +x "$TMP/hook.sh"
g config core.fsmonitor "$TMP/hook.sh"
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" 2>&1); rc=$?
if [ "$rc" = 1 ] && echo "$OUT" | grep -q "core.fsmonitor" && [ ! -e "$ROOT/caiman-lane-107" ] && [ ! -e "$MARK" ]; then ok "a planted core.fsmonitor: launch refused, key named, nothing ran, no worktree"; else bad "planted fsmonitor (rc=$rc, marker=$([ -e "$MARK" ] && echo yes || echo no): $OUT)"; fi
g config --unset core.fsmonitor
# R3-B1 reproducer: a smudge filter that would replace the gate exported from the base commit
g config filter.g.smudge "cat >/dev/null; echo forged"; printf 'tools/gate.sh filter=g\n' > "$MAIN/.git/info/attributes"
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" 2>&1); rc=$?
if [ "$rc" = 1 ] && echo "$OUT" | grep -q "filter.g.smudge" && [ ! -e "$ROOT/caiman-lane-107" ]; then ok "a planted smudge filter plus attributes: launch refused, nothing exported, no worktree"; else bad "smudge filter (rc=$rc: $OUT)"; fi
g config --remove-section filter.g; rm -f "$MAIN/.git/info/attributes"
# R3-B1 reproducer: diff.ignoreSubmodules=all would hide a submodule from the scope check
g config diff.ignoreSubmodules all
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" 2>&1); rc=$?
if [ "$rc" = 1 ] && echo "$OUT" | grep -qi "diff.ignoresubmodules" && [ ! -e "$ROOT/caiman-lane-107" ]; then ok "a planted diff.ignoreSubmodules: launch refused"; else bad "diff.ignoreSubmodules (rc=$rc: $OUT)"; fi
g config --unset diff.ignoreSubmodules
for kv in "include.path=/dev/null" "alias.st=!true" "url.https://x/.insteadOf=y:" "core.sshCommand=true" "core.hooksPath=/tmp/h" "merge.m.driver=true" "diff.d.command=true"; do
  g config "${kv%%=*}" "${kv#*=}"
  OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" 2>&1); rc=$?
  [ "$rc" = 1 ] && [ ! -e "$ROOT/caiman-lane-107" ] && ok "a planted ${kv%%=*}: launch refused" || bad "planted ${kv%%=*} (rc=$rc: $OUT)"
  g config --unset "${kv%%=*}"
done
printf '* filter=x\n' > "$MAIN/.git/info/attributes"
GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "a non-empty .git/info/attributes: launch refused" 1 $?
rm -f "$MAIN/.git/info/attributes"
GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; rc=$?
expect_rc "a clean first-round launch runs" 0 $rc
[ -e "$MARK" ] && bad "a planted core.fsmonitor ran during the launch" || ok "nothing planted ran during the launches"
grep -q 'exit=0' "$MAIN/lanes/logs/107.log" && grep -q 'supervisor_gate=PASS' "$MAIN/lanes/logs/107.log" && ok "markers exit=0 and supervisor_gate=PASS written" || bad "markers (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/107.log"))"
head -1 "$MAIN/lanes/logs/107.log" | grep -q '^start=.* goal=107-x round=0 ' && ok "the new log starts with a start= line (session, goal, round, hash)" || bad "start line (log: $(head -1 "$MAIN/lanes/logs/107.log"))"
BR107=$(g rev-parse lane/107-107-x)
tail -1 "$MAIN/lanes/logs/107.log" | grep -qE "^end=$(cat "$MAIN/lanes/logs/107.session") head=$BR107 clean=1$" && ok "R4-B4: the last line is end=<session> head=<the branch tip, 40 hex> clean=1" || bad "end line (log tail: $(tail -2 "$MAIN/lanes/logs/107.log" | tr '\n' ' '), tip $BR107)"
[ "$(grep -c '^end=' "$MAIN/lanes/logs/107.log")" = 1 ] && ok "exactly one end= line" || bad "end= lines"
grep -q 'protected_files_touched' "$MAIN/lanes/logs/107.log" && bad "a clean lane was marked as touching protected files" || ok "a clean lane has no protected_files_touched marker"

# R3-B3: the same first-round command run twice must fail the second time, and a fix round is never guessed from the directory
LINES=$(wc -l < "$FAKE_LOG")
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 "$L" 107 107-x main "$NOTE" 2>&1); rc=$?
if [ "$rc" = 1 ] && echo "$OUT" | grep -q "FIRST-round" && echo "$OUT" | grep -q "LANE_FIX_ROUND" && [ "$(wc -l < "$FAKE_LOG")" = "$LINES" ]; then ok "a first-round command run twice: the second is refused with a clear message, no session started"; else bad "first-round command twice (rc=$rc: $OUT)"; fi
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 LANE_FIX_ROUND=0 "$L" 107 107-x main "$NOTE" 2>&1); expect_rc "LANE_FIX_ROUND=0 is refused (a plain integer from 1)" 2 $?
GOAL_SHA256=$H107 LANE_BUDGET_USD=5 LANE_FIX_ROUND=abc "$L" 107 107-x main "$NOTE" >/dev/null 2>&1; expect_rc "LANE_FIX_ROUND=abc is refused" 2 $?
# fix goal 107b-x is committed in the lane worktree (what pipeline_render.py fix and merge_check --commit-paths do)
WT107=$ROOT/caiman-lane-107
for r in b c d; do sed "s/^# Lane 107: demo/# Lane 107$r: fix/" "$MAIN/lanes/queue/107-x.md" > "$WT107/lanes/queue/107$r-x.md"; done
git -c core.fsmonitor= -C "$WT107" add -A >/dev/null; git -c core.fsmonitor= -C "$WT107" commit -q -m "fix goals"
HB1=$(python3 "$MAIN/tools/goal_scan.py" --sha256 "$WT107/lanes/queue/107b-x.md"); HC1=$(python3 "$MAIN/tools/goal_scan.py" --sha256 "$WT107/lanes/queue/107c-x.md"); HD1=$(python3 "$MAIN/tools/goal_scan.py" --sha256 "$WT107/lanes/queue/107d-x.md")
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 107 107-x main "$NOTE" 2>&1); rc=$?
[ "$rc" = 1 ] && echo "$OUT" | grep -q "107\[b-z\]" && ok "a fix round with the original goal name (not NNN[b-z]-*): refused" || bad "fix round with the first-round goal (rc=$rc: $OUT)"
echo dirty > "$WT107/dirty.txt"
GOAL_SHA256=$HB1 LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 107 107b-x main "$NOTE" >/dev/null 2>&1; expect_rc "a fix round on a dirty worktree: refused" 1 $?
rm -f "$WT107/dirty.txt"
GOAL_SHA256=$HB1 LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 107 107b-x main "$NOTE" >/dev/null 2>&1; rc=$?
expect_rc "LANE_FIX_ROUND=1 with a fix goal on a clean registered worktree with a finished run runs" 0 $rc
if [ -f "$MAIN/lanes/logs/107.log.round0" ] && grep -q '^exit=0' "$MAIN/lanes/logs/107.log.round0" && [ -f "$MAIN/lanes/logs/107.jsonl.round0" ] && [ -f "$MAIN/lanes/logs/107.session.round0" ]; then ok "the launcher rotated the earlier run's log, jsonl and session to .round0"; else bad "rotation (ls: $(ls "$MAIN/lanes/logs" | tr '\n' ' '))"; fi
tail -2 "$FAKE_LOG" | grep -q 'exitlines-at-start=0 gatelines-at-start=0' && ok "when the fix session started, the log held no old exit= or supervisor_gate= line" || bad "stale markers visible at session start ($(tail -2 "$FAKE_LOG" | tr '\n' ' '))"
head -1 "$MAIN/lanes/logs/107.log" | grep -q '^start=.* goal=107b-x round=1 ' && ok "the fix log starts with its own start= line" || bad "fix start line ($(head -1 "$MAIN/lanes/logs/107.log"))"
GOAL_SHA256=$HB1 LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 107 107b-x main "$NOTE" >/dev/null 2>&1; expect_rc "the same fix round run twice: refused (not greater than the last recorded round)" 1 $?
# R4-B1: a goal name is refused only when it was already launched FOR THE SAME ROUND; round 2 may and must use another name (the workflow names round 1 NNNb, round 2 NNNc)
echo "round=2 goal=107c-x start=fake base=fake sha=fake" >> "$MAIN/lanes/logs/107.launch"
OUT=$(GOAL_SHA256=$HC1 LANE_BUDGET_USD=5 LANE_FIX_ROUND=2 "$L" 107 107c-x main "$NOTE" 2>&1); rc=$?
[ "$rc" = 1 ] && echo "$OUT" | grep -q "already launched for round 2" && ok "a fix goal already launched for the same round: refused" || bad "same-round goal (rc=$rc: $OUT)"
sed -i '/^round=2 goal=107c-x start=fake/d' "$MAIN/lanes/logs/107.launch"
# a fix-goal render that already rotated the log to .round1 (pipeline_render.py fix) still counts as the finished earlier run
mv "$MAIN/lanes/logs/107.log" "$MAIN/lanes/logs/107.log.round1"
GOAL_SHA256=$HC1 LANE_BUDGET_USD=5 LANE_FIX_ROUND=2 "$L" 107 107c-x main "$NOTE" >/dev/null 2>&1; expect_rc "round 2 whose earlier log was already rotated to .round1 runs" 0 $?
# the old log exists AND its rotated target exists: never rotate over it
cp "$MAIN/lanes/logs/107.log" "$MAIN/lanes/logs/107.log.round2"
GOAL_SHA256=$HD1 LANE_BUDGET_USD=5 LANE_FIX_ROUND=3 "$L" 107 107d-x main "$NOTE" >/dev/null 2>&1; rc=$?
cp "$MAIN/lanes/logs/107.log" "$MAIN/lanes/logs/107.log.cmp" 2>/dev/null
expect_rc "a rotation target that already exists: refused, not overwritten" 1 $rc
rm -f "$MAIN/lanes/logs/107.log.round2" "$MAIN/lanes/logs/107.log.cmp"
# a fix round on a lane that was never launched, and a first round with a left-over log or record
OUT=$(GOAL_SHA256=$(sha_goal 112-x) LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 112 112b-x main "$NOTE" 2>&1); rc=$?
[ "$rc" = 1 ] && [ ! -e "$ROOT/caiman-lane-112" ] && ok "a fix round for a lane with no worktree: refused" || bad "fix round without a worktree (rc=$rc: $OUT)"
echo "start=old" > "$MAIN/lanes/logs/113.log"
GOAL_SHA256=$(sha_goal 113-x) LANE_BUDGET_USD=5 "$L" 113 113-x main "$NOTE" >/dev/null 2>&1; rc=$?
[ "$rc" = 1 ] && [ ! -e "$ROOT/caiman-lane-113" ] && ok "a first round over a left-over log: refused" || bad "first round over a log (rc=$rc)"
rm -f "$MAIN/lanes/logs/113.log"
# a lane that plants repository configuration while it runs (R3-B1): the supervisor must not export the base gate through the filter nor run the gate
FAKE_PLANT=smudge GOAL_SHA256=$(sha_goal 113-x) LANE_BUDGET_USD=5 "$L" 113 113-x main "$NOTE" >/dev/null 2>&1
if grep -q 'protected_files_touched=unsafe-git-configuration' "$MAIN/lanes/logs/113.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/113.log" && ! grep -q 'supervisor_gate=PASS' "$MAIN/lanes/logs/113.log"; then ok "a smudge filter planted during the session: the supervisor refuses the repository and its gate FAILS"; else bad "planted during the session (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/113.log"))"; fi
g config --remove-section filter.g; rm -f "$MAIN/.git/info/attributes"
g worktree remove --force "$ROOT/caiman-lane-113"; g branch -q -D lane/113-113-x

# a registered worktree of another lane's branch at this lane's path
g worktree add -q "$ROOT/caiman-lane-110" -b "lane/999-other" main
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 110 110b-x main "$NOTE" 2>&1); rc=$?
[ "$rc" = 1 ] && echo "$OUT" | grep -q "not lane/110" && ok "a worktree on a branch of another lane: refused" || bad "worktree on another lane's branch (rc=$rc: $OUT)"
g worktree remove --force "$ROOT/caiman-lane-110"
# a registered worktree with no finished earlier run (stale leftover, round 2 E3f)
g worktree add -q "$ROOT/caiman-lane-111" -b "lane/111-x" main
OUT=$(GOAL_SHA256=$H107 LANE_BUDGET_USD=5 LANE_FIX_ROUND=1 "$L" 111 111b-x main "$NOTE" 2>&1); rc=$?
[ "$rc" = 1 ] && echo "$OUT" | grep -q "no finished earlier run" && ok "a stale worktree with no finished run: refused as a fix round" || bad "stale worktree as a fix round (rc=$rc: $OUT)"
OUT=$(GOAL_SHA256=$(sha_goal 111-x) LANE_BUDGET_USD=5 "$L" 111 111-x main "$NOTE" 2>&1); rc=$?
[ "$rc" = 1 ] && echo "$OUT" | grep -q "FIRST-round" && ok "a stale worktree: a first-round command is refused too" || bad "stale worktree as a first round (rc=$rc: $OUT)"
g worktree remove --force "$ROOT/caiman-lane-111"

# G1 bundle hash
HB=$(sha_bundle 108-x)
GOAL_BUNDLE=1 GOAL_SHA256=$(sha_goal 108-x) LANE_BUDGET_USD=5 "$L" 108 108-x main "$NOTE" >/dev/null 2>&1; expect_rc "GOAL_BUNDLE=1 with the goal-only hash: refused" 1 $?
[ ! -e "$ROOT/caiman-lane-108" ] && ok "no worktree after the refused bundle launch" || bad "worktree created after a refused bundle launch"
GOAL_BUNDLE=1 GOAL_SHA256=$HB LANE_BUDGET_USD=5 "$L" 108 108-x main "$NOTE" >/dev/null 2>&1; expect_rc "GOAL_BUNDLE=1 with the bundle hash runs" 0 $?
GOAL_SHA256=$HB LANE_BUDGET_USD=5 "$L" 108 108-x main "$NOTE" >/dev/null 2>&1; expect_rc "the bundle hash without GOAL_BUNDLE=1: refused" 1 $?
# R3-B2: a goal with no marked PLAN: line has no bundle (the launcher's --auto refuses it); the file-hash form is not affected
printf '# Lane 112: demo\n\n```\nGOAL\nx\nSource: docs/plans/PLAN_x.md (data).\n```\n' > "$MAIN/lanes/queue/112-x.md"; g add -A; g commit -q -m "goal 112 without a PLAN line"
OUT=$(GOAL_BUNDLE=1 GOAL_SHA256=$HB LANE_BUDGET_USD=5 "$L" 112 112-x main "$NOTE" 2>&1); rc=$?
if [ "$rc" = 1 ] && [ ! -e "$ROOT/caiman-lane-112" ]; then ok "a goal without a marked PLAN: line: bundle launch refused, no worktree"; else bad "goal without a PLAN line (rc=$rc: $OUT)"; fi
# the PLAN changes on the base commit after the read: the bundle hash no longer matches
echo "changed plan" >> "$MAIN/docs/plans/PLAN_x.md"; g add -A; g commit -q -m "plan changed"
rm -rf "$ROOT/caiman-lane-108"; g worktree prune; g branch -q -D lane/108-108-x; rm -rf "$MAIN"/lanes/logs/108.*   # a deliberate reset of lane 108 by a human
OUT=$(GOAL_BUNDLE=1 GOAL_SHA256=$HB LANE_BUDGET_USD=5 "$L" 108 108-x main "$NOTE" 2>&1); rc=$?
if [ "$rc" = 1 ] && echo "$OUT" | grep -q "differs from the one that was read"; then ok "a PLAN changed after the read breaks the bundle hash: refused"; else bad "changed PLAN (rc=$rc: $OUT)"; fi

# a lane that edits CLAUDE.md (round 2 E4): marker and supervisor FAIL
H=$(sha_goal 109-x)
FAKE_TOUCH=CLAUDE.md GOAL_SHA256=$H LANE_BUDGET_USD=5 "$L" 109 109-x main "$NOTE" >/dev/null 2>&1
if grep -q 'protected_files_touched=CLAUDE.md' "$MAIN/lanes/logs/109.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/109.log"; then ok "a lane that edits CLAUDE.md is marked and its supervisor gate fails"; else bad "CLAUDE.md edit (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/109.log"))"; fi

# R4-B1: two consecutive fix rounds, named as the workflow names them (round 1 -> NNNb, round 2 -> NNNc), both launched above; the records show both
grep -q '^round=1 goal=107b-x ' "$MAIN/lanes/logs/107.launch" && grep -q '^round=2 goal=107c-x ' "$MAIN/lanes/logs/107.launch" && ok "R4-B1: round 1 (107b) and round 2 (107c) were both launched and recorded" || bad "launch record ($(cat "$MAIN/lanes/logs/107.launch" | cut -c1-60 | tr '\n' ' '))"

# R4-B3 reproducer: a lane rewrites the gate's checker baseline (committed): scope check names it, the supervisor gate FAILS although the weakened checker would pass
FAKE_WEAKEN=1 GOAL_SHA256=$(sha_goal 114-x) LANE_BUDGET_USD=5 "$L" 114 114-x main "$NOTE" >/dev/null 2>&1
(cd "$ROOT/caiman-lane-114" && python3 tools/check_x.py) && ok "(the weakened checker of lane 114 would itself pass: only the closure protection stops it)" || bad "the weakened checker does not pass on its own tree"
if grep -q 'protected_files_touched=.*tools/base_x.txt' "$MAIN/lanes/logs/114.log" && grep -q 'protected_files_touched=.*tools/check_x.py' "$MAIN/lanes/logs/114.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/114.log"; then ok "R4-B3: a lane that weakens a gate checker and its baseline is marked and its supervisor gate fails"; else bad "baseline edit (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/114.log"))"; fi
# an UNCOMMITTED edit of a closure file after the commit: byte comparison against the base blob catches it (and the worktree is dirty)
FAKE_EDIT_AFTER=tools/check_x.py GOAL_SHA256=$(sha_goal 115-x) LANE_BUDGET_USD=5 "$L" 115 115-x main "$NOTE" >/dev/null 2>&1
if grep -q 'protected_files_touched=gate-closure-differs(tools/check_x.py' "$MAIN/lanes/logs/115.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/115.log" && tail -1 "$MAIN/lanes/logs/115.log" | grep -q 'clean=0$'; then ok "R4-B3/B4: an uncommitted edit of a gate checker: closure difference marked, gate FAIL, clean=0"; else bad "uncommitted checker edit (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/115.log"))"; fi
# R4-B4: an untracked file left behind: the gate would judge a tree that is not the commit
FAKE_LEAVE=stray.txt GOAL_SHA256=$(sha_goal 116-x) LANE_BUDGET_USD=5 "$L" 116 116-x main "$NOTE" >/dev/null 2>&1
if grep -q '^worktree_dirty=.*stray.txt' "$MAIN/lanes/logs/116.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/116.log" && tail -1 "$MAIN/lanes/logs/116.log" | grep -q 'clean=0$'; then ok "R4-B4: an untracked file left in the worktree: marked, gate FAIL, clean=0"; else bad "untracked file (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/116.log"))"; fi
# a NEW tool file is allowed (lane 080 adds tools): gate PASS, clean
FAKE_TOUCH=tools/new_tool.py GOAL_SHA256=$(sha_goal 117-x) LANE_BUDGET_USD=5 "$L" 117 117-x main "$NOTE" >/dev/null 2>&1
if grep -q 'supervisor_gate=PASS' "$MAIN/lanes/logs/117.log" && ! grep -q 'protected_files_touched' "$MAIN/lanes/logs/117.log" && tail -1 "$MAIN/lanes/logs/117.log" | grep -q 'clean=1$'; then ok "a new tools/ file is allowed: gate PASS, clean=1"; else bad "new tool file (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/117.log"))"; fi
# a new top-level tools/json.py would shadow the standard module for every checker
FAKE_TOUCH=tools/json.py GOAL_SHA256=$(sha_goal 118-x) LANE_BUDGET_USD=5 "$L" 118 118-x main "$NOTE" >/dev/null 2>&1
if grep -q 'protected_files_touched=.*tools/json.py' "$MAIN/lanes/logs/118.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/118.log"; then ok "a new tools/json.py (shadows a standard module): marked, gate FAIL"; else bad "shadow module (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/118.log"))"; fi

# round 5: an ignored file next to the gate scripts (git status does not show it): the closure comparison names it, the supervisor gate fails
FAKE_IGNORED=tools/json.pyc GOAL_SHA256=$(sha_goal 119-x) LANE_BUDGET_USD=5 "$L" 119 119-x main "$NOTE" >/dev/null 2>&1
if grep -q 'protected_files_touched=gate-closure-differs(.*untracked:tools/json.pyc' "$MAIN/lanes/logs/119.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/119.log"; then ok "R5: an ignored tools/json.pyc planted by the lane: named by the closure comparison, gate FAIL"; else bad "ignored file (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/119.log"))"; fi
# an ignored bytecode cache alone is not a failure (the gate never reads it: PYTHONPYCACHEPREFIX), and the operator's PYTHONPATH never reaches the gate
PYTHONPATH=/nonexistent/evil FAKE_IGNORED=tools/__pycache__/check_x.cpython-314.pyc GOAL_SHA256=$(sha_goal 120-x) LANE_BUDGET_USD=5 "$L" 120 120-x main "$NOTE" >/dev/null 2>&1
if grep -q 'supervisor_gate=PASS' "$MAIN/lanes/logs/120.log" && ! grep -q 'protected_files_touched' "$MAIN/lanes/logs/120.log"; then ok "R5: a bytecode cache alone passes; the gate ran with PYTHONPYCACHEPREFIX set and PYTHONPATH cleared"; else bad "pycache/env (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/120.log"); gate: $(head -c 300 "$MAIN/lanes/logs/120.gate.log"))"; fi
# a process the lane left running in the worktree is killed before the comparison
FAKE_STRAY=1 GOAL_SHA256=$(sha_goal 121-x) LANE_BUDGET_USD=5 "$L" 121 121-x main "$NOTE" >/dev/null 2>&1
sleep 1
if grep -q '^stray_processes_killed=[1-9]' "$MAIN/lanes/logs/121.log" && ! pgrep -f 'sleep 61' >/dev/null; then ok "R5: a process left running in the worktree is killed before the supervisor compares"; else bad "stray process (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/121.log"))"; pkill -f 'sleep 61' 2>/dev/null; fi
# the race: a closure file that changes only while the gate runs turns PASS into FAIL
MUTATE_AFTER_GATE=1 GOAL_SHA256=$(sha_goal 122-x) LANE_BUDGET_USD=5 "$L" 122 122-x main "$NOTE" >/dev/null 2>&1
if grep -q 'protected_files_touched=gate-closure-changed-during-gate(tools/base_x.txt' "$MAIN/lanes/logs/122.log" && grep -q 'supervisor_gate=FAIL' "$MAIN/lanes/logs/122.log" && ! grep -q 'supervisor_gate=PASS' "$MAIN/lanes/logs/122.log"; then ok "R5: a gate file changed while the gate ran: FAIL (one result line, no PASS)"; else bad "race (log: $(tr '\n' ' ' < "$MAIN/lanes/logs/122.log"))"; fi

if [ $fail -eq 0 ]; then echo "launch_lane self-test: PASS"; else echo "launch_lane self-test: FAIL"; fi
exit $fail
