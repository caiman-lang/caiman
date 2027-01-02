# From an unfinished expression to a reviewable capability change

Status: current
Area: developer tools
Covers: prototype/src/lsp.rs, prototype/src/ide_ast.rs, prototype/src/ide_complete.rs, prototype/src/mcp.rs, prototype/src/audit.rs, prototype/tests/lsp_protocol.rs

2027-01-01 · First edition · Supersedes nothing

Caiman v0.1.0-alpha.1 is pre-alpha and has yet to undergo an external security audit.

An editor can help finish a call before the program parses. A reviewer needs a
different answer once the edit compiles. Did the new call give the program
another capability, such as reading a clock? The same `caiman` binary can serve
both requests.

## What the editor sees at the dot

Save this little scoring rule as `review.cm`.

```cm
struct Report { score: Int }

fn total(r: borrow Report): Int {
    r.score + 1
}

pub fn main() {
    let r = Report { score: 41 };
    print(total(r));
}
```

Start `caiman lsp` as the editor's Language Server Protocol (LSP) server over
standard input and output. In the unsaved buffer, replace `total(r)` with `r.`
and request completion after the dot. A normal parser expects another name
there. Rejecting the entire function would lose the declaration that tells us
the type of `r`.

The IDE parser records a **cursor hole**, a description of what is missing
and which expression precedes it. It repairs a temporary copy so the parser
can still recover the surrounding declarations. If parsing the whole buffer
fails, it can recover individual items. `LineStarts` maps between byte offsets
and LSP positions in UTF-16 code units. This matters when an earlier character
occupies several UTF-8 bytes.

The receiver type gives two useful paths. A field completion can insert `score`.
Uniform function call syntax (UFCS) completion can find a function that accepts
the receiver as its first argument and rewrite the expression to `total(r)`.
The replacement covers the receiver as well as the dot. Otherwise the editor
would leave an extra `r.` in front of the call. Check additional edits too.
A suggested function can require an effect on the enclosing function.

A hole inside a `match` has different evidence. The engine looks at the type
being matched and the variants already covered. It can rank the next missing
enum variant in declaration order and offer binders for its payload. The
checker still enforces exhaustiveness after insertion. A recovered tree is
useful for editing even while the original buffer fails `caiman check`.

## Read the latency test before quoting a number

The server keeps an incremental package cache with content hashes. A cold
startup and a completion in an open workspace exercise different work.
`prototype/tests/lsp_protocol.rs` builds a synthetic workspace, warms the
cache, then performs 20 edits. After receiving diagnostics for each edit it
times three round trips for completion, hover and signature help.

The release test checks the pooled 95th percentile against a 15 ms ceiling and
the 99th against 30 ms. The shorthand `< 15 ms` would hide the inclusive
threshold, the percentile and the excluded diagnostic wait. These are test
thresholds. To obtain a measurement, run the release fixture and record
the revision, hardware, host load and distribution alongside the result.

```sh
cargo test --release --manifest-path prototype/Cargo.toml --test lsp_protocol p_lsp_1_latency_50_packages_100k_loc -- --nocapture
```

## Give an agent the same source

Start `caiman mcp --root .` from the example directory for a Model Context
Protocol (MCP) client. A client can use `tools/list` to discover the tools
and ask `caiman_complete_at` about an incomplete expression. Pass the edited
`source` if the file on disk still contains the complete program. This tool
uses one-based line and column inputs, whereas LSP positions start at zero. In the first program
with the replacement above, the cursor after the dot is at line 9, column 13
for MCP. Its response offers both `score` and `total`.

Follow up with `caiman_check` on the complete proposed source. If the checker
reports a diagnostic, `caiman_explain_error` accepts its code. Keeping the
exact input for each request avoids a common mistake where completion sees
the editor's draft and verification silently reads yesterday's file.

## Detect an extra effect even when the example still passes

Save this second version as `clock.cm`. The helper now reads the clock.

```cm
struct Report { score: Int }

fn total(r: borrow Report): Int with Clock {
    r.score + now()
}

pub fn main() with Clock {
    let r = Report { score: 41 };
    print(total(r));
}
```

Use the SDK's `caiman audit` command. Its prototype spelling is
`caiman-proto --audit`. Generate the baseline from the reviewed source.

```sh
caiman audit --json review.cm > baseline.json
caiman audit --diff baseline.json --fail-on-widening clock.cm
```

The second command exits with status 1 and reports `added=Clock` for the
public `main` function. The effect comparison uses exposed functions.
The full report also lists private helpers. For the equivalent source-to-source
comparison over MCP, call `caiman_audit` with `base_path` set to `review.cm`
and `head_path` set to `clock.cm`. Both inputs there are source files.

An audit row describes checked program text. A newly dynamic network peer or
an added foreign declaration also warrants review. The listing cannot tell
how many system calls ran, whether a branch was reached, or which connections
foreign code opened. For an actual syscall diff, record operating-system traces
of both binaries under the same inputs and compare them separately. The source
report explains which operations became possible, while the traces show what
happened on those two runs.
