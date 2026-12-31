# Diagnostics in the layer's vocabulary, and the JSON output

Status: current
Area: spec
Covers: prototype/src/diag.rs, tools/layer_check.py, tools/layers

Lane 045 (DECISIONS 103.61, SIMPLICITY_DOCTRINE sections 7 and 9). Two promises: the text a person reads speaks the vocabulary of the layer they are in, and a tool can read the same diagnostic with every field in a fixed place.

## The human text

`error[CODE]: reason at line N`, then an optional line `help: fix`. The code stays (a name to look up in docs/spec/ERROR_CODES.md). The internal rule id (`R-TYP-1`) never appears in it; it is in the `rule` field of the JSON. A stop while the program runs says `error: runtime error in `main`: integer overflow`; only a spawned riverflow (layer 4 and up) says `in riverflow K (`f`)`. Parse errors show the text as written (`found `)``), never an internal token name.

An overflow that the compiler can see from literals alone (`255 + 1` as a `UInt8`) is `E0505`: `integer overflow: 256 does not fit in UInt8`. An overflow through a name (`let x = 1000; x * x * ...`) is not folded: the program prints what it printed, then stops with the run-time error.

## `--diagnostics=json`

Put the flag first, or right after the mode flag (`--emit-c --diagnostics=json f.cm`). A document is one line of stderr; the program's stdout is untouched. A run prints zero, one or two documents: the warnings of the front end as their own document before the program starts, then a run-time stop as a second one. Schema 1 (unchanged by the number of documents):

```
{"schema": 1, "diagnostics": [ D, ... ]}
D = {"code": "E1401" | null, "severity": "error" | "warning", "phase": "compile" | "run",
     "span": {"file": "f.cm", "line": 3, "end_line": 3} | line null,
     "rule": "R-TYP-1" | null, "reason": "text, no rule id, no line suffix", "fix": "one line" | null}
```

- `severity`: `error`, or `warning` for the warnings of the front end (W1610 and W1611, a tail-looking call that keeps its stack place, R-TCE-1). A warning does not stop the run: a run with only warnings exits as the program does, prints one document on stderr and leaves stdout untouched; a run with no warning prints nothing. The warnings are printed before the program starts (so a long-running program shows them at once), each with `"phase": "compile"`; when the program then stops with a run-time error, that error is a second document with `"phase": "run"`. Without the flag the same warning is the text line `warning[W1610]: ... at line N`.
- A `Fatal` load error (an unreadable file, E1606, E1502) is one document of `"phase": "compile"`, `severity` `error`, with exit status 2: the span names the file the message names (` at line L of F`) or else the file given on the command line, `line` is `null` when the message has none, and `code` is `null` for a plain message such as an unreadable file. The text mode keeps its `error: ...` line. `caiman test`, `bench` and `doc` do not read the flag.
- `code`: the stable error code; `null` for a parse error and for a run-time stop.
- `span`: the file and the line. A line of another file of the program names that file (the human text says ` at line L of F`). The compiler tracks lines, not columns, so `end_line` equals `line` and there is no column.
- `rule`: the rule of docs/spec/CORE_CALCULUS.md that the check enforces, when the message names one.
- `reason`: the human text without the rule id and without ` at line N` or ` at line N of F` (parse errors keep their own wording).
- `fix`: the `help:` line of the human text. For a parse error that says what it expected, `fix` is `write X here` (JSON only; the human text has no help line for it). Otherwise `null` when the compiler has no suggestion.

New keys may be added later; existing keys keep their meaning. The test `prototype/tests/diagnostics_json.rs` holds 23 different diagnostics, each with code, span, rule, reason and fix.

## The layer check

`tools/layer_check.sh` runs every layer 0 to 3 program of the child test (`tools/child_test/gen/*/L<n>/`) and about 20 one-token mutants of each (delete a token, rename an identifier, change an operator inside the layer's own operators; fixed seed). It fails when a stderr line: names a technical term taught above the program's layer (`tools/layers/terms.tsv`; text in backticks is the program's own names and is skipped); has an error code outside the layer's cumulative set (`tools/layers/CODES.tsv`); shows `(R-...)`; is a `note:` line; or when an original prints anything but a run-time stop. It also fails when a score in the newest `bench/child_test/round*.tsv` is below `baseline.tsv`. `tools/test_layer_check.sh` holds the seeded failures. The allowlists are terms, not every word: ordinary English words are not checked.

### The trigger set (lane 170, B-505)

`tools/layers/triggers/L0..L3/<CODE>.cm` holds one program for each diagnostic a layer 0 to 3 program can reach: the 13 codes of `tools/layers/CODES.tsv`, E0113 (a mutating Bytes call on a buffer that is not a `var`) and the warnings W1610 and W1611. The first line `// trigger: CODE` names the code; `tools/layer_check.sh` runs the set with the same four rules and fails when a trigger produces another code or none. W1612 is unreachable from a single file: it is switched on by `warn_non_tail_self_call` in a package manifest, which no layer 0 to 3 program has. The `fix` column says what the JSON `fix` field holds (the `help:` line); where it is null the reason is given.

| Code | Trigger | `help:` line | Reason when `fix` is null |
|---|---|---|---|
| E1401 | L0/E1401 | yes | |
| E1402 | L0/E1402 | yes | |
| E0505 | L0/E0505 | yes | |
| E1403 | L0/E1403, L1/E1403 | yes | |
| E1406 | L2/E1406 | yes | (added by lane 170; before it the message had none) |
| E1407 | L2/E1407 | yes | |
| E1408 | L2/E1408 | yes | |
| E1413 | L2/E1413 | yes | |
| E0112 | L3/E0112 | yes | |
| E1404 | L3/E1404 | yes | |
| E1405 | L3/E1405 | yes | |
| E1411 | L3/E1411 | yes | |
| E0113 | L3/E0113 | yes | |
| E1410 | L3/E1410 | no | a run-time stop: the program is right until the data is wrong, so there is no source line to change |
| W1610 | L3/W1610 | no | a warning about a program that is correct: it may run out of room on a very deep chain, and the reason after `because` already says what to change |
| W1611 | L2/W1611 | no | the same, for a call between two functions |

## The complexity ratchet

`tools/complexity_ratchet.py` counts reserved keywords, contextual words, grammar productions, error codes and warning codes and compares them with `tools/layers/complexity_counts.tsv`. A count may not grow; a raise needs an edit of that file in a commit whose message says `decision N.N`. Caps: keywords 35, contextual words 10 (12 today, a recorded debt), error codes 120, warnings 40.
