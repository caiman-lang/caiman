# Commit trailers: `Verified:` on lane commits, `Gate:` on train merges

Status: current
Area: process
Covers: tools/hooks/commit-msg.d/20-verified, .claude/skills/verify/rules.json, .claude/skills/verify/verify.py
Source: docs/plans/VERIFICATION_PLAN.md sections 7 and 10, item V5 (lane 804).

## 1. What a trailer is and where it must sit

A trailer is a `Key: value` line in the last paragraph of a commit message. It must be in one block with the attribution lines, with no blank line between them:

```
Lane 804: short subject

Body text.

Verified: none
Co-Authored-By: <the attribution line the session gives>
```

Git itself locates trailers, so the check and the train's count cannot disagree. Read a commit's values back with:

    git log -1 --format='%(trailers:key=Verified,valueonly)'

A `Verified:` line followed by a blank line is not a trailer. A one-paragraph message has no trailers. Lines starting with `#` are ignored. The key matches in any case, and a folded line is unfolded.

## 2. The three forms of `Verified:`

| Form | Example |
|---|---|
| `Verified: none` | `Verified: none` |
| `Verified: verify <host> <toolchain> rules@<sha> <verdict>` | `Verified: verify mac-arm64 clang rules@e3c3cea12405 pass` |
| `Verified: pre-push <host> <verdict>` | `Verified: pre-push linux-arm64-vm pass` |

Each form may end with `; <note>`, for example `...; x86 path unverified on this host` (row R05 of section 7) or the step counts that verify prints.

- `<host>` is a lower-case host id such as `mac-arm64`, `linux-x86_64` or `linux-arm64-vm`; underscores are allowed.
- `<toolchain>` is `clang`, `gcc` or `unknown`.
- `rules@<sha>` is the base commit whose `.claude/skills/verify/rules.json` judged the diff (7 to 40 hex digits; verify prints 12).
- `<verdict>` is `pass`, `fail`, `not-runnable` (prose: not runnable yet) or, in the verify form only, `needs-own-goal` (prose: needs its own goal).

`none` is legal and honest: nothing was verified. It is also the right stamp when the base holds no verify rules. A check that did not run is never written as `pass`.

The regular expression applied to the value after git has unfolded and trimmed it (case-sensitive, fullmatch):

    (?:none|verify [a-z0-9][a-z0-9_-]* [A-Za-z0-9][A-Za-z0-9._+-]* rules@[0-9a-f]{7,40} (?:pass|fail|not-runnable|needs-own-goal)|pre-push [a-z0-9][a-z0-9_-]* (?:pass|fail|not-runnable))(?:; .+)?

If a commit has several `Verified:` lines, it counts as present, and as recognised when one of them matches.

## 3. The train's `Gate:` line

The train merge, not a lane, writes a `Gate:` line. The commit-msg check does not look at it. The plan's example:

    Gate: T70 aarch64-macos pass, aarch64-linux pass, x86_64-linux pass|no-evidence, windows build pass <log sha256>

## 4. The commit-msg check

`tools/hooks/commit-msg.d/20-verified` reads the message file that git passes it and looks for a `Verified:` trailer. It has three outcomes:

- ok: the trailer is present and matches a form. Nothing is written.
- missing: no `Verified:` trailer. One log line is written.
- unrecognized: a trailer is present but matches no form. One log line is written.

Merges are exempt. The check exits 0 in every case and never blocks. The log goes to `$CAIMAN_HOOK_LOG` if set, otherwise to the `caiman/commit-msg.20-verified.log` file inside the repository's shared git directory. It is never a tracked file. Lane 804 does not install the hook into the git hooks folder; installing it belongs to item E1.

## 5. Observe mode, two clocks

- The hook: for the first 2 trains it logs and never blocks. After that it enforces presence only, and it never judges the content of the trailer. Turning that on needs its own goal.
- verify: for the first 5 trains each lane's verify verdict is recorded beside the nightly's verdict. Enforce mode starts only once verify catches at least 80% of the seeded mutants that the full gate catches. The control set is 20 clean commits, with at most 1 false alarm. Lane 804's result is in `lanes/done/804-HANDOFF.md`.

## 6. How a miss becomes a trigger

A nightly failure on a lane that verify passed is a miss. A miss that recurs becomes a new trigger row (guideline G9). A new or changed row changes the verify rules, and inside an ordinary lane that change is refused by row R11: it needs its own goal. The rules a lane is judged by are always the ones in its base commit (`git show <base>:.claude/skills/verify/rules.json`).

## 7. How to stamp a lane commit today

Run verify against the merge base with main, and copy the printed `trailer:` line:

    BASE=$(git merge-base HEAD origin/main)
    python3 .claude/skills/verify/verify.py run --base "$BASE" --diff-range "$BASE..HEAD" --export-root scratch/<lane>/verify

When it answers "no rules at base", stamp `Verified: none`. The skill is described in `.claude/skills/verify/SKILL.md`.
