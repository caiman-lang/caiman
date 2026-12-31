#!/usr/bin/env python3
"""Deadline sweep of the operations C charges an on_unwind handler (lane 541, B-1004). Stdlib only.

Status: current
Area: tools
Covers: unknown

An `on_unwind(self) deadline D` handler spends one operation of the interpreter per `Op` (interp.rs `exec`). For every D
from 1 to the end of the run of a shape (the smallest D at which the interpreter prints what it prints with a huge
deadline, plus 3), the output of `--run-mir`, of C at -O0 and of C at -O2 must equal the interpreter's output at the same D
(stdout and exit code). The C is compiled once per shape with a sentinel deadline, and the sentinel is patched in a copy of
the binary for each D (reusing `run`, `build_c` and `patched_runs` of tools/tail_sweep.py, which does not change).

  python3 tools/tick_sweep.py --new BIN [--shape NAME ...] [--group fail|pin|extra] [--engines mir,c-O0,c-O2]

Exit 0 when every shape of every selected group agrees at every deadline (MATCH); 1 when one differs (DIFFER). A shape
whose `--run-mir` says "is not lowered to MIR yet" is compared without that engine, and the tool prints which.
The oracle is the interpreter run live, so there is no golden file. Generated files go to a temporary directory.
"""
import argparse
import concurrent.futures
import os
import resource
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import tail_sweep as ts  # noqa: E402  (run, build_c, patched_runs, SENT)

ROOT = os.path.dirname(HERE)
TEMPLATES = os.path.join(ROOT, "prototype", "tests", "tick_sweep")
HUGE = 1000000
CAP = 400  # the largest deadline the interpreter is probed at to find the end of a run
WORKERS = 4

SKEL = """resource type Link closes AppError { fd: Int, on_unwind(self) deadline DL {
    print("start");
    BODY
    print("end");
    discard self.close();
} }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
DECLS
fn holder() with Suspend {
    let c = Link{fd: 1};
    yield();
    discard c.close();
}
pub fn main() with Spawn, Suspend {
    let h = spawn holder();
    yield();
    cancel(h);
    yield(); yield(); yield(); yield(); yield(); yield();
    print("main done")
}
"""

ENUM_A = "enum Sh { A(Int), B }"
ENUM_ABC = "enum Sh { A, B, C }"
LOOP = "var i = 0; var s = 0; while i < 5 { s = s + i; i = i + 1; }"
SHAPE_T = "struct P { x: Int, y: Int }"
RD = "fn rd(n: Int): Result[AppError, Int] { Ok(n) }"

# (name, group, decls, body, lowered to MIR). The 24 shapes of the lane goal F2 that differ on the base, then the 22 pins
# (equal in every engine on the base and after), then the extra shapes of step 1 (a form the analysis did not cover).
FAIL = [
    ("f01_loop5", "", LOOP, True),
    ("f02_loop0", "", "var i = 0; var s = 0; while i < 0 { s = s + i; i = i + 1; }", True),
    ("f03_break", "", "var i = 0; while i < 5 { i = i + 1; if i == 3 { break; } }", True),
    ("f04_continue", "", "var i = 0; var s = 0; while i < 4 { i = i + 1; if i == 2 { continue; } s = s + i; }", True),
    ("f05_loop_let", "", "var i = 0; while i < 3 { let t = i; i = i + 1; }", True),
    ("f06_nested", "", "var i = 0; while i < 2 { var j = 0; while j < 2 { j = j + 1; } i = i + 1; }", True),
    ("f07_var_only_fn", "fn g(n: Int): Int { var b = bytes_new(4); n + 1 }", "let r = g(self.fd);", True),
    ("f08_var_only_block", "fn g(n: Int): Int { { var a = 1; n + a } }", "let r = g(self.fd);", True),
    ("f09_match_first", ENUM_ABC, "let e = Sh::A; let r = match e { Sh::A => 1, Sh::B => 2, Sh::C => 3 };", True),
    ("f10_match_second", ENUM_A, "let e = Sh::B; let r = match e { Sh::A(x) => x, Sh::B => 0 };", True),
    ("f11_match_third", ENUM_ABC, "let e = Sh::C; let r = match e { Sh::A => 1, Sh::B => 2, Sh::C => 3 };", True),
    ("f12_match_binder", ENUM_A, "let e = Sh::A(3); let r = match e { Sh::A(x) => x, Sh::B => 0 };", True),
    (
        "f13_match_option",
        "fn g(n: Int): Int { let o = Some(n); match o { Some(x) => x + 1, None => 0 } }",
        "let r = g(self.fd);",
        True,
    ),
    (
        "f14_match_result",
        "",
        "let e: Result[AppError, Int] = Ok(1); let t = match e { Ok(x) => x, Err(_) => 0 };",
        True,
    ),
    ("f15_is_binder", "", "let o = Some(3); var s = 0; if o is Some(x) { s = x; }", True),
    ("f16_is_wild", "", "let o = Some(3); var s = 0; if o is Some(_) { s = 1; }", True),
    ("f17_is_not", "", "let o = Some(3); var s = 0; if o is not Some(_) { s = 1; }", True),
    ("f18_var_arg", "fn h(x: var Int) { x = x + 1; }", "var x = 1; h(x);", True),
    (
        "f19_dyn_call",
        "sealed trait Sh { fn area(self): Int; }\nstruct Ci { r: Int }\nimpl Sh for Ci { fn area(self): Int { self.r } }\n"
        "fn g(n: Int): Int { let d: dyn Sh = Ci { r: n }; d.area() }",
        "let r = g(self.fd);",
        True,
    ),
    ("f20_vec_index", "", "let v = [1, 2]; let t = v[0] + v[1];", False),
    ("f21_vec_len", "", "let v = [1, 2, 3]; let a = vec_len(v);", False),
    (
        "f22_tail_in_arm",
        ENUM_A + "\nfn tm(n: Int, e: Sh): Int { match e { Sh::A(x) => if n == 0 { x } else { tm(n - 1, Sh::A(x + 1)) }, Sh::B => 0 } }",
        "let r = tm(3, Sh::A(1));",
        True,
    ),
]

PINS = [
    ("n01_call", "fn f1(n: Int): Int { n + 1 }", "let r = f1(self.fd);", True),
    ("n02_suspending_call", "fn sc(n: Int): Int with Suspend { yield(); n + 1 }", "let r = sc(self.fd);", True),
    ("n03_if_else", "", "var s = 0; if self.fd > 0 { s = 1; } else { s = 2; }", True),
    ("n04_if_else_let", "", "var s = 0; if self.fd > 0 { let t = 4; s = t; } else { let u = 5; s = u; }", True),
    ("n05_early_return", "fn er(n: Int): Int { if n > 0 { return n; } 0 }", "let r = er(self.fd);", True),
    ("n06_struct_field", SHAPE_T, "let p = P { x: 1, y: self.fd }; let r = p.x + p.y;", True),
    ("n07_destructure", SHAPE_T, "let p = P { x: 1, y: self.fd }; let P { x, y } = p; let r = x + y;", True),
    ("n08_and_not", "", "let b = self.fd > 0 && !(self.fd > 5);", True),
    ("n09_str_concat", "", 'let s = "a" + "b";', True),
    ("n10_float", "", "let f = 1.5 * 2.0 + 0.5;", True),
    ("n11_neg_not", "", "let a = -self.fd; let b = ~self.fd;", True),
    (
        "n12_self_tail",
        "fn cnt(n: Int, acc: Int): Int { if n == 0 { acc } else { cnt(n - 1, acc + 1) } }",
        "let r = cnt(4, 0);",
        True,
    ),
    (
        "n13_recursion",
        "fn fib(n: Int): Int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }",
        "let r = fib(4);",
        True,
    ),
    ("n14_field_assign", SHAPE_T, "var p = P { x: 1, y: 2 }; p.x = 5;", True),
    ("n15_vec_index_assign", "", "var v = [1, 2, 3]; v[1] = 9;", False),
    ("n16_channel", "", "let (tx, rx) = channel(2, Block); discard send(tx, 1);", True),
    ("n17_arena", "", "arena a budget 200 { let b = bytes_new_in(a, 10); }", True),
    (
        "n18_with",
        "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n"
        "fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }\n"
        "fn wb(n: Int): Result[AppError, Int] { with d = mk(n)? { Ok(d.fd) } }",
        "discard wb(self.fd);",
        True,
    ),
    (
        "n19_try",
        RD,
        "let t = try { let a = rd(1)?; Ok(a + 100) }; discard t;",
        True,
    ),
    (
        "n20_mutating_builtin",
        "",
        "var b = bytes_new(8); bytes_set(b, 0, 1); bytes_push_be(b, 5, 2); bytes_clear(b);",
        True,
    ),
    ("n21_spawn_join", "fn w(n: Int): Int with Suspend { n + 1 }", "let h = spawn w(self.fd); let r = h.join();", True),
    (
        "n22_question",
        RD + "\nfn q(n: Int): Result[AppError, Int] { let a = rd(n)?; Ok(a + 1) }",
        "discard q(self.fd);",
        True,
    ),
]

# Step 1 of the lane: forms the analysis of the goal did not cover.
EXTRA = [
    (
        "x01_loop_returns",
        "fn lr(n: Int): Int { var i = 0; while i < 5 { if i == n { return i; } i = i + 1; } 0 }",
        "let r = lr(self.fd);",
        True,
    ),
    (
        "x02_arm_returns",
        ENUM_A + "\nfn ar(e: Sh): Int { match e { Sh::A(x) => { return x; }, Sh::B => 0 } }",
        "let r = ar(Sh::A(self.fd));",
        True,
    ),
    (
        "x03_yield_in_loop",
        "fn yl(n: Int): Int with Suspend { var i = 0; var s = 0; while i < 3 { yield(); s = s + i; i = i + 1; } s + n }",
        "let r = yl(self.fd);",
        True,
    ),
    (
        "x04_with_in_loop",
        "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n"
        "fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }\n"
        "fn wl(n: Int): Result[AppError, Int] { var i = 0; var s = 0; while i < 2 { with d = mk(n)? { s = s + d.fd; } i = i + 1; } Ok(s) }",
        "discard wl(self.fd);",
        True,
    ),
    (
        "x05_match_in_loop_continue",
        ENUM_A + "\nfn mc(n: Int): Int { var i = 0; var s = 0; while i < 4 { i = i + 1; let e = if i == 2 { Sh::B } else { Sh::A(i) }; match e { Sh::A(x) => { s = s + x; }, Sh::B => { continue; } } } s + n }",
        "let r = mc(self.fd);",
        True,
    ),
    (
        "x06_break_nested",
        "",
        "var i = 0; while i < 3 { var j = 0; while j < 3 { j = j + 1; if j == 2 { break; } } i = i + 1; }",
        True,
    ),
    (
        "x07_match_loop_break",
        ENUM_A + "\nfn mb(n: Int): Int { var i = 0; while i < 5 { i = i + 1; match Sh::A(i) { Sh::A(x) => { if x == n { break; } }, Sh::B => {} } } i }",
        "let r = mb(self.fd + 2);",
        True,
    ),
    (
        "x08_match_wild_arm",
        ENUM_A,
        "let e = Sh::B; let r = match e { Sh::A(_) => 1, _ => 2 };",
        True,
    ),
    (
        "x09_match_whole_binder",
        "",
        "let r = match self.fd { n => n + 1 };",
        True,
    ),
    (
        "x10_match_nested_calls",
        "fn id(n: Int): Int { n }\nfn mm(o: Option[Int]): Int { match o { Some(x) => id(x) + id(1), None => id(0) } }",
        "let r = mm(Some(self.fd));",
        True,
    ),
    ("x11_var_arg_in_loop", "fn h(x: var Int) { x = x + 1; }", "var x = 1; var i = 0; while i < 3 { h(x); i = i + 1; }", True),
    (
        "x12_var_arg_two",
        "fn h2(a: var Int, b: var Int) { a = a + b; }",
        "var a = 1; var b = 2; h2(a, b);",
        True,
    ),
    ("x13_vec_len_two", "", "let v = [1, 2, 3]; let a = vec_len(v) + vec_len(v);", False),
    ("x15_vec_push_pop", "", "var v = [1, 2]; vec_push(v, 3); let a = vec_pop(v);", False),
    ("x16_vec_swap_clear", "", "var v = [1, 2, 3]; vec_swap(v, 0, 2); vec_clear(v);", False),
    ("x17_vec_fill_new", "", "let v = vec_fill(3, 7); var w: Vec[Int] = vec_new(); vec_push(w, 1);", False),
    ("x18_vec_index_of_name", "", "let v = [1, 2, 3]; let i = 1; let t = v[i];", False),
    ("x19_vec_len_of_literal", "", "let a = vec_len([1, 2, 3]);", False),
    ("x20_retry", "idempotent fn idem(): Int { 3 }", "let a = retry(idem);", True),
    (
        "x21_race",
        "fn slow(): Int with Suspend { yield(); yield(); 1 }\nfn fast(): Int with Suspend { 2 }",
        "let a = race(slow, fast);",
        True,
    ),
    ("x22_decode", "struct Rec { name: Str, n: Int8 }", 'let r = decode[Rec](raw_input("name=a;n=100")); discard r;', True),
    ("x23_new_in", "struct Node { x: Int, label: Str }", 'arena a budget 200 { let n = Node.new_in(a, x: 4, label: "abc"); }', True),
    (
        "x24_match_in_place_bytes",
        "fn ip(): Int { let r: Result[AppError, Bytes] = Ok(bytes_new(4)); match r { Ok(b) => bytes_len(b), Err(_) => 0 } }",
        "let a = ip();",
        True,
    ),
    (
        "x25_is_in_place_bytes",
        "fn ip2(): Int { let r: Result[AppError, Bytes] = Ok(bytes_new(4)); var s = 0; if r is Ok(_) { s = 1; } s }",
        "let a = ip2();",
        True,
    ),
    (
        "x14_arena_with_loop",
        "",
        "var i = 0; arena a budget 200 { while i < 2 { let b = bytes_new_in(a, 4); i = i + 1; } }",
        True,
    ),
]


def program(shape, deadline):
    """The text of one shape with its deadline."""
    name, decls, body = shape[0], shape[1], shape[2]
    if decls in ("@p09", "@p02"):
        text = open(os.path.join(TEMPLATES, decls[1:] + ".cm")).read()
        return text.replace("deadline DL", "deadline %d" % deadline)
    return SKEL.replace("DECLS", decls).replace("BODY", body).replace("deadline DL", "deadline %d" % deadline)


SHAPES = (
    [(n, "fail", d, b, m) for (n, d, b, m) in FAIL]
    + [("f23_p09", "fail", "@p09", "", True), ("f24_p02", "fail", "@p02", "", True)]
    + [(n, "pin", d, b, m) for (n, d, b, m) in PINS]
    + [(n, "extra", d, b, m) for (n, d, b, m) in EXTRA]
)


def interp_run(bin_, text, tmp, tag, mir):
    p = os.path.join(tmp, "%s.cm" % tag)
    with open(p, "w") as f:
        f.write(text)
    r = ts.run([bin_, "--run-mir", p] if mir else [bin_, p])
    os.unlink(p)
    return r


def first_full(outs, full):
    for i, o in enumerate(outs):
        if o == full:
            return i + 1
    return None


def sweep_shape(bin_, shape, tmp, engines):
    name, group, decls, body, lowered = shape
    shape3 = (name, decls, body)
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS)
    try:
        full = interp_run(bin_, program(shape3, HUGE), tmp, name + "_full", False)
        if "|rc=0" not in full:
            return {"error": "the interpreter does not run the shape to its end: %r" % full[:300]}
        # the interpreter at every deadline from 1; the end of the run is the first deadline that prints the full output
        interp = []
        d = 1
        while True:
            batch = list(range(d, d + 16))
            interp += list(pool.map(lambda x: interp_run(bin_, program(shape3, x), tmp, "%s_i%d" % (name, x), False), batch))
            d += 16
            if first_full(interp, full) is not None or d > CAP:
                break
        end = first_full(interp, full)
        if end is None:
            return {"error": "no deadline up to %d reaches the full output of the interpreter" % CAP}
        dmax = end + 3
        interp = interp[:dmax]
        if len(interp) < dmax:
            interp += list(pool.map(lambda x: interp_run(bin_, program(shape3, x), tmp, "%s_i%d" % (name, x), False), range(len(interp) + 1, dmax + 1)))
        res = {"end": end, "dmax": dmax, "interp": interp, "full": full, "engines": {}, "skipped": []}
        if "mir" in engines:
            probe = interp_run(bin_, program(shape3, HUGE), tmp, name + "_mfull", True)
            if "is not lowered to MIR yet" in probe or not lowered:
                res["skipped"].append("mir")
            else:
                res["engines"]["mir"] = list(pool.map(lambda x: interp_run(bin_, program(shape3, x), tmp, "%s_m%d" % (name, x), True), range(1, dmax + 1)))
        sentinel_src = os.path.join(tmp, "%s_sent.cm" % name)
        with open(sentinel_src, "w") as f:
            f.write(program(shape3, ts.SENT))
        for opt in ("-O0", "-O2"):
            if "c" + opt in engines:
                b = ts.build_c(bin_, sentinel_src, os.path.join(tmp, "%s_c%s" % (name, opt)), opt)
                res["engines"]["c" + opt] = ts.patched_runs(b, dmax, tmp, "%s%s" % (name, opt))
                os.unlink(b)
        return res
    finally:
        pool.shutdown()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--new", required=True, help="the caiman-proto binary")
    ap.add_argument("--shape", action="append", help="a shape name or the start of one (f01, n05_...)")
    ap.add_argument("--group", action="append", choices=["fail", "pin", "extra"], help="default: all three")
    ap.add_argument("--engines", default="mir,c-O0,c-O2", help="the engines compared with the interpreter")
    ap.add_argument("--list", action="store_true", help="print the shape names and exit")
    a = ap.parse_args()
    if a.list:
        for s in SHAPES:
            print(s[0], s[1])
        return
    shapes = [s for s in SHAPES if (not a.group or s[1] in a.group) and (not a.shape or any(s[0].startswith(x) for x in a.shape))]
    if not shapes:
        raise SystemExit("no such shape")
    # a probe must never take the laptop down (lane 541 SAFETY): the children inherit this limit
    try:
        resource.setrlimit(resource.RLIMIT_AS, (4000000000, 4000000000))
    except (ValueError, OSError):
        pass  # macOS cannot lower RLIMIT_AS
    engines = a.engines.split(",")
    tmp = tempfile.mkdtemp(prefix="tick_sweep_")
    counts = {"fail": [0, 0], "pin": [0, 0], "extra": [0, 0]}
    try:
        for shape in shapes:
            name, group = shape[0], shape[1]
            r = sweep_shape(a.new, shape, tmp, engines)
            if "error" in r:
                print("%s: ERROR %s" % (name, r["error"]))
                counts[group][1] += 1
                continue
            bad = 0
            notes = []
            for eng, got in r["engines"].items():
                diff = [i + 1 for i, (x, y) in enumerate(zip(r["interp"], got)) if x != y]
                ff = first_full(got, r["full"])
                if diff:
                    bad += 1
                    shift = (r["end"] - ff) if ff else None
                    print("%s %s: %d of %d deadlines differ, D=%s%s; interpreter prints the full output from D=%d, %s from D=%s (shift %s)"
                          % (name, eng, len(diff), r["dmax"], diff[:6], "..." if len(diff) > 6 else "", r["end"], eng, ff, shift))
                    i = diff[0] - 1
                    print("    D=%d interp=%r %s=%r" % (diff[0], r["interp"][i][-90:], eng, got[i][-90:]))
                else:
                    notes.append(eng)
            if r["skipped"]:
                notes.append("no %s (not lowered to MIR yet)" % ",".join(r["skipped"]))
            print("%s: %d deadlines, %d distinct outputs, %s [%s]" % (name, r["dmax"], len(set(r["interp"])), "MATCH" if not bad else "DIFFER", ", ".join(notes)))
            counts[group][0 if not bad else 1] += 1
            sys.stdout.flush()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("SUMMARY " + " ".join("%s: %d MATCH %d DIFFER" % (g, c[0], c[1]) for g, c in counts.items() if c[0] + c[1]))
    sys.exit(1 if any(c[1] for c in counts.values()) else 0)


if __name__ == "__main__":
    main()
