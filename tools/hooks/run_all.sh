#!/usr/bin/env bash
# CI runner for pre-commit and commit-msg checks over a commit range (ENGINEERING_SYSTEM.md section 3.5).
# Usage:
#   tools/hooks/run_all.sh <base>..<head>
#   tools/hooks/run_all.sh <base> <head>
set -eu
export LC_ALL=C

die() { echo "run_all.sh: $*" >&2; exit 2; }

if [ $# -eq 1 ]; then
  RANGE="$1"
elif [ $# -eq 2 ]; then
  RANGE="$1..$2"
else
  die "usage: run_all.sh <base>..<head> | run_all.sh <base> <head>"
fi

REPO="$(git rev-parse --show-toplevel 2>/dev/null || (cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P))"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
TOOLS_DIR="$(cd "$HERE/.." && pwd -P)"

COMMITS="$(git -C "$REPO" rev-list --reverse "$RANGE")" || die "invalid commit range: $RANGE"
if [ -z "$COMMITS" ]; then
  echo "run_all.sh: 0 commits in range $RANGE"
  exit 0
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/caiman-run-all.XXXXXX")" || die "cannot make temp dir"
trap 'rm -rf "$TMP"' EXIT

count=0
failed=0
while IFS= read -r sha; do
  [ -n "$sha" ] || continue
  count=$((count + 1))
  parent_count="$(git -C "$REPO" cat-file -p "$sha" | awk '/^$/{exit} /^parent /{n++} END{print n+0}')"

  # 1. commit-msg checks (exempt merge commits with >= 2 parents)
  if [ "$parent_count" -lt 2 ]; then
    msg_file="$TMP/msg_$sha"
    git -C "$REPO" show -s --format=%B "$sha" > "$msg_file"
    shopt -s nullglob
    for hook in "$HERE/commit-msg.d"/*; do
      if [ -f "$hook" ] && [ -x "$hook" ]; then
        if ! "$hook" "$msg_file"; then
          echo "run_all.sh: commit $sha failed $(basename "$hook")" >&2
          failed=1
          break
        fi
      fi
    done
  fi

  # 2. pre-commit checks on the commit's changed ACMR blobs
  commit_dir="$TMP/tree_$sha"
  rm -rf "$commit_dir"
  mkdir -p "$commit_dir"
  if ! python3 - "$REPO" "$TOOLS_DIR" "$sha" "$parent_count" "$commit_dir" "$TMP/plat_$sha" "$TMP/has_files_$sha" <<'PY'
import os, re, subprocess, sys

repo, tools_dir, sha, parent_count, out_dir, plat_dir, has_files_flag = (
    sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), sys.argv[5], sys.argv[6], sys.argv[7]
)
if parent_count >= 2:
    cmd = ["git", "-C", repo, "diff-tree", "-c", "--no-commit-id", "-r", "--raw", "-z", "--diff-filter=ACMR", sha]
elif parent_count == 0:
    cmd = ["git", "-C", repo, "diff-tree", "--root", "--no-commit-id", "-r", "--raw", "-z", "--diff-filter=ACMR", sha]
else:
    cmd = ["git", "-C", repo, "diff-tree", "--no-commit-id", "-r", "--raw", "-z", "--diff-filter=ACMR", sha]

raw = subprocess.check_output(cmd)
toks = raw.split(b"\0")
entries = []
i = 0
while i < len(toks) and toks[i]:
    meta = toks[i].decode("ascii", "replace").lstrip(":").split()
    if len(meta) < 5 or i + 1 >= len(toks):
        sys.exit(2)
    entries.append((meta[1], meta[3], toks[i + 1].decode("utf-8", "surrogateescape")))
    i += 2

if not entries:
    sys.exit(0)

blobs = [e for e in entries if e[0] not in ("120000", "160000") and set(e[1]) != {"0"}]
data_by_sha = {}
if blobs:
    inp = "".join(f"{e[1]}\n" for e in blobs).encode("ascii")
    p = subprocess.run(["git", "-C", repo, "cat-file", "--batch"], input=inp, stdout=subprocess.PIPE, check=True)
    buf, pos = p.stdout, 0
    for _, bsha, _ in blobs:
        nl = buf.index(b"\n", pos)
        hdr = buf[pos:nl].split()
        if len(hdr) != 3 or hdr[1] != b"blob":
            sys.exit(2)
        sz = int(hdr[2])
        data_by_sha[bsha] = buf[nl + 1:nl + 1 + sz]
        pos = nl + 1 + sz + 1

for mode, bsha, rel in entries:
    if mode == "160000":
        continue
    dst = os.path.join(out_dir, rel)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    if mode == "120000":
        tgt = subprocess.check_output(["git", "-C", repo, "cat-file", "blob", bsha])
        with open(dst, "wb") as fh:
            fh.write(tgt)
    else:
        with open(dst, "wb") as fh:
            fh.write(data_by_sha.get(bsha, b""))

open(has_files_flag, "w").close()

md_entries = [(m, s, p) for m, s, p in entries if p.endswith(".md") and m not in ("120000", "160000")]
if md_entries:
    sys.path.insert(0, tools_dir)
    import docs_check, docs_lint
    md_entries = [(m, s, p) for m, s, p in md_entries if not p.startswith(docs_check.EXCLUDED_PREFIXES) and p != docs_check.DOCS_MAP]

if md_entries:

    def read_commit_or_repo(rel):
        p = subprocess.run(["git", "-C", repo, "cat-file", "blob", f"{sha}:{rel}"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if p.returncode == 0:
            return p.stdout.decode("utf-8", "replace")
        full = os.path.join(repo, rel)
        if os.path.isfile(full):
            with open(full, encoding="utf-8", errors="replace") as fh:
                return fh.read()
        return ""

    dm_text = read_commit_or_repo("DOCS_MAP.md")
    gen = set()
    sec = None
    for ln in dm_text.splitlines():
        if ln.startswith("## "):
            sec = ln[3:].strip()
        m_row = re.match(r"\| `([^`]+)` \| .*? \| (.*?) \| .* \|$", ln)
        if m_row and sec == "GENERATED":
            gen.add(m_row.group(1))

    commit_paths = {p for _, _, p in entries}
    problems = []
    for _, bsha, rel in md_entries:
        text = data_by_sha.get(bsha, b"").decode("utf-8", "replace")
        for pr in docs_lint.lint_text(rel, text, repo, gen):
            if pr.startswith(f"{rel}: successor ") and pr.endswith(" does not exist"):
                tok = pr[len(f"{rel}: successor "):-len(" does not exist")]
                if tok in commit_paths or subprocess.run(["git", "-C", repo, "cat-file", "-e", f"{sha}:{tok}"], stderr=subprocess.DEVNULL).returncode == 0:
                    continue
            if pr.startswith(f"{rel}: generator ") and pr.endswith(" does not exist"):
                tok = pr[len(f"{rel}: generator "):-len(" does not exist")]
                if tok in commit_paths or subprocess.run(["git", "-C", repo, "cat-file", "-e", f"{sha}:{tok}"], stderr=subprocess.DEVNULL).returncode == 0:
                    continue
            problems.append(pr)
    if problems:
        for pr in problems:
            print("docs_lint: " + pr, file=sys.stderr)
        sys.exit(1)

plat_entries = [(m, s, p) for m, s, p in entries if (p.startswith("runtime/") or p.startswith("prototype/src/")) and m not in ("120000", "160000")]
if plat_entries:
    os.makedirs(os.path.join(plat_dir, "runtime"), exist_ok=True)
    os.makedirs(os.path.join(plat_dir, "prototype", "src"), exist_ok=True)
    os.makedirs(os.path.join(plat_dir, "tools"), exist_ok=True)
    exc = subprocess.run(["git", "-C", repo, "cat-file", "blob", f"{sha}:tools/platform_exceptions.txt"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if exc.returncode == 0:
        with open(os.path.join(plat_dir, "tools", "platform_exceptions.txt"), "wb") as fh:
            fh.write(exc.stdout)
    elif os.path.isfile(os.path.join(repo, "tools", "platform_exceptions.txt")):
        with open(os.path.join(repo, "tools", "platform_exceptions.txt"), "rb") as src, open(os.path.join(plat_dir, "tools", "platform_exceptions.txt"), "wb") as dst:
            dst.write(src.read())
    for _, bsha, p in plat_entries:
        if (p.startswith("runtime/") and "/" not in p[len("runtime/"):] and (p.endswith(".h") or p.endswith(".c"))) or p == "prototype/src/cgen.rs":
            with open(os.path.join(plat_dir, p), "wb") as fh:
                fh.write(data_by_sha.get(bsha, b""))
    rc = subprocess.run([sys.executable, os.path.join(tools_dir, "check_platform.py"), "--root", plat_dir]).returncode
    if rc != 0:
        sys.exit(rc)
PY
  then
    echo "run_all.sh: commit $sha failed docs_lint or check_platform" >&2
    failed=1
  fi

  if [ -e "$TMP/has_files_$sha" ]; then
    rm -f "$TMP/has_files_$sha"
    if ! bash "$TOOLS_DIR/publish_audit.sh" --tree "$commit_dir" --no-gitleaks; then
      echo "run_all.sh: commit $sha failed publish_audit" >&2
      failed=1
    fi
  fi
done <<< "$COMMITS"

echo "run_all.sh: checked $count commit(s) in $RANGE"
exit $failed
