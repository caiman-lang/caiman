#!/usr/bin/env bash
# Test suite for Caiman git hooks and publish_audit.sh --staged (E-01).
# Creates throwaway repos in $TMPDIR (cleaned up on EXIT) and never touches the host repo's git hooks.
set -u
export LC_ALL=C

MAIN_REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/caiman-test-hooks.XXXXXX")" || exit 2
trap 'rm -rf "$TMP"' EXIT

PASS=0
FAIL=0
ok() { echo "ok   $1"; PASS=$((PASS + 1)); }
fail() { echo "FAIL $1${2:+: $2}"; FAIL=$((FAIL + 1)); }

# ---- 0. Make sure publish_audit.sh --self-test still passes 9/9 + 3/3 ----
echo "=== 0. publish_audit.sh --self-test ==="
if out="$(bash "$MAIN_REPO/tools/publish_audit.sh" --self-test 2>&1)" && printf '%s\n' "$out" | grep -q 'SELFTEST: 9/9 PASS (controls 3/3)'; then
  ok "publish_audit.sh --self-test (9/9 + 3/3)"
else
  fail "publish_audit.sh --self-test" "$out"
fi

# ---- 1. Build a throwaway repository in $TMPDIR and install hooks ----
echo "=== 1. Setup throwaway repo & install.sh ==="
R="$TMP/repo"
mkdir -p "$R/tools/hooks/commit-msg.d" "$R/docs" "$R/runtime" "$R/prototype/src"
git -C "$R" init -q -b main
git -C "$R" config user.name "Test User"
git -C "$R" config user.email "$(printf '%s@%s.%s' test example com)"

cp "$MAIN_REPO/tools/publish_audit.sh" "$R/tools/"
cp "$MAIN_REPO/tools/publish_audit.allow" "$R/tools/"
cp "$MAIN_REPO/tools/publish_audit.large" "$R/tools/"
cp "$MAIN_REPO/tools/docs_lint.py" "$R/tools/"
cp "$MAIN_REPO/tools/docs_check.py" "$R/tools/"
cp "$MAIN_REPO/tools/check_platform.py" "$R/tools/"
cp "$MAIN_REPO/tools/platform_exceptions.txt" "$R/tools/"
cp "$MAIN_REPO/tools/decisions_index.py" "$R/tools/"
cp "$MAIN_REPO/tools/core_map.py" "$R/tools/"
cp "$MAIN_REPO/tools/changelog.py" "$R/tools/"
cp "$MAIN_REPO/DOCS_MAP.md" "$R/DOCS_MAP.md"
cp "$MAIN_REPO/tools/hooks/install.sh" "$R/tools/hooks/"
cp "$MAIN_REPO/tools/hooks/pre-commit" "$R/tools/hooks/"
cp "$MAIN_REPO/tools/hooks/commit-msg" "$R/tools/hooks/"
cp "$MAIN_REPO/tools/hooks/run_all.sh" "$R/tools/hooks/"
cp "$MAIN_REPO/tools/hooks/commit-msg.d/"* "$R/tools/hooks/commit-msg.d/"
chmod +x "$R/tools/publish_audit.sh" "$R/tools/hooks/install.sh" "$R/tools/hooks/pre-commit" "$R/tools/hooks/commit-msg" "$R/tools/hooks/run_all.sh" "$R/tools/hooks/commit-msg.d/"*

# Initial commit before installing hooks
printf '# Throwaway repo\n\nStatus: current\nArea: test\nCovers: unknown\n' > "$R/docs/readme.md"
git -C "$R" add -A
git -C "$R" commit -q -m "chore: initial throwaway base"

if out="$(cd "$R" && bash tools/hooks/install.sh 2>&1)" && [ -x "$R/.git/hooks/pre-commit" ] && [ -x "$R/.git/hooks/commit-msg" ] && [ -x "$R/.git/hooks/pre-push" ]; then
  ok "install.sh created 3 executable shims"
else
  fail "install.sh initial install" "$out"
fi

# Idempotency check
if out2="$(cd "$R" && bash tools/hooks/install.sh 2>&1)" && printf '%s\n' "$out2" | grep -q 'updated=0, unchanged=3'; then
  ok "install.sh is idempotent on re-run"
else
  fail "install.sh idempotency" "$out2"
fi

# Non-overwrite refusal check
cp "$R/.git/hooks/pre-commit" "$TMP/pre-commit.bak"
printf '#!/bin/sh\necho custom\n' > "$R/.git/hooks/pre-commit"
if (cd "$R" && bash tools/hooks/install.sh >/dev/null 2>&1); then
  fail "install.sh should refuse to overwrite non-shim hook"
elif grep -q 'echo custom' "$R/.git/hooks/pre-commit"; then
  ok "install.sh refuses to overwrite non-shim hook and leaves it intact"
else
  fail "install.sh modified custom hook on failure"
fi
cp "$TMP/pre-commit.bak" "$R/.git/hooks/pre-commit"
chmod +x "$R/.git/hooks/pre-commit"

# ---- 2. C1: 5/5 seeded bad commits refused ----
echo "=== 2. C1: 5 seeded bad commits ==="
seed_bad() {
  local name="$1" msg="$2" expect_pat="$3" out=""
  if [ -z "$(git -C "$R" diff --cached --name-only)" ]; then
    fail "C1 $name refused" "nothing staged"
    git -C "$R" reset -q --hard HEAD
    git -C "$R" clean -fdq
    return
  fi
  if out="$(cd "$R" && git commit -q -m "$msg" 2>&1)"; then
    fail "C1 $name refused" "commit unexpectedly succeeded"
  elif printf '%s\n' "$out" | grep -qE "$expect_pat"; then
    ok "C1 $name refused"
  else
    fail "C1 $name refused" "wrong refusal output: $out"
  fi
  git -C "$R" reset -q --hard HEAD
  git -C "$R" clean -fdq
}

# 1: home path
mkdir -p "$R/docs"
printf 'see /%s/%s/x\n' Users alice > "$R/docs/bad1.txt"
git -C "$R" add docs/bad1.txt
seed_bad "1_home_path" "docs: seeded bad home path" 'HOST:'

# 2: host name
mkdir -p "$R/docs"
printf 'connect to db%sinternal\n' . > "$R/docs/bad2.txt"
git -C "$R" add docs/bad2.txt
seed_bad "2_host_name" "docs: seeded bad host name" 'HOST:'

# 3: 1,048,577-byte unlisted file
python3 -c 'import sys; open(sys.argv[1], "wb").write(b"x" * 1048577)' "$R/unlisted.bin"
git -C "$R" add unlisted.bin
seed_bad "3_large_unlisted" "chore: seeded 1048577-byte file" 'LARGE:'

# 4: .md without Status:
mkdir -p "$R/docs"
printf '# Missing status header\n\nBody text.\n' > "$R/docs/bad4.md"
git -C "$R" add docs/bad4.md
seed_bad "4_md_no_status" "docs: seeded md without status" 'docs_lint:.*Status:'

# 5: OS include outside runtime/os/
mkdir -p "$R/runtime"
printf '#include <unistd.h>\n' > "$R/runtime/bad.h"
git -C "$R" add runtime/bad.h
seed_bad "5_os_include" "chore: seeded unistd include in runtime" 'platform boundary: 1 violation'

# ---- 3. C2 & C3: Replay 20 clean control commits from main ----
echo "=== 3. C2 & C3: 20 clean control commits + timing ==="
CONTROL_COMMITS=(
  4fea58561263d59e99171d6cd81545b969f615fa
  c0fdd065f1c25a64c0ca6d891ae09c22df7e8c32
  4bb7be79e201f45193a4668b3a815196686a3aec
  b76b75bfdb71c46fa5af46f187ea6cb822e54fd9
  8cebf36e8a1bee762595ec6c379e39f48fd76176
  ab22693abdf87a33f19221fc54b6009d50a9f1d7
  7daee0eb1f8397080b123ee4a4783c779bfd7650
  e9ab4f0f855abad8ce39d181bcaa84e3b33e800a
  85c10a33f541687e6d18eead64a10f5339ffec37
  e21c391b8a4f03f2b729db82ae16ded5aa115d40
  8dbfe01865ef6c669c31586ac2297923b1ee77d5
  89de2852e415bb362f6f5d281170abf57240546e
  b76169ed777fd0111dd4dab260dd399ae32fe25b
  c624a38fe961ef00fafaf2f16253104a3c4972cc
  5ead0fc5519440d01d83fc036470410807b98b23
  f86f2735f8d80c5394ec38057e85ec99bbd1ba7d
  acfc9bd7ce31184794ea67d8bb92882f2872f524
  04a165f33706d9a89c111dbff8adfbb2ee4b0d05
  47aa0c3db0a940b23f109ce5566943c95281e1ef
  4070af4e541a8a5223e181a03be53e35987a0f0d
)

c2_refusals=0
c2_slowest_ms=0
c2_decisions=0
c2_coremap=0
c2_type_refused=0

for sha in "${CONTROL_COMMITS[@]}"; do
  # Check 10-type on subject (info note only)
  subj="$(git -C "$MAIN_REPO" log -1 --format=%s "$sha")"
  printf '%s\n' "$subj" > "$TMP/subj.msg"
  if ! "$R/tools/hooks/commit-msg.d/10-type" "$TMP/subj.msg" >/dev/null 2>&1; then
    c2_type_refused=$((c2_type_refused + 1))
  fi

  # Extract commit's ACMR blobs from MAIN_REPO and stage them in throwaway repo R
  nfiles="$(python3 - "$MAIN_REPO" "$R" "$sha" <<'PY'
import os, subprocess, sys
src_repo, dst_repo, sha = sys.argv[1], sys.argv[2], sys.argv[3]
raw = subprocess.check_output(
    ["git", "-C", src_repo, "diff-tree", "--no-commit-id", "-r", "--raw", "-z", "--diff-filter=ACMR", sha]
)
toks = raw.split(b"\0")
entries = []
i = 0
while i < len(toks) and toks[i]:
    meta = toks[i].decode("ascii", "replace").lstrip(":").split()
    entries.append((meta[1], meta[3], toks[i + 1].decode("utf-8", "surrogateescape")))
    i += 2

blobs = [e for e in entries if e[0] not in ("120000", "160000") and set(e[1]) != {"0"}]
data_by_sha = {}
if blobs:
    inp = "".join(f"{e[1]}\n" for e in blobs).encode("ascii")
    p = subprocess.run(["git", "-C", src_repo, "cat-file", "--batch"], input=inp, stdout=subprocess.PIPE, check=True)
    buf, pos = p.stdout, 0
    for _, bsha, _ in blobs:
        nl = buf.index(b"\n", pos)
        sz = int(buf[pos:nl].split()[2])
        data_by_sha[bsha] = buf[nl + 1:nl + 1 + sz]
        pos = nl + 1 + sz + 1

stage_paths = []
for mode, bsha, rel in entries:
    if mode in ("120000", "160000"):
        continue
    dst = os.path.join(dst_repo, rel)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    with open(dst, "wb") as fh:
        fh.write(data_by_sha.get(bsha, b""))
    stage_paths.append(rel)

if stage_paths:
    subprocess.run(["git", "-C", dst_repo, "add", "--"] + stage_paths, check=True)
print(len(stage_paths))
PY
)"

  if git -C "$R" diff --cached --name-only | grep -qx 'DECISIONS.md'; then c2_decisions=$((c2_decisions + 1)); fi
  if git -C "$R" diff --cached --name-only | grep -qx 'CORE_MAP.json'; then c2_coremap=$((c2_coremap + 1)); fi

  res="$(python3 - "$R" <<'PY'
import subprocess, time, sys
repo = sys.argv[1]
t0 = time.monotonic()
p = subprocess.run(["bash", ".git/hooks/pre-commit"], cwd=repo, capture_output=True, text=True)
ms = int(round((time.monotonic() - t0) * 1000))
print(f"{p.returncode} {ms}")
if p.returncode != 0:
    sys.stderr.write(p.stdout + p.stderr)
PY
)"
  rc="${res%% *}"
  ms="${res##* }"
  echo "  control ${sha:0:12} files=$nfiles rc=$rc time=${ms}ms | ${subj:0:60}"
  if [ "$rc" -ne 0 ]; then
    c2_refusals=$((c2_refusals + 1))
  fi
  if [ "$ms" -gt "$c2_slowest_ms" ]; then
    c2_slowest_ms="$ms"
  fi

  git -C "$R" reset -q --hard HEAD
  git -C "$R" clean -fdq
done

echo "  info: 10-type would refuse $c2_type_refused of 20 historical control subjects"
if [ "$c2_refusals" -eq 0 ] && [ "$c2_decisions" -ge 1 ] && [ "$c2_coremap" -ge 1 ]; then
  ok "C2: 20 clean control commits -> 0 refusals (DECISIONS.md=$c2_decisions, CORE_MAP.json=$c2_coremap)"
else
  fail "C2: control commits" "refusals=$c2_refusals DECISIONS=$c2_decisions CORE_MAP=$c2_coremap"
fi

if [ "$c2_slowest_ms" -le 10000 ]; then
  ok "C3: slowest pre-commit run ${c2_slowest_ms}ms <= 10000ms"
else
  fail "C3: slowest pre-commit run" "${c2_slowest_ms}ms > 10000ms"
fi

# ---- 4. C4: merge_check.py --check-repo & --self-test ----
echo "=== 4. C4: merge_check.py checks ==="
if out="$(python3 "$MAIN_REPO/tools/merge_check.py" --check-repo "$R" 2>&1)"; then
  ok "C4: merge_check.py --check-repo exited 0 (core.hooksPath not set)"
else
  rc=$?
  fail "C4: merge_check.py --check-repo" "exited $rc: $out"
fi

if out="$(python3 "$MAIN_REPO/tools/merge_check.py" --self-test 2>&1)"; then
  ok "C4: merge_check.py --self-test PASS"
else
  fail "C4: merge_check.py --self-test" "$out"
fi

# ---- 5. C5: Network-command scan across tools/hooks/** ----
echo "=== 5. C5: Network-command scan across tools/hooks/** ==="
net_hits="$(python3 - "$MAIN_REPO/tools/hooks" <<'PY'
import os, re, sys

root = sys.argv[1]
pat = re.compile(
    r"(?<![A-Za-z0-9_.-])(?:"
    r"curl|wget|nc|ncat|ssh|scp|rsync|ftp|ftplib|smtplib|urllib|http\.client|socket|requests|gh"
    r")(?![A-Za-z0-9_.-])"
    r"|https?://"
    r"|\bgit\s+(?:push|fetch|pull|ls-remote|clone)\b"
)
hits = []
for dp, dn, fn in os.walk(root):
    dn[:] = [d for d in dn if d != "__pycache__"]
    for f in sorted(fn):
        p = os.path.join(dp, f)
        rel = os.path.relpath(p, root)
        with open(p, encoding="utf-8", errors="replace") as fh:
            for ln, line in enumerate(fh, 1):
                if pat.search(line):
                    hits.append(f"{rel}:{ln}: {line.strip()}")
for h in hits:
    print(h)
print(f"HITS={len(hits)}")
PY
)"
if printf '%s\n' "$net_hits" | grep -qx 'HITS=0'; then
  ok "C5: network-command scan reports 0 hits across tools/hooks/**"
else
  fail "C5: network-command scan" "$net_hits"
fi

# ---- 6. publish_audit.sh --staged vs unstaged working tree & unborn HEAD ----
echo "=== 6. publish_audit.sh --staged isolation & unborn HEAD ==="
U="$TMP/unborn"
mkdir -p "$U/docs"
git -C "$U" init -q -b main
printf 'clean staged text\n' > "$U/docs/a.txt"
git -C "$U" add docs/a.txt
# Dirty working tree with a home path that is NOT staged
printf 'dirty unstaged /%s/%s/x\n' Users bob > "$U/docs/a.txt"
if (cd "$U" && bash "$MAIN_REPO/tools/publish_audit.sh" --staged >/dev/null 2>&1); then
  ok "publish_audit.sh --staged ignores unstaged working-tree edits (unborn HEAD)"
else
  fail "publish_audit.sh --staged should ignore unstaged edits"
fi
# Now stage the bad edit, clean working tree
git -C "$U" add docs/a.txt
printf 'clean working tree\n' > "$U/docs/a.txt"
if (cd "$U" && bash "$MAIN_REPO/tools/publish_audit.sh" --staged >/dev/null 2>&1); then
  fail "publish_audit.sh --staged should catch staged bad content even when working tree is clean"
else
  ok "publish_audit.sh --staged catches staged bad content when working tree is clean"
fi

# ---- 7. commit-msg dispatcher, 10-type, 20-verified, 30-signoff, MERGE_HEAD ----
echo "=== 7. commit-msg dispatcher, 10-type, 20-verified, 30-signoff ==="
# 7a: 10-type valid & invalid subjects
for good in "feat: add feature" "fix(cgen): handle null" "docs(plans,relay): qualify paths" "test: add case" "bench: add row" "perf: speed up" "refactor: simplify" "chore: tidy" "ci: add job" "build: bump" "revert: undo" "merge: train T70"; do
  printf '%s\n' "$good" > "$TMP/m.msg"
  if ! "$R/tools/hooks/commit-msg.d/10-type" "$TMP/m.msg" >/dev/null 2>&1; then
    fail "10-type valid '$good'"
  fi
done
ok "10-type accepts all 12 valid types & scopes"

bad_type_ok=0
for bad in "prototype: old" "tools: old" "runtime: old" "wip: old" "unknown: x" "feat:nospace" "feat:   " "feat(): empty scope" ""; do
  printf '%s\n' "$bad" > "$TMP/m.msg"
  if "$R/tools/hooks/commit-msg.d/10-type" "$TMP/m.msg" >/dev/null 2>&1; then
    fail "10-type should refuse '$bad'"
    bad_type_ok=1
  fi
done
[ "$bad_type_ok" -eq 0 ] && ok "10-type refuses legacy prefixes and malformed subjects"

# 7b: dispatcher order (10-type runs first; failure stops before 20-verified / 30-signoff write logs)
VLOG="$R/.git/caiman/commit-msg.20-verified.log"
SLOG="$R/.git/caiman/commit-msg.30-signoff.log"
rm -f "$VLOG" "$SLOG"
printf 'wip: bad subject\n' > "$TMP/bad.msg"
if (cd "$R" && bash .git/hooks/commit-msg "$TMP/bad.msg" >/dev/null 2>&1); then
  fail "dispatcher should fail on bad subject"
elif [ ! -e "$VLOG" ] && [ ! -e "$SLOG" ]; then
  ok "commit-msg stops at 10-type before 20-verified and 30-signoff"
else
  fail "commit-msg ran later hooks after 10-type failed"
fi

# Verify exact lexicographical order via temporary copy of commit-msg.d
ORD_R="$TMP/order_repo"
mkdir -p "$ORD_R/tools/hooks/commit-msg.d"
git -C "$ORD_R" init -q -b main
cp "$MAIN_REPO/tools/hooks/commit-msg" "$ORD_R/tools/hooks/commit-msg"
chmod +x "$ORD_R/tools/hooks/commit-msg"
printf '#!/usr/bin/env bash\necho 10 >> "%s/order.log"\n' "$TMP" > "$ORD_R/tools/hooks/commit-msg.d/10-first"
printf '#!/usr/bin/env bash\necho 20 >> "%s/order.log"\n' "$TMP" > "$ORD_R/tools/hooks/commit-msg.d/20-second"
printf '#!/usr/bin/env bash\necho 30 >> "%s/order.log"\n' "$TMP" > "$ORD_R/tools/hooks/commit-msg.d/30-third"
chmod +x "$ORD_R/tools/hooks/commit-msg.d/"*
printf 'feat: order check\n' > "$TMP/ord.msg"
if (cd "$ORD_R" && bash tools/hooks/commit-msg "$TMP/ord.msg") && [ "$(tr '\n' ',' < "$TMP/order.log")" = "10,20,30," ]; then
  ok "commit-msg runs commit-msg.d/* in LC_ALL=C name order (10 -> 20 -> 30)"
else
  fail "commit-msg order" "$(cat "$TMP/order.log" 2>/dev/null || true)"
fi

# 7c: 20-verified and 30-signoff observe logs through dispatcher
mkdir -p "$R/docs"
printf 'clean line\n' > "$R/docs/c1.txt"
git -C "$R" add docs/c1.txt
if (cd "$R" && git commit -q -m "feat: missing both trailers" >/dev/null 2>&1) \
  && grep -q $'\t20-verified\tobserve\tmissing\t' "$VLOG" \
  && grep -q $'\t30-signoff\tobserve\tmissing\t' "$SLOG"; then
  ok "20-verified and 30-signoff write observe logs through dispatcher and exit 0"
else
  fail "20-verified / 30-signoff observe logs"
fi

# Present trailers write 0 new lines
v_before="$(wc -l < "$VLOG" | tr -d ' ')"
s_before="$(wc -l < "$SLOG" | tr -d ' ')"
printf 'clean line 2\n' > "$R/docs/c2.txt"
git -C "$R" add docs/c2.txt
printf 'feat: with trailers\n\nVerified: none\nSigned-off-by: Test User <%s@%s.%s>\n' test example com > "$TMP/good.msg"
if (cd "$R" && git commit -q -F "$TMP/good.msg" >/dev/null 2>&1); then
  v_after="$(wc -l < "$VLOG" | tr -d ' ')"
  s_after="$(wc -l < "$SLOG" | tr -d ' ')"
  if [ "$v_after" = "$v_before" ] && [ "$s_after" = "$s_before" ]; then
    ok "20-verified and 30-signoff log nothing when trailers are present"
  else
    fail "unexpected log lines added" "v:$v_before->$v_after s:$s_before->$s_after"
  fi
else
  fail "commit with valid trailers failed"
fi

# 7d: MERGE_HEAD exemption
touch "$R/.git/MERGE_HEAD"
printf "Merge branch 'main' into feature\n" > "$TMP/merge.msg"
if (cd "$R" && bash .git/hooks/commit-msg "$TMP/merge.msg" >/dev/null 2>&1); then
  v_m="$(wc -l < "$VLOG" | tr -d ' ')"
  s_m="$(wc -l < "$SLOG" | tr -d ' ')"
  if [ "$v_m" = "$v_before" ] && [ "$s_m" = "$s_before" ]; then
    ok "MERGE_HEAD exempts commit-msg (0 hooks run, 0 log lines)"
  else
    fail "MERGE_HEAD ran observe hooks" "v:$v_before->$v_m s:$s_before->$s_m"
  fi
else
  fail "MERGE_HEAD exemption failed"
fi
rm -f "$R/.git/MERGE_HEAD"

# ---- 8. run_all.sh on clean range (with merge commit) and bad ranges ----
echo "=== 8. run_all.sh commit range checks ==="
BASE_SHA="$(git -C "$R" rev-parse HEAD)"
git -C "$R" checkout -q -b side
printf '# Side doc\n\nStatus: current\nArea: test\nCovers: unknown\n' > "$R/docs/side.md"
git -C "$R" add docs/side.md
git -C "$R" commit -q -m "docs: add side doc"
git -C "$R" checkout -q main
printf '# Main doc\n\nStatus: current\nArea: test\nCovers: unknown\n' > "$R/docs/main2.md"
git -C "$R" add docs/main2.md
git -C "$R" commit -q -m "docs: add main2 doc"
git -C "$R" merge -q --no-ff --no-edit -m "Merge branch 'side'" side

if (cd "$R" && bash tools/hooks/run_all.sh "$BASE_SHA..HEAD" >/dev/null 2>&1); then
  ok "run_all.sh passes clean range including 2-parent merge commit"
else
  fail "run_all.sh on clean range"
fi

# Bad 10-type in range (committed with --no-verify only in throwaway repo to seed CI history)
BAD_BASE="$(git -C "$R" rev-parse HEAD)"
printf 'clean\n' > "$R/docs/bad_type_ci.txt"
git -C "$R" add docs/bad_type_ci.txt
git -C "$R" -c core.hooksPath=/dev/null commit -q -m "wip: bypassed locally"
if (cd "$R" && bash tools/hooks/run_all.sh "$BAD_BASE" HEAD >/dev/null 2>&1); then
  fail "run_all.sh should fail range with legacy wip: subject"
else
  ok "run_all.sh refuses legacy wip: subject in range"
fi
git -C "$R" reset -q --hard "$BAD_BASE"

# Bad home path in range
printf 'bad /%s/%s/secret\n' Users alice > "$R/docs/bad_home_ci.txt"
git -C "$R" add docs/bad_home_ci.txt
git -C "$R" -c core.hooksPath=/dev/null commit -q -m "docs: bypassed home path"
if (cd "$R" && bash tools/hooks/run_all.sh "$BAD_BASE..HEAD" >/dev/null 2>&1); then
  fail "run_all.sh should fail range with home path"
else
  ok "run_all.sh refuses home path in range"
fi
git -C "$R" reset -q --hard "$BAD_BASE"

# ---- 9. E-07: pre-push hook checks (0 cargo) ----
echo "=== 9. E-07: pre-push hook checks (0 cargo) ==="
P="$TMP/push_repo"
mkdir -p "$P/.claude/skills/verify" "$P/tools/hooks" "$P/docs" "$P/std" "$P/runtime/os/macos" "$P/runtime/os/linux" "$P/runtime/os/windows" "$P/prototype/src" "$P/examples"
git -C "$P" init -q -b main
NOREPLY_EMAIL="$(printf '%s@%s.%s' tester users.noreply.github com)"
git -C "$P" config user.name "Test User"
git -C "$P" config user.email "$NOREPLY_EMAIL"

cp "$MAIN_REPO/.claude/skills/verify/rules.json" "$P/.claude/skills/verify/rules.json"
cp "$MAIN_REPO/.claude/skills/verify/verify.py" "$P/.claude/skills/verify/verify.py"
cp "$MAIN_REPO/tools/hooks/install.sh" "$P/tools/hooks/install.sh"
cp "$MAIN_REPO/tools/hooks/pre-push" "$P/tools/hooks/pre-push"
chmod +x "$P/tools/hooks/install.sh" "$P/tools/hooks/pre-push"
cat > "$P/tools/cheap_steps.sh" <<'EOF'
#!/usr/bin/env bash
echo "PASS  docs_lint (0s)"
echo "CHEAP: PASS"
exit 0
EOF
chmod +x "$P/tools/cheap_steps.sh"
printf 'scratch/\n' > "$P/.gitignore"
printf '// initial std\n' > "$P/std/io.cm"
printf '/* gate */\n' > "$P/tools/gate.sh"
printf '# Base\n\nStatus: current\nArea: test\nCovers: unknown\n' > "$P/docs/base.md"
git -C "$P" add -A
git -C "$P" commit -q -m "chore: initial verify base"
BASE_P="$(git -C "$P" rev-parse HEAD)"

(cd "$P" && bash tools/hooks/install.sh >/dev/null 2>&1) || fail "E-07 install.sh in push_repo"

# 9a. 11 seeded diffs (R01-R11) via verify.py select --base "$BASE_P" (0 cargo)
seed_select() {
  local row="$1" branch="$2" rel="$3" content="$4" want="$5"
  git -C "$P" checkout -q -b "$branch" "$BASE_P"
  mkdir -p "$P/$(dirname "$rel")"
  printf '%s\n' "$content" > "$P/$rel"
  git -C "$P" add "$rel"
  git -C "$P" -c core.hooksPath=/dev/null commit -q -m "test: seed $row"
  local got
  got="$(cd "$P" && python3 .claude/skills/verify/verify.py select --base "$BASE_P" --diff-range "${BASE_P}..HEAD" --json | python3 -c 'import json,sys; d=json.load(sys.stdin); print(",".join(r["id"] for r in d["rows"]))')"
  if [ "$got" = "$want" ]; then
    ok "E-07 select $row ($rel -> $got)"
  else
    fail "E-07 select $row ($rel)" "got='$got' want='$want'"
  fi
  git -C "$P" checkout -q main
}

seed_select "R01" "seed/r01" "docs/note.md" "Status: current" "R01"
seed_select "R02" "seed/r02" "runtime/os/macos/io.h" "int macos_io(void);" "R01,R02"
seed_select "R03" "seed/r03" "runtime/os/linux/io.h" "int linux_io(void);" "R01,R03"
seed_select "R04" "seed/r04" "runtime/os/windows/io.h" "int win_io(void);" "R01,R04"
seed_select "R05" "seed/r05" "runtime/os/cpu_x86.h" "int cpu_x86(void);" "R01,R05"
seed_select "R06" "seed/r06" "runtime/rt_chan.h" "int chan(void);" "R01,R06"
seed_select "R07" "seed/r07" "prototype/src/cgen.rs" "fn cgen() {}" "R01,R07"
seed_select "R08" "seed/r08" "prototype/src/checker.rs" "fn check() {}" "R01,R08"
seed_select "R09" "seed/r09" "examples/new_prog.cm" "fn main() {}" "R01,R09"
seed_select "R10" "seed/r10" "std/io.cm" "// modified std" "R01,R10"
seed_select "R11" "seed/r11" "tools/gate.sh" "#!/bin/sh" "R01,R11"

# 9b. Full pre-push run on R01 (docs-only, 0 cargo)
R01_SHA="$(git -C "$P" rev-parse seed/r01)"
PLOG="$P/.git/caiman/pre-push.log"
rm -f "$PLOG"
if out="$(cd "$P" && printf 'refs/heads/seed/r01 %s refs/heads/seed/r01 %s\n' "$R01_SHA" "0000000000000000000000000000000000000000" | bash .git/hooks/pre-push origin /tmp/caiman-lang/caiman.git 2>&1)" \
  && printf '%s\n' "$out" | grep -q 'Verified: verify' \
  && [ -f "$PLOG" ] && grep -q $'\tpre-push\tobserve\tpass\t' "$PLOG"; then
  ok "E-07 pre-push R01 docs-only run passes, prints trailer, and logs"
else
  fail "E-07 pre-push R01 docs-only run" "$out"
fi

# 9c. Full pre-push refusal on R11 (tools/gate.sh)
R11_SHA="$(git -C "$P" rev-parse seed/r11)"
if out="$(cd "$P" && printf 'refs/heads/seed/r11 %s refs/heads/seed/r11 %s\n' "$R11_SHA" "0000000000000000000000000000000000000000" | bash .git/hooks/pre-push origin /tmp/local-mirror 2>&1)"; then
  fail "E-07 pre-push R11 refusal" "unexpectedly exited 0"
elif printf '%s\n' "$out" | grep -q 'needs its own goal'; then
  ok "E-07 pre-push refuses R11 with 'needs its own goal'"
else
  fail "E-07 pre-push R11 refusal output" "$out"
fi

# 9d. Non-noreply email guard on public remote vs non-public remote
git -C "$P" checkout -q -b seed/bad-email "$BASE_P"
BAD_EMAIL="$(printf '%s@%s.%s' dev example com)"
printf 'docs update\n' > "$P/docs/email_test.md"
git -C "$P" add docs/email_test.md
git -C "$P" -c user.email="$BAD_EMAIL" -c core.hooksPath=/dev/null commit -q -m "docs: non-noreply email test"
BAD_EMAIL_SHA="$(git -C "$P" rev-parse HEAD)"
git -C "$P" checkout -q main

if out="$(cd "$P" && printf 'refs/heads/seed/bad-email %s refs/heads/seed/bad-email %s\n' "$BAD_EMAIL_SHA" "0000000000000000000000000000000000000000" | bash .git/hooks/pre-push origin /tmp/caiman-lang/caiman.git 2>&1)"; then
  fail "E-07 pre-push non-noreply email on public remote" "unexpectedly exited 0"
elif printf '%s\n' "$out" | grep -q 'non-noreply email'; then
  ok "E-07 pre-push refuses non-noreply email on public remote (caiman-lang/caiman)"
else
  fail "E-07 pre-push non-noreply email output" "$out"
fi

if out="$(cd "$P" && printf 'refs/heads/seed/bad-email %s refs/heads/seed/bad-email %s\n' "$BAD_EMAIL_SHA" "0000000000000000000000000000000000000000" | bash .git/hooks/pre-push origin /tmp/private-mirror.git 2>&1)"; then
  ok "E-07 pre-push allows non-noreply email on non-public remote"
else
  fail "E-07 pre-push on non-public remote" "$out"
fi

# 9e. Delete-ref skip
if (cd "$P" && printf 'refs/heads/old 0000000000000000000000000000000000000000 refs/heads/old %s\n' "$BASE_P" | bash .git/hooks/pre-push origin /tmp/caiman-lang/caiman.git >/dev/null 2>&1); then
  ok "E-07 pre-push skips deleted refs (all-zero local_sha)"
else
  fail "E-07 pre-push delete-ref skip"
fi

# 9f. Base-rule invariant: editing working-tree rules.json gives byte-identical output
R10_SHA="$(git -C "$P" rev-parse seed/r10)"
before_sel="$(cd "$P" && python3 .claude/skills/verify/verify.py select --base "$BASE_P" --diff-range "${BASE_P}..${R10_SHA}" --json)"
before_push="$(cd "$P" && printf 'refs/heads/seed/r01 %s refs/heads/seed/r01 %s\n' "$R01_SHA" "0000000000000000000000000000000000000000" | bash .git/hooks/pre-push origin /tmp/local-mirror 2>&1)"
cp "$P/.claude/skills/verify/rules.json" "$TMP/rules.orig.json"
python3 -c 'import sys; p=sys.argv[1]; s=open(p).read().replace("std/**", "std-mutated/**"); open(p,"w").write(s)' "$P/.claude/skills/verify/rules.json"
after_sel="$(cd "$P" && python3 .claude/skills/verify/verify.py select --base "$BASE_P" --diff-range "${BASE_P}..${R10_SHA}" --json)"
after_push="$(cd "$P" && printf 'refs/heads/seed/r01 %s refs/heads/seed/r01 %s\n' "$R01_SHA" "0000000000000000000000000000000000000000" | bash .git/hooks/pre-push origin /tmp/local-mirror 2>&1)"
cp "$TMP/rules.orig.json" "$P/.claude/skills/verify/rules.json"
if [ "$before_sel" = "$after_sel" ] && [ "$before_push" = "$after_push" ]; then
  ok "E-07 base-rule invariant: working-tree rules.json edit yields byte-identical output"
else
  fail "E-07 base-rule invariant"
fi

# 9g. 20 control commits from lanes/done/804-HANDOFF.md checked via verify.py select (0 cargo)
if python3 - "$MAIN_REPO" <<'PY'
import json, subprocess, sys
repo = sys.argv[1]
commits = [
    ("C01", "7eba1a62a4d9", ["R01", "R03"]),
    ("C02", "b6ad2d61fb3b", ["R01", "R03", "R05", "R06"]),
    ("C03", "6dcb2897bed8", ["R01", "R06"]),
    ("C04", "2836946e5b1d", ["R01", "R06", "R07"]),
    ("C05", "a6bde0914613", ["R01", "R06", "R09"]),
    ("C06", "4fa097e28426", ["R01", "R07"]),
    ("C07", "cec1ead94508", ["R01", "R07"]),
    ("C08", "12301873387d", ["R01", "R08"]),
    ("C09", "fafc340ab424", ["R01", "R08"]),
    ("C10", "51dd965dd94c", ["R01", "R08"]),
    ("C11", "f063c0a9195e", ["R01", "R09"]),
    ("C12", "a85745960f4c", ["R01", "R09"]),
    ("C13", "0eed95aee4ef", ["R01", "R08", "R09"]),
    ("C14", "5081fbc309ed", ["R01", "R07", "R09"]),
    ("C15", "7d3248fb0f93", ["R01", "R10"]),
    ("C16", "1e0b39fdc1bd", ["R01", "R09", "R10"]),
    ("C17", "d8519a62507c", ["R01", "R11"]),
    ("C18", "a1cb115471b8", ["R01"]),
    ("C19", "97f4c8ed6ea0", ["R01"]),
    ("C20", "26c6a7f37977", ["R01"]),
]
for cid, sha, want in commits:
    p = subprocess.run(
        ["python3", ".claude/skills/verify/verify.py", "select", "--base", "HEAD", "--commit", sha, "--json"],
        cwd=repo, capture_output=True, text=True, check=True,
    )
    data = json.loads(p.stdout)
    got = [r["id"] for r in data["rows"]]
    if got != want:
        print(f"MISMATCH {cid} {sha}: got={got} want={want}", file=sys.stderr)
        sys.exit(1)
    if cid == "C17" and not any(r.get("refuse") for r in data["rows"]):
        print("C17 missing R11 refuse flag", file=sys.stderr)
        sys.exit(1)
PY
then
  ok "E-07 20 control commits from 804-HANDOFF.md match verify.py select 20/20 (0 cargo)"
else
  fail "E-07 804-HANDOFF 20 control commits select"
fi

echo "=== Summary: PASS=$PASS FAIL=$FAIL ==="
[ "$FAIL" -eq 0 ]
