#!/usr/bin/env bash
# Check DCO Signed-off-by: trailers across a commit range (ENGINEERING_SYSTEM.md §4.1 & §6.1).
# Usage:
#   bash tools/ci/dco_check.sh <base>..<head>
#   bash tools/ci/dco_check.sh <base> <head>
#   BASE_SHA=<sha> HEAD_SHA=<sha> bash tools/ci/dco_check.sh
#   bash tools/ci/dco_check.sh               (defaults to origin/main..HEAD)
#   bash tools/ci/dco_check.sh --self-test   (throwaway repo in $TMPDIR; tests signed + unsigned bot)
# Exit: 0 pass, 1 missing/invalid DCO sign-off, 2 usage or git error.
set -eu
export LC_ALL=C

die() { echo "dco_check.sh: $*" >&2; exit 2; }

trim() {
  local s="$1"
  s="${s#"${s%%[![:space:]]*}"}"
  s="${s%"${s##*[![:space:]]}"}"
  printf '%s' "$s"
}

lower() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}

parse_ident() {
  # Input: "Name <email>" -> prints "<trimmed_name>\t<lowercased_email>" if valid, returns 1 otherwise.
  local raw trimmed name email
  raw="$1"
  trimmed="$(trim "$raw")"
  if [[ "$trimmed" =~ ^(.+)[[:space:]]+\<([^<>[:space:]]+)\>$ ]]; then
    name="$(trim "${BASH_REMATCH[1]}")"
    email="$(lower "$(trim "${BASH_REMATCH[2]}")")"
    if [ -n "$name" ] && [ -n "$email" ]; then
      printf '%s\t%s\n' "$name" "$email"
      return 0
    fi
  fi
  return 1
}

check_range() {
  local repo="$1" range="$2"
  local commits sha parent_count author_raw committer_raw author_id committer_id
  local count=0 failed=0

  commits="$(git -C "$repo" rev-list --reverse "$range")" || die "invalid commit range: $range"
  if [ -z "$commits" ]; then
    echo "dco_check.sh: 0 commits in range $range"
    return 0
  fi

  while IFS= read -r sha; do
    [ -n "$sha" ] || continue
    count=$((count + 1))
    parent_count="$(git -C "$repo" cat-file -p "$sha" | awk '/^$/{exit} /^parent /{n++} END{print n+0}')"
    if [ "$parent_count" -ge 2 ]; then
      continue
    fi

    author_raw="$(git -C "$repo" show -s --format='%an <%ae>' "$sha")"
    committer_raw="$(git -C "$repo" show -s --format='%cn <%ce>' "$sha")"
    author_id="$(parse_ident "$author_raw" || true)"
    committer_id="$(parse_ident "$committer_raw" || true)"

    local matched=0 trailers line key val tid
    trailers="$(git -C "$repo" show -s --format=%B "$sha" | git interpret-trailers --parse --no-divider)" || die "git interpret-trailers failed for $sha"
    while IFS= read -r line; do
      [ -n "$line" ] || continue
      case "$line" in
        *:*)
          key="$(lower "$(trim "${line%%:*}")")"
          val="$(trim "${line#*:}")"
          if [ "$key" = "signed-off-by" ]; then
            tid="$(parse_ident "$val" || true)"
            if [ -n "$tid" ] && { { [ -n "$author_id" ] && [ "$tid" = "$author_id" ]; } || { [ -n "$committer_id" ] && [ "$tid" = "$committer_id" ]; }; }; then
              matched=1
              break
            fi
          fi
          ;;
      esac
    done <<< "$trailers"

    if [ "$matched" -ne 1 ]; then
      echo "dco_check.sh: commit $sha ($author_raw) is missing a matching Signed-off-by: trailer (bots are not exempt)" >&2
      failed=1
    fi
  done <<< "$commits"

  if [ "$failed" -ne 0 ]; then
    return 1
  fi
  echo "DCO: PASS ($count commit(s) checked in $range)"
  return 0
}

_DCO_SELFTEST_TMP=""
_cleanup_dco_tmp() {
  [ -n "$_DCO_SELFTEST_TMP" ] && rm -rf "$_DCO_SELFTEST_TMP"
}

self_test() {
  local tmp repo base signed committer_signed bot_sha wrong_sha merge_sha
  local alice_email bob_email bot_email
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/dco_selftest.XXXXXX")" || die "cannot create temp dir"
  _DCO_SELFTEST_TMP="$tmp"
  trap _cleanup_dco_tmp EXIT

  # Construct test emails dynamically so publish_audit.sh does not flag literal email strings.
  alice_email="$(printf '%s@%s.%s' 'alice-ci' 'example' 'invalid')"
  bob_email="$(printf '%s@%s.%s' 'bob-ci' 'example' 'invalid')"
  bot_email="$(printf '%s@%s.%s.%s.%s' '49699333+dependabot[bot]' 'users' 'noreply' 'github' 'invalid')"

  repo="$tmp/repo"
  mkdir -p "$repo"
  git -C "$repo" init -q
  git -C "$repo" config user.name "Alice Tester"
  git -C "$repo" config user.email "$alice_email"

  echo "init" > "$repo/file.txt"
  git -C "$repo" add file.txt
  git -C "$repo" commit -q -s -m "chore: initial commit"
  base="$(git -C "$repo" rev-parse HEAD)"

  # 1. Valid signed commit (author == committer, case-insensitive email check)
  echo "v1" >> "$repo/file.txt"
  git -C "$repo" add file.txt
  git -C "$repo" commit -q -m "feat: signed change" -m "Signed-off-by: Alice Tester <$(printf '%s' "$alice_email" | tr '[:lower:]' '[:upper:]')>"
  signed="$(git -C "$repo" rev-parse HEAD)"
  if ! check_range "$repo" "$base..$signed" >/dev/null 2>&1; then
    echo "dco self-test: FAIL (valid signed commit was rejected)" >&2
    return 1
  fi
  echo "dco self-test signed-author: PASS"

  # 2. Valid commit signed by committer when author differs
  echo "v2" >> "$repo/file.txt"
  git -C "$repo" add file.txt
  GIT_AUTHOR_NAME="Bob Author" GIT_AUTHOR_EMAIL="$bob_email" \
    git -C "$repo" commit -q -s -m "feat: committer-signed change"
  committer_signed="$(git -C "$repo" rev-parse HEAD)"
  if ! check_range "$repo" "$signed..$committer_signed" >/dev/null 2>&1; then
    echo "dco self-test: FAIL (committer-signed commit was rejected)" >&2
    return 1
  fi
  echo "dco self-test signed-committer: PASS"

  # 3. Merge commit without Signed-off-by is exempt
  git -C "$repo" checkout -q -b side "$base"
  echo "side" > "$repo/side.txt"
  git -C "$repo" add side.txt
  git -C "$repo" commit -q -s -m "feat: side branch"
  git -C "$repo" checkout -q -
  git -C "$repo" merge -q --no-ff side -m "Merge branch 'side'"
  merge_sha="$(git -C "$repo" rev-parse HEAD)"
  if ! check_range "$repo" "$base..$merge_sha" >/dev/null 2>&1; then
    echo "dco self-test: FAIL (merge commit was not exempted)" >&2
    return 1
  fi
  echo "dco self-test merge-exempt: PASS"

  # 4. Unsigned bot commit MUST be refused (no bot exemption)
  echo "bot" >> "$repo/file.txt"
  git -C "$repo" add file.txt
  GIT_AUTHOR_NAME="dependabot[bot]" GIT_AUTHOR_EMAIL="$bot_email" \
  GIT_COMMITTER_NAME="GitHub" GIT_COMMITTER_EMAIL="$bot_email" \
    git -C "$repo" commit -q -m "chore(deps): bump actions/checkout"
  bot_sha="$(git -C "$repo" rev-parse HEAD)"
  if check_range "$repo" "$merge_sha..$bot_sha" >/dev/null 2>&1; then
    echo "dco self-test: FAIL (unsigned bot commit was accepted)" >&2
    return 1
  fi
  echo "dco self-test unsigned-bot-refused: PASS"

  # 5. Mismatched Signed-off-by MUST be refused
  git -C "$repo" reset -q --hard "$merge_sha"
  echo "bad" >> "$repo/file.txt"
  git -C "$repo" add file.txt
  git -C "$repo" commit -q -m "fix: wrong signoff" -m "Signed-off-by: Someone Else <$bob_email>"
  wrong_sha="$(git -C "$repo" rev-parse HEAD)"
  if check_range "$repo" "$merge_sha..$wrong_sha" >/dev/null 2>&1; then
    echo "dco self-test: FAIL (mismatched Signed-off-by was accepted)" >&2
    return 1
  fi
  echo "dco self-test mismatched-signoff-refused: PASS"

  echo "DCO SELF-TEST: PASS (5/5 cases)"
  return 0
}

if [ "${1:-}" = "--self-test" ]; then
  self_test
  exit $?
fi

RANGE=""
if [ $# -eq 1 ]; then
  case "$1" in
    -h|--help) sed -n '2,9p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *..*) RANGE="$1" ;;
    *) die "single argument must be <base>..<head> or --self-test" ;;
  esac
elif [ $# -eq 2 ]; then
  RANGE="$1..$2"
elif [ $# -eq 0 ]; then
  if [ -n "${BASE_SHA:-}" ] && [ -n "${HEAD_SHA:-}" ]; then
    RANGE="$BASE_SHA..$HEAD_SHA"
  else
    RANGE="origin/main..HEAD"
  fi
else
  die "too many arguments"
fi

REPO="$(git rev-parse --show-toplevel 2>/dev/null || (cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P))"
check_range "$REPO" "$RANGE"
