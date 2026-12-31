#!/usr/bin/env python3
"""The one definition of the default gcc flags for the C route (lane 033).

The default string lives in tools/default_cflags.txt. `CAIMAN_CFLAGS` overrides it for one run. Shell callers use
`tools/cflags.sh`, the Rust `--run-c` path reads the same file (include_str!) and the same variable. Provenance
labels come from `label()` so that every generated table says which flag set built the C ("C via gcc -O2 -fpeel-loops")."""
import os, sys
HERE = os.path.dirname(os.path.abspath(__file__))

def default_cflags():
    v = os.environ.get("CAIMAN_CFLAGS")
    if v is not None and v.strip():
        return v.strip()
    return open(os.path.join(HERE, "default_cflags.txt")).read().strip()

def hardening_cflags():
    """The flags `--run-c` appends to the defaults when the host cc accepts them (lane 388, B-708; tools/hardening_cflags.txt).
    They are not part of `default_cflags()`: the bench flags and the label stay `-O2` / "C via gcc -O2"."""
    return open(os.path.join(HERE, "hardening_cflags.txt")).read().strip()

def fp_cflags():
    """The flag the cc step of `--run-c` appends after the caller's or the default flags unless they already name an `-ffp-contract=`
    option (lane 501, B-1012; tools/fp_cflags.txt): gcc fuses `a * b + c` into one instruction on a target with FMA (x86-64 with
    `-march=native`, aarch64 by default), the interpreter rounds twice. It is not part of `default_cflags()` and not of `label()`:
    the bench flags and the label "C via gcc -O2" stay as they are, and it changes no instruction on a target without FMA."""
    return open(os.path.join(HERE, "fp_cflags.txt")).read().strip()

def split(flags=None):
    return (flags if flags is not None else default_cflags()).split()

def label(flags=None):
    """Provenance label for a flag set (decision 73.1 wording): 'C via gcc <flags>'."""
    return "C via gcc " + (flags if flags is not None else default_cflags())

if __name__ == "__main__":
    print(label() if "--label" in sys.argv else default_cflags())
