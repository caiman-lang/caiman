#!/usr/bin/env bash
# Publication audit (V1_ROADMAP gate 5, DECISIONS 68.4; PUBLIC_LAUNCH section 2.2). Read-only; one line per finding.
# Exit 0 = nothing to remove; exit 1 = the findings listed must be removed, reviewed or allowlisted; exit 2 = usage or setup error.
# Usage:
#   tools/publish_audit.sh                 scan the tracked files of this checkout (git ls-files)
#   tools/publish_audit.sh --tree DIR      scan every file under DIR (an exported tree, for example a git archive export)
#   tools/publish_audit.sh --staged        scan only the staged blobs of the git index (no gitleaks)
#   tools/publish_audit.sh --self-test     build 9 seeded trees and 3 control trees and check the audit on each; --keep DIR keeps the trees in DIR
#   --commits      tracked mode only: also list the distinct commit author names and emails
#   --strict       a skipped TERMS or GITLEAKS step becomes a failure (the cut procedure uses it; CI does not)
#   --allow FILE   use FILE as the allowlist (default: publish_audit.allow next to this script)
#   --large FILE   use FILE as the large-file list (default: publish_audit.large next to this script)
#   --no-gitleaks  do not run the gitleaks step
# Classes: EMAIL, IPV4, HOST (home-directory paths and private host-name suffixes), KEY, TERMS (private terms), PATH (path names), LARGE.
# The script, its allowlist and its lists are scanned like any other file. Paths are printed relative to the scan root in both modes.
# PUBLISH_AUDIT_TERMS names a private file of fixed strings, one per line, matched without regard to case; blank lines and lines
#   starting with # are ignored. That file is never tracked. Unset: the script prints "TERMS: skipped". A TERMS finding prints the
#   file and the line number only; a PATH finding for a term prints the path with the term replaced by [term].
# Allowlist: one extended regex per line, matched against "file:line:text" of the EMAIL, IPV4, HOST and KEY findings; blank lines
#   and lines starting with # are ignored. TERMS, PATH and LARGE findings are never allowlisted.
# Large-file list: "path ceiling_bytes reason" per line. A file over 1048576 bytes that is not listed, or a listed file over its
#   ceiling, is a LARGE finding.
# Gitleaks: with --tree, when gitleaks is installed at the pinned version below, runs "gitleaks dir" with tools/gitleaks.toml.
set -u
export LC_ALL=C
GITLEAKS_PIN="8.30.1"   # the pinned gitleaks version (Homebrew bottle on the Mac, 2026-11-29); sha256 of the binary in docs/PUBLISH_AUDIT.md
LIMIT=1048576
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SELF="$HERE/$(basename "${BASH_SOURCE[0]}")"
ALLOW="$HERE/publish_audit.allow"
LARGE="$HERE/publish_audit.large"
MODE=tracked TREE="" COMMITS=0 SELFTEST=0 KEEP="" STRICT=0 NOGL=0
die() { echo "publish_audit.sh: $1" >&2; exit 2; }
abspath() { case "$1" in /*) printf '%s\n' "$1" ;; *) printf '%s\n' "$PWD/$1" ;; esac; }
while [ $# -gt 0 ]; do
  case "$1" in
    --tree) shift; [ -n "${1:-}" ] && [ -d "$1" ] || die "--tree needs a directory"; [ "$MODE" = staged ] && die "cannot combine --tree and --staged"; TREE="$1"; MODE=tree ;;
    --staged) [ "$MODE" = tree ] && die "cannot combine --tree and --staged"; MODE=staged ;;
    --commits) COMMITS=1 ;;
    --self-test) SELFTEST=1 ;;
    --keep) shift; [ -n "${1:-}" ] || die "--keep needs a directory"; KEEP="$(abspath "$1")" ;;
    --allow) shift; [ -n "${1:-}" ] || die "--allow needs a file"; ALLOW="$(abspath "$1")" ;;
    --large) shift; [ -n "${1:-}" ] || die "--large needs a file"; LARGE="$(abspath "$1")" ;;
    --strict) STRICT=1 ;;
    --no-gitleaks) NOGL=1 ;;
    -h|--help) sed -n '2,23p' "$SELF"; exit 0 ;;
    *) die "unknown option $1" ;;
  esac
  shift
done
TERMS_FILE=""
[ -n "${PUBLISH_AUDIT_TERMS:-}" ] && TERMS_FILE="$(abspath "$PUBLISH_AUDIT_TERMS")"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/publish_audit.XXXXXX")" || die "cannot make a temporary directory"
trap 'rm -rf "$TMP"' EXIT

# ---- self-test: every seed is assembled at run time, so this file holds no string that one of its own classes matches ----
self_test() {
  local root pass=0 cpass=0 n=0
  if [ -n "$KEEP" ]; then root="$KEEP"; else root="$TMP/selftest"; fi
  mkdir -p "$root" || die "cannot make $root"
  : > "$root/empty"
  printf '%s\n' '# made-up words for the self-test' '' 'zorblatt' 'quixomber' > "$root/terms.txt"
  new_case() { mkdir -p "$root/$1/docs" && printf 'A clean line of text.\n' > "$root/$1/docs/readme.txt"; }
  run_case() { # kind(seed|control) name class-or-NONE [large-list]
    local kind="$1" name="$2" want="$3" large="${4:-$root/empty}" out rc got exp="COUNTS:" c total=1 wantrc=1
    [ "$want" = NONE ] && { total=0; wantrc=0; }
    for c in EMAIL IPV4 HOST KEY TERMS PATH LARGE; do
      if [ "$c" = "$want" ]; then exp="$exp $c=1"; else exp="$exp $c=0"; fi
    done
    exp="$exp TOTAL=$total"
    out="$(PUBLISH_AUDIT_TERMS="$root/terms.txt" bash "$SELF" --tree "$root/$name" --allow "$root/empty" --large "$large" --no-gitleaks 2>&1)"
    rc=$?
    got="$(printf '%s\n' "$out" | grep '^COUNTS: ')"
    if [ "$rc" -eq "$wantrc" ] && [ "$got" = "$exp" ]; then
      echo "SELFTEST $kind $name: PASS (exit $rc; $got)"
      if [ "$kind" = seed ]; then pass=$((pass + 1)); else cpass=$((cpass + 1)); fi
    else
      echo "SELFTEST $kind $name: FAIL (exit $rc, wanted $wantrc; got '$got', wanted '$exp')"
    fi
  }
  new_case 1_email;      printf 'write to %s@%s.%s today\n' builder example org > "$root/1_email/docs/a.txt"
  new_case 2_ipv4;       printf 'the host is at %s.%s.%s.%s\n' 10 20 30 40 > "$root/2_ipv4/docs/a.txt"
  new_case 3_host;       printf 'connect to db%sinternal first\n' . > "$root/3_host/docs/a.txt"
  new_case 4_linux_home; printf 'see /%s/%s/notes\n' home builder > "$root/4_linux_home/docs/a.txt"
  new_case 5_macos_home; printf 'see /%s/%s/notes\n' Users builder > "$root/5_macos_home/docs/a.txt"
  new_case 6_key;        printf 'id %s%s\n' AKIA Q7Q7Q7Q7Q7Q7Q7Q7 > "$root/6_key/docs/a.txt"
  new_case 7_term_file;  printf 'about the %s%s plan\n' ZORB latt > "$root/7_term_file/docs/a.txt"
  new_case 8_term_path;  printf 'A second clean line.\n' > "$root/8_term_path/docs/quixomber_notes.txt"
  new_case 9_large;      head -c $((LIMIT + 1)) /dev/zero > "$root/9_large/docs/blob.dat"
  run_case seed 1_email EMAIL
  run_case seed 2_ipv4 IPV4
  run_case seed 3_host HOST
  run_case seed 4_linux_home HOST
  run_case seed 5_macos_home HOST
  run_case seed 6_key KEY
  run_case seed 7_term_file TERMS
  run_case seed 8_term_path PATH
  run_case seed 9_large LARGE
  # controls: a clean tree with a loopback address and a file of exactly the limit; a listed file at its ceiling; a listed file over it
  new_case c1_clean; printf 'bind to 127.0.0.1 or 0.0.0.0\n' > "$root/c1_clean/docs/a.txt"
  head -c "$LIMIT" /dev/zero > "$root/c1_clean/docs/blob.dat"
  new_case c2_listed; head -c $((LIMIT + 1)) /dev/zero > "$root/c2_listed/docs/blob.dat"
  printf '# path ceiling reason\ndocs/blob.dat %s a listed file at its ceiling\n' $((LIMIT + 1)) > "$root/large_at"
  new_case c3_over; head -c $((LIMIT + 1)) /dev/zero > "$root/c3_over/docs/blob.dat"
  printf 'docs/blob.dat %s a listed file one byte over its ceiling\n' "$LIMIT" > "$root/large_over"
  run_case control c1_clean NONE
  run_case control c2_listed NONE "$root/large_at"
  run_case control c3_over LARGE "$root/large_over"
  [ -n "$KEEP" ] && echo "SELFTEST: the trees are kept in $root"
  if [ "$pass" -eq 9 ] && [ "$cpass" -eq 3 ]; then echo "SELFTEST: 9/9 PASS (controls 3/3)"; return 0; fi
  echo "SELFTEST: $pass/9 FAIL (controls $cpass/3)"; return 1
}
if [ "$SELFTEST" -eq 1 ]; then self_test; exit $?; fi

# ---- the list of paths ----
if [ "$MODE" = tree ]; then
  cd "$TREE" || die "cannot enter $TREE"
  find . -name .git -prune -o \( -type f -o -type l \) -print | sed 's|^\./||' | sort > "$TMP/paths"
elif [ "$MODE" = staged ]; then
  TOP="$(git rev-parse --show-toplevel 2>/dev/null)" || die "not a git checkout (use --tree DIR)"
  STAGED_DIR="$TMP/staged"
  mkdir -p "$STAGED_DIR" || die "cannot make staged directory"
  python3 - "$TOP" "$STAGED_DIR" "$TMP/paths" <<'PY' || die "cannot read staged index"
import os, subprocess, sys

top, out_dir, paths_file = sys.argv[1], sys.argv[2], sys.argv[3]
raw = subprocess.check_output(
    ["git", "-C", top, "diff", "--cached", "--raw", "-z", "--diff-filter=ACMR"]
)
toks = raw.split(b"\0")
entries = []
i = 0
while i < len(toks) and toks[i]:
    meta = toks[i].decode("ascii", "replace").lstrip(":").split()
    if len(meta) < 5 or i + 1 >= len(toks):
        sys.exit(2)
    new_mode, new_sha, path = meta[1], meta[3], toks[i + 1].decode("utf-8", "surrogateescape")
    entries.append((new_mode, new_sha, path))
    i += 2

blobs = [e for e in entries if e[0] not in ("120000", "160000") and set(e[1]) != {"0"}]
data_by_sha = {}
if blobs:
    inp = "".join(f"{e[1]}\n" for e in blobs).encode("ascii")
    p = subprocess.run(["git", "-C", top, "cat-file", "--batch"], input=inp, stdout=subprocess.PIPE, check=True)
    buf, pos = p.stdout, 0
    for _, sha, _ in blobs:
        nl = buf.index(b"\n", pos)
        hdr = buf[pos:nl].split()
        if len(hdr) != 3 or hdr[1] != b"blob":
            sys.exit(2)
        sz = int(hdr[2])
        data_by_sha[sha] = buf[nl + 1:nl + 1 + sz]
        pos = nl + 1 + sz + 1

paths = []
for mode, sha, rel in entries:
    if mode == "160000":
        continue
    paths.append(rel)
    dst = os.path.join(out_dir, rel)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    if mode == "120000":
        tgt = subprocess.check_output(["git", "-C", top, "cat-file", "blob", sha])
        with open(dst, "wb") as fh:
            fh.write(tgt)
    else:
        with open(dst, "wb") as fh:
            fh.write(data_by_sha.get(sha, b""))

with open(paths_file, "w", encoding="utf-8", errors="surrogateescape") as fh:
    for p in sorted(paths):
        fh.write(p + "\n")
PY
  cd "$STAGED_DIR" || die "cannot enter staged directory"
else
  cd "$HERE/.." || die "cannot enter the checkout"
  git rev-parse --is-inside-work-tree >/dev/null 2>&1 || die "not a git checkout (use --tree DIR)"
  git ls-files -z | tr '\0' '\n' | sort > "$TMP/paths"
fi
grep -v -E '\.(png|jpg|gif|tar|gz|lock)$' "$TMP/paths" > "$TMP/content"
: > "$TMP/allow"
[ -f "$ALLOW" ] && grep -v -E '^[[:space:]]*(#|$)' "$ALLOW" > "$TMP/allow"
found=0
N=0
emit() { # label raw-file: drop allowlisted lines, print the rest, set N
  if [ -s "$TMP/allow" ]; then grep -v -E -f "$TMP/allow" "$2" > "$TMP/kept"; else cp "$2" "$TMP/kept"; fi
  N=$(grep -c '' "$TMP/kept")
  [ "$N" -gt 0 ] && { cut -c1-200 "$TMP/kept" | sed "s/^/$1: /"; found=1; }
  return 0
}
scan() { # label extended-regex
  tr '\n' '\0' < "$TMP/content" | xargs -0 grep -I -H -n -E -e "$2" /dev/null > "$TMP/raw" 2>/dev/null
  emit "$1" "$TMP/raw"
}
HOST_RE='/home/[a-z]|/Users/[A-Za-z0-9_]|C:\\Users\\|\.[l]an\b|\.[i]nternal\b'
scan EMAIL '[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'; N_EMAIL=$N
# IPV4 in perl: the grep of macOS has no -P. Loopback and bind-all are not reported. Files with a NUL byte are skipped, like grep -I.
perl -e 'open(my $l, "<", $ARGV[0]) or exit 2;
  while (my $f = <$l>) { chomp $f; open(my $h, "<", $f) or next; my $b = ""; read($h, $b, 32768); next if index($b, "\0") >= 0;
    seek($h, 0, 0); my $n = 0;
    while (my $s = <$h>) { $n++; chomp $s;
      print "$f:$n:$s\n" if $s =~ /\b(?!127\.0\.0\.1\b|0\.0\.0\.0\b)([0-9]{1,3}\.){3}[0-9]{1,3}\b/; } }' "$TMP/content" > "$TMP/raw"
emit IPV4 "$TMP/raw"; N_IPV4=$N
scan HOST "$HOST_RE"; N_HOST=$N
scan KEY '-----BEGIN [A-Z ]*(PRIVATE|PUBLIC) KEY|AKIA[0-9A-Z]{16}|ghp_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|sk-[A-Za-z0-9]{20,}|(api[_-]?key|secret|token|passwd|password)[[:space:]]*[:=][[:space:]]*["'"'"'][^"'"'"' ]{8,}'; N_KEY=$N

# ---- TERMS and PATH: the matched text of a private term is never printed ----
N_TERMS=skipped; N_PATH=0; HAVE_TERMS=0
if [ -z "$TERMS_FILE" ]; then
  echo "TERMS: skipped (PUBLISH_AUDIT_TERMS is not set)"
else
  [ -r "$TERMS_FILE" ] || die "the file named by PUBLISH_AUDIT_TERMS cannot be read"
  tr -d '\r' < "$TERMS_FILE" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' | grep -v -E '^(#|$)' > "$TMP/terms"
  if [ -s "$TMP/terms" ]; then HAVE_TERMS=1; else echo "TERMS: skipped (the terms file holds no term)"; fi
fi
PERL_TERMS='open(my $t, "<", $ARGV[1]) or exit 2; my @t = <$t>; chomp @t; @t = sort { length($b) <=> length($a) } grep { length } @t;
  my $re = join("|", map { quotemeta } @t); $re = qr/$re/i; open(my $l, "<", $ARGV[2]) or exit 2; my $k = 0;
  while (my $f = <$l>) { chomp $f; $k++;
    if ($ARGV[0] eq "path") { my $m = $f; print "PATH: path $k of the sorted list: $m (private term)\n" if $m =~ s/$re/[term]/g; next; }
    open(my $h, "<", $f) or next; my $b = ""; read($h, $b, 32768); next if index($b, "\0") >= 0; seek($h, 0, 0); my $n = 0;
    while (my $s = <$h>) { $n++; print "TERMS: $f:$n\n" if $s =~ $re; } }'
if [ "$HAVE_TERMS" -eq 1 ]; then
  perl -e "$PERL_TERMS" file "$TMP/terms" "$TMP/content" > "$TMP/kept"
  N_TERMS=$(grep -c '' "$TMP/kept"); [ "$N_TERMS" -gt 0 ] && { cat "$TMP/kept"; found=1; }
fi
grep -E -e "$HOST_RE" "$TMP/paths" | sed -e 's/^/PATH: /' -e 's/$/ (host or home pattern)/' > "$TMP/kept"
[ "$HAVE_TERMS" -eq 1 ] && perl -e "$PERL_TERMS" path "$TMP/terms" "$TMP/paths" >> "$TMP/kept"
N_PATH=$(grep -c '' "$TMP/kept"); [ "$N_PATH" -gt 0 ] && { cat "$TMP/kept"; found=1; }

# ---- LARGE ----
[ -f "$LARGE" ] || : > "$TMP/nolarge"
perl -e 'my ($lf, $pf, $limit) = @ARGV; my %c;
  if (open(my $l, "<", $lf)) { while (my $s = <$l>) { next if $s =~ /^\s*(#|$)/; my ($p, $c) = split(" ", $s);
      if (!defined($c) || $c !~ /^[0-9]+$/) { print STDERR "publish_audit.sh: large-file list line $.: want \"path ceiling_bytes reason\"\n"; exit 2; }
      $c{$p} = $c; } }
  open(my $h, "<", $pf) or exit 2;
  while (my $f = <$h>) { chomp $f; my @s = lstat($f) or next; my $z = $s[7];
    if (exists $c{$f}) { print "LARGE: $f $z bytes (over its ceiling of $c{$f} bytes)\n" if $z > $c{$f}; }
    elsif ($z > $limit) { print "LARGE: $f $z bytes (over $limit bytes and not in the large-file list)\n"; } }' \
  "$( [ -f "$LARGE" ] && printf '%s' "$LARGE" || printf '%s' "$TMP/nolarge" )" "$TMP/paths" "$LIMIT" > "$TMP/kept" || die "the large-file list is malformed"
N_LARGE=$(grep -c '' "$TMP/kept"); [ "$N_LARGE" -gt 0 ] && { cat "$TMP/kept"; found=1; }

# ---- gitleaks: only on an exported tree, only at the pinned version; the secret text is redacted and only rule, file and line are printed ----
GL=none
if [ "$MODE" = staged ]; then echo "GITLEAKS: not run in staged mode (it runs with --tree)"
elif [ "$MODE" != tree ]; then echo "GITLEAKS: not run in tracked mode (it runs with --tree)"
elif [ "$NOGL" -eq 1 ]; then echo "GITLEAKS: skipped (--no-gitleaks)"; GL=skipped
elif ! command -v gitleaks >/dev/null 2>&1; then echo "GITLEAKS: skipped (not installed)"; GL=skipped
else
  glv="$(gitleaks version 2>/dev/null | head -n 1 | sed 's/^v//')"
  if [ "$glv" != "$GITLEAKS_PIN" ]; then echo "GITLEAKS: skipped (version $glv found, version $GITLEAKS_PIN is pinned)"; GL=skipped
  else
    gitleaks dir . --config "$HERE/gitleaks.toml" --redact --no-banner --no-color --verbose --exit-code 1 > "$TMP/gl" 2>&1; glrc=$?
    grep -E '^(RuleID|File|Line):' "$TMP/gl" | sed 's/^/GITLEAKS: /'
    case "$glrc" in
      0) echo "GITLEAKS: PASS (version $glv)" ;;
      1) echo "GITLEAKS: FINDINGS (version $glv)"; found=1 ;;
      *) echo "GITLEAKS: ERROR (exit $glrc)"; found=1 ;;
    esac
  fi
fi
if [ "$STRICT" -eq 1 ]; then
  [ "$N_TERMS" = skipped ] && { echo "STRICT: the TERMS step was skipped"; found=1; }
  [ "$GL" = skipped ] && { echo "STRICT: the GITLEAKS step was skipped"; found=1; }
fi
if [ "$COMMITS" -eq 1 ]; then
  if [ "$MODE" != tracked ]; then echo "AUTHOR: skipped (--commits needs tracked mode)"; else git log --format='AUTHOR: %an <%ae>' | sort | uniq -c | sort -rn; fi
fi
nt=$N_TERMS; [ "$nt" = skipped ] && nt=0
echo "COUNTS: EMAIL=$N_EMAIL IPV4=$N_IPV4 HOST=$N_HOST KEY=$N_KEY TERMS=$N_TERMS PATH=$N_PATH LARGE=$N_LARGE TOTAL=$((N_EMAIL + N_IPV4 + N_HOST + N_KEY + nt + N_PATH + N_LARGE))"
total=$(grep -c '' "$TMP/paths")
if [ "$MODE" = tree ]; then what="tree mode, $total files"
elif [ "$MODE" = staged ]; then what="staged mode, $total files"
else what="tracked mode, $total files, pack $(git count-objects -vH 2>/dev/null | awk '/size-pack/ {print $2 $3}')"; fi
echo "audit: $what; $([ $found -eq 0 ] && echo PASS || echo 'FINDINGS (see above)')"
exit $found
