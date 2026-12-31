#!/usr/bin/env python3
"""Grammar-directed fuzzer for the caiman checker, biased toward ownership shapes.

Usage:
    python3 prototype/tools/fuzz_checker.py --seeds A:B [--jobs 1] [--budget-cpu-seconds S] [--out scratch/fuzz]
    python3 prototype/tools/fuzz_checker.py --minimize SEED [--out scratch/fuzz]

A seed deterministically produces one program (random.Random(seed)). The programs use the prototype's
syntax for unique/borrow Bytes parameters, resources (`resource type Doc closes AppError`), moves in
branches and loops, early return and break, channels with spawn/send/recv, enums with match, and
Bytes builtins. Since lane 010 step 6 they also cover `var` parameters (fn f(o: var Bytes) called with a bare
var binding), growable Bytes (bytes_with_cap, bytes_push_be, bytes_clear, read back) and reassign-after-move
(a var moved into a unique parameter and assigned again before its next use, in straight-line code and in
loops). The new shapes are weighted by W_VAR in the default mix. About a third carry one deliberate ownership
violation (rejected by the checker) or a runtime error (accepted, run and compared).

Properties checked per program (diff_c.rs logic):
  (0) neither the interpreter nor --emit-c panics (exit 101 or 'panicked' in stderr), accepted or not.
  (1) if the front end accepts (exit 0, or exit 1 after a `step 1:` trace line):
      (a) --emit-c succeeds ('cgen: unsupported' is counted as unsupported, not a failure), and the C
          program's stdout and exit status equal the interpreter's;
      (b) gcc -O0 -fsanitize=undefined,address -Wall -Werror builds, and the run prints no
          'Sanitizer' or 'runtime error:' report;
      (c) for programs without spawn or channel, the live block count in the `stats:` line (CAIMAN_STATS=1) is
          not above the baseline, the count of
          `pub fn main() { print("end"); }` built the same way.

Failure reasons: interp-panic, interp-timeout, emit-panic, emit-failed, emit-timeout, gcc-failed,
gcc-timeout, c-timeout, stdout-mismatch, exit-mismatch, sanitizer, live-mismatch, harness-error.

Output (under --out, default scratch/fuzz at the repository root, relative paths resolve there):
  results.jsonl        one line per program run: seed, outcome, accepted, reason, detail, cpu_s, inject, live
  fail_<seed>.cm       the program of a failing seed; fail_<seed>.txt its reason; fail_<seed>.c its C
  min_<seed>.cm        the output of --minimize (same failure reason, fewer lines)
  work/                per-seed scratch, removed as soon as the seed passes, rejects or is unsupported

CPU budget: the sum of this process's and its children's user+sys time (resource.getrusage). The run stops
starting new programs when it is reached. --jobs above 1 runs programs in threads, so the per-program cpu_s
then overlaps and only the total is exact.
"""
import argparse
import json
import os
import random
import re
import resource
import shutil
import subprocess
import sys
import threading
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait

PROTO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPO = os.path.dirname(PROTO)
BIN = os.environ.get("CAIMAN_BIN") or os.path.join(PROTO, "target", "release", "caiman-proto")
DEFAULT_OUT = os.path.join(REPO, "scratch", "fuzz")
DEFAULT_BUDGET = 120.0
P_BAD = 0.3
# Weight of each statement shape of the var/growable/reassign families in the default mix (the other shapes weigh 1 to 3).
W_VAR = 6
INTERP_TIMEOUT = 10
EMIT_TIMEOUT = 60
GCC_TIMEOUT = 60
C_TIMEOUT = 10
GCC_FLAGS = ["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"]
BAD_KINDS = [
    "use_after_move",
    "leak_res",
    "double_close",
    "loop_move",
    "branch_move",
    "return_open",
    "borrow_mut",
    "runtime_oob",
    "var_arg_let",
    "var_arg_read",
    "var_use_after_move",
    "var_loop_move",
]

# Declarations that are emitted only when the body uses them (an unused function would trip -Wunused in C).
PRELUDE_ERROR = 'impl Error for AppError { code: "E_IO", retryable: false, personal: false }'
PRELUDE_DOC = "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }"
PRELUDE_STEP = "enum Step { Go(Int), Halt }"

HELPERS = {
    "consume_b": [
        "fn consume_b(b: unique Bytes): Int {",
        "    bytes_len(b)",
        "}",
    ],
    "pass_b": [
        "fn pass_b(b: unique Bytes): unique Bytes {",
        "    bytes_set(b, 0, @K@);",
        "    b",
        "}",
    ],
    "maybe_pass": [
        "fn maybe_pass(b: unique Bytes, c: Bool): unique Bytes {",
        "    if c {",
        "        return b;",
        "    }",
        "    b",
        "}",
    ],
    "peek_b": [
        "fn peek_b(b: borrow Bytes): Int {",
        "    bytes_len(b)",
        "}",
    ],
    "mut_borrow": [
        "fn mut_borrow(b: borrow Bytes): Int {",
        "    bytes_set(b, 0, 1);",
        "    bytes_len(b)",
        "}",
    ],
    "early_leak": [
        "fn early_leak(f: unique Doc, c: Bool): Int {",
        "    if c {",
        "        return 1;",
        "    }",
        "    discard f.close();",
        "    2",
        "}",
    ],
    "peek_d": [
        "fn peek_d(d: borrow Doc): Int {",
        "    d.fd",
        "}",
    ],
    "close_d": [
        "fn close_d(d: unique Doc, c: Bool): Int {",
        "    if c {",
        "        discard d.close();",
        "        return 1;",
        "    }",
        "    discard d.close();",
        "    2",
        "}",
    ],
    "sum_to": [
        "fn sum_to(n: Int): Int {",
        "    var t = 0;",
        "    var i = 0;",
        "    while i < n {",
        "        t = t + i + @K@;",
        "        i = i + 1;",
        "    }",
        "    t",
        "}",
    ],
    "fill_v": [
        "fn fill_v(o: var Bytes, k: Int) {",
        "    bytes_put_be(o, 1, 1, k);",
        "}",
    ],
    "fwd_v": [
        "fn fwd_v(o: var Bytes, k: Int) {",
        "    fill_v(o, k);",
        "}",
    ],
    "copy_v": [
        "fn copy_v(dst: var Bytes, src: borrow Bytes) {",
        "    bytes_put_be(dst, 0, 1, bytes_get_be(src, 0, 1));",
        "}",
    ],
    "fill_n": [
        "fn fill_n(o: var Bytes, k: Int) {",
        "    bytes_put_be(o, 0, 1, k);",
        "}",
    ],
    "prod": [
        "fn prod(out: Channel[unique Bytes], n: Int) with Suspend {",
        "    var i = 0;",
        "    while i < n {",
        "        discard send(out, bytes_new(i + @K@));",
        "        i = i + 1;",
        "    }",
        "}",
    ],
    "cons": [
        "fn cons(input: Channel[unique Bytes], n: Int, done: Channel[Int]) with Suspend {",
        "    var total = 0;",
        "    var i = 0;",
        "    while i < n {",
        "        let b = recv(input);",
        "        total = total + bytes_len(b);",
        "        i = i + 1;",
        "    }",
        "    discard send(done, total);",
        "}",
    ],
}
HELPER_ORDER = [
    "consume_b", "pass_b", "maybe_pass", "peek_b", "mut_borrow", "early_leak", "peek_d", "close_d", "sum_to",
    "prod", "cons", "fill_v", "fwd_v", "copy_v", "fill_n",
]
# A helper that calls another one pulls it in too.
HELPER_DEPS = {"fwd_v": ["fill_v"]}


def fixed_vars(s):
    """The var Bytes of length >= 2 in scope (fixed-size: index 1 is in bounds)."""
    return [n for n, grow in s.all_vars() if not grow]


def growable_vars(s):
    return [n for n, grow in s.all_vars() if grow]


class Scope:
    """Ownership state of one block: the unique Bytes and open resources it declared."""

    def __init__(self, parent=None, loop=False):
        self.parent = parent
        self.loop = loop
        self.bytes = []
        self.res = []
        self.vars = []  # (name, growable) of the `var` Bytes bindings this block declared

    def chain(self):
        s = self
        while s is not None:
            yield s
            s = s.parent

    def all_bytes(self):
        return [n for s in self.chain() for n in s.bytes]

    def all_res(self):
        return [n for s in self.chain() for n in s.res]

    def all_vars(self):
        return [v for s in self.chain() for v in s.vars]

    def in_loop(self):
        return any(s.loop for s in self.chain())


class Gen:
    def __init__(self, seed, p_bad=P_BAD):
        self.rng = random.Random(seed)
        self.counter = 0
        self.bad = None
        if self.rng.random() < p_bad:
            self.bad = self.rng.choice(BAD_KINDS)
        self.k = self.rng.randint(1, 9)

    def fresh(self, prefix):
        self.counter += 1
        return f"{prefix}{self.counter}"

    def cond(self):
        r = self.rng.random()
        if r < 0.3:
            return "true"
        if r < 0.5:
            return "false"
        return f"{self.rng.randint(0, 3)} < {self.rng.randint(0, 3)}"

    # ---- statements of a block; each appends lines at indent `ind` ----

    def stmt(self, s, depth, ind, out):
        pad = "    " * ind
        opts = [
            (3, self.new_bytes),
            (1, self.new_plain),
            (2, self.new_res),
            (2, self.print_fn),
            (1, self.enum_match),
        ]
        if s.all_bytes():
            opts.append((3, self.print_len))
        if s.all_bytes() or fixed_vars(s):
            opts.append((3, self.wide_read))
        if s.bytes:
            opts += [(2, self.move_pass), (2, self.move_consume), (1, self.move_maybe)]
        if s.res:
            opts += [(2, self.close_res), (1, self.close_fn)]
        if s.all_res():
            opts.append((1, self.peek_res))
        opts.append((W_VAR, self.new_var))
        if s.all_vars():
            opts += [(W_VAR, self.var_print), (W_VAR, self.var_move)]
        if fixed_vars(s):
            opts.append((W_VAR, self.var_fill))
        if len(fixed_vars(s)) >= 2:
            opts.append((1, self.var_copy))
        if growable_vars(s):
            opts += [(W_VAR, self.var_push), (1, self.var_clear)]
        if depth < 3:
            opts.append((2, self.if_stmt))
        if depth < 2:
            opts.append((2, self.while_stmt))
        opts.append((1, self.exit_if))
        weights = [w for w, _ in opts]
        fn = self.rng.choices(opts, weights)[0][1]
        fn(s, depth, ind, out)

    def block(self, parent, depth, ind, loop, count):
        sc = Scope(parent, loop)
        lines = []
        for _ in range(count):
            self.stmt(sc, depth, ind, lines)
        for r in sc.res:
            lines.append("    " * ind + f"discard {r}.close();")
        return lines

    def new_bytes(self, s, depth, ind, out):
        n = self.fresh("b")
        out.append("    " * ind + f"let {n} = bytes_new({self.rng.randint(2, 10)});")
        s.bytes.append(n)

    def new_res(self, s, depth, ind, out):
        n = self.fresh("f")
        out.append("    " * ind + f"let {n} = Doc{{fd: {self.rng.randint(0, 9)}}};")
        s.res.append(n)

    def print_fn(self, s, depth, ind, out):
        pad = "    " * ind
        if self.rng.random() < 0.5:
            out.append(pad + f'print("t{self.fresh("")}");')
        else:
            out.append(pad + f"print(sum_to({self.rng.randint(0, 5)}));")

    def enum_match(self, s, depth, ind, out):
        pad = "    " * ind
        st, v = self.fresh("st"), self.fresh("v")
        out.append(pad + f"let {st} = if {self.cond()} {{ Step::Halt }} else {{ Step::Go({self.rng.randint(0, 9)}) }};")
        out.append(pad + f"match {st} {{")
        out.append(pad + f"    Step::Go({v}) => {{ print({v}); }}")
        out.append(pad + '    Step::Halt => { print("halt"); }')
        out.append(pad + "}")

    def wide_read(self, s, depth, ind, out):
        pad = "    " * ind
        x = self.rng.choice(s.all_bytes() + fixed_vars(s))
        out.append(pad + f"if bytes_len({x}) >= 8 {{")
        out.append(pad + f"    print(bytes_get_i8({x}, 0), bytes_get_u16({x}, 0), bytes_get_u32({x}, 0), bytes_get_u64({x}, 0));")
        out.append(pad + "} else {")
        out.append(pad + f"    if bytes_len({x}) >= 1 {{")
        out.append(pad + f"        print(bytes_get_i8({x}, 0));")
        out.append(pad + "    }")
        out.append(pad + "}")

    def print_len(self, s, depth, ind, out):
        x = self.rng.choice(s.all_bytes())
        form = self.rng.choice([f"bytes_len({x})", f"peek_b({x})"])
        out.append("    " * ind + f"print({form});")

    def move_pass(self, s, depth, ind, out):
        x = self.rng.choice(s.bytes)
        n = self.fresh("b")
        out.append("    " * ind + f"let {n} = pass_b({x});")
        s.bytes.remove(x)
        s.bytes.append(n)

    def move_maybe(self, s, depth, ind, out):
        x = self.rng.choice(s.bytes)
        n = self.fresh("b")
        out.append("    " * ind + f"let {n} = maybe_pass({x}, {self.cond()});")
        s.bytes.remove(x)
        s.bytes.append(n)

    def move_consume(self, s, depth, ind, out):
        x = self.rng.choice(s.bytes)
        out.append("    " * ind + f"print(consume_b({x}));")
        s.bytes.remove(x)

    def close_res(self, s, depth, ind, out):
        x = self.rng.choice(s.res)
        out.append("    " * ind + f"discard {x}.close();")
        s.res.remove(x)

    def close_fn(self, s, depth, ind, out):
        x = self.rng.choice(s.res)
        flag = "true" if self.rng.random() < 0.5 else "false"
        out.append("    " * ind + f"print(close_d({x}, {flag}));")
        s.res.remove(x)

    def peek_res(self, s, depth, ind, out):
        x = self.rng.choice(s.all_res())
        out.append("    " * ind + f"print(peek_d({x}));")

    def if_stmt(self, s, depth, ind, out):
        pad = "    " * ind
        out.append(pad + f"if {self.cond()} {{")
        out += self.block(s, depth + 1, ind + 1, False, self.rng.randint(1, 3))
        if self.rng.random() < 0.5:
            out.append(pad + "} else {")
            out += self.block(s, depth + 1, ind + 1, False, self.rng.randint(1, 3))
        out.append(pad + "}")

    def while_stmt(self, s, depth, ind, out):
        pad = "    " * ind
        iv = self.fresh("i")
        limit = self.rng.randint(1, 3)
        out.append(pad + f"var {iv} = 0;")
        out.append(pad + f"while {iv} < {limit} {{")
        out += self.block(s, depth + 1, ind + 1, True, self.rng.randint(1, 3))
        out.append(pad + f"    {iv} = {iv} + 1;")
        out.append(pad + "}")

    def exit_if(self, s, depth, ind, out):
        """A conditional break out of a loop; it closes the resources of the scopes it leaves.

        `return;` is not used: the prototype's parser wants a value after `return`, and main returns nothing.
        Early returns from functions are covered by the close_d helper.
        """
        if not s.in_loop():
            return self.print_fn(s, depth, ind, out)
        pad = "    " * ind
        leaving = []
        for sc in s.chain():
            leaving += sc.res
            if sc.loop:
                break
        out.append(pad + f"if {self.cond()} {{")
        for r in leaving:
            out.append(pad + f"    discard {r}.close();")
        out.append(pad + "    break;")
        out.append(pad + "}")

    def new_plain(self, s, depth, ind, out):
        """A plain (not unique) Bytes: borrowed only, never moved into a unique parameter or mutated."""
        pad = "    " * ind
        p = self.fresh("p")
        out.append(pad + f'let {p} = bytes_from_str("{self.rng.choice(["ab", "xyz", "hello"])}");')
        out.append(pad + f"print(bytes_len({p}));")

    # ---- var bindings, var parameters, growable Bytes, reassign-after-move (lane 010 step 6) ----

    def new_var(self, s, depth, ind, out):
        pad = "    " * ind
        n = self.fresh("v")
        if self.rng.random() < 0.5:
            out.append(pad + f"var {n} = bytes_new({self.rng.randint(2, 10)});")
            s.vars.append((n, False))
        else:
            out.append(pad + f"var {n} = bytes_with_cap({self.rng.randint(1, 6)});")
            s.vars.append((n, True))

    def var_print(self, s, depth, ind, out):
        x, _ = self.rng.choice(s.all_vars())
        out.append("    " * ind + f"print(bytes_len({x}));")

    def var_fill(self, s, depth, ind, out):
        """A bare var binding passed to a var parameter, which writes it in place (index 1 is in bounds)."""
        pad = "    " * ind
        x = self.rng.choice(fixed_vars(s))
        fn = self.rng.choice(["fill_v", "fwd_v"])
        out.append(pad + f"{fn}({x}, {self.rng.randint(0, 9)});")
        out.append(pad + f"print(bytes_get_be({x}, 1, 1));")

    def var_copy(self, s, depth, ind, out):
        """Two distinct var roots in one call: one var parameter, one borrow."""
        pad = "    " * ind
        dst, src = self.rng.sample(fixed_vars(s), 2)
        out.append(pad + f"copy_v({dst}, {src});")
        out.append(pad + f"print(bytes_get_be({dst}, 0, 1));")

    def var_move(self, s, depth, ind, out):
        """A var moved into a unique parameter and reassigned, in one statement or split in two.

        The reassignment follows the move on the same straight-line path, so the var is live at every statement
        boundary (the loop back-edge included). A growable var is reset with bytes_with_cap, so it stays growable;
        pass_b writes index 0 and needs a non-empty buffer, so a growable var only takes consume_b or maybe_pass.
        """
        pad = "    " * ind
        x, grow = self.rng.choice(s.all_vars())
        if grow:
            kind = self.rng.choice(["inplace_maybe", "split_maybe", "split_consume"])
            init = f"bytes_with_cap({self.rng.randint(1, 6)})"
        else:
            kind = self.rng.choice(["inplace_pass", "inplace_maybe", "split_pass", "split_maybe", "split_consume"])
            init = f"bytes_new({self.rng.randint(2, 6)})"
        cond = self.cond()
        if kind == "inplace_pass":
            out.append(pad + f"{x} = pass_b({x});")
        elif kind == "inplace_maybe":
            out.append(pad + f"{x} = maybe_pass({x}, {cond});")
        elif kind == "split_consume":
            out.append(pad + f"print(consume_b({x}));")
            out.append(pad + f"{x} = {init};")
        else:
            n = self.fresh("b")
            call = f"pass_b({x})" if kind == "split_pass" else f"maybe_pass({x}, {cond})"
            out.append(pad + f"let {n} = {call};")
            out.append(pad + f"{x} = {init};")
            s.bytes.append(n)

    def var_push(self, s, depth, ind, out):
        """Pushes into a growable var; the read-back is at index 0, which the pushes just filled."""
        pad = "    " * ind
        g = self.rng.choice(growable_vars(s))
        for _ in range(self.rng.randint(1, 3)):
            out.append(pad + f"bytes_push_be({g}, 1, {self.rng.randint(0, 9)});")
        out.append(pad + f"print(bytes_len({g}), bytes_get_be({g}, 0, 1));")

    def var_clear(self, s, depth, ind, out):
        pad = "    " * ind
        g = self.rng.choice(growable_vars(s))
        out.append(pad + f"bytes_clear({g});")
        out.append(pad + f"print(bytes_len({g}), bytes_cap({g}));")

    # ---- deliberate violations, each self-contained at the top level of main ----

    def inject(self, kind):
        b, f, i = self.fresh("b"), self.fresh("f"), self.fresh("i")
        if kind == "use_after_move":
            return [f"let {b} = bytes_new(2);", f"print(consume_b({b}));", f"print(bytes_len({b}));"]
        if kind == "leak_res":
            return [f"let {f} = Doc{{fd: 1}};", f"print(peek_d({f}));"]
        if kind == "double_close":
            return [f"let {f} = Doc{{fd: 1}};", f"discard {f}.close();", f"discard {f}.close();"]
        if kind == "loop_move":
            return [
                f"let {b} = bytes_new(2);",
                f"var {i} = 0;",
                f"while {i} < 2 {{",
                f"    print(consume_b({b}));",
                f"    {i} = {i} + 1;",
                "}",
            ]
        if kind == "branch_move":
            return [f"let {b} = bytes_new(2);", "if true {", f"    print(consume_b({b}));", "}", f"print(bytes_len({b}));"]
        if kind == "return_open":
            return [f"let {f} = Doc{{fd: 2}};", f"print(early_leak({f}, true));"]
        if kind == "borrow_mut":
            return [f"let {b} = bytes_new(2);", f"print(mut_borrow({b}));"]
        if kind == "var_arg_let":
            return [f"let {b} = bytes_new(2);", f"fill_v({b}, 1);", f"print(bytes_get_be({b}, 1, 1));"]
        if kind == "var_arg_read":
            return [f"var {b} = bytes_new(2);", f"fill_n({b}, bytes_len({b}));"]
        if kind == "var_use_after_move":
            return [f"var {b} = bytes_new(2);", f"print(consume_b({b}));", f"print(bytes_len({b}));"]
        if kind == "var_loop_move":
            return [
                f"var {b} = bytes_new(2);",
                f"var {i} = 0;",
                f"while {i} < 2 {{",
                f"    print(consume_b({b}));",
                f"    {i} = {i} + 1;",
                "}",
            ]
        if kind == "runtime_oob":
            return [f"let {b} = bytes_new(2);", f"print(bytes_get({b}, 9));"]
        raise ValueError(kind)

    def main_chunks(self):
        top = Scope(None)
        chunks = []
        use_ch = self.rng.random() < 0.5
        if use_ch:
            ch, dn, hc, hp, t = (self.fresh(p) for p in ("ch", "dn", "hc", "hp", "t"))
            n = self.rng.randint(1, 3)
            nrecv = n + (1 if self.rng.random() < 0.1 else 0)  # sometimes one receive too many: a deadlock
            chunks.append([
                f"let {ch} = channel({self.rng.randint(1, 2)}, Block);",
                f"let {dn} = channel(1, Block);",
                f"let {hc} = spawn cons({ch}, {nrecv}, {dn});",
                f"let {hp} = spawn prod({ch}, {n});",
                f"let {t} = recv({dn});",
                f"print({t});",
                f"discard {hp}.join();",
                f"discard {hc}.join();",
            ])
        for _ in range(self.rng.randint(3, 7)):
            chunk = []
            self.stmt(top, 0, 1, chunk)
            chunks.append(chunk)
        chunks.append([f"discard {r}.close();" for r in top.res])
        if self.bad is not None:
            inj = ["    " + line for line in self.inject(self.bad)]
            chunks.insert(self.rng.randint(0, len(chunks)), inj)
        return use_ch, chunks

    def program(self, seed):
        use_ch, chunks = self.main_chunks()
        body = [line for chunk in chunks for line in chunk]
        body_text = "\n".join(body)
        head = "pub fn main() with Spawn, Suspend {" if use_ch else "pub fn main() {"
        main_lines = [head] + body + ["}"]
        needed = {name for name in HELPER_ORDER if re.search(r"\b" + name + r"\(", body_text)}
        for name in list(needed):
            needed.update(HELPER_DEPS.get(name, []))
        helpers = [name for name in HELPER_ORDER if name in needed]
        helper_lines = []
        for name in helpers:
            helper_lines += [line.replace("@K@", str(self.k)) for line in HELPERS[name]]
            helper_lines.append("")
        helper_text = "\n".join(helper_lines)
        prelude = []
        if "Doc" in body_text or "Doc" in helper_text:
            prelude += [PRELUDE_ERROR, PRELUDE_DOC]
        if "Step::" in body_text:
            prelude.append(PRELUDE_STEP)
        text_lines = [f"// fuzz seed {seed} (tools/fuzz_checker.py); injected: {self.bad or 'none'}"]
        text_lines += prelude
        if prelude:
            text_lines.append("")
        text_lines += helper_lines + main_lines
        return "\n".join(text_lines) + "\n"


def generate(seed):
    """The program for a seed, and the injected violation (or None)."""
    g = Gen(seed)
    return g.program(seed), g.bad


# ---- running the checker ----

def cpu_used():
    own = resource.getrusage(resource.RUSAGE_SELF)
    kids = resource.getrusage(resource.RUSAGE_CHILDREN)
    return own.ru_utime + own.ru_stime + kids.ru_utime + kids.ru_stime


def run(argv, timeout, env=None):
    """(returncode or None on timeout, stdout bytes, stderr text)."""
    try:
        p = subprocess.run(argv, capture_output=True, timeout=timeout, env=env)
    except subprocess.TimeoutExpired:
        return None, b"", "timeout"
    return p.returncode, p.stdout, p.stderr.decode(errors="replace")


def panicked(rc, err):
    return rc is not None and (rc == 101 or rc < 0 or "panicked" in err)


def first_line(text):
    for line in text.splitlines():
        if line.strip():
            return line.strip()[:200]
    return ""


def check(src, work, baseline_live):
    """Runs every property on one program file. Returns a dict with outcome, reason, detail, accepted, live."""
    res = {"outcome": None, "accepted": False, "reason": None, "detail": "", "live": None}
    interp_rc, out, err = run([BIN, src], INTERP_TIMEOUT)
    if interp_rc is None:
        return dict(res, outcome="fail", reason="interp-timeout", detail="interpreter ran past 10 s")
    if panicked(interp_rc, err):
        return dict(res, outcome="fail", reason="interp-panic", detail=first_line(err))
    accepted = interp_rc == 0 or (interp_rc == 1 and b"step 1: " in out)
    if not accepted:
        return dict(res, outcome="rejected", detail=first_line(err))
    res["accepted"] = True

    c_path = os.path.join(work, "prog.c")
    rc, _, err = run([BIN, "--emit-c", src, "-o", c_path], EMIT_TIMEOUT)
    if rc is None:
        return dict(res, outcome="fail", reason="emit-timeout")
    if panicked(rc, err):
        return dict(res, outcome="fail", reason="emit-panic", detail=first_line(err))
    if rc != 0:
        if "cgen: unsupported" in err:
            return dict(res, outcome="unsupported", detail=first_line(err))
        return dict(res, outcome="fail", reason="emit-failed", detail=first_line(err))

    bin_path = os.path.join(work, "prog")
    rc, _, err = run(["gcc"] + GCC_FLAGS + ["-o", bin_path, c_path], GCC_TIMEOUT)
    if rc is None:
        return dict(res, outcome="fail", reason="gcc-timeout")
    if rc != 0:
        return dict(res, outcome="fail", reason="gcc-failed", detail=first_line(err))

    env = dict(os.environ, ASAN_OPTIONS="detect_leaks=1", CAIMAN_STATS="1")
    rc2, out2, err2 = run([bin_path], C_TIMEOUT, env=env)
    if rc2 is None:
        return dict(res, outcome="fail", reason="c-timeout")
    if out2 != out:
        return dict(res, outcome="fail", reason="stdout-mismatch", detail=first_line(err2))
    if rc2 != interp_rc:
        return dict(res, outcome="fail", reason="exit-mismatch", detail=f"C {rc2}, interpreter {interp_rc}")
    if "Sanitizer" in err2 or "runtime error:" in err2:
        return dict(res, outcome="fail", reason="sanitizer", detail=first_line(err2))
    stats = [line for line in err2.splitlines() if line.startswith("stats:")]
    if not stats or " live=" not in stats[-1]:
        res["detail"] = "no stats line"
        res["outcome"] = "pass"
        return res
    live = int(stats[-1].split(" live=")[1].split()[0])
    res["live"] = live
    # Channels and spawned riverflows leave 2 to 3 runtime blocks each until process exit (measured in lane 004),
    # so the leak property only applies to programs without them that exit normally (a trap leaves live blocks); a leak is MORE live blocks than the baseline.
    _text = open(src).read()
    uses_conc = "spawn " in _text or "channel(" in _text
    # One-time runtime blocks (measured): empty main 4, `print` +1, a resource value +1. baseline_live is the
    # print-only program, so a resource adds one more.
    expected = baseline_live + (1 if "Doc{" in _text else 0)
    if rc2 == 0 and not uses_conc and live > expected:
        return dict(res, outcome="fail", reason="live-mismatch", detail=f"live={live}, expected {expected}")
    res["outcome"] = "pass"
    return res


BASELINE_SRC = 'pub fn main() { print("end"); }\n'


def measure_baseline(work):
    os.makedirs(work, exist_ok=True)
    src = os.path.join(work, "baseline.cm")
    with open(src, "w") as f:
        f.write(BASELINE_SRC)
    c_path = os.path.join(work, "baseline.c")
    rc, _, err = run([BIN, "--emit-c", src, "-o", c_path], EMIT_TIMEOUT)
    if rc != 0:
        raise SystemExit(f"baseline --emit-c failed: {err.strip()}")
    bin_path = os.path.join(work, "baseline")
    rc, _, err = run(["gcc"] + GCC_FLAGS + ["-o", bin_path, c_path], GCC_TIMEOUT)
    if rc != 0:
        raise SystemExit(f"baseline gcc failed: {err.strip()}")
    env = dict(os.environ, ASAN_OPTIONS="detect_leaks=1", CAIMAN_STATS="1")
    rc, _, err = run([bin_path], C_TIMEOUT, env=env)
    stats = [line for line in err.splitlines() if line.startswith("stats:")]
    if rc != 0 or not stats:
        raise SystemExit(f"baseline run failed (exit {rc}): {err.strip()}")
    return int(stats[-1].split(" live=")[1].split()[0])


# ---- driver ----

def process_seed(seed, out_dir, baseline_live):
    work = os.path.join(out_dir, "work", str(seed))
    os.makedirs(work, exist_ok=True)
    src = os.path.join(work, "prog.cm")
    text, bad = generate(seed)
    with open(src, "w") as f:
        f.write(text)
    t0 = cpu_used()
    try:
        r = check(src, work, baseline_live)
    except Exception as e:  # a harness bug is reported, not hidden
        r = {"outcome": "fail", "reason": "harness-error", "detail": repr(e), "accepted": False, "live": None}
    cpu = cpu_used() - t0
    rec = {"seed": seed, "outcome": r["outcome"], "accepted": r["accepted"], "reason": r.get("reason"),
           "detail": r.get("detail", ""), "cpu_s": round(cpu, 3), "inject": bad, "live": r.get("live")}
    if r["outcome"] == "fail":
        shutil.copy(src, os.path.join(out_dir, f"fail_{seed}.cm"))
        c_path = os.path.join(work, "prog.c")
        if os.path.exists(c_path):
            shutil.copy(c_path, os.path.join(out_dir, f"fail_{seed}.c"))
        with open(os.path.join(out_dir, f"fail_{seed}.txt"), "w") as f:
            f.write(f"seed {seed}\nreason {r['reason']}\ndetail {rec['detail']}\ninjected {bad}\n")
    shutil.rmtree(work, ignore_errors=True)
    return rec


class Tally:
    def __init__(self):
        self.run = 0
        self.accepted = 0
        self.rejected = 0
        self.unsupported = 0
        self.passed = 0
        self.failures = {}
        self.reject_reasons = {}

    def add(self, rec):
        self.run += 1
        if rec["accepted"]:
            self.accepted += 1
        if rec["outcome"] == "rejected":
            self.rejected += 1
            key = rec["detail"][:60]
            self.reject_reasons[key] = self.reject_reasons.get(key, 0) + 1
        elif rec["outcome"] == "fail":
            self.failures[rec["reason"]] = self.failures.get(rec["reason"], 0) + 1
        elif rec["outcome"] == "unsupported":
            self.unsupported += 1
        else:
            self.passed += 1


def write_record(path, rec, lock):
    with lock:
        with open(path, "a") as f:
            f.write(json.dumps(rec) + "\n")


def summary(tally, cpu):
    total = max(tally.run, 1)
    print(f"programs run: {tally.run}")
    print(f"accepted by the front end: {tally.accepted} ({100.0 * tally.accepted / total:.1f}%)")
    print(f"rejected: {tally.rejected}")
    print(f"unsupported by the C backend: {tally.unsupported}")
    print(f"passing (accepted and every property holds): {tally.passed}")
    print(f"failures by reason: {tally.failures if tally.failures else 'none'}")
    print(f"CPU seconds used: {cpu:.1f}")
    per_hour = tally.run / (cpu / 3600.0) if cpu > 0 else 0.0
    print(f"programs per CPU-hour: {per_hour:.0f}")
    if tally.reject_reasons:
        top = sorted(tally.reject_reasons.items(), key=lambda kv: -kv[1])[:5]
        print("top rejection messages: " + "; ".join(f"{n}x {m}" for m, n in top))


def ddmin(lines, test):
    """Chunked delta debugging on lines: keeps a deletion while test(candidate) still holds."""
    n = 2
    while len(lines) >= 2:
        chunk = -(-len(lines) // n)
        reduced = False
        for i in range(0, len(lines), chunk):
            cand = lines[:i] + lines[i + chunk:]
            if cand and test(cand):
                lines = cand
                n = max(n - 1, 2)
                reduced = True
                break
        if not reduced:
            if n >= len(lines):
                break
            n = min(len(lines), n * 2)
    return lines


def minimize(seed, out_dir, baseline_live):
    fail_src = os.path.join(out_dir, f"fail_{seed}.cm")
    if os.path.exists(fail_src):
        with open(fail_src) as f:
            text = f.read()
    else:
        text, _ = generate(seed)
    work = os.path.join(out_dir, "work", f"min_{seed}")
    os.makedirs(work, exist_ok=True)
    src = os.path.join(work, "prog.cm")

    def result(lines):
        with open(src, "w") as f:
            f.write("\n".join(lines) + "\n")
        return check(src, work, baseline_live)

    lines = text.rstrip("\n").split("\n")
    first = result(lines)
    if first["outcome"] != "fail":
        shutil.rmtree(work, ignore_errors=True)
        raise SystemExit(f"seed {seed} does not fail (outcome {first['outcome']}); nothing to minimize")
    reason = first["reason"]
    print(f"minimizing seed {seed}: reason {reason}, {len(lines)} lines")
    minimal = ddmin(lines, lambda cand: result(cand)["outcome"] == "fail" and result(cand)["reason"] == reason)
    final = "\n".join(minimal) + "\n"
    dest = os.path.join(out_dir, f"min_{seed}.cm")
    with open(dest, "w") as f:
        f.write(final)
    shutil.rmtree(work, ignore_errors=True)
    print(f"minimal program: {len(minimal)} lines, reason {reason}, written to {dest}")
    return 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--seeds", help="A:B, the seeds range(A, B)")
    ap.add_argument("--minimize", type=int, metavar="SEED", help="delta-debug the failing program of SEED")
    ap.add_argument("--jobs", type=int, default=1)
    ap.add_argument("--budget-cpu-seconds", type=float, default=DEFAULT_BUDGET)
    ap.add_argument("--out", default=DEFAULT_OUT)
    args = ap.parse_args(argv)

    out_dir = args.out if os.path.isabs(args.out) else os.path.join(REPO, args.out)
    os.makedirs(out_dir, exist_ok=True)
    if not os.path.exists(BIN):
        raise SystemExit(f"missing release binary {BIN}; build it first")
    start_cpu = cpu_used()
    baseline_live = measure_baseline(os.path.join(out_dir, "work", "baseline"))
    print(f"baseline live blocks: {baseline_live}")

    if args.minimize is not None:
        return minimize(args.minimize, out_dir, baseline_live)
    if not args.seeds:
        raise SystemExit("give --seeds A:B or --minimize SEED")
    a, b = (int(x) for x in args.seeds.split(":"))
    budget = args.budget_cpu_seconds
    results = os.path.join(out_dir, "results.jsonl")
    lock = threading.Lock()
    tally = Tally()

    def over_budget():
        return cpu_used() - start_cpu >= budget

    seeds = iter(range(a, b))
    with ThreadPoolExecutor(max_workers=max(1, args.jobs)) as ex:
        inflight = set()

        def submit_next():
            if over_budget():
                return
            seed = next(seeds, None)
            if seed is not None:
                inflight.add(ex.submit(process_seed, seed, out_dir, baseline_live))

        for _ in range(max(1, args.jobs)):
            submit_next()
        while inflight:
            done, _ = wait(inflight, return_when=FIRST_COMPLETED)
            for fut in done:
                inflight.discard(fut)
                rec = fut.result()
                tally.add(rec)
                write_record(results, rec, lock)
                submit_next()
    cpu = cpu_used() - start_cpu
    summary(tally, cpu)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
