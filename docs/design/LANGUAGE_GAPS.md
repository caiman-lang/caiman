# LANGUAGE_GAPS: one index of the five language-gap lists

Status: current
Area: design
Covers: broker/FINDINGS.md, bench/kernels/FINDINGS.md, lanes/done/006-FINDINGS.md, lanes/done/016-GAPS.md, prototype/RULE_FINDINGS.md

The language gaps met by the Caiman work are kept in five files, one per source: the Kafka-subset broker port, the kernel bench, two lane studies of the standard library, and the checker against the core calculus. Each file keeps its own format and numbering, and none is merged here. This page is the index only: which file, what it covers, how its items are numbered, and how many are open. It does not restate any gap, and it does not edit the lists.

## The five lists

| List file | What it covers | Id style | Entries | Open |
|---|---|---|---|---|
| `broker/FINDINGS.md` | Language gaps met writing the Kafka-subset broker in Caiman (`broker/broker.cm`). Compiler changes made during the port are listed separately. | `F<n>` (`F24b` is a sub-item); compiler changes `C1` to `C13` are not gaps and are not counted | 27 | 24 |
| `bench/kernels/FINDINGS.md` | Gaps the kernels K1 to K4 hit, each with its workaround. Findings that are not gaps are a separate section and not counted. | plain number `1` to `11` within the section "Language gaps hit" | 11 | 11 |
| `lanes/done/006-FINDINGS.md` | What `std/` cannot express without generics or traits, and prototype gaps (sections A to C). Section D, the cost-model result, is not counted. | section letter and number, `A1` to `A6`, `B1` to `B5`, `C1` to `C10` | 21 | 21 |
| `lanes/done/016-GAPS.md` | Language gaps met writing `std/data`, `json`, `frame`, `io` and `sync`, each with a failing program. None was built. | `G<n>` (table rows) | 15 | 15 |
| `prototype/RULE_FINDINGS.md` | Per-rule findings: rules the checker and `docs/spec/CORE_CALCULUS.md` disagree on, or that are unclear or unimplementable. | plain number `1` to `69` within "## Findings", each labelled with its rule id (for example `R-OWN-6`) | 69 | 35 |

Total open entries across the five lists: 106 (as of 2026-10-23).

## How the counts are made

Counts are made by grep, not by hand. An entry is closed when its own text says so: `(fixed` (broker) or `Resolved` (rule findings). Every other entry is open. Entries whose text says "worked around" are open, because the language still has the gap. Lane 016 has no status column and none of its gaps was built, so all 15 are open.

Commands that reproduce the table (run from the repository root):

```
grep -c '^- \*\*F[0-9]' broker/FINDINGS.md
grep '^- \*\*F[0-9]' broker/FINDINGS.md | grep -c '(fixed'
sed -n '/^## Language gaps hit/,/^## Findings that/p' bench/kernels/FINDINGS.md | grep -c '^[0-9]\+\. \*\*'
sed -n '/^## A\./,/^## D\./p' lanes/done/006-FINDINGS.md | grep -c '^[0-9]\+\. \*\*'
grep -c '^| G[0-9]\+ |' lanes/done/016-GAPS.md
sed -n '/^## Findings/,/^## Coverage/p' prototype/RULE_FINDINGS.md | grep -c '^[0-9]\+\. \*\*'
sed -n '/^## Findings/,/^## Coverage/p' prototype/RULE_FINDINGS.md | grep '^[0-9]\+\. \*\*' | grep -c 'Resolved\|(fixed'
```

Limits of the count: it counts entries, not verified open gaps. Broker F10 says it is fixed "for the cases that leaked per request" and is counted as closed, although part of it remains. A list that gains or loses entries changes its count here only when this page is updated; the grep commands above are the reference.

## Where the lists change

Each list is edited by the lane or session that owns it, never through this index. A new gap found in one list is added to that list. The index changes only when a list is added, removed or renamed, or when a count needs refreshing.
