# LANG_AUDIT: `caiman-proto --audit`, the compliance evidence listing

Status: current
Area: tooling
Covers: prototype/src/audit.rs, prototype/src/wirelower.rs, prototype/src/main.rs, prototype/tests/audit_343.rs, prototype/tests/audit_343/

Written 2026-10-31 (lane 343, B-985; DECISIONS 117.343). ARCHITECTURE.md section 5 and BANKING_FRAMEWORK 2.2 and 2.4 call this command `lang audit`; the built name is `caiman-proto --audit` (ARCHITECTURE.md is not edited). Built, not validated.

A risk office asks what the engine can touch: which functions use the disk or the network, where, which foreign code is called, which errors are dropped, and whether the binary can open a connection to anything but its configured peers. The command answers from the program text the compiler accepted. It is a listing, not a proof about a binary. It reads files only and opens no socket.

```
caiman-proto --audit [--json] [--include-std-fns] [--check-peers FILE] <file.cm>
caiman-proto --audit --diff <base.json> [--json] [--fail-on-widening] [--check-peers FILE] <file.cm>
caiman-proto --audit --classes
```

## 1. Rows

One row per line, sorted by package, function, line, then kind, with no absolute path (the output is the same wherever the repository is checked out; `tests/audit_343.rs` `c4_output_is_identical_across_runs_and_across_a_copy_at_another_path`). A single file with no manifest is package `main`. Lines are lines of the file that holds the code. All examples below are the hand-written expected files that the tests compare byte for byte.

| Row | Meaning |
|---|---|
| `audit: pure <package> <function> source=<source>` | A checked purity promise. The source is `@pure` or the manifest setting `pure_domain`. |
| `audit: wire <package> <provider> root=<name> lifetime=<kind> lazy=<bool> bind=<port> dependencies=<names>` | Direct provider dependencies in the selected root. Test replacements appear under the test root and omit unreachable adapters. |
| `audit: fn <package> <function> pub=<yes\|no> effects=<A,B\|none> source=<declared\|inferred>` | One per function. A public function shows what its `with` clause declares (`none` when it has none). A private function with a clause shows the clause. A private function without one shows the set the checker inferred (`Report.inferred`). Effects are sorted. |
| `audit: fns std count=<n>` | The functions of package `std` are one count line (a program that imports std lists hundreds). `--include-std-fns` prints them as `fn` rows instead. The summary count is the same either way. |
| `audit: site <package> <function> line=<n> effect=<E> via=<callee>` | One per call of a callee that carries `Disk`, `Net`, `Clock`, `Rand` or `Foreign[X]` (one row per effect). `via` is the builtin or the user function; a user function carries the effects it declares or the checker inferred. A `spawn` is a site of the spawned function. Rows inside std are included. |
| `audit: peer <package> <function> line=<n> kind=<connect\|listen\|other> host=<text\|dynamic> port=<n\|dynamic> peer-check=<ok\|FAIL\|n/a>` | One per network site classified `connect`, `listen` or `other` (section 3). |
| `audit: foreign: <row of --foreign-audit>` | The `@foreign` rows exactly as `--foreign-audit` prints them (`audit: ` in front), produced by the same function (`audit::foreign_rows`), so the two cannot drift. The count line of `--foreign-audit` is not repeated; the summary has `foreign=`. |
| `audit: classified-fields <package> fields=<a,b\|none>` | One per loaded package (including the default package `main`), listing its manifest `classified_fields` registry (`none` when absent or empty, B-1255). |
| `audit: marker <package> <function> idempotent=<yes\|no> nocancel=<yes\|no>` | Only for a function that has one. A `nocancel` function is refused by the checker (E0802), so on a program that compiles `nocancel` is always `no`. |
| `audit: discard <package> <function> line=<n> callee=<name\|expression>` | Every `discard` statement. `callee` is the called function or method (a `?` is looked through); anything else is `expression`. A discard is where an error can be dropped. |
| `audit: reveal <package> <function> line=<n> via=<callee>` | A call of a classified reveal function, found by name from the table `REVEAL_FNS` in audit.rs (`cls_reveal_str`, `cls_reveal_int`, `__cls_unwrap`). A function with a similar name that is not in the table gets no row. |
| `audit: compare <package> <function> line=<n> via=<callee>` | A call whose name starts with `cls_same_`: an equality on classified values that writes no audit entry. |
| `audit: auditchan <package> <function> line=<n> policy=<DropNewest\|DropOldest>` | A `Channel[RevealEntry]` made with an overflow policy that drops messages: `send` still answers Ok while reveal entries are lost. Found from the written channel type (`let`, `var`, or function result) or inferred from uses such as `let (tx, rx) = channel(2, DropOldest)` via `send`, `recv`, or call signatures. |
| `audit: claim-std manifest=<path from the repository root>` | A `caiman.toml` outside the repository's `std/` folder that says `package = "std"`. The name is not an identity (probe p21: one manifest line makes an application package `std`), so a check keyed on the name is open to it; this row is the control. |
| `audit: sensitive <package> <function> kind=ctx-detach reason="<text>" line=<n>` | Every `ctx_detach(ctx, "reason")` boundary: preserves trace + tenant hash while clearing deadline and cancel token (`"kind": "ctx-detach"` in JSON). |
| `audit: summary functions=<n> sites=<n> peers=<n> foreign=<n> markers=<n> discards=<n> reveals=<n> compares=<n> auditchans=<n> claim-std=<n> classified-fields=<n> unresolved-calls=<n>` | The counts. Each equals the number of rows of its kind (`functions` counts `fn` rows plus the `count=` of `fns` lines); the tests check this on every fixture. |

Every value in a text row is written on one line (lane 477, B-1236; B-1733): a backslash is written `\\`, a line feed `\n`, a carriage return `\r`, a tab `\t`, any other character below U+0020 or U+007F `\xNN` (two lowercase hex digits), and C1 controls (`U+0080..=U+009F`), Unicode line separators (`U+2028`, `U+2029`), and bidi format controls (`U+061C`, `U+200E..=U+200F`, `U+202A..=U+202E`, `U+2066..=U+2069`) `\u{NNNN}` (four lowercase hex digits). Everything else, non-ASCII text and spaces included, is written as it is. So a string literal such as `"db.example<LF>audit: summary ..."` cannot start a second row: a host, a package or function name and every part of a `foreign` row (the package, the header and the `reason="..."` text, after the existing escape of `"` and `\`; `--foreign-audit` prints the same escaped line) are escaped, and every line of the listing starts with `audit: `. The peer check compares the raw value; only the printed text changes. The JSON form is unchanged: it keeps the raw value, and the `text` of a `foreign` row is the unescaped line. Not escaped by this rule: a space or `=` inside a value (a value can hold text that looks like a `key=value` pair on the same row, never a second row).

A call of a trait method: when the checker resolved the receiver, the site names the impl function (`via=Sink::put[FileSink]`). Through a `dyn` receiver or a type parameter the impl is not known: the row carries the union of the effects of all impls of the method (`via=Sink::put`, an upper bound) and the call is counted in `unresolved-calls` when that union carries at least one of the five evidence effects. A call that is unresolved and whose impls carry none of the five effects gives no row and is not counted. Pinned by `traits.expected`:

```
audit: site main use_concrete line=15 effect=Disk via=Sink::put[FileSink]
audit: site main use_dyn line=18 effect=Disk via=Sink::put
audit: site main use_dyn line=18 effect=Net via=Sink::put
```

### Exit codes

- 0: the program loaded and passed the checks (also for an empty listing), and the peer check, if asked for, passed.
- 1: the program does not compile (the diagnostics are printed as the other flags print them and nothing is listed), or `--check-peers` was given and a network site is `FAIL`.
- 2: a usage error, an unreadable program or peers file, or a bad line in the peers file (the message is `<file>:<line>: not a host:port line`).

Stderr: when `--check-peers` is given and the summary has `foreign` above 0, one line is written after the listing, in text and in JSON mode, and the exit code does not change: `audit: note: --check-peers does not cover <n> @foreign item(s): a connection made in C code is not a peer row (docs/spec/LANG_AUDIT.md section 3)` (`<n>` is the `foreign=` of the summary). Nothing is written without the flag or when `foreign` is 0 (lane 477, B-1238).

### JSON (`--json`)

One object `{"rows": [...], "schema": "caiman-audit/1", "summary": {...}}`, keys sorted, no timestamps, no paths. A row is an object with `kind` (the row type above), `package`, `function`, and the fields of the text row (`line` and `count` are numbers). The `kind=` field of a peer row is `class` in JSON, because `kind` is the row type. A foreign row has `text` (the `--foreign-audit` line). The rows and the summary are the same as the text form (`c4_json_parses_has_the_schema_and_the_counts_of_the_text_form`).

### Trust-boundary delta (`--diff <base.json>`)

`caiman-proto --audit --diff <base.json> [--json] [--fail-on-widening] [--check-peers FILE] <file.cm>` (B-2289, PV-3A) compares a previously recorded `caiman-audit/1` JSON baseline (`<base.json>`) against `<file.cm>` while ignoring line-number shifts:

| Row | Meaning |
|---|---|
| `audit-diff: fn-effects <pkg> <fn> pub=<yes\|no> added=<E1,E2\|none> removed=<E3\|none>` | Exposed (`pub=yes` or manifest-exposed) function whose effect set changed, or a newly exposed function carrying effects. |
| `audit-diff: foreign <added\|removed\|changed> <pkg> <text>` | An added, removed, or modified `@foreign` declaration. |
| `audit-diff: peer <added\|widened\|removed> <pkg> <fn> kind=<connect\|listen\|other> host=<h> port=<p>` | A network peer change; `widened` when a literal `host:port` becomes `dynamic`. |
| `audit-diff: marker <added\|removed> <pkg> <fn> idempotent=yes` | A function gaining or losing an `idempotent` claim. |
| `audit-diff: sensitive <added\|removed> kind=<discard\|reveal\|compare\|auditchan\|ctx-detach> <pkg> <fn> [reason="<text>"]` | Per-function count delta of sensitive operations (plus `kind=claim-std <manifest>` and `kind=ctx-detach reason="..."`). |
| `audit-diff: summary widened=<n> narrowed=<n> status=<UNCHANGED\|NARROWED\|WIDENED>` | Delta counts and overall trust-boundary status (`WIDENED` whenever `widened > 0`). |

- With `--json`, emits `{"added_or_widened": [...], "narrowed": [...], "schema": "caiman-audit-diff/1", "status": "...", "summary": {"narrowed": <n>, "status": "...", "widened": <n>}}` with sorted keys, zero timestamps, and zero host paths.
- With `--fail-on-widening`, exits `1` when `widened > 0`, and `0` when `status` is `UNCHANGED` or `NARROWED` (assuming compilation and any `--check-peers` check succeed).
- Malformed baseline JSON, an unreadable `<base.json>`, or a `schema` other than `caiman-audit/1` exits `2`.
- Normal `build`, `run`, and `test` paths execute zero audit-diff code.

## 2. What is compiler-enforced and what is tool-checked

| Control | Who holds it | Backed by |
|---|---|---|
| A function uses only the effects it declares (E0301); a private function's effects are inferred | compiler (checker) | `fn` rows read the checker's result: `c1_declared_and_inferred_sources_follow_the_checker` |
| Which functions reach Disk, Net, Clock, Rand or foreign code, and where | tool (this listing) | `c1_effects_fixture_rows_equal_the_hand_written_file`, `c1_trait_method_calls_name_the_impl_or_carry_the_union_of_the_impls` |
| Which sites open or accept a connection, and to which literal peer | tool | `c2_peer_check_marks_each_connect_site_and_exits_1` |
| A connect site is one of the configured peers | tool, only for a literal peer; a dynamic one is `FAIL` | `c2_a_peers_file_that_lists_every_literal_peer_exits_0`, `c2_without_check_peers_the_exit_is_0_and_every_peer_check_is_na`, `c2_a_malformed_peers_line_exits_2_and_names_the_line` |
| Every Net builtin has a class (a new one cannot slip past the peer check) | tool, test over `builtin_effects` | `c2_every_net_builtin_has_a_class`, `c2_the_class_check_fails_on_a_name_with_no_class` |
| Foreign functions are declared, with a reason and whether they have a stand-in | compiler (E0707 and the manifest rules) for the declaration; tool for the listing | `c3_foreign_rows_are_the_rows_of_foreign_audit` |
| What a foreign function does behind the shim, and a connection made inside C code | reviewed (the `reason` text and the C source are read by a person) | not machine-checked |
| Which errors are dropped (`discard`) | tool | `c3_markers_discards_reveals_compares_and_audit_channels_equal_the_hand_written_file` |
| Where classified values are revealed or compared without an entry | tool, by name | the same test |
| An audit channel that drops messages | tool, where the type is written | the same test |
| A manifest that claims `package = "std"` | tool | `c3_a_manifest_outside_std_that_says_package_std_is_a_claim` |
| The listing is the same on every run and every path | tool | `c4_output_is_identical_across_runs_and_across_a_copy_at_another_path` |
| The command accepts every program the examples hold | tool | `c4_audit_exits_0_on_every_example` |

## 3. The peer check and its limits

A network builtin is classified in one table (`NET_CLASSES` in audit.rs; `caiman-proto --audit --classes` prints it): `connect` (`tcp_connect_to`, `tcp_connect`), `listen` (`tcp_listen`, `tcp_listen_at`), `io` (`tcp_accept`, `tcp_read`, `tcp_write`, `tcp_sendfile`), `setting` (`net_deadline`) and `other` (`net_call`). Only `connect`, `listen` and `other` get a `peer` row. A test reads the Net arms of `builtin_effects` in checker.rs and fails when a name has no class, so a builtin added later (UDP, name lookup) must be classified.

`tcp_connect(port)` is the loopback host (`127.0.0.1`) with that port. `tcp_connect_to(host, port)` has a literal peer when both arguments are a string literal and an integer literal, or a `static` with such a literal value; otherwise that part is `dynamic`. `net_call("host:port")` is read the same way. The peers file has one `host:port` per line; `#` starts a comment; blank lines are ignored.

With `--check-peers FILE`: `peer-check=ok` when the peer is literal and listed; `FAIL` when it is literal and not listed, or when any part is dynamic (it cannot be proved); a listen site is `n/a` and never a failure. Without the flag every row says `n/a`. The peers come from a file named on the command line because `caiman.toml` rejects an unknown key (pkg.rs).

Limits, stated so the output is not read as more than it is:

- A host held in a variable, read from configuration at run time or computed is `dynamic`, and so `FAIL`. A `static` is read by name; a parameter or local that has the same name hides it anywhere in that function (per function, not per scope) and makes the part `dynamic` (`c2_a_local_that_has_the_name_of_a_static_hides_it`).
- A connection made inside C code behind an `@foreign` function does not appear as a `peer` row. It appears only as a `foreign` row, and the C source must be reviewed. `--check-peers` says so on stderr when the program has such an item (section 1, exit codes).
- The check shows what the program text can prove. It is not a network policy. The host's firewall or network policy (BANKING_FRAMEWORK 2.2, layer a) is still needed.
- The listing says nothing about a binary built from other source, or about code the compiler did not load.
- The listing walks function bodies only; the bodies of `test`, `examples` and `bench` blocks are not walked because they do not ship in the built binary (`c4_test_examples_and_bench_bodies_are_not_walked`).

## 4. What is not built

- Dynamic dispatch sites as their own rows (they are the unresolved calls above), `own` conversions and trait impls for classified types (ARCHITECTURE.md section 5 names them).
- Trust levels, and claims with reasons (R-SND-4, R-EFF-4): today "claims" means the `idempotent` marker.
- A build step that fails when `--check-peers` fails (the `--audit --diff` delta command is now built; see section 1).
- The registry of classified field names (goal 342) printed per package; it needs a manifest key.
- The stale-deadline check, and a check of channel policy beyond `Channel[RevealEntry]` with a dropping policy.
- The UDP and name-lookup builtins of goal 331: they need a row in `NET_CLASSES`.
- Reveal rows work by name: before goal 342 merges there is no `std/classified`, and the tests use stand-in functions in the fixture. After it merges, a reveal function with a new name needs a row in `REVEAL_FNS`.
