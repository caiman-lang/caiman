# tools/security: security audit harnesses (lane 068)

Status: current
Area: security tools
Covers: tools/security

`bash tools/security/run_all.sh` runs the four surfaces (QUICK=1 for a minute-sized pass). Scope, budgets, findings and what was not tested: `docs/reviews/SECURITY_AUDIT_068.md`. Local targets only.

| file | role |
|---|---|
| `fuzz_front.py` | surface 1: mutated and hostile `.cm` source into `--emit-c` and the interpreter; classes panic, signal, oom, hang |
| `fuzz_pkg.py` | surface 1b: hostile `caiman.toml`, `caiman-lint.toml` and `include` lines |
| `probe_runtime.py`, `probes/` | surfaces 2 and 3: adversarial programs and reproducer folders through C under ASan+UBSan and the default flags |
| `fuzz_broker.py` | surface 4: hostile Produce, Fetch, Metadata and ApiVersions frames, torn and slow clients, against an ASan+UBSan broker |
| `hardening.sh` | `readelf` readout of PIE, RELRO, NX, canary and fortify for the emitted broker (checksec is not installed) |

Python 3 standard library only. The sanitizer C comes from gcc; there is no clang, libFuzzer or AFL++ on this machine (BACKLOG B-710).
