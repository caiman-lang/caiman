#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Differential semantic property fuzzer for Caiman 5-feature programs.

Synthesizes deterministic, front-end-valid `.cm` programs combining all five
required feature families:
  1. `enum` + exhaustive `match` (payloads, nested/`or` patterns, `is` checks)
  2. Regions / lexical `arena` (`arena a budget N`, `T.new_in`, `bytes_new_in`,
     nested arenas, `Cell`, region-polymorphic `borrow[x]` views)
  3. `Result[E, T]` + `impl Error` + `impl Convert` + `?` + `try { ... }` +
     `test` blocks (`check ... is Err(...)` and `check ...`)
  4. `Vec` and `Map` (Cohort A: inline `Bytes`-backed vector & open-addressed
     hash map; Cohort B: native `Vec[T]` + `std.data` `mi_*`/`hk_*`/`vi_*`/`vb_*`)
  5. `dyn Trait` / `sealed trait` (multiple `impl` structs, dynamic dispatch
     `d.compute(...)`, and checked downcasts `match d { Trait::Impl(s) => ... }`)

Cohort A (`0 .. count//2 - 1`) stays inside `--emit-c --from-mir` coverage and
compares AST Interpreter, MIR Executor (`OPT=0` & `OPT=1`), `caiman-proto test`
(`interp` vs AST C `cc -O0`), AST C (`--run-c`, `CAIMAN_STATS=1`), and MIR C
(`--emit-c --from-mir` + `--run-c --from-mir`, `CAIMAN_STATS=1`).

Cohort B (`count//2 .. count - 1`) exercises full stdlib `Vec` + `std.data`
`mi_*`/`hk_*` maps + `bytes_new_in` across AST Interpreter, `caiman-proto test`,
AST C (`--run-c`, `CAIMAN_STATS=1`), and MIR verification (`--emit-c --from-mir`
+ `--mir-stats` at `OPT=0` & `OPT=1`).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import dataclasses
import hashlib
import json
import os
from pathlib import Path
import random
import re
import subprocess
import sys
import threading
import time
from typing import Any, Callable


REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_PROTO = os.path.expanduser("~/.cache/caiman/target/tw2/release/caiman-proto")
DEFAULT_STD_ROOT = str(REPO_ROOT / "std")
DEFAULT_WORK_DIR = "/tmp/tw9_w5_probes"
BASELINE_LIVE_BLOCKS = 6

STATS_RE = re.compile(
    r"stats:\s+allocs=(\d+)\s+frees=(\d+)\s+live=(\d+)\s+bytes_new=(\d+)\s+peak_live_bytes=(\d+)"
)
VERIFY_ERRORS_RE = re.compile(r"\bverify_errors=(\d+)\b")

DOCUMENTED_COHORT_B_REFUSALS = (
    "local:type:Vec",
    "rvalue:TakeVar",
    "param:var",
    "builtin:bytes_new_in",
    "rvalue:ArenaCharge:text",
    "builtin:vec_",
    "builtin:own",
    "local:unknown",
    "a Vec form",
    "a Vec element write",
)


@dataclasses.dataclass(frozen=True)
class CmdResult:
    cmd: list[str]
    rc: int
    stdout: str
    stderr: str
    elapsed_ms: float


@dataclasses.dataclass
class ProbeOutcome:
    index: int
    name: str
    cohort: str
    cfg_variant: int
    stress_mode: str
    cm_path: str
    line_count: int
    front_end_ok: bool
    status: str  # "pass" | "divergence" | "front_end_error"
    divergences: list[dict[str, Any]]
    interp_rc: int
    interp_stdout: str
    mir_opt0_rc: int | None
    mir_opt1_rc: int | None
    test_rc: int
    ast_c_rc: int
    ast_c_stats: dict[str, int] | None
    mir_emit_rc: int
    mir_c_rc: int | None
    mir_c_stats: dict[str, int] | None
    mir_verify_errors: int | None
    refusal_forms: list[str]
    elapsed_ms: float


def probe_rng(master_seed: int, index: int) -> random.Random:
    digest = hashlib.sha256(f"tw9-w5:{master_seed}:{index}".encode("utf-8")).digest()
    sub_seed = int.from_bytes(digest[:16], "big")
    return random.Random(sub_seed)


def parse_stats(stderr: str) -> dict[str, int] | None:
    for line in reversed(stderr.splitlines()):
        m = STATS_RE.search(line)
        if m:
            return {
                "allocs": int(m.group(1)),
                "frees": int(m.group(2)),
                "live": int(m.group(3)),
                "bytes_new": int(m.group(4)),
                "peak_live_bytes": int(m.group(5)),
            }
    return None


def parse_refusals(stderr: str) -> list[str]:
    forms: list[str] = []
    for line in stderr.splitlines():
        line_s = line.strip()
        if line_s.startswith("mir-emit: unsupported:"):
            rest = line_s[len("mir-emit: unsupported:") :].strip()
            form = rest.split(" (", 1)[0].strip()
            if form not in forms:
                forms.append(form)
        elif line_s.startswith("error: mir: unsupported:"):
            rest = line_s[len("error: mir: unsupported:") :].strip()
            if rest not in forms:
                forms.append(rest)
    return forms


# ---------------------------------------------------------------------------
# Recursive Typed Expression & Control-Flow Synthesizer
# ---------------------------------------------------------------------------


class ExprBuilder:
    """Generates bounded, overflow-safe, side-effect-aware Caiman expressions."""

    def __init__(self, rng: random.Random, sfx: str) -> None:
        self.rng = rng
        self.sfx = sfx

    def int_lit(self, lo: int = -40, hi: int = 90) -> str:
        v = self.rng.randint(lo, hi)
        return str(v) if v >= 0 else f"(0 - {-v})"

    def bool_expr(self, int_vars: list[str], depth: int = 2) -> str:
        if depth <= 0 or not int_vars:
            a = self.rng.choice(int_vars) if int_vars else "1"
            b = self.int_lit(-20, 40)
            op = self.rng.choice(["==", "!=", "<", "<=", ">", ">="])
            return f"({a} {op} {b})"
        kind = self.rng.randint(0, 4)
        if kind in (0, 1):
            lhs = self.int_expr(int_vars, depth - 1)
            rhs = self.int_expr(int_vars, depth - 1)
            op = self.rng.choice(["==", "!=", "<", "<=", ">", ">="])
            return f"({lhs} {op} {rhs})"
        if kind == 2:
            b1 = self.bool_expr(int_vars, depth - 1)
            b2 = self.bool_expr(int_vars, depth - 1)
            op = self.rng.choice(["&&", "||"])
            return f"({b1} {op} {b2})"
        if kind == 3:
            v = self.rng.choice(int_vars)
            m = self.rng.choice([2, 3, 4, 5, 7])
            r = self.rng.randint(0, m - 1)
            return f"(smod_{self.sfx}({v}, {m}) == {r})"
        inner = self.bool_expr(int_vars, depth - 1)
        return f"(!{inner})"

    def int_expr(
        self,
        int_vars: list[str],
        depth: int = 2,
        extra_atoms: list[str] | None = None,
    ) -> str:
        atoms = list(int_vars)
        if extra_atoms:
            atoms.extend(extra_atoms)
        if depth <= 0 or (atoms and self.rng.random() < 0.30):
            if atoms and self.rng.random() < 0.72:
                return self.rng.choice(atoms)
            return self.int_lit(-35, 85)

        choice = self.rng.randint(0, 7)
        if choice in (0, 1, 2):
            lhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            rhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            op = self.rng.choice(["+", "-", "*"])
            return f"clamp_{self.sfx}({lhs} {op} {rhs})"
        if choice == 3:
            lhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            rhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            fn = self.rng.choice([f"sdiv_{self.sfx}", f"smod_{self.sfx}"])
            return f"{fn}({lhs}, {rhs})"
        if choice == 4:
            lhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            rhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            op = self.rng.choice(["&", "|", "^"])
            return f"clamp_{self.sfx}(({lhs}) {op} ({rhs}))"
        if choice == 5:
            lhs = self.int_expr(int_vars, depth - 1, extra_atoms)
            sh = self.rng.randint(1, 3)
            op = self.rng.choice(["<<", ">>"])
            return f"clamp_{self.sfx}(({lhs}) {op} {sh})"
        if choice == 6:
            cond = self.bool_expr(int_vars, max(0, depth - 1))
            t_arm = self.int_expr(int_vars, depth - 1, extra_atoms)
            e_arm = self.int_expr(int_vars, depth - 1, extra_atoms)
            return f"(if {cond} {{ {t_arm} }} else {{ {e_arm} }})"
        # Inline match join with or-pattern over Tag enum
        scrut = self.int_expr(int_vars, depth - 1, extra_atoms)
        a1 = self.int_expr(int_vars, depth - 1, extra_atoms)
        a2 = self.int_expr(int_vars, depth - 1, extra_atoms)
        tag_ty = f"Tag_{self.sfx}"
        return (
            f"(match mk_tag_{self.sfx}({scrut}) {{ "
            f"{tag_ty}::Idle | {tag_ty}::Flag(false) => {a1}, "
            f"{tag_ty}::Flag(true) => clamp_{self.sfx}({a2} + 3), "
            f"{tag_ty}::Mark(u) | {tag_ty}::Span(u, 0) => clamp_{self.sfx}(u + {a1}), "
            f"{tag_ty}::Span(u, w) => clamp_{self.sfx}(u - w + {a2}) "
            f"}})"
        )


def pick_stress_mode(index: int, cohort: str, rng: random.Random) -> str:
    """Selects deterministic stress modes across the 200-program corpus.

    Every stress mode generates 100% front-end-valid Caiman (0 syntax/type
    errors) while exercising adversarial compiler corners alongside the main
    clean parity corpus.
    """
    if cohort == "A":
        # Deterministic adversarial probes spread across Cohort A (0..99)
        special = {
            7: "adv_borrow_owned_call",
            19: "adv_borrow_owned_join",
            31: "adv_variant_try_temp",
            43: "adv_test_unique_enum_arg",
            58: "adv_test_var_eval_order",
            73: "adv_borrow_owned_call",
            88: "adv_borrow_owned_join",
        }
        if index in special:
            return special[index]
        # Allow rare seed-driven activation on larger custom campaigns
        if index >= 100 and rng.random() < 0.08:
            return rng.choice(list(special.values()))
        return "clean"
    else:
        # Deterministic adversarial probes spread across Cohort B (100..199)
        offset = index % 100
        special_b = {
            11: "adv_test_borrow_vec_arg",
            27: "adv_test_unique_enum_arg",
            46: "adv_test_var_eval_order",
            64: "adv_test_borrow_vec_arg",
            81: "adv_variant_try_temp",
        }
        if offset in special_b:
            return special_b[offset]
        return "clean"


def generate_common_helpers(sfx: str, eb: ExprBuilder) -> str:
    c_lim = eb.rng.choice([500000, 750000, 900000])
    c_mod = eb.rng.choice([499979, 749993, 899981])
    tag_ty = f"Tag_{sfx}"
    in_err = f"InnerErr_{sfx}"
    out_err = f"OuterErr_{sfx}"
    retry_flag = "true" if eb.rng.random() < 0.5 else "false"
    k1 = eb.rng.randint(3, 19)
    k2 = eb.rng.randint(5, 29)
    return f"""enum {in_err} {{
    BadSlot(Int),
    Negative(Int),
    SpanErr(Int, Int),
    EmptyCase
}}
impl Error for {in_err} {{ code: "E_IN_{sfx}", retryable: {retry_flag}, personal: false }}

enum {out_err} {{
    Inner({in_err}),
    Overflow(Int),
    Rejected(Int)
}}
impl Error for {out_err} {{ code: "E_OUT_{sfx}", retryable: false, personal: false }}

impl Convert[{in_err}, {out_err}] for {in_err} {{
    fn convert(self): {out_err} {{
        if self is {in_err}::SpanErr(lo, hi) && lo > hi {{
            return {out_err}::Overflow(lo - hi);
        }}
        match self {{
            {in_err}::EmptyCase | {in_err}::Negative(0) => {out_err}::Rejected({k1}),
            {in_err}::Negative(n) => {out_err}::Inner({in_err}::Negative(n)),
            {in_err}::BadSlot(s) => {out_err}::Inner({in_err}::BadSlot(s)),
            {in_err}::SpanErr(a, b) => {out_err}::Inner({in_err}::SpanErr(a, b)),
        }}
    }}
}}

enum {tag_ty} {{
    Idle,
    Mark(Int),
    Span(Int, Int),
    Flag(Bool)
}}

enum Op_{sfx} {{
    Put(Int, Int),
    Query(Int),
    Tagged({tag_ty}),
    Combo(Int, {tag_ty}),
    Reset
}}

unique enum Packet_{sfx} {{
    Raw(Bytes, Int),
    Meta(Int),
    EmptyPkt
}}

struct Pair_{sfx} {{
    a: Int,
    b: Int
}}

fn clamp_{sfx}(x: Int): Int {{
    if x > {c_lim} {{
        x % {c_mod}
    }} else if x < (0 - {c_lim}) {{
        0 - ((0 - x) % {c_mod})
    }} else {{
        x
    }}
}}

fn sdiv_{sfx}(a: Int, b: Int): Int {{
    if b == 0 || (a < (0 - {c_lim}) && b == (0 - 1)) {{
        clamp_{sfx}(a + {k2})
    }} else {{
        clamp_{sfx}(a / b)
    }}
}}

fn smod_{sfx}(a: Int, b: Int): Int {{
    if b == 0 || (a < (0 - {c_lim}) && b == (0 - 1)) {{
        0
    }} else {{
        a % b
    }}
}}

fn mk_tag_{sfx}(x: Int): {tag_ty} {{
    let m = smod_{sfx}(if x < 0 {{ 0 - x }} else {{ x }}, 5);
    if m == 0 {{
        {tag_ty}::Idle
    }} else if m == 1 {{
        {tag_ty}::Mark(clamp_{sfx}(x + {k1}))
    }} else if m == 2 {{
        {tag_ty}::Span(clamp_{sfx}(x), 0)
    }} else if m == 3 {{
        {tag_ty}::Span(clamp_{sfx}(x), {k2})
    }} else {{
        {tag_ty}::Flag((x & 1) == 0)
    }}
}}

fn borrow_buf_{sfx}(b: borrow Bytes): borrow[b] Bytes {{ b }}
fn borrow_win_{sfx}(b: borrow Bytes, off: Int, n: Int): borrow[b] Bytes {{ slice(b, off, n) }}

fn mk_buf_{sfx}(seed: Int): Bytes {{
    var b = bytes_new(16);
    bytes_put_be(b, 0, 8, clamp_{sfx}(seed * {k1} + {k2}));
    bytes_put_be(b, 8, 8, clamp_{sfx}(seed ^ {k2}));
    b
}}

fn mk_pkt_{sfx}(seed: Int): Packet_{sfx} {{
    if seed < 0 {{
        return Packet_{sfx}::EmptyPkt;
    }}
    if (seed & 1) == 0 {{
        return Packet_{sfx}::Raw(mk_buf_{sfx}(seed), clamp_{sfx}(seed + {k1}));
    }}
    Packet_{sfx}::Meta(clamp_{sfx}(seed * {k2}))
}}

fn consume_pkt_{sfx}(p: Packet_{sfx}): Int {{
    match p {{
        Packet_{sfx}::Raw(buf, tag_v) => {{
            let win: borrow Bytes = borrow_win_{sfx}(buf, 0, 8);
            let csum = widen(crc32c(win, 0, bytes_len(win))) % 10007;
            clamp_{sfx}(bytes_get_be(buf, 0, 8) + tag_v + csum)
        }}
        Packet_{sfx}::Meta(m) => clamp_{sfx}(m + {k1}),
        Packet_{sfx}::EmptyPkt => {k2},
    }}
}}

fn step_var_old_{sfx}(v: var Int, delta: Int): Int {{
    let prev = v + 0;
    v = clamp_{sfx}(v + delta);
    prev
}}
"""


def generate_cohort_a_probe(index: int, master_seed: int) -> tuple[str, int, str]:
    rng = probe_rng(master_seed, index)
    sfx = f"a{index:03d}"
    eb = ExprBuilder(rng, sfx)
    cfg_variant = rng.randint(0, 3)
    stress_mode = pick_stress_mode(index, "A", rng)

    header = generate_common_helpers(sfx, eb)
    in_err = f"InnerErr_{sfx}"
    out_err = f"OuterErr_{sfx}"
    tag_ty = f"Tag_{sfx}"
    op_ty = f"Op_{sfx}"
    pair_ty = f"Pair_{sfx}"
    abox_ty = f"ArenaBox_{sfx}"
    trait_ty = f"Strat_{sfx}"

    n_impls = rng.choice([2, 3])
    b_outer = rng.choice([4096, 8192, 16384])
    b_inner = rng.choice([1024, 2048, 4096])
    rounds = rng.randint(3, 5)
    seed_base = rng.randint(5, 45)
    c1 = rng.randint(2, 17)
    c2 = rng.randint(3, 23)
    c3 = rng.randint(4, 31)

    expr_impl1 = eb.int_expr(["x", "y", "self.k", "t0"], depth=2)
    expr_impl2 = eb.int_expr(["x", "y", "self.m", "self.d", "t0"], depth=2)
    expr_impl3 = eb.int_expr(["x", "y", "self.w", "t0"], depth=2)
    expr_loop = eb.int_expr(["seed", "idx", "cur_acc"], depth=2)
    expr_join = eb.int_expr(["seed", "v_try", "down_v", "cell_sum"], depth=2)

    impl3_decl = ""
    impl3_downcast_arm = ""
    pick_strat_body = f"""    if (sel & 1) == 0 {{
        let d: dyn {trait_ty} = AddStrat_{sfx} {{ k: clamp_{sfx}(seed + {c1}) }};
        return Ok(d);
    }}
    let d: dyn {trait_ty} = AffineStrat_{sfx} {{ m: {c2}, d: clamp_{sfx}(seed - {c3}) }};
    Ok(d)"""

    if n_impls == 3:
        impl3_decl = f"""
struct XorStrat_{sfx} {{ w: Int }}
impl {trait_ty} for XorStrat_{sfx} {{
    fn compute(borrow self, x: Int, y: Int, tbl: borrow Bytes): Int {{
        let t0 = if bytes_len(tbl) >= 8 {{ bytes_get_be(tbl, 0, 8) }} else {{ 0 }};
        {expr_impl3}
    }}
    fn check_step(borrow self, x: Int): Result[{in_err}, Int] {{
        if x < (0 - 500) {{
            return Err({in_err}::Negative(x));
        }}
        Ok(clamp_{sfx}((x ^ self.w) + {c3}))
    }}
}}
"""
        impl3_downcast_arm = f"        {trait_ty}::XorStrat_{sfx}(xs) => clamp_{sfx}(xs.w + d.compute(x, xs.w, view)),\n"
        pick_strat_body = f"""    let m = smod_{sfx}(if sel < 0 {{ 0 - sel }} else {{ sel }}, 3);
    if m == 0 {{
        let d: dyn {trait_ty} = AddStrat_{sfx} {{ k: clamp_{sfx}(seed + {c1}) }};
        return Ok(d);
    }}
    if m == 1 {{
        let d: dyn {trait_ty} = AffineStrat_{sfx} {{ m: {c2}, d: clamp_{sfx}(seed - {c3}) }};
        return Ok(d);
    }}
    let d: dyn {trait_ty} = XorStrat_{sfx} {{ w: clamp_{sfx}(seed + {c2}) }};
    Ok(d)"""

    # Stress-mode specific blocks inside Cohort A
    stress_loop_snippet = ""
    if stress_mode == "adv_borrow_owned_call":
        stress_loop_snippet = f"""
            let leaked_view: borrow Bytes = mk_buf_{sfx}(seed + idx);
            cur_acc = clamp_{sfx}(cur_acc + bytes_get_be(leaked_view, 0, 8));"""
    elif stress_mode == "adv_borrow_owned_join":
        stress_loop_snippet = f"""
            let join_view: borrow Bytes = if (idx & 1) == 0 {{
                mk_buf_{sfx}(seed + idx)
            }} else {{
                bytes_new(16)
            }};
            cur_acc = clamp_{sfx}(cur_acc + bytes_len(join_view));"""

    stress_fn_decl = ""
    stress_call_in_eval = ""
    if stress_mode == "adv_variant_try_temp":
        stress_fn_decl = f"""
fn build_pkt_fallible_{sfx}(seed: Int, gate: Int): Result[{in_err}, Int] {{
    let pkt = Packet_{sfx}::Raw(mk_buf_{sfx}(seed), fallible_gate_{sfx}(gate)?);
    Ok(consume_pkt_{sfx}(pkt))
}}
"""
        stress_call_in_eval = f"""
        let adv_r: Result[{in_err}, Int] = try {{
            let pv = build_pkt_fallible_{sfx}(seed, seed % 2)?;
            Ok(pv)
        }};
        let adv_bonus = match adv_r {{
            Ok(v) => v,
            Err(_) => {c1},
        }};"""
    else:
        stress_call_in_eval = f"        let adv_bonus = {c1};"

    # Control-flow variation block inside eval_probe
    if cfg_variant == 0:
        cfg_extra_block = f"""
        let nested_v = arena inner_ar budget {b_inner} {{
            let sub = {abox_ty}.new_in(inner_ar, pair_c: {pair_ty} {{ a: seed, b: {c1} }}, tag_c: {tag_ty}::Idle, flag_c: true, bias: {c2});
            sub.hits.set(clamp_{sfx}(seed + {c3}));
            bump_box_{sfx}(sub, {c1}, mk_tag_{sfx}(seed));
            clamp_{sfx}(sub.hits.get() + sub.pair_c.get().a)
        }};"""
    elif cfg_variant == 1:
        cfg_extra_block = f"""
        let owned_arm_buf: Bytes = match mk_tag_{sfx}(seed) {{
            {tag_ty}::Idle | {tag_ty}::Flag(false) => mk_buf_{sfx}(seed + 1),
            {tag_ty}::Flag(true) => mk_buf_{sfx}(seed + 2),
            {tag_ty}::Mark(k) | {tag_ty}::Span(k, _) => mk_buf_{sfx}(k),
        }};
        let nested_v = consume_pkt_{sfx}(Packet_{sfx}::Raw(owned_arm_buf, seed));"""
    elif cfg_variant == 2:
        cfg_extra_block = f"""
        var scan_k = 0;
        var scan_sum = 0;
        while scan_k < 5 {{
            scan_k = scan_k + 1;
            if scan_k == 2 {{
                continue;
            }}
            arena loop_ar budget {b_inner} {{
                let lbox = {abox_ty}.new_in(loop_ar, hits: scan_k, pair_c: {pair_ty} {{ a: scan_k, b: seed }}, tag_c: mk_tag_{sfx}(scan_k), flag_c: false, bias: 1);
                scan_sum = clamp_{sfx}(scan_sum + lbox.hits.get() + lbox.pair_c.get().b);
                if scan_k == 4 {{
                    break;
                }}
            }}
        }}
        let nested_v = scan_sum;"""
    else:
        cfg_extra_block = f"""
        var rolling = mk_buf_{sfx}(seed);
        var ri = 0;
        while ri < 3 {{
            rolling = if (ri & 1) == 0 {{ mk_buf_{sfx}(seed + ri + 5) }} else {{ rolling }};
            ri = ri + 1;
        }}
        let r_slice: borrow Bytes = borrow_win_{sfx}(rolling, 0, 16);
        let nested_v = clamp_{sfx}(bytes_get_be(r_slice, 0, 8) + widen(crc32c(r_slice, 0, 16)) % 4093);"""

    # Test block assertions (including optional adversarial test checks)
    extra_test_checks = ""
    if stress_mode == "adv_test_unique_enum_arg":
        extra_test_checks = f"""
    let expected_pkt = consume_pkt_{sfx}(mk_pkt_{sfx}({seed_base}));
    check consume_pkt_{sfx}(mk_pkt_{sfx}({seed_base})) == expected_pkt;"""
    elif stress_mode == "adv_test_var_eval_order":
        extra_test_checks = f"""
    var cur_v = {seed_base};
    check cur_v == {{ step_var_old_{sfx}(cur_v, {c1}) }};"""

    code = f"""{header}
struct {abox_ty} {{
    hits: Cell[Int],
    pair_c: Cell[{pair_ty}],
    tag_c: Cell[{tag_ty}],
    flag_c: Cell[Bool],
    bias: Int
}}

fn borrow_abox_{sfx}(st: borrow {abox_ty}): borrow[st] {abox_ty} {{ st }}

fn bump_box_{sfx}(st: borrow {abox_ty}, delta: Int, tg: {tag_ty}) {{
    let cur = st.hits.get();
    st.hits.set(clamp_{sfx}(cur + delta));
    let p = st.pair_c.get();
    st.pair_c.set({pair_ty} {{ a: clamp_{sfx}(p.a + delta), b: clamp_{sfx}(p.b ^ delta) }});
    st.tag_c.set(tg);
    st.flag_c.set(!st.flag_c.get());
}}

sealed trait {trait_ty} {{
    fn compute(borrow self, x: Int, y: Int, tbl: borrow Bytes): Int;
    fn check_step(borrow self, x: Int): Result[{in_err}, Int];
}}

struct AddStrat_{sfx} {{ k: Int }}
struct AffineStrat_{sfx} {{ m: Int, d: Int }}

impl {trait_ty} for AddStrat_{sfx} {{
    fn compute(borrow self, x: Int, y: Int, tbl: borrow Bytes): Int {{
        let t0 = if bytes_len(tbl) >= 8 {{ bytes_get_be(tbl, 0, 8) }} else {{ 0 }};
        {expr_impl1}
    }}
    fn check_step(borrow self, x: Int): Result[{in_err}, Int] {{
        if x < 0 {{
            return Err({in_err}::Negative(x));
        }}
        Ok(clamp_{sfx}(x + self.k))
    }}
}}

impl {trait_ty} for AffineStrat_{sfx} {{
    fn compute(borrow self, x: Int, y: Int, tbl: borrow Bytes): Int {{
        let t0 = if bytes_len(tbl) >= 8 {{ bytes_get_be(tbl, 0, 8) }} else {{ 0 }};
        {expr_impl2}
    }}
    fn check_step(borrow self, x: Int): Result[{in_err}, Int] {{
        if x < 0 {{
            return Err({in_err}::BadSlot(x));
        }}
        Ok(clamp_{sfx}(x * self.m + self.d))
    }}
}}
{impl3_decl}
fn make_strat_{sfx}(seed: Int, sel: Int): Result[{out_err}, dyn {trait_ty}] {{
    if sel < (0 - 100) {{
        return Err({out_err}::Rejected(sel));
    }}
{pick_strat_body}
}}

fn downcast_score_{sfx}(d: dyn {trait_ty}, x: Int, tbl: borrow Bytes): Int {{
    let view: borrow Bytes = borrow_buf_{sfx}(tbl);
    let fast_tag = if d is {trait_ty}::AddStrat_{sfx}(a) {{ a.k }} else {{ 0 }};
    let not_aff = if d is not {trait_ty}::AffineStrat_{sfx}(_) {{ {c1} }} else {{ 0 }};
    let arm_v = match d {{
        {trait_ty}::AddStrat_{sfx}(a) => clamp_{sfx}(a.k + d.compute(x, a.k, view)),
        {trait_ty}::AffineStrat_{sfx}(af) => clamp_{sfx}(af.d + d.compute(x, af.m, view)),
{impl3_downcast_arm}    }};
    clamp_{sfx}(arm_v + fast_tag + not_aff)
}}

// Inline open-addressed hash map over Bytes (8 slots * 24 bytes: [used, key, val]).
fn bmap_slot_{sfx}(k: Int): Int {{
    let h = if k < 0 {{ 0 - k }} else {{ k }};
    (h * 17 + 5) & 7
}}

fn bmap_get_{sfx}(m: borrow Bytes, k: Int): Option[Int] {{
    var slot = bmap_slot_{sfx}(k);
    var probes = 0;
    while probes < 8 {{
        let off = slot * 24;
        let used = bytes_get_be(m, off, 8);
        if used == 0 {{
            return None;
        }}
        if bytes_get_be(m, off + 8, 8) == k {{
            return Some(bytes_get_be(m, off + 16, 8));
        }}
        slot = (slot + 1) & 7;
        probes = probes + 1;
    }}
    None
}}

fn fallible_gate_{sfx}(x: Int): Result[{in_err}, Int] {{
    if x == 0 {{
        return Err({in_err}::EmptyCase);
    }}
    if x < 0 {{
        return Err({in_err}::Negative(x));
    }}
    if x > 900 {{
        return Err({in_err}::SpanErr(x, 900));
    }}
    Ok(clamp_{sfx}(x * {c1} + {c2}))
}}
{stress_fn_decl}
fn eval_op_{sfx}(op: {op_ty}, bmap: borrow Bytes, bvec: borrow Bytes, st: borrow {abox_ty}, d: dyn {trait_ty}): Result[{out_err}, Int] {{
    let st_view: borrow {abox_ty} = borrow_abox_{sfx}(st);
    match op {{
        {op_ty}::Put(slot, val) => {{
            let sub: Result[{in_err}, Int] = try {{
                if slot < 0 || slot >= (bytes_len(bvec) / 8) {{
                    let bad: Result[{in_err}, Int] = Err({in_err}::BadSlot(slot));
                    let _u = bad?;
                }}
                let checked = d.check_step(val)?;
                let cur = bytes_get_be(bvec, slot * 8, 8);
                Ok(clamp_{sfx}(cur + checked + st_view.bias))
            }};
            Ok(sub?)
        }}
        {op_ty}::Query(k) => {{
            match bmap_get_{sfx}(bmap, k) {{
                Some(found) => Ok(clamp_{sfx}(found + downcast_score_{sfx}(d, k, bvec))),
                None => {{
                    let miss: Result[{in_err}, Int] = Err({in_err}::BadSlot(k));
                    Ok(miss?)
                }}
            }}
        }}
        {op_ty}::Tagged({tag_ty}::Idle | {tag_ty}::Flag(false)) | {op_ty}::Reset => {{
            Ok(clamp_{sfx}(st_view.hits.get() + downcast_score_{sfx}(d, {c1}, bvec)))
        }}
        {op_ty}::Tagged({tag_ty}::Flag(true)) => {{
            let g = fallible_gate_{sfx}(st_view.hits.get() + 1)?;
            Ok(clamp_{sfx}(g + {c2}))
        }}
        {op_ty}::Tagged({tag_ty}::Mark(n) | {tag_ty}::Span(n, 0)) => {{
            let g = fallible_gate_{sfx}(n)?;
            Ok(clamp_{sfx}(g + d.compute(n, {c3}, bvec)))
        }}
        {op_ty}::Tagged({tag_ty}::Span(a, b)) => {{
            if a > b + 500 {{
                let sp: Result[{in_err}, Int] = Err({in_err}::SpanErr(a, b));
                return Ok(sp?);
            }}
            Ok(clamp_{sfx}(a + b + d.compute(a, b, bvec)))
        }}
        {op_ty}::Combo(x, tg) => {{
            let base = match tg {{
                {tag_ty}::Idle => {c1},
                {tag_ty}::Mark(k) => k,
                {tag_ty}::Span(u, w) => clamp_{sfx}(u + w),
                {tag_ty}::Flag(f) => if f {{ {c2} }} else {{ {c3} }},
            }};
            let checked = d.check_step(x)?;
            Ok(clamp_{sfx}(base + checked))
        }}
    }}
}}

fn run_pipeline_{sfx}(seed: Int, cmd: {op_ty}): Result[{out_err}, Int] {{
    if seed < (0 - 1000) {{
        return Err({out_err}::Rejected(seed));
    }}
    arena outer_ar budget {b_outer} {{
        let box_st = {abox_ty}.new_in(
            outer_ar,
            hits: 1,
            pair_c: {pair_ty} {{ a: seed, b: {c1} }},
            tag_c: mk_tag_{sfx}(seed),
            flag_c: false,
            bias: {c2}
        );
        var bvec = bytes_with_cap(64);
        var bmap = bytes_new(192);
        var idx = 0;
        var cur_acc = clamp_{sfx}(seed + {c1});
        while idx < 4 {{
            let bval = {expr_loop};
            bytes_push_be(bvec, 8, bval);
            // Open-addressed linear-probing insert into bmap
            let key = idx * 3 + 1;
            var slot = bmap_slot_{sfx}(key);
            var placed = false;
            var tries = 0;
            while tries < 8 && !placed {{
                let off = slot * 24;
                let used = bytes_get_be(bmap, off, 8);
                if used == 0 || bytes_get_be(bmap, off + 8, 8) == key {{
                    bytes_put_be(bmap, off, 8, 1);
                    bytes_put_be(bmap, off + 8, 8, key);
                    bytes_put_be(bmap, off + 16, 8, clamp_{sfx}(bval + idx));
                    placed = true;
                }} else {{
                    slot = (slot + 1) & 7;
                }}
                tries = tries + 1;
            }}
            bump_box_{sfx}(box_st, idx + 1, mk_tag_{sfx}(bval));{stress_loop_snippet}
            cur_acc = clamp_{sfx}(cur_acc + bval);
            idx = idx + 1;
        }}
        let strat = make_strat_{sfx}(seed, seed + idx)?;
        let down_v = downcast_score_{sfx}(strat, cur_acc, bvec);
{cfg_extra_block}
{stress_call_in_eval}
        let v_try = eval_op_{sfx}(cmd, bmap, bvec, box_st, strat)?;
        let cell_sum = clamp_{sfx}(box_st.hits.get() + box_st.pair_c.get().a + nested_v + adv_bonus);
        let tag_bonus = match box_st.tag_c.get() {{
            {tag_ty}::Idle | {tag_ty}::Flag(false) => 1,
            {tag_ty}::Flag(true) => 2,
            {tag_ty}::Mark(k) | {tag_ty}::Span(k, 0) => clamp_{sfx}(k),
            {tag_ty}::Span(a, b) => clamp_{sfx}(a - b),
        }};
        let pkt_score = consume_pkt_{sfx}(mk_pkt_{sfx}(seed));
        let final_v = {expr_join};
        Ok(clamp_{sfx}(final_v + tag_bonus + pkt_score))
    }}
}}

fn classify_err_{sfx}(r: Result[{out_err}, Int]): Bool {{
    r is Err({out_err}::Inner({in_err}::BadSlot(s))) && s >= 50
}}

test "probe_{sfx}_suite" {{
    let ok1 = run_pipeline_{sfx}({seed_base}, {op_ty}::Put(1, {c1}));
    check ok1 is Ok(_);
    let ok2 = run_pipeline_{sfx}({seed_base} + 1, {op_ty}::Query(4));
    check ok2 is Ok(_);
    let e_slot = run_pipeline_{sfx}({seed_base}, {op_ty}::Query(99));
    check e_slot is Err({out_err}::Inner({in_err}::BadSlot(99)));
    check classify_err_{sfx}(e_slot);
    let e_neg = run_pipeline_{sfx}({seed_base}, {op_ty}::Tagged({tag_ty}::Mark(0 - 7)));
    check e_neg is Err({out_err}::Inner({in_err}::Negative(_)));
    let e_conv = run_pipeline_{sfx}({seed_base}, {op_ty}::Tagged({tag_ty}::Mark(0)));
    check e_conv is Err({out_err}::Rejected(_));
    let e_ovf = run_pipeline_{sfx}({seed_base}, {op_ty}::Tagged({tag_ty}::Span(950, 10)));
    check e_ovf is Err({out_err}::Overflow(_));{extra_test_checks}
}}

pub fn main() {{
    var round = 0;
    var grand = 0;
    while round < {rounds} {{
        let s = {seed_base} + round;
        let r1 = run_pipeline_{sfx}(s, {op_ty}::Put(round % 4, {c1} + round));
        let r2 = run_pipeline_{sfx}(s, {op_ty}::Query(4));
        let r3 = run_pipeline_{sfx}(s, {op_ty}::Combo(round + 2, mk_tag_{sfx}(s)));
        let r4 = run_pipeline_{sfx}(s, {op_ty}::Query(77));
        let r5 = run_pipeline_{sfx}(s, {op_ty}::Tagged({tag_ty}::Mark(0)));
        grand = clamp_{sfx}(grand + match r1 {{ Ok(v) => v, Err(_) => 0 - 1 }});
        grand = clamp_{sfx}(grand + match r2 {{ Ok(v) => v, Err(_) => 0 - 2 }});
        grand = clamp_{sfx}(grand + match r3 {{ Ok(v) => v, Err(_) => 0 - 3 }});
        if classify_err_{sfx}(r4) {{
            grand = clamp_{sfx}(grand + 17);
        }}
        if r5 is Err({out_err}::Rejected(code_v)) {{
            grand = clamp_{sfx}(grand + code_v);
        }}
        round = round + 1;
    }}
    var vcheck = {seed_base};
    let same_order = vcheck == {{ step_var_old_{sfx}(vcheck, {c1}) }};
    print("{sfx}", grand, same_order, consume_pkt_{sfx}(mk_pkt_{sfx}({seed_base})));
}}
"""
    return code, cfg_variant, stress_mode


def generate_cohort_b_probe(
    index: int, master_seed: int, vec_lowering_clean: bool
) -> tuple[str, int, str]:
    rng = probe_rng(master_seed, index)
    sfx = f"b{index:03d}"
    eb = ExprBuilder(rng, sfx)
    cfg_variant = rng.randint(0, 3)
    stress_mode = pick_stress_mode(index, "B", rng)
    # `adv_test_borrow_vec_arg` uses `vec_push` + `xs[0]`; keep sub-cohort B2 free of `vec_push`/`xs[0]`
    if vec_lowering_clean and stress_mode == "adv_test_borrow_vec_arg":
        stress_mode = "clean"

    common = generate_common_helpers(sfx, eb)
    in_err = f"InnerErr_{sfx}"
    out_err = f"OuterErr_{sfx}"
    tag_ty = f"Tag_{sfx}"
    op_ty = f"Op_{sfx}"
    pair_ty = f"Pair_{sfx}"
    ameta_ty = f"ArenaMeta_{sfx}"
    trait_ty = f"AggTrait_{sfx}"

    b_outer = rng.choice([8192, 16384])
    b_inner = rng.choice([2048, 4096])
    abuf_len = rng.choice([16, 24, 32])
    use_var_hk = rng.random() < 0.5
    rounds = rng.randint(2, 4)
    seed_base = rng.randint(6, 50)
    c1 = rng.randint(2, 15)
    c2 = rng.randint(3, 21)
    c3 = rng.randint(5, 27)

    expr_agg1 = eb.int_expr(["k", "m_val", "h_val", "v_head", "self.weight"], depth=2)
    expr_agg2 = eb.int_expr(["k", "m_val", "h_val", "v_head", "self.bias"], depth=2)
    expr_loop = eb.int_expr(["seed", "idx", "running"], depth=2)
    expr_final = eb.int_expr(["seed", "op_val", "down_v", "meta_hits"], depth=2)

    if vec_lowering_clean:
        # Sub-cohort B2 (`probe_170..199`): holds `Vec[Int]` (`vec_new` + `vec_len`) + `std.data` `vi_*`/`vb_*` + `mi_*`/`hk_*`
        # so `--emit-c --from-mir` executes `mir_verify::verify` directly before `cgen_mir` refuses `local:type:Vec` / `rvalue:TakeVar`!
        vec_head_expr = f"clamp_{sfx}(vec_len(xs) + {c1})"
        vec_build_helpers = f"""
fn build_vec_{sfx}(seed: Int): Vec[Int] {{
    var xs: Vec[Int] = vec_new();
    let _keep = seed;
    xs
}}

fn score_vec_borrow_{sfx}(xs: borrow Vec[Int]): Int {{
    vec_len(xs) + {c1}
}}
"""
        vec_populate_stmt = f"""            discard vi_push(vi_buf, item_v);
            discard vb_push(vb_buf, mk_buf_{sfx}(item_v));"""
        vec_extra_init = """        var vi_buf = vi_new(8);
        var vb_buf = vb_new(128);"""
        vec_extra_read = f"clamp_{sfx}(vi_sum(vi_buf) + vb_len(vb_buf) + vec_len(xs))"
    else:
        # Sub-cohort B1 (`probe_100..169`): full `Vec[Int]` (`vec_new` + `vec_push` + `xs[i]` indexing + `xs[i] = ...` write)
        vec_head_expr = "if vec_len(xs) > 0 { xs[0] } else { 0 }"
        vec_build_helpers = f"""
fn build_vec_{sfx}(seed: Int): Vec[Int] {{
    var xs: Vec[Int] = vec_new();
    vec_push(xs, clamp_{sfx}(seed + {c1}));
    vec_push(xs, clamp_{sfx}(seed * 2 + {c2}));
    xs
}}

fn score_vec_borrow_{sfx}(xs: borrow Vec[Int]): Int {{
    if vec_len(xs) == 0 {{ 0 }} else {{ clamp_{sfx}(xs[0] + vec_len(xs)) }}
}}
"""
        vec_populate_stmt = f"""            vec_push(xs, item_v);
            if idx > 0 {{
                xs[0] = clamp_{sfx}(xs[0] + (idx & 3));
            }}
            discard vi_push(vi_buf, item_v);"""
        vec_extra_init = "        var vi_buf = vi_new(8);"
        vec_extra_read = f"clamp_{sfx}(xs[0] + vi_sum(vi_buf) + vec_len(xs))"

    if use_var_hk:
        hk_init = "var hk = hk_new(4, 0);"
        hk_put_stmt = f"if !hk_put(hk, mk_buf_{sfx}(key), clamp_{sfx}(item_v + {c2})) {{ hk = hk_grown(hk, hk_next_cap(hk, 16)); discard hk_put(hk, mk_buf_{sfx}(key), clamp_{sfx}(item_v + {c2})); }}"
        hk_lookup_expr = f"opt_or(hk_get(hk, mk_buf_{sfx}(k)), 0)"
        hk_maint_stmt = f"if (seed & 1) == 0 {{ discard hk_remove(hk, mk_buf_{sfx}(1)); }}"
    else:
        hk_init = "var hk = hk_new(4, 8);"
        hk_put_stmt = f"if !hk_put(hk, key * 10, clamp_{sfx}(item_v + {c2})) {{ hk = hk_grown(hk, hk_next_cap(hk, 16)); discard hk_put(hk, key * 10, clamp_{sfx}(item_v + {c2})); }}"
        hk_lookup_expr = "opt_or(hk_get(hk, k * 10), 0)"
        hk_maint_stmt = "if (seed & 1) == 1 { discard hk_remove(hk, 10); }"

    stress_fn_decl = ""
    stress_eval_stmt = f"        let adv_bonus = {c2};"
    if stress_mode == "adv_variant_try_temp":
        stress_fn_decl = f"""
fn build_pkt_fallible_{sfx}(seed: Int, gate: Int): Result[{in_err}, Int] {{
    let pkt = Packet_{sfx}::Raw(mk_buf_{sfx}(seed), fallible_step_{sfx}(gate)?);
    Ok(consume_pkt_{sfx}(pkt))
}}
"""
        stress_eval_stmt = f"""        let adv_res: Result[{in_err}, Int] = try {{
            let pv = build_pkt_fallible_{sfx}(seed, seed % 2)?;
            Ok(pv)
        }};
        let adv_bonus = match adv_res {{ Ok(v) => v, Err(_) => {c2} }};"""

    if cfg_variant == 0:
        cfg_arena_tail = f"""        let sub_score = arena inner_ar budget {b_inner} {{
            let inner_b = bytes_new_in(inner_ar, 16);
            let sub_m = {ameta_ty}.new_in(inner_ar, hits: seed, pair_c: {pair_ty} {{ a: {c1}, b: seed }}, label: "inner_{sfx}");
            sub_m.hits.set(clamp_{sfx}(sub_m.hits.get() + bytes_len(inner_b)));
            sub_m.hits.get()
        }};"""
    elif cfg_variant == 1:
        cfg_arena_tail = f"""        let owned_b: Bytes = if (seed & 1) == 0 {{
            mk_buf_{sfx}(seed + 3)
        }} else {{
            var tmp_b = bytes_new(16);
            bytes_put_be(tmp_b, 0, 8, seed + {c3});
            tmp_b
        }};
        let sub_score = consume_pkt_{sfx}(Packet_{sfx}::Raw(owned_b, bytes_len(abuf)));"""
    elif cfg_variant == 2:
        cfg_arena_tail = f"""        discard mi_retain_ge(mp, 0 - 100000);
        let sub_score = clamp_{sfx}(mi_len(mp) + hk_len(hk) + bytes_len(abuf));"""
    else:
        cfg_arena_tail = f"""        let view_abuf: borrow Bytes = borrow_buf_{sfx}(abuf);
        let sub_score = clamp_{sfx}(bytes_len(view_abuf) + hk_capacity(hk));"""

    extra_test_checks = ""
    if stress_mode == "adv_test_borrow_vec_arg":
        extra_test_checks = f"""
    let expected_vec = score_vec_borrow_{sfx}(build_vec_{sfx}({seed_base}));
    check score_vec_borrow_{sfx}(build_vec_{sfx}({seed_base})) == expected_vec;"""
    elif stress_mode == "adv_test_unique_enum_arg":
        extra_test_checks = f"""
    let expected_pkt = consume_pkt_{sfx}(mk_pkt_{sfx}({seed_base}));
    check consume_pkt_{sfx}(mk_pkt_{sfx}({seed_base})) == expected_pkt;"""
    elif stress_mode == "adv_test_var_eval_order":
        extra_test_checks = f"""
    var cur_v = {seed_base};
    check cur_v == {{ step_var_old_{sfx}(cur_v, {c1}) }};"""

    code = f"""import std.data;

{common}
struct {ameta_ty} {{
    hits: Cell[Int],
    pair_c: Cell[{pair_ty}],
    label: Str
}}

fn bump_meta_{sfx}(m: borrow {ameta_ty}, delta: Int) {{
    m.hits.set(clamp_{sfx}(m.hits.get() + delta));
    let p = m.pair_c.get();
    m.pair_c.set({pair_ty} {{ a: clamp_{sfx}(p.a + delta), b: clamp_{sfx}(p.b + 1) }});
}}

{vec_build_helpers}
sealed trait {trait_ty} {{
    fn compute(borrow self, xs: borrow Vec[Int], mp: borrow Bytes, hk: borrow Bytes, k: Int): Int;
    fn validate(borrow self, v: Int): Result[{in_err}, Int];
}}

struct WeightedAgg_{sfx} {{ weight: Int }}
struct FallbackAgg_{sfx} {{ bias: Int, limit: Int }}

impl {trait_ty} for WeightedAgg_{sfx} {{
    fn compute(borrow self, xs: borrow Vec[Int], mp: borrow Bytes, hk: borrow Bytes, k: Int): Int {{
        let m_val = mi_get_or(mp, k, 0);
        let h_val = {hk_lookup_expr};
        let v_head = {vec_head_expr};
        {expr_agg1}
    }}
    fn validate(borrow self, v: Int): Result[{in_err}, Int] {{
        if v < 0 {{
            return Err({in_err}::Negative(v));
        }}
        Ok(clamp_{sfx}(v * self.weight + {c1}))
    }}
}}

impl {trait_ty} for FallbackAgg_{sfx} {{
    fn compute(borrow self, xs: borrow Vec[Int], mp: borrow Bytes, hk: borrow Bytes, k: Int): Int {{
        let m_val = mi_get_or(mp, k, self.bias);
        let h_val = {hk_lookup_expr};
        let v_head = {vec_head_expr};
        {expr_agg2}
    }}
    fn validate(borrow self, v: Int): Result[{in_err}, Int] {{
        if v > self.limit {{
            return Err({in_err}::SpanErr(v, self.limit));
        }}
        if v == 0 {{
            return Err({in_err}::EmptyCase);
        }}
        Ok(clamp_{sfx}(v + self.bias))
    }}
}}

fn select_agg_{sfx}(seed: Int): Result[{out_err}, dyn {trait_ty}] {{
    if seed < (0 - 500) {{
        return Err({out_err}::Rejected(seed));
    }}
    if (seed & 1) == 0 {{
        let d: dyn {trait_ty} = WeightedAgg_{sfx} {{ weight: {c1} }};
        return Ok(d);
    }}
    let d: dyn {trait_ty} = FallbackAgg_{sfx} {{ bias: {c2}, limit: 800 }};
    Ok(d)
}}

fn downcast_agg_{sfx}(d: dyn {trait_ty}, xs: borrow Vec[Int], mp: borrow Bytes, hk: borrow Bytes, k: Int): Int {{
    let bonus = if d is {trait_ty}::WeightedAgg_{sfx}(wa) {{ wa.weight }} else {{ {c3} }};
    let core_v = match d {{
        {trait_ty}::WeightedAgg_{sfx}(wa) => clamp_{sfx}(wa.weight + d.compute(xs, mp, hk, k)),
        {trait_ty}::FallbackAgg_{sfx}(fa) => clamp_{sfx}(fa.bias + d.compute(xs, mp, hk, k)),
    }};
    clamp_{sfx}(core_v + bonus)
}}

fn fallible_step_{sfx}(x: Int): Result[{in_err}, Int] {{
    if x == 0 {{
        return Err({in_err}::EmptyCase);
    }}
    if x < 0 {{
        return Err({in_err}::Negative(x));
    }}
    Ok(clamp_{sfx}(x + {c3}))
}}
{stress_fn_decl}
fn eval_stdlib_pipe_{sfx}(seed: Int, cmd: {op_ty}): Result[{out_err}, Int] {{
    arena outer_ar budget {b_outer} {{
        let meta = {ameta_ty}.new_in(outer_ar, hits: 0, pair_c: {pair_ty} {{ a: seed, b: {c1} }}, label: "probe_{sfx}");
        let abuf = bytes_new_in(outer_ar, {abuf_len});
        var xs: Vec[Int] = vec_new();
{vec_extra_init}
        var mp = mi_new(4);
        {hk_init}
        var idx = 0;
        var running = clamp_{sfx}(seed + {c1});
        while idx < 5 {{
            let item_v = {expr_loop};
{vec_populate_stmt}
            let key = idx + 1;
            if !mi_put(mp, key, item_v) {{
                mp = mi_grown(mp, mi_next_cap(mp, 16));
                discard mi_put(mp, key, item_v);
            }}
            {hk_put_stmt}
            bump_meta_{sfx}(meta, idx + 1);
            running = clamp_{sfx}(running + item_v);
            idx = idx + 1;
        }}
        {hk_maint_stmt}
        let agg = select_agg_{sfx}(seed)?;
        let down_v = downcast_agg_{sfx}(agg, xs, mp, hk, 2);
{cfg_arena_tail}
{stress_eval_stmt}
        let op_val = match cmd {{
            {op_ty}::Put(k, v) => {{
                let sub: Result[{in_err}, Int] = try {{
                    let checked = agg.validate(v)?;
                    if !mi_put(mp, k, checked) {{
                        mp = mi_grown(mp, mi_next_cap(mp, 16));
                        discard mi_put(mp, k, checked);
                    }}
                    Ok(clamp_{sfx}(agg.compute(xs, mp, hk, k) + checked))
                }};
                sub?
            }}
            {op_ty}::Query(k) => {{
                let sub: Result[{in_err}, Int] = try {{
                    match mi_get(mp, k) {{
                        Some(found) => Ok(clamp_{sfx}(found + agg.compute(xs, mp, hk, k))),
                        None => {{
                            let e_miss: Result[{in_err}, Int] = Err({in_err}::BadSlot(k));
                            Ok(e_miss?)
                        }}
                    }}
                }};
                sub?
            }}
            {op_ty}::Tagged({tag_ty}::Idle | {tag_ty}::Flag(false)) | {op_ty}::Reset => {{
                clamp_{sfx}(down_v + {vec_extra_read})
            }}
            {op_ty}::Tagged({tag_ty}::Flag(true)) => {{
                let g = fallible_step_{sfx}(meta.hits.get())?;
                clamp_{sfx}(g + {vec_extra_read})
            }}
            {op_ty}::Tagged({tag_ty}::Mark(n) | {tag_ty}::Span(n, 0)) => {{
                let g = fallible_step_{sfx}(n)?;
                clamp_{sfx}(g + agg.compute(xs, mp, hk, 2))
            }}
            {op_ty}::Tagged({tag_ty}::Span(a, b)) => {{
                if a > b + 400 {{
                    let e_sp: Result[{in_err}, Int] = Err({in_err}::SpanErr(a, b));
                    let _u = e_sp?;
                }}
                clamp_{sfx}(a + b + {vec_extra_read})
            }}
            {op_ty}::Combo(x, tg) => {{
                let t_v = match tg {{
                    {tag_ty}::Idle => 0,
                    {tag_ty}::Mark(m) => m,
                    {tag_ty}::Span(u, w) => clamp_{sfx}(u - w),
                    {tag_ty}::Flag(f) => if f {{ 7 }} else {{ 3 }},
                }};
                let cv = agg.validate(x)?;
                clamp_{sfx}(t_v + cv)
            }}
        }};
        let meta_hits = clamp_{sfx}(meta.hits.get() + meta.pair_c.get().a + sub_score + adv_bonus);
        let joined = {expr_final};
        Ok(clamp_{sfx}(joined + consume_pkt_{sfx}(mk_pkt_{sfx}(seed))))
    }}
}}

test "probe_{sfx}_suite" {{
    check eval_stdlib_pipe_{sfx}({seed_base}, {op_ty}::Put(2, {c1})) is Ok(_);
    check eval_stdlib_pipe_{sfx}({seed_base} + 1, {op_ty}::Query(2)) is Ok(_);
    check eval_stdlib_pipe_{sfx}({seed_base}, {op_ty}::Query(88)) is Err({out_err}::Inner({in_err}::BadSlot(88)));
    check eval_stdlib_pipe_{sfx}({seed_base}, {op_ty}::Tagged({tag_ty}::Mark(0))) is Err({out_err}::Rejected(_));
    check eval_stdlib_pipe_{sfx}({seed_base}, {op_ty}::Tagged({tag_ty}::Mark(0 - 9))) is Err({out_err}::Inner({in_err}::Negative(_)));
    check eval_stdlib_pipe_{sfx}({seed_base}, {op_ty}::Tagged({tag_ty}::Span(900, 5))) is Err({out_err}::Overflow(_));{extra_test_checks}
}}

pub fn main() {{
    var round = 0;
    var acc = 0;
    while round < {rounds} {{
        let s = {seed_base} + round;
        let r1 = eval_stdlib_pipe_{sfx}(s, {op_ty}::Put(2, {c1} + round));
        let r2 = eval_stdlib_pipe_{sfx}(s, {op_ty}::Query(3));
        let r3 = eval_stdlib_pipe_{sfx}(s, {op_ty}::Tagged(mk_tag_{sfx}(s)));
        let r4 = eval_stdlib_pipe_{sfx}(s, {op_ty}::Query(91));
        acc = clamp_{sfx}(acc + match r1 {{ Ok(v) => v, Err(_) => 0 - 1 }});
        acc = clamp_{sfx}(acc + match r2 {{ Ok(v) => v, Err(_) => 0 - 2 }});
        acc = clamp_{sfx}(acc + match r3 {{ Ok(v) => v, Err(_) => 0 - 3 }});
        if r4 is Err({out_err}::Inner({in_err}::BadSlot(code_k))) && code_k == 91 {{
            acc = clamp_{sfx}(acc + 23);
        }}
        round = round + 1;
    }}
    var vcheck = {seed_base};
    let same_order = vcheck == {{ step_var_old_{sfx}(vcheck, {c1}) }};
    let vscore = score_vec_borrow_{sfx}(build_vec_{sfx}({seed_base}));
    print("{sfx}", acc, same_order, vscore);
}}
"""
    return code, cfg_variant, stress_mode


def synthesize_probe(index: int, count: int, master_seed: int) -> tuple[str, str, int, str]:
    cohort_split = count // 2
    if index < cohort_split:
        code, cfg_variant, stress_mode = generate_cohort_a_probe(index, master_seed)
        return "A", code, cfg_variant, stress_mode
    # Within Cohort B, last 30% omit `vec_push`/`xs[0]` so `--emit-c --from-mir` directly executes `mir_verify::verify`
    b_index = index - cohort_split
    b_total = max(1, count - cohort_split)
    vec_lowering_clean = b_index >= int(b_total * 0.7)
    code, cfg_variant, stress_mode = generate_cohort_b_probe(
        index, master_seed, vec_lowering_clean=vec_lowering_clean
    )
    return "B", code, cfg_variant, stress_mode


# ---------------------------------------------------------------------------
# Subprocess Execution & Differential Verification Oracle
# ---------------------------------------------------------------------------


def run_cmd(
    cmd: list[str],
    scratch_dir: Path,
    std_root: str,
    extra_env: dict[str, str] | None = None,
    timeout_sec: float = 45.0,
) -> CmdResult:
    scratch_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["CAIMAN_STD_ROOT"] = std_root
    env["CAIMAN_SCRATCH"] = str(scratch_dir)
    env["TMPDIR"] = str(scratch_dir)
    # Ensure clean default trace/opt unless overridden
    env.pop("CAIMAN_TRACE", None)
    env.pop("CAIMAN_MIR_OPT", None)
    env.pop("CAIMAN_STATS", None)
    if extra_env:
        env.update(extra_env)

    t0 = time.monotonic()
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(scratch_dir),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout_sec,
            check=False,
        )
        elapsed_ms = (time.monotonic() - t0) * 1000.0
        return CmdResult(
            cmd=cmd,
            rc=proc.returncode,
            stdout=proc.stdout,
            stderr=proc.stderr,
            elapsed_ms=elapsed_ms,
        )
    except subprocess.TimeoutExpired as exc:
        elapsed_ms = (time.monotonic() - t0) * 1000.0
        return CmdResult(
            cmd=cmd,
            rc=124,
            stdout=(exc.stdout or "") if isinstance(exc.stdout, str) else "",
            stderr=f"TIMEOUT after {timeout_sec}s",
            elapsed_ms=elapsed_ms,
        )


def evaluate_probe_file(
    cm_path: Path,
    index: int,
    cohort: str,
    cfg_variant: int,
    stress_mode: str,
    proto: str,
    std_root: str,
    scratch_dir: Path,
) -> ProbeOutcome:
    t_start = time.monotonic()
    divergences: list[dict[str, Any]] = []
    line_count = cm_path.read_text(encoding="utf-8").count("\n")

    # 1. AST Interpreter (also validates 100% front-end acceptance!)
    interp = run_cmd([proto, str(cm_path)], scratch_dir, std_root)
    front_end_ok = interp.rc == 0 and "error[" not in interp.stderr and "parse error" not in interp.stderr
    if not front_end_ok:
        return ProbeOutcome(
            index=index,
            name=cm_path.stem,
            cohort=cohort,
            cfg_variant=cfg_variant,
            stress_mode=stress_mode,
            cm_path=str(cm_path),
            line_count=line_count,
            front_end_ok=False,
            status="front_end_error",
            divergences=[
                {
                    "kind": "front_end_rejection",
                    "detail": interp.stderr.strip(),
                    "rc": interp.rc,
                }
            ],
            interp_rc=interp.rc,
            interp_stdout=interp.stdout,
            mir_opt0_rc=None,
            mir_opt1_rc=None,
            test_rc=-1,
            ast_c_rc=-1,
            ast_c_stats=None,
            mir_emit_rc=-1,
            mir_c_rc=None,
            mir_c_stats=None,
            mir_verify_errors=None,
            refusal_forms=[],
            elapsed_ms=(time.monotonic() - t_start) * 1000.0,
        )

    # 2. Unit test runner (`caiman-proto test`: Interpreter vs AST C `cc -O0`)
    test_res = run_cmd([proto, "test", "-j", "1", str(cm_path)], scratch_dir, std_root)
    if test_res.rc != 0:
        combined = f"{test_res.stdout}\n{test_res.stderr}"
        if "engine diffs" in combined and not re.search(r"\b0 engine diffs\b", combined):
            div_kind = "test_engine_diff"
        elif "error[" in combined:
            div_kind = "test_lowering_compile_error"
        else:
            div_kind = "test_semantic_fail"
        divergences.append(
            {
                "kind": div_kind,
                "rc": test_res.rc,
                "detail": combined.strip()[:800],
            }
        )

    # 3. AST C Backend (`--run-c` with `CAIMAN_STATS=1`)
    ast_c = run_cmd(
        [proto, "--run-c", str(cm_path)],
        scratch_dir,
        std_root,
        extra_env={"CAIMAN_STATS": "1"},
    )
    ast_c_stats = parse_stats(ast_c.stderr)
    if ast_c.rc != interp.rc:
        divergences.append(
            {
                "kind": "ast_c_exit_mismatch",
                "interp_rc": interp.rc,
                "ast_c_rc": ast_c.rc,
                "detail": ast_c.stderr.strip()[:600],
            }
        )
    elif ast_c.stdout != interp.stdout:
        divergences.append(
            {
                "kind": "ast_c_stdout_mismatch",
                "interp_stdout": interp.stdout.strip(),
                "ast_c_stdout": ast_c.stdout.strip(),
            }
        )
    if ast_c_stats is not None and ast_c_stats["live"] != BASELINE_LIVE_BLOCKS:
        divergences.append(
            {
                "kind": "ast_c_memory_leak",
                "expected_live": BASELINE_LIVE_BLOCKS,
                "actual_live": ast_c_stats["live"],
                "stats": ast_c_stats,
            }
        )

    mir_opt0_rc: int | None = None
    mir_opt1_rc: int | None = None
    mir_c_rc: int | None = None
    mir_c_stats: dict[str, int] | None = None
    mir_verify_errors: int | None = None
    refusal_forms: list[str] = []

    if cohort == "A":
        # Cohort A: full MIR execution (`OPT=0` & `OPT=1`) + `--emit-c --from-mir` + `--run-c --from-mir`
        mir0 = run_cmd(
            [proto, "--run-mir", str(cm_path)],
            scratch_dir,
            std_root,
            extra_env={"CAIMAN_MIR_OPT": "0"},
        )
        mir_opt0_rc = mir0.rc
        if mir0.rc == 3 or "mir verify:" in mir0.stderr:
            divergences.append(
                {
                    "kind": "mir_verify_error",
                    "phase": "run-mir-opt0",
                    "rc": mir0.rc,
                    "detail": mir0.stderr.strip()[:600],
                }
            )
        elif mir0.rc != interp.rc or mir0.stdout != interp.stdout:
            divergences.append(
                {
                    "kind": "mir_exec_mismatch_opt0",
                    "interp_rc": interp.rc,
                    "mir_rc": mir0.rc,
                    "interp_stdout": interp.stdout.strip(),
                    "mir_stdout": mir0.stdout.strip(),
                    "detail": mir0.stderr.strip()[:600],
                }
            )

        mir1 = run_cmd(
            [proto, "--run-mir", str(cm_path)],
            scratch_dir,
            std_root,
            extra_env={"CAIMAN_MIR_OPT": "1"},
        )
        mir_opt1_rc = mir1.rc
        if mir1.rc == 3 or "mir verify:" in mir1.stderr:
            if not any(d["kind"] == "mir_verify_error" for d in divergences):
                divergences.append(
                    {
                        "kind": "mir_verify_error",
                        "phase": "run-mir-opt1",
                        "rc": mir1.rc,
                        "detail": mir1.stderr.strip()[:600],
                    }
                )
        elif mir1.rc != interp.rc or mir1.stdout != interp.stdout:
            divergences.append(
                {
                    "kind": "mir_exec_mismatch_opt1",
                    "interp_rc": interp.rc,
                    "mir_rc": mir1.rc,
                    "interp_stdout": interp.stdout.strip(),
                    "mir_stdout": mir1.stdout.strip(),
                    "detail": mir1.stderr.strip()[:600],
                }
            )

        out_c = scratch_dir / f"{cm_path.stem}_mir.c"
        mir_emit = run_cmd(
            [proto, "--emit-c", "--from-mir", str(cm_path), "-o", str(out_c)],
            scratch_dir,
            std_root,
        )
        if out_c.exists():
            out_c.unlink()
        mir_emit_rc = mir_emit.rc
        refusal_forms = parse_refusals(mir_emit.stderr)

        if mir_emit.rc == 3 or "mir verify:" in mir_emit.stderr:
            if not any(d["kind"] == "mir_verify_error" for d in divergences):
                divergences.append(
                    {
                        "kind": "mir_verify_error",
                        "phase": "emit-c-from-mir",
                        "rc": mir_emit.rc,
                        "detail": mir_emit.stderr.strip()[:600],
                    }
                )
        elif mir_emit.rc != 0:
            divergences.append(
                {
                    "kind": "cohort_a_unexpected_mir_refusal",
                    "rc": mir_emit.rc,
                    "refusal_forms": refusal_forms,
                    "detail": mir_emit.stderr.strip()[:600],
                }
            )
        else:
            mir_verify_errors = 0
            mir_c = run_cmd(
                [proto, "--run-c", "--from-mir", str(cm_path)],
                scratch_dir,
                std_root,
                extra_env={"CAIMAN_STATS": "1"},
            )
            mir_c_rc = mir_c.rc
            mir_c_stats = parse_stats(mir_c.stderr)
            if mir_c.rc != interp.rc:
                divergences.append(
                    {
                        "kind": "mir_c_exit_mismatch",
                        "interp_rc": interp.rc,
                        "mir_c_rc": mir_c.rc,
                        "detail": mir_c.stderr.strip()[:600],
                    }
                )
            elif mir_c.stdout != interp.stdout:
                divergences.append(
                    {
                        "kind": "mir_c_stdout_mismatch",
                        "interp_stdout": interp.stdout.strip(),
                        "mir_c_stdout": mir_c.stdout.strip(),
                    }
                )
            if ast_c_stats is not None and mir_c_stats is not None:
                if mir_c_stats["live"] != ast_c_stats["live"]:
                    divergences.append(
                        {
                            "kind": "stats_live_leak_divergence",
                            "ast_c_live": ast_c_stats["live"],
                            "mir_c_live": mir_c_stats["live"],
                            "ast_c_stats": ast_c_stats,
                            "mir_c_stats": mir_c_stats,
                        }
                    )
    else:
        # Cohort B: `--emit-c --from-mir` refusal/verifier check + `--mir-stats` verifier check
        out_c = scratch_dir / f"{cm_path.stem}_mir.c"
        mir_emit = run_cmd(
            [proto, "--emit-c", "--from-mir", str(cm_path), "-o", str(out_c)],
            scratch_dir,
            std_root,
        )
        if out_c.exists():
            out_c.unlink()
        mir_emit_rc = mir_emit.rc
        refusal_forms = parse_refusals(mir_emit.stderr)

        if mir_emit.rc == 101:
            divergences.append(
                {
                    "kind": "compiler_panic",
                    "phase": "emit-c-from-mir",
                    "rc": mir_emit.rc,
                    "detail": mir_emit.stderr.strip()[:600],
                }
            )
        elif mir_emit.rc == 3 or "mir verify:" in mir_emit.stderr:
            divergences.append(
                {
                    "kind": "mir_verify_error",
                    "phase": "emit-c-from-mir",
                    "rc": mir_emit.rc,
                    "detail": mir_emit.stderr.strip()[:600],
                }
            )
        elif mir_emit.rc == 2:
            unexpected = [
                f
                for f in refusal_forms
                if not any(f.startswith(doc) or doc in f for doc in DOCUMENTED_COHORT_B_REFUSALS)
            ]
            if unexpected:
                divergences.append(
                    {
                        "kind": "cohort_b_undocumented_refusal",
                        "unexpected_forms": unexpected,
                        "all_forms": refusal_forms,
                    }
                )

        # Also run `--mir-stats` so `mir_verify::verify` runs even when `vec_push`/`xs[i]` stopped `--emit-c --from-mir` early
        mstats = run_cmd([proto, "--mir-stats", str(cm_path)], scratch_dir, std_root)
        if mstats.rc == 101:
            divergences.append(
                {
                    "kind": "compiler_panic",
                    "phase": "mir-stats",
                    "rc": mstats.rc,
                    "detail": mstats.stderr.strip()[:600],
                }
            )
        else:
            m = VERIFY_ERRORS_RE.search(mstats.stdout)
            if m:
                mir_verify_errors = int(m.group(1))
                if mir_verify_errors > 0 and not any(
                    d["kind"] == "mir_verify_error" for d in divergences
                ):
                    divergences.append(
                        {
                            "kind": "mir_verify_error",
                            "phase": "mir-stats",
                            "verify_errors": mir_verify_errors,
                            "detail": mstats.stdout.strip()[:400],
                        }
                    )

    status = "divergence" if divergences else "pass"
    return ProbeOutcome(
        index=index,
        name=cm_path.stem,
        cohort=cohort,
        cfg_variant=cfg_variant,
        stress_mode=stress_mode,
        cm_path=str(cm_path),
        line_count=line_count,
        front_end_ok=True,
        status=status,
        divergences=divergences,
        interp_rc=interp.rc,
        interp_stdout=interp.stdout.strip(),
        mir_opt0_rc=mir_opt0_rc,
        mir_opt1_rc=mir_opt1_rc,
        test_rc=test_res.rc,
        ast_c_rc=ast_c.rc,
        ast_c_stats=ast_c_stats,
        mir_emit_rc=mir_emit_rc,
        mir_c_rc=mir_c_rc,
        mir_c_stats=mir_c_stats,
        mir_verify_errors=mir_verify_errors,
        refusal_forms=refusal_forms,
        elapsed_ms=(time.monotonic() - t_start) * 1000.0,
    )


# ---------------------------------------------------------------------------
# Delta-Debugging Source Reducer (`--minimize`)
# ---------------------------------------------------------------------------


def split_top_level_items(src: str) -> list[str]:
    """Splits a `.cm` source file into top-level declaration chunks for ddmin."""
    chunks: list[str] = []
    cur: list[str] = []
    depth = 0
    for line in src.splitlines(keepends=True):
        cur.append(line)
        # Track brace balance outside string literals
        in_str = False
        esc = False
        for ch in line:
            if esc:
                esc = False
                continue
            if ch == "\\":
                esc = True
                continue
            if ch == '"':
                in_str = not in_str
                continue
            if not in_str:
                if ch == "{":
                    depth += 1
                elif ch == "}":
                    depth = max(0, depth - 1)
        if depth == 0 and line.strip() and not line.lstrip().startswith("//"):
            if line.rstrip().endswith("}") or line.rstrip().endswith(";"):
                chunks.append("".join(cur))
                cur = []
    if cur:
        chunks.append("".join(cur))
    return chunks


def ddmin_reduce(
    src: str,
    keep_predicate: Callable[[str], bool],
) -> str:
    """Two-pass delta-debugging reducer: top-level chunks first, then inner lines."""
    chunks = split_top_level_items(src)
    n = 2
    while len(chunks) >= 2:
        step = max(1, len(chunks) // n)
        reduced = False
        for start in range(0, len(chunks), step):
            cand_chunks = chunks[:start] + chunks[start + step :]
            if not cand_chunks:
                continue
            cand_src = "".join(cand_chunks)
            if keep_predicate(cand_src):
                chunks = cand_chunks
                n = max(2, n - 1)
                reduced = True
                break
        if not reduced:
            if n >= len(chunks):
                break
            n = min(len(chunks), n * 2)

    lines = "".join(chunks).splitlines(keepends=True)
    i = 0
    while i < len(lines):
        stripped = lines[i].strip()
        if not stripped or stripped.startswith("//") or stripped.startswith("check ") or stripped.startswith("let ") or stripped.startswith("grand =") or stripped.startswith("acc ="):
            cand_lines = lines[:i] + lines[i + 1 :]
            cand_src = "".join(cand_lines)
            if keep_predicate(cand_src):
                lines = cand_lines
                continue
        i += 1
    return "".join(lines)


def minimize_probe_by_index(
    index: int,
    count: int,
    seed: int,
    work_dir: Path,
    proto: str,
    std_root: str,
) -> Path | None:
    cohort, code, cfg_variant, stress_mode = synthesize_probe(index, count, seed)
    min_dir = work_dir / "minimized"
    min_dir.mkdir(parents=True, exist_ok=True)
    scratch = work_dir / f"scratch_min_{index:03d}"
    scratch.mkdir(parents=True, exist_ok=True)

    orig_path = min_dir / f"probe_{index:03d}_orig.cm"
    orig_path.write_text(code, encoding="utf-8")
    orig_out = evaluate_probe_file(
        orig_path, index, cohort, cfg_variant, stress_mode, proto, std_root, scratch
    )
    if not orig_out.divergences:
        return None
    target_kinds = {d["kind"] for d in orig_out.divergences}
    cand_path = min_dir / f"probe_{index:03d}_cand.cm"

    def pred(cand_src: str) -> bool:
        cand_path.write_text(cand_src, encoding="utf-8")
        out = evaluate_probe_file(
            cand_path, index, cohort, cfg_variant, stress_mode, proto, std_root, scratch
        )
        if not out.front_end_ok:
            return False
        found_kinds = {d["kind"] for d in out.divergences}
        return target_kinds.issubset(found_kinds)

    reduced_src = ddmin_reduce(code, pred)
    if cand_path.exists():
        cand_path.unlink()
    final_path = min_dir / f"probe_{index:03d}_min.cm"
    final_path.write_text(reduced_src, encoding="utf-8")
    return final_path


# ---------------------------------------------------------------------------
# Parallel Campaign Runner & CLI
# ---------------------------------------------------------------------------


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Caiman 5-feature differential semantic property fuzzer."
    )
    p.add_argument("--count", type=int, default=200, help="Total probes to synthesize (default: 200)")
    p.add_argument("--seed", type=int, default=20261222, help="Master PRNG seed (default: 20261222)")
    p.add_argument("--jobs", type=int, default=6, help="Parallel worker threads (default: 6)")
    p.add_argument(
        "--work-dir",
        type=str,
        default=DEFAULT_WORK_DIR,
        help=f"Scratch directory outside git worktree (default: {DEFAULT_WORK_DIR})",
    )
    p.add_argument(
        "--proto",
        type=str,
        default=os.environ.get("CAIMAN_PROTO", DEFAULT_PROTO),
        help="Path to precompiled caiman-proto binary",
    )
    p.add_argument(
        "--std-root",
        type=str,
        default=os.environ.get("CAIMAN_STD_ROOT", DEFAULT_STD_ROOT),
        help="Path to Caiman std directory",
    )
    p.add_argument("--json-out", type=str, default=None, help="Optional JSON summary output path")
    p.add_argument("--index", type=int, default=None, help="Run a single deterministic probe index")
    p.add_argument("--minimize", type=int, default=None, help="Minimize a diverging probe index via ddmin")
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    proto_path = Path(args.proto)
    if not proto_path.is_file():
        print(f"error: caiman-proto binary not found at {proto_path}", file=sys.stderr)
        return 2

    work_dir = Path(args.work_dir).resolve()
    probes_dir = work_dir / "probes"
    probes_dir.mkdir(parents=True, exist_ok=True)

    if args.minimize is not None:
        t0 = time.monotonic()
        out_path = minimize_probe_by_index(
            args.minimize, args.count, args.seed, work_dir, str(proto_path), args.std_dir if hasattr(args, "std_dir") else args.std_root
        )
        dt = time.monotonic() - t0
        if out_path is None:
            print(f"probe_{args.minimize:03d}: no divergence to minimize ({dt:.2f}s)")
            return 0
        lines = out_path.read_text(encoding="utf-8").count("\n")
        print(f"minimized probe_{args.minimize:03d} -> {out_path} ({lines} lines, {dt:.2f}s)")
        return 0

    indices = [args.index] if args.index is not None else list(range(args.count))

    # Assign a dedicated scratch directory per worker thread to eliminate collisions
    tls = threading.local()
    worker_lock = threading.Lock()
    worker_seq = [0]

    def get_worker_scratch() -> Path:
        wid = getattr(tls, "wid", None)
        if wid is None:
            with worker_lock:
                wid = worker_seq[0]
                worker_seq[0] += 1
            tls.wid = wid
        d = work_dir / f"scratch_{wid:02d}"
        d.mkdir(parents=True, exist_ok=True)
        return d

    def run_one(idx: int) -> ProbeOutcome:
        cohort, code, cfg_variant, stress_mode = synthesize_probe(idx, args.count, args.seed)
        cm_path = probes_dir / f"probe_{idx:03d}.cm"
        cm_path.write_text(code, encoding="utf-8")
        scratch_dir = get_worker_scratch()
        return evaluate_probe_file(
            cm_path=cm_path,
            index=idx,
            cohort=cohort,
            cfg_variant=cfg_variant,
            stress_mode=stress_mode,
            proto=str(proto_path),
            std_root=args.std_root,
            scratch_dir=scratch_dir,
        )

    t_campaign = time.monotonic()
    outcomes: list[ProbeOutcome] = []
    max_workers = max(1, min(args.jobs, len(indices)))
    with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as pool:
        futs = {pool.submit(run_one, idx): idx for idx in indices}
        for fut in concurrent.futures.as_completed(futs):
            outcomes.append(fut.result())

    outcomes.sort(key=lambda o: o.index)
    wall_sec = time.monotonic() - t_campaign

    total = len(outcomes)
    fe_ok = sum(1 for o in outcomes if o.front_end_ok)
    fe_err = total - fe_ok
    passed = sum(1 for o in outcomes if o.status == "pass")
    diverged = sum(1 for o in outcomes if o.status == "divergence")

    cohort_a = [o for o in outcomes if o.cohort == "A"]
    cohort_b = [o for o in outcomes if o.cohort == "B"]

    div_by_kind: dict[str, list[str]] = {}
    for o in outcomes:
        for d in o.divergences:
            div_by_kind.setdefault(d["kind"], []).append(o.name)

    summary: dict[str, Any] = {
        "seed": args.seed,
        "count": total,
        "jobs": max_workers,
        "wall_clock_seconds": round(wall_sec, 3),
        "work_dir": str(work_dir),
        "proto": str(proto_path),
        "std_root": args.std_root,
        "front_end_accepted": fe_ok,
        "front_end_errors": fe_err,
        "passed": passed,
        "diverged": diverged,
        "cohort_a": {
            "total": len(cohort_a),
            "front_end_accepted": sum(1 for o in cohort_a if o.front_end_ok),
            "passed": sum(1 for o in cohort_a if o.status == "pass"),
            "diverged": sum(1 for o in cohort_a if o.status == "divergence"),
            "mir_c_emitted_and_ran": sum(1 for o in cohort_a if o.mir_c_rc == 0),
        },
        "cohort_b": {
            "total": len(cohort_b),
            "front_end_accepted": sum(1 for o in cohort_b if o.front_end_ok),
            "passed": sum(1 for o in cohort_b if o.status == "pass"),
            "diverged": sum(1 for o in cohort_b if o.status == "divergence"),
            "ast_c_ran_clean": sum(
                1
                for o in cohort_b
                if o.ast_c_rc == 0
                and o.ast_c_stats is not None
                and o.ast_c_stats["live"] == BASELINE_LIVE_BLOCKS
            ),
            "mir_verify_zero_errors": sum(
                1 for o in cohort_b if o.mir_verify_errors == 0
            ),
        },
        "divergence_breakdown": {k: sorted(v) for k, v in sorted(div_by_kind.items())},
        "diverging_probes": [
            dataclasses.asdict(o) for o in outcomes if o.status != "pass"
        ],
        "probes": [dataclasses.asdict(o) for o in outcomes],
    }

    if args.json_out:
        json_path = Path(args.json_out)
        json_path.parent.mkdir(parents=True, exist_ok=True)
        json_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    print(
        f"semantic_probe_runner: total={total} seed={args.seed} jobs={max_workers} "
        f"wall={wall_sec:.2f}s front_end_ok={fe_ok}/{total} pass={passed} diverged={diverged}"
    )
    print(
        f"  Cohort A (full-MIR 5-feature):    total={len(cohort_a)} "
        f"fe_ok={summary['cohort_a']['front_end_accepted']} "
        f"pass={summary['cohort_a']['passed']} "
        f"diverged={summary['cohort_a']['diverged']} "
        f"mir_c_ran={summary['cohort_a']['mir_c_emitted_and_ran']}"
    )
    print(
        f"  Cohort B (full-stdlib 5-feature): total={len(cohort_b)} "
        f"fe_ok={summary['cohort_b']['front_end_accepted']} "
        f"pass={summary['cohort_b']['passed']} "
        f"diverged={summary['cohort_b']['diverged']} "
        f"mir_verify_clean={summary['cohort_b']['mir_verify_zero_errors']}"
    )
    if div_by_kind:
        print("  Divergences by kind:")
        for k, names in sorted(div_by_kind.items()):
            print(f"    - {k} ({len(names)}): {', '.join(sorted(names))}")
    if fe_err > 0:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
