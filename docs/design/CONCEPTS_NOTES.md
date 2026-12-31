# Concepts classification notes

Status: current
Area: design
Covers: docs/spec/CONCEPTS.md, docs/design/STDLIB_LAYERS.md

Moved out of docs/spec/CONCEPTS.md to stay under the word cap (non-normative rationale; the spec table is authoritative).

## Borderline classifications

Scope is the main one. R-EFF-6 and R-EFF-7 make "no riverflow outlives its scope" a core fact, and R-SCP-1 to R-SCP-4 fix the contract of `join`, `race`, `all` and `timeout`; the operations are still a library API over those rules, so I class it library and cite them. Channel is runtime, as in docs/archive/MECHANISM_LEVELS.md, though docs/design/STDLIB_LAYERS.md calls it a core type with a library API; R-CHN-1 to R-CHN-5 fix its contract and the checker adds only `Send` and `Suspend`. Riverflow is core because the checker places `Spawn`, `Suspend`, and cancellation checks, but the scheduler is runtime; I count it once as core. Derivation is core (a fixed compiler facility) while the JSON codec using it is library. HTTP and JSON are Layer 1 in docs/design/STDLIB_LAYERS.md ("runtime-backed"); I class them library because they add no checker rule.

