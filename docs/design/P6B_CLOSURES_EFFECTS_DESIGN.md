# P6B_CLOSURES_EFFECTS_DESIGN: effect variables, lambdas, capture modes, iterators and the P6b build lanes

Status: draft
Area: checker
Covers: prototype/src/checker.rs, prototype/src/types.rs, prototype/src/mono.rs, prototype/src/parser.rs, prototype/src/lexer.rs, prototype/src/main.rs, prototype/src/allocs.rs, prototype/src/mir.rs, prototype/src/cgen.rs, docs/spec/CORE_CALCULUS.md, docs/spec/SYNTAX.md, docs/design/KERNEL_SUITE.md

**Date:** 2026-10-30, main f35a5a22. **Supersedes:** none. Research note R1 (docs/plans/V1_GOAL_COVERAGE.md section 4.2; coverage rows A1 to A4; wave 2). This is the design pass that DECISIONS 71.3 asks for. DECISIONS.md wins any conflict. **Every item here is a proposal**: nothing is decided until a decision record says so. The note changes no decision, backlog state, queue item or goal. Facts this pass did not check are marked (unverified).

The owner wants closures last in v1 (DECISIONS 71.1). This note keeps that order: the closure lanes start only after the 71.1 list (section 9). Core identity feature 4 (closures, iterators, for-comprehensions and typeclass-style traits at Go/Rust cost, no tracing GC, strict by default; DECISIONS 103.24, 103.26) is not cut, deferred or weakened here. Three points could be read as narrowing it; each is marked **owner** where it appears and listed in section 13.

## 0. Summary

| Question | Recommendation | Trade-off |
|---|---|---|
| Effect variables (A1) | Set variables written in the generic list (`fn map[A, B, E](..., f: fn(A): B with E): ... with E`), substituted at each call site; no rows, no unification (R-EFF-3 as written, SYNTAX S4). | A function type stored in a field or a value must name concrete effects; only functions take effect variables. |
| Do they fit the build budget (B-271) | Yes, by the probes in section 3, with one fix: the effect fixpoint must run in call-graph order (it is quadratic in call depth today: 7.56x at depth 2000). The cost that matters is the C size of monomorphized copies, which costs per line what hand-written code costs. | The probe is a proxy: effect variables do not exist yet, so the effect-variable lane re-measures (reversal numbers RN-1 to RN-4). |
| Lambda form (A2) | Scala form: `x => e`, `(x, y) => e`, `() => e`, `(x: Int) => e`, block body `x => { ... }`. No new token, keyword or contextual word. | The parser needs a short look-ahead to the closing `)` before `=>`. |
| Capture modes (A2) | Inferred, one model: copy for plain values, borrow (read or `var`) for a non-escaping lambda, move for an escaping one; a resource is never captured; shown by a new `--emit-captures` report. | No way to force a mode by hand; the report is the only place the mode is written. |
| Lowering (A2) | Non-escaping lambdas are lifted to named functions and the higher-order function is copied once per lambda (monomorphized); escaping function values become an enum with one variant per lambda, called by a `match` (defunctionalization). Both in `mono.rs`, before the interpreter, the MIR and the C emitter, which do not change. | Defunctionalization needs the whole program in one build, which is how the prototype builds today; a per-package build would need a function-pointer form (RN-7). |
| Iterator surface (A3) | Method chains over a source (`v.filter(x => x % 3 != 0).map(x => x * x).sum()`), lowered by a fusion pass into one loop; `for x in v` over any source; a comprehension form `for x in xs if p(x) => e` that is a chain. | **owner:** in v1 a chain must end in a consumer (`sum`, `fold`, `collect`, a `for` loop, ...): an unconsumed chain cannot be stored or returned. |
| Build lanes (A4) | Five lanes: effect variables, closures core, iterators, escaping closures, the K6 check. At most 5 blocking checks each (section 9). | One lane more than the "about 4" of V1_GOAL_COVERAGE 4.5: escaping closures would push the closures-core lane past 5 checks. |
| Reversal numbers | Section 10, set before any lane starts. | They rest on proxies measured on a loaded laptop in instruction counts. |

## 1. Terms

- **Closure**: a function value that can use local names of the place where it was written. **Lambda**: the expression that writes one, `x => x + k`. **Capture**: a local name (`k`) that the lambda body uses from outside.
- **Higher-order function**: a function with a parameter of function type, `fn apply(f: fn(Int): Int, x: Int): Int`.
- **Escaping**: a closure is escaping when it can be used after the call that received it returns (stored in a variable, a field, a `Vec`, a channel, or returned). Otherwise it is **non-escaping**.
- **Monomorphization**: making one copy (an **instance**) of a generic function per set of type arguments; `mono.rs` does this for generics today (lane 035).
- **Lambda lifting**: turning a lambda into an ordinary named function whose captures are extra parameters.
- **Defunctionalization**: representing a function value as an enum with one variant per lambda that can flow there; the captures are the variant's payload, and a call is a `match` with a direct call per variant.
- **Effect**: what a function may do besides compute (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`). **Effect variable**: a name `E` that stands for "whatever effects the argument function has".
- **Fusion**: compiling `filter` then `map` then `sum` into one loop with no intermediate collection.
- **Instruction count**: the `instructions:u` counter of `perf stat` (user-space instructions retired). On this shared, loaded laptop it is the primary measure (AGENTS.md); every time or cycle number in this note is a judgement.

## 2. What exists on main (found by name, f35a5a22)

- **Effects.** `prototype/src/checker.rs` runs before the type checker. Effects are sets of names (`KNOWN_EFFECTS` plus `Foreign[X]`). Public or annotated functions have fixed sets; private ones start empty and grow in a round-robin loop over `prog.fns` until nothing changes. A trait method call `x.m()` takes an upper bound: the declared effects of every trait method named `m` plus a call edge to every impl of `m` (the receiver type is not known yet). No effect variables: E0303 is reserved (docs/spec/ERROR_CODES.md), `prototype/NOT_IMPLEMENTED.md` lists R-EFF-3 as "no higher-order functions".
- **Function types.** The only place a function type can be written is a `registry` item (`RegistryDef` in parser.rs, lane 035 S6); `mono::lower_registries` turns it into a function `R$call` that matches the key and calls each entry directly. Probe C1 below: `fn ap(f: fn(Int): Int, x: Int)` is a parse error ("expected type name, found `fn`"). No lambda: probe C2, `let f = x => x + k;` is a parse error at `=>`.
- **Generics.** Only functions take type parameters (`FnDef.tparams`); structs, traits and impls do not (`StructDef`, `TraitDef`, `TraitImpl` have none), and there are no associated types. A trait method with its own type parameter parses and is accepted when unused (probe C3).
- **Monomorphization.** `mono.rs` is an AST-to-AST pass after the checks: each generic function is cloned per list of type arguments, sealed `dyn Trait` becomes the enum `Trait$dyn` with one variant per implementor, and the registry becomes a `match`. `front_end_mono` in main.rs then runs the effect checker and the type checker again on the instances when any exist. So the interpreter, the MIR and the C emitter see only plain functions.
- **MIR and C.** `mir.rs` has only direct calls (`Terminator::Call { callee: String, .. }`). `mir_opt.rs` has no inliner (B-344 open). `cgen.rs` still reads the AST (B-350, lane 212, R-C over MIR, open). The emitted C is one file and gcc -O2 sees the whole program.
- **Loops.** `for i in a..b { }` is turned into a `while` by the parser (parser.rs). There is no `for x in v`, no `Seq` trait (DECISIONS 33.7, SYNTAX S12).
- **Audit.** There is no `lang audit` command. Precedents for a report: `--foreign-audit` (one line per declaration, lane 302) and `--emit-allocs` (allocation sites with kinds such as `box`, lane 019).
- **Budget counts** (tools/layers/complexity_counts.tsv): reserved keywords 30 (cap 35), contextual words 13 (cap 10, a recorded debt that may not grow), error codes 99 (cap 120).
- **Lane 035's note** (lanes/done/035-HANDOFF.md, "Next"): closures need function values with parameter modes and capture sets in function types; a `var` mode in function types is the shared prerequisite (B-646).
- **Doc conflict.** docs/spec/SYNTAX.md S12 and its item 7 still say "Closures: not in v1" (its status is `unclear`). DECISIONS 71.1 supersedes that (70.7); DECISIONS wins.

## 3. Probes

Environment for every number below: this laptop (12 cores, shared; load average 14 to 24 during the runs), compiler `prototype/target/release/caiman-proto` of the main checkout (built 2026-10-29 14:09, sha256 prefix f3fa87d182cfdaa2, stated current for main by the orchestrator: unverified), main HEAD f35a5a22 at probe time, gcc 16.2.1 with `-O2` (tools/default_cflags.txt), `perf stat -e instructions:u`. Every run was under `systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0`. No cargo build, cargo test or mir_diff ran. Medians are given; the spread is stated per probe. These are probes for a design, not lane results, and no prediction was registered (DECISIONS 87.2 applies to the lanes).

### 3.1 Today's state (C1 to C3)

```
// C1: parse error at line 2: expected type name, found `fn`
fn sq(x: Int): Int { x * x }
fn ap(f: fn(Int): Int, x: Int): Int { f(x) }
fn main() { print(ap(sq, 3)); }

// C2: parse error at line 1: expected `;`, found `=>`
fn main() { let k = 2; let f = x => x + k; print(1); }

// C3: accepted (prints 1): a trait method with its own type parameter
trait Seq { fn len(self): Int; fn at[T](self, i: Int): T; }
fn main() { print(1); }
```

### 3.2 P1: what the proposed lowering costs at run time (a K6 proxy)

Closures do not exist, so the probe writes by hand the code that the proposed lowering would produce and compares it with the hand-written loop. Data and chain follow KERNEL_SUITE.md 3.2 chain B (the chain with a captured `k`): `x_j = j*7 + 1`, M = 10^6, R = 10 passes, filter `x mod 3 != 0`, map `(x*x + k) mod 1000003`, sum. All four variants print the same checksum, 3332922883087. Shared code and the four `main` bodies:

```
fn fill(m: Int): Vec[Int] {
    var v = vec_fill(m, 0);
    var i = 0;
    while i < m { v[i] = i * 7 + 1; i = i + 1; }
    v
}

// loop: the hand-written loop
fn main() {
    let v = fill(1000000);
    var total = 0;
    for pass in 0..10 {
        let k = pass;
        var s = 0;
        for j in 0..vec_len(v) { let x = v[j]; if x % 3 != 0 { s = s + (x * x + k) % 1000003; } }
        total = total + s;
    }
    print(total);
}

// lifted: what `v.filter(x => x % 3 != 0).map(x => (x * x + k) % 1000003).sum()` becomes under the
// non-escaping route: each lambda a named function, the capture `k` an extra parameter, one instance
fn lam_keep(x: Int): Bool { x % 3 != 0 }
fn lam_sq(x: Int, k: Int): Int { (x * x + k) % 1000003 }
fn filter_map_sum_inst1(v: borrow Vec[Int], k: Int): Int {
    var s = 0;
    for j in 0..vec_len(v) { let x = v[j]; if lam_keep(x) { s = s + lam_sq(x, k); } }
    s
}
// main: for pass in 0..10 { total = total + filter_map_sum_inst1(v, pass); }

// defun: the escaping route, a function value as an enum of its lambdas, called by a match
enum F1 { SqA(Int), SqB(Int) }
fn call_f1(f: F1, x: Int): Int {
    match f { F1::SqA(k) => (x * x + k) % 1000003, F1::SqB(k) => (k + x * x) % 1000003 }
}
fn filter_map_sum_dyn(v: borrow Vec[Int], f: F1): Int {
    var s = 0;
    for j in 0..vec_len(v) { let x = v[j]; if lam_keep(x) { s = s + call_f1(f, x); } }
    s
}
// main: let f = if pass % 2 == 0 { F1::SqA(pass) } else { F1::SqB(pass) }; total = total + filter_map_sum_dyn(v, f);

// eager: option I1 (section 8), each stage builds a new Vec
fn filter_inst(v: borrow Vec[Int]): Vec[Int] {
    var out: Vec[Int] = vec_new();
    for j in 0..vec_len(v) { let x = v[j]; if lam_keep(x) { vec_push(out, x); } }
    out
}
fn map_inst(v: borrow Vec[Int], k: Int): Vec[Int] {
    var out: Vec[Int] = vec_new();
    for j in 0..vec_len(v) { vec_push(out, lam_sq(v[j], k)); }
    out
}
// sum(v) is a plain loop; main: total = total + sum(map_inst(filter_inst(v), pass));
```

Method: `caiman-proto --emit-c`, then `cc -O2`, then the binary under `perf stat`; 5 interleaved rounds of every variant at M = 10^6 and at M = 0 (start-up); the `fill` cost (8,440,975 instructions, from a program that only fills) is subtracted too, so the figure is the kernel alone over M*R = 10^7 element visits.

| Variant | Instructions per visit (median) | Ratio to loop | Spread (5 rounds) |
|---|---|---|---|
| loop | 22.667 | 1.000 | under 20 instructions per run |
| lifted (non-escaping route) | 22.667 | 1.000 (+43 instructions in 2.27e8) | under 10 |
| defun (escaping route, 2 variants) | 25.333 | 1.118 | under 30 |
| eager (one Vec per stage) | 35.356 | 1.560 | under 30 |

Reading. (1) gcc -O2 inlines a lifted lambda that sits in the same C file, so the non-escaping route meets the registered K6-1 bar (pipeline at most 1.02x the loop, DECISIONS 116.207) by construction, on the C route of today. (2) A call through the enum costs 4.0 instructions (2.667 per visit, two thirds of the visits pass the filter) with two variants that gcc can see; a larger enum or one gcc cannot see through costs more (unverified; lane 208's K-dispatch rerun is the better prior, section 11). (3) Eager stages cost 56 percent more and allocate, so they cannot meet K6-1.

### 3.3 P2: the effect fixpoint and call depth

A chain of N private functions, `f_i` calls `f_{i+1}`, the last calls `now()`; written caller-first (the worst order for the round-robin loop) or callee-first, with effects inferred or declared (`with Clock`). Generator (run as `python3 gen_chain.py N ORDER MODE > file.cm`):

```
import sys
n, order, mode = int(sys.argv[1]), sys.argv[2], sys.argv[3]
fns = []
for i in range(1, n + 1):
    w = " with Clock" if mode == "declared" else ""
    body = "now()" if i == n else f"f{i+1}(x + 1)"
    fns.append(f"fn f{i}(x: Int): Int{w} {{ {body} }}")
if order == "callee_first":
    fns.reverse()
print("\n".join(fns))
print("fn main() with Clock { print(f1(0)); }")
```

Measure: `caiman-proto --emit-mono-stats file.cm` (the whole front end, no C), 3 rounds, spread under 0.1 percent.

| N | callee-first inferred | caller-first declared | caller-first inferred | caller-first inferred / callee-first |
|---|---|---|---|---|
| 250 | 39.5 M | 40.0 M | 139.0 M | 3.52x |
| 500 | 107.5 M | 108.4 M | 532.8 M | 4.96x |
| 1000 | 329.8 M | 331.8 M | 2,110.3 M | 6.40x |
| 2000 | 1,127.8 M | 1,132.2 M | 8,527.8 M | 7.56x |

Reading. (1) Inference in the bad order adds work that grows with the square of the depth: the loop moves an effect one step up the chain per round. A worklist in reverse call-graph order (strongly connected components, callees first) makes it one pass. Effect variables add call edges through lambdas, so the effect-variable lane should make this fix first (RN-2). (2) Even the declared and well-ordered chains grow faster than N (28x for 8x more functions), in a phase outside the effect and type checks: `--time-front`, which runs only those two, costs 249 M on the 2000 declared chain against 1,132 M for the whole front end. The phase was not located (unverified; finding F2 in section 12). Ordinary programs have short chains: `prototype/tools/gen.py` bounds them at depth 6 and its programs scale linearly (section 3.4).

### 3.4 P3 and P4: what one monomorphized instance costs to compile

A trait `Step` with K implementors and a 9-line body that calls `t.step(s)`. Three shapes: **generic** (one `fn run[T: Step]`, K instances), **hand** (K hand-written copies `run0` .. `runK`), **base** (the K structs and impls only). Generator (`python3 gen_mono.py K MODE`):

```
import sys
k, mode = int(sys.argv[1]), sys.argv[2]
out = ["trait Step {\n    fn step(self, acc: Int): Int;\n}"]
for i in range(k):
    out.append(f"struct S{i} {{ v: Int }}\nimpl Step for S{i} {{\n    fn step(self, acc: Int): Int {{ acc + {i} * self.v }}\n}}")
body = "    var s = acc;\n    var j = 0;\n    while j < 4 {\n        s = s + j;\n        if s > 1000 { s = s - 1000; }\n        j = j + 1;\n    }\n    t.step(s)"
if mode == "generic":
    out.append("fn run[T: Step](t: T, acc: Int): Int {\n" + body + "\n}")
elif mode == "hand":
    for i in range(k):
        out.append(f"fn run{i}(t: S{i}, acc: Int): Int {{\n" + body + "\n}")
calls = []
for i in range(k):
    if mode == "generic": calls.append(f"    a = run(S{i} {{ v: {i} }}, a);")
    elif mode == "hand": calls.append(f"    a = run{i}(S{i} {{ v: {i} }}, a);")
    elif i == 0: calls.append(f"    a = S{i} {{ v: {i} }}.step(a);")
out.append("fn main() {\n    var a = 0;\n" + "\n".join(calls) + "\n    print(a);\n}")
print("\n".join(out))
```

Front end (`--emit-mono-stats`, 3 rounds, spread under 0.6 percent), cost per instance or copy = (shape − base) / K:

| K | base | generic | hand | per generic instance | per hand copy |
|---|---|---|---|---|---|
| 100 | 18.0 M | 47.4 M | 64.2 M | 0.29 M | 0.46 M |
| 200 | 36.2 M | 95.1 M | 151.9 M | 0.29 M | 0.58 M |
| 400 | 76.4 M | 198.9 M | 402.9 M | 0.31 M | 0.82 M |
| 800 | 167.7 M | 433.9 M | 1,199.2 M | 0.33 M | 1.29 M |

gcc -O2 on the emitted C (`cc -O2 -c`, 3 rounds, spread under 0.02 percent): base K = 800 12,157 M, generic K = 800 36,062 M, so **29.9 M instructions per instance** (27.2 M at K = 200); an instance is 155 lines of C for 9 lines of Caiman. For scale, `gen.py --lines 10000 --c-subset` (153,918 C lines) costs 54,848 M in gcc, 5.5 M per Caiman line, and `gen.py --lines 100000 --c-subset` costs 3,194 M in the whole front end, 31.9 k per Caiman line (10k lines: 31.4 k, so linear).

Reading. (1) A generic instance costs the front end about 33 k instructions per line of its body, the same rate as ordinary code (31.9 k). (2) gcc costs about 90 times the front end per instance, so the compile cost of monomorphized closures is the size of the C they produce. (3) The hand-written copies grow faster than linearly (0.46 M to 1.29 M per copy). The likely cause is the trait-call upper bound in checker.rs: each of the K call sites of `t.step` gets an edge to all K impls of `step`, so K² edges (`--time-front`, which runs only the checks and lexes and parses twice, costs 1,320 M at K = 800 against 1,199 M for the whole front end, so the growth is in the checks; the attribution to that loop is from reading the code, unverified; finding F3). The generic shape avoids it because its single call site is resolved before the second check.

### 3.5 Answer to B-271 (proposal)

"Do effect variables fit the build budget?" With the design of section 4 (set variables substituted at call sites), effect variables add one set union per call edge of a higher-order function and no work per instance, because the effect pass does not run per instance for them. The probes show two real costs nearby and neither is the variables themselves: the fixpoint order (P2; fix in the effect-variable lane) and the instance count of monomorphized closures, whose cost per line equals ordinary code in the front end and is dominated by gcc (P3, P4). A closure-based program therefore costs what the equivalent hand-written program costs, plus one instance per lambda passed to a user higher-order function; fused pipelines (section 8) add no instance at all. Projection, judgement only: 2,000 such instances of 10 lines in a 100k-line program add about 0.7 G instructions to a 3.2 G front end and about 60 G to gcc, about 11 percent of a gcc build that is 10 times the 10k-line figure (linear scaling unverified). The 16.1 budget (clean release under 2 minutes at 100k lines) already fails on gcc (230 s, START_HERE.md, older provenance), so closures move a failing number by a proportional amount; they do not create a new failure. B-271 stays parked until the effect-variable lane measures RN-1 to RN-4.

## 4. Effect variables (row A1)

**Rule (R-EFF-3, SYNTAX S4).** An effect variable is a generic parameter that appears in a `with` clause: `fn map[A, B, E](xs: borrow Vec[A], f: fn(A): B with E): Vec[B] with E`. Inside the body, calling `f` performs `E`, and `E` must be in the function's own `with` (else E0301). A `with` name that is neither a known effect nor a parameter of the function is E0303 (activating the reserved code). A parameter used both as a type and in a `with` is E0303.

**At a call site** each effect variable is bound to the union of the effect sets of the arguments whose types mention it: a named function's declared or inferred set, a lambda's inferred set (the effects its body performs), a function-typed value's declared set. The call performs the callee's concrete effects plus the bound sets. No unification: the binding is read from the arguments.

**Where variables may appear (v1):** function signatures and the function types inside them only. Not in a struct field, a `Vec` element type, a registry type or a channel element type: a stored function type names concrete effects. Not on trait methods (DECISIONS 103.28 H1 already forbids them on object-safe traits; v1 extends that to all traits, one rule fewer).

**Checker changes.** The effect checker treats `E` inside a function as one more effect name allowed by that function's `with` (the set machinery exists); call edges to a higher-order function carry the argument sets; the round-robin loop becomes a worklist in reverse call-graph order (RN-2). The type checker learns function types as parameter types (`fn(A): B with E`, with parameter modes `borrow`, `var` and owned as in registry types, plus the `var` mode lane 035 named) and named functions as arguments. `idempotent` and `nocancel` functions may not call a function-typed parameter in v1 (note: R-SND-8 cannot see through it).

Options:

| Option | What | Verdict |
|---|---|---|
| EV-a | Set variables substituted at call sites (above) | **Recommended.** Cheapest checker change, matches R-EFF-3 and S4, public signatures stay exact (R-EFF-2). |
| EV-b | No variables: a function-typed parameter names a fixed upper set (`with Net, Disk`) | Rejected: every caller of `map` must declare effects it may not perform, so pure code that maps cannot stay pure; breaks 71.3 ("effects flow through iterator functions by effect variables"). |
| EV-c | No variables: re-run effect inference on each instance after monomorphization | Rejected for public functions: R-EFF-2 requires public effects to be written, so a public `map` would need a variable anyway. (It is how trait-bounded generics work today: upper bound first, exact check on the instance.) |
| EV-d | Row polymorphism with unification (Koka style) | Rejected: R-EFF-3 says "a set, not a row"; more rules for no v1 use. |

## 5. Lambda form (row A2; DECISIONS 71.2(a))

| Option | Form | Verdict |
|---|---|---|
| LF-a | Scala: `x => e`, `(x, y) => e`, `() => e`, `(x: Int) => e`, `x => { stmts; e }` | **Recommended.** The owner prefers the Scala feel (71.2(a)); `=>` is already a token (`Tok::FatArrow`); no keyword or contextual word. |
| LF-b | Rust: `\|x\| e`, `\|\| e` | Readable to Rust users and LL(1), but `\|` is already the or-pattern and bit-or token and `\|\|` needs a special case; not the owner's target feel. |
| LF-c | Anonymous `fn(x: Int): Int { ... }` | Verbose; loses the concise feel 71.4 asks for. |

Parsing LF-a: at the start of an expression, an identifier followed by `=>` begins a lambda (two tokens of look-ahead); `(` begins a lambda when the matching `)` is followed by `=>` (a scan over balanced parentheses, then back). In a `match`, the arm pattern is parsed as a pattern, so `p => e` stays an arm and a lambda can only be in the arm body (`Some(v) => xs.map(x => x + v)`); the formatter writes parentheses around a lambda that is itself an arm body. Parameter types come from the expected function type (the parameter the lambda is passed to); with no expected type (`let f = x => x + 1;`) the parameters must be typed. The result type is inferred. A lambda's effects are always inferred, never written.

Body rules (v1): `return`, `break`, `continue` and `?` are refused inside a lambda body, with one new code and a help line ("a lambda returns its last expression; use a loop to stop early"). Reason: a fused pipeline inlines the body into the enclosing function, where `return` would mean something else than in a lifted function. Reopen when a `try_fold` style consumer is wanted (note).

## 6. Capture modes (row A2; DECISIONS 71.3)

One user-facing model, inferred, never written:

| Captured name | Non-escaping lambda | Escaping lambda |
|---|---|---|
| Plain value (`Int`, `Float`, `Bool`, fixed-width ints) | copy | copy |
| Other value, only read | borrow (like a `borrow` argument for the duration of the call) | move: the name is dead afterwards (existing use-after-move rules) |
| A `var` assigned in the body (`total = total + x`) | `var` borrow (like a `var` argument) | refused: shared mutable state goes through a `Cell` |
| A borrowed value or slice | borrow, rooted like an argument (the `root_check` of B-147 applies) | refused: a borrow cannot escape (existing E0105 family) |
| A resource (R-RES) | refused, never implicit (71.3); pass it as a parameter | refused |

- A `var` captured mutably by one lambda may not be named by another argument of the same call (the existing rule for a `var` argument in flight); one new code if no existing one fits.
- An escaping closure whose body consumes a moved capture is `unique` and its call consumes it (the "FnOnce-like" case of 71.3): the existing unique-value rules apply to the closure value, so a second call is the existing use-after-move error.
- `Send` (R-SND-3): an escaping closure value is `Send` when every capture is; a non-escaping lambda never crosses a riverflow.
- **Which lambdas escape** is inferred per higher-order function: a function-typed parameter that the body only calls, or passes on to another non-escaping parameter, is non-escaping; one that the body stores, returns or sends is escaping. A lambda literal passed to a non-escaping parameter is non-escaping; any other lambda is escaping. For a public function the result is part of its interface (a change breaks callers, so the interface file records it).
- **The audit** (71.3: "shown by `lang audit`"): `lang audit` does not exist, so the closures-core lane adds `caiman-proto --emit-captures <file.cm>`, one line per lambda: file, line, escaping or not, then each captured name with its mode, then `send` or `not send`. When `lang audit` is built it includes this report.
- `spawn` keeps named functions with explicit arguments (71.2(c) says a closure "may be allowed"); a spawn closure would need move captures written by hand, a new contextual word over budget. Note, not in these lanes.

Options considered: CM-a inferred and reported (above, **recommended**, it is 71.3); CM-b explicit capture lists `[k, move buf] x => e` (visible but verbose; contradicts "one simple model"); CM-c a `move` word as in Rust (one more contextual word, 13 against a cap of 10, may not grow).

## 7. Lowering: checker, MIR and C backend

**Order of passes** (main.rs `front_end_mono`): parse, effect check, type check (lambdas typed in place, captures inferred), then `mono.rs` lowers lambdas with the generics, then the effect and type checks run again on the lowered program. Today that second check runs only when there are generic instances (`stats.total > 0`); the closures-core lane must run it whenever a lambda or a pipeline was lowered, so every lowered program is checked again as plain code (a cheap second line of defence for soundness).

**Non-escaping route (R-mono).** Each lambda becomes a named function `f$lamN`; each capture becomes an extra parameter with the mode of section 6 (copy as a value, borrow as `borrow`, `var` as `var`). Each call of a higher-order function with a lambda or a named function in a function-typed parameter gets its own instance, in which calls of that parameter become direct calls of the lifted function with the captures appended. Two call sites with the same named function share an instance. Probe P1 shows gcc then inlines the call (1.000x the loop).

**Escaping route.** Options:

| Option | Representation | Verdict |
|---|---|---|
| E1 | Code pointer plus environment pointer; the environment on the heap or in an arena | Most general (works across separate compilation, fits a direct backend). Needs a new MIR terminator for an indirect call, function pointers in cgen.rs and the interpreter, and one allocation per closure (visible in `--emit-allocs`). Not buildable today; cost not measured. |
| E2 | Defunctionalization: each function type used as a value becomes an enum `Fn$<hash>` with one variant per lambda or named function converted to it anywhere in the program; the payload holds the captures; a call is `Fn$<hash>$call(f, args)`, a match with direct calls | **Recommended now.** Reuses the sealed-`dyn` and registry lowering of `mono.rs`; the interpreter, MIR and C emitter do not change; no allocation unless the payload is recursive (a closure capturing a value of its own type), which becomes a `unique` box under the existing R-OWN-8 rules and shows as `box` in `--emit-allocs`. P1: 1.118x the loop with two variants. Needs the whole program in one build. |
| E3 | E1 with the environment always in an arena region | Matches the 71.3 wording "budgeted in an arena", but ties every closure value to an arena block; too narrow as the only form. |

E2 differs from the letter of 71.3 ("an escaping closure allocates and the allocation is visible"): with E2 an escaping closure normally allocates nothing; the cost that stays visible is the size of the value (the largest payload of its type), which `--emit-captures` prints. This is recorded as a difference for the decision, not resolved here (section 12, C2). When a function value must cross a separately compiled package boundary (per-module C, B-350 and B-354), or a type outgrows the limits of RN-7, that type switches to E1 by a new decision.

**MIR and C.** Nothing changes in `mir.rs`, `mir_lower.rs` or `cgen.rs` for the recommended routes: they see plain functions, enums and matches. Lane 212 (R-C over MIR) is therefore neither a prerequisite nor blocked. The MIR inliner (B-344) is not needed for K6-1 on the C route: the instance and the lifted lambda are emitted into the caller's C file, also under per-module C, so gcc can inline them (P1; the per-module claim is unverified until B-354 exists). DECISIONS 71.1 lists the MIR inliner before closures; this note keeps that order (an **owner** question, section 13).

## 8. Iterator surface and for-comprehensions (row A3; DECISIONS 71.2(e), 33, 103.41)

**Sources** (what a chain or a `for x in` can start from): `Vec[T]`, `Bytes` (as `Int` bytes), a range `a..b`, a `Map`'s `keys()` and `values()` in insertion order (33.5), and any user type with inherent methods `len(self): Int` and `at(self, i: Int): T` (the `Seq` shape of 33 and S12, checked by shape because traits have no associated types today). Not in v1: channels, file lines and generators as chain sources (they keep `while` loops; note for the stream engine, SC rows).

**Adaptors**: `map`, `filter`, `take(n)`, `skip(n)`, `take_while`, `enumerate` (a two-parameter lambda `(i, x) =>`, no tuple needed), `zip(other)` (two parameters), `flat_map(x => <chain>)`. **Consumers**: `fold(init, (acc, x) => ...)`, `sum`, `count`, `any`, `all`, `min`, `max`, `find` (these three return `Option`), `for_each`, `collect()` (builds a `Vec`: the one allocation, shown in `--emit-allocs`), and a `for` loop. All are std library names, not keywords.

Options:

| Option | What | Verdict |
|---|---|---|
| I1 | Eager library functions over `Vec` (`map` returns a new `Vec`) | Simplest, but each stage allocates: P1 measures 1.56x the loop, so K6-1 fails. Rejected as the chain semantics; kept as what `collect()` does once. |
| I2 | Lazy adaptor types as in Rust (`Map[S, F]` structs implementing an iterator trait) | Most general (an iterator can be stored and returned). Needs generic structs, generic impls with bounds and associated types, none of which exist (section 2); the largest checker change, and fusion depends on gcc inlining nested `next` calls. Later, same surface. |
| I3 | Fused chains: after type checking, a chain from a source through adaptors to a consumer is rewritten into one loop with each lambda body inlined | **Recommended.** Fusion by construction (the loop is the hand-written loop, so K6-1 holds without depending on gcc), no new type forms, no instance, effects exact (the bodies run in the enclosing function). **owner:** a chain that does not end in a consumer is an error (help: add `.collect()` or a consumer), so in v1 an unconsumed iterator cannot be stored or returned. The surface is I2's, so moving to I2 later breaks no source (RN-8). |

**`for x in c`** over any source, with the same lowering (closes the S3 item of 33.7 and S12). **For-comprehensions** (core feature 4). Options:

- FC-a: no extra form: chains, `for` loops, and the existing `try { let a = f()?; let b = g(a)?; ... }` for Option and Result (the monadic part of a Scala for-comprehension). Zero grammar. **owner:** without a comprehension form, this could be read as dropping the feature.
- FC-b: a comprehension expression that is a chain: `for x in xs, y in ys(x) if x < y => x * y`, lowered to `xs.flat_map(x => ys(x).filter(y => x < y).map(y => x * y))`, consumed like any chain: `(for x in xs if x > 0 => x * x).sum()`. Only existing keywords and tokens (`for`, `in`, `if`, `=>`); one grammar production.
- FC-c: Scala's `yield` or 103.41's `where` and `select` words: `yield` is already a builtin (a riverflow yield, `Suspend`), and new contextual words are over budget (13 against 10).

**Recommendation: FC-b**, built at the end of the iterators lane; the spelling is the owner's taste (B-496 is an owner decision), and whether a comprehension used as a value should mean `.collect()` without writing it is left to the owner (it would be a hidden allocation, so the recommendation is no). The same `where` word of the `examples` rows is not reused, because a lambda makes it unnecessary (103.41 asked that `where` mean one thing; it then means only the `examples` filter).

## 9. Build lanes (row A4)

Five lanes. Each lists its rows, at most 5 blocking checks (commands with their output in the handoff), the model tier under DECISIONS 117.25 (S+OV: Sonnet 5.5 high builds, an Opus 5.5 high validator, because it changes the checker or the C path or frees memory; S: Sonnet builds and validates, train gate), the host and `depends_on`. Lane numbers are not assigned here (V1_GOAL_COVERAGE 4.1: take the next free number). Every lane: conflict group `cgen-checker` (except P6b-5: `quiet-window`), host linux, both engines (interpreter and C) for every test, `mir_diff` left to the train gate (laptop memory), complexity ratchet unchanged for keywords (30) and contextual words (13).

**Start condition for the closure lanes (P6b-2 to P6b-5), DECISIONS 71.1:** after generics and traits (lane 035, merged), effect variables (P6b-1), the MIR inliner (B-344) and the standard libraries phase, unless the owner rules otherwise (section 13). P6b-1 is not a closure lane: 71.2(d) places the effect-variable answer with the generics milestone, so it can start once `cgen-checker` is free.

**P6b-1 Function-typed parameters and effect variables (R-EFF-3).** Rows A1; B-271 (measurement), B-361 (function values of named functions), B-646 (the `var` mode in function types). Scope: `fn(A): B with E` as a parameter type; named functions as arguments; R-mono instances per named function; effect variables and E0303; the worklist fixpoint. No lambda. Checks:
1. R-EFF-3 rule tests: the ok and fail rows of CORE_CALCULUS 3 plus a variable used as a type, a substitution case (a `map` called with a `Net` function inside a function without `with Net` is E0301 naming the call; with a pure function it is accepted); both engines; one compile-fail example per code.
2. RN-1 and RN-2 measured on the lane's base and head and met (the two generator commands of section 3, `perf stat` output).
3. RN-3 and RN-4 measured with the higher-order variant of `gen_mono.py` (named functions in place of impls) and met.
4. The emitted C of a higher-order call contains no function pointer and `--emit-mono-stats` lists one instance per distinct function argument.
5. The affected-only gate passes (ASan and UBSan differential corpus included).
Tier S+OV. depends_on: the train that frees `cgen-checker` (T28 at the time of writing).

**P6b-2 Lambdas and capture inference, non-escaping (closures core).** Rows A2 (non-escaping part); B-361; B-147 (its reopen trigger: closure capture must not bypass `root_check`). Scope: sections 5 and 6 for non-escaping lambdas, the lifting of section 7, `--emit-captures`, the second check after lowering. A lambda in an escaping position is refused with a help line until P6b-4. Checks:
1. Parser and grammar: every LF-a form parses and runs on both engines; `tools/complexity_ratchet.py` shows keywords 30, contextual words 13, error codes at most 102, with the grammar count raised under the lane's decision id.
2. Capture rule tests, one per row of the table in section 6 (copy, borrow, `var` borrow, refused resource, refused borrow escape, double `var` capture, `return` in a body), each refused case with its code; `--emit-captures` on a fixture prints the expected modes.
3. B-147: the `slc_1_fail_b147_*` family gains a captured-slice case that is refused, and a captured slice inside `root_check`'s reach that is accepted.
4. The lowered program is checked again whenever a lambda was lowered (a seeded lowering mutant that drops a capture's mode is caught by the second check).
5. The affected-only gate passes.
Tier S+OV. depends_on: P6b-1; the 71.1 start condition.

**P6b-3 Fused chains, `for x in`, comprehensions.** Rows A3; B-338 (Seq fusion), B-496 (surface, with the owner's ruling on FC-b), DECISIONS 33.7 (`for x in v`). Scope: section 8 (I3, sources, adaptors, consumers, FC-b if ruled). Checks:
1. Examples rows for every adaptor and consumer: normal, empty, one element, the largest `Int` sum overflow trap, `take(0)`, `skip` past the end; both engines.
2. `--emit-allocs` on a chain without `collect()` lists no new site; with `collect()` exactly one.
3. An unconsumed chain is a compile-fail with its help line; a chain over a user type with `len`/`at` runs.
4. `for x in v` and a comprehension produce the same output as their hand-written loops on the guide examples the lane converts (at least five).
5. The affected-only gate passes.
Tier S+OV. depends_on: P6b-2.

**P6b-4 Escaping closures (function values, defunctionalization).** Rows A2 (escaping part); B-086 (`map_err` needs function values); DECISIONS 76.2 (registry entries may be closures after P6b). Scope: function-typed `let`, fields, `Vec` elements, results and registry entries; move captures; `unique` once-closures; `Send` from captures; E2 lowering; the recursive-payload box. Checks:
1. Ownership tests: a moved capture is dead afterwards; a once-closure called twice is refused; a closure with a non-`Send` capture sent to a channel is E0403; both engines.
2. Emitted C has no function pointer; `--emit-allocs` shows `box` only for the recursive-payload fixture.
3. RN-6 met on the escaping probe (P1's `defun` shape written with real closures).
4. Leak and double-free: a closure value holding a `unique` capture is dropped exactly once on every path (ASan run plus the leak test).
5. RN-7 report: variants per function type and the largest payload, printed for std, the broker and the test corpus.
Tier S+OV (frees memory). depends_on: P6b-2. Runs after or beside P6b-3 (same conflict group, so in practice one after the other).

**P6b-5 K6 closure kernels and the 71.4 check (measurement only).** Rows A4; B-456 (K6 pipeline rows); DECISIONS 71.4 (P-dev check), 103.41, 116.207. Scope: `kernel_pipeline.cm`, `kernel_capture.cm`, `kernel_fnvalue.cm`, `kernel_k1_pipe.cm` in `bench/kernels/k6/` with lane 208's runner and twins; no compiler change. Checks:
1. Predictions registered in `bench/primitives/predictions.json` in a commit before the first measurement (87.2; `git log` order shown).
2. Every K6 variant prints the shared checksum lines (runner exit 0).
3. K6-1 (registered: pipeline at most 1.02x the loop, chains A and B, K1-pipe against K1) and RN-5 reported as pass or fail with median, min..max and provenance (73.1).
4. RN-9: each pipeline file has fewer code lines than its loop file (`grep -cv` of blank and comment lines shown).
5. A RESULTS.md table that restates lane 208's K6-2 result next to the new rows.
Tier S. depends_on: P6b-3, P6b-4 (for `kernel_fnvalue` P6b-1 is enough), lane 208 merged. Host linux, quiet window.

If the owner wants four lanes, P6b-4 can join P6b-2; that lane would need about 9 blocking checks, over the cap of 5, so the recommendation is five.

## 10. Reversal numbers (set before any lane starts)

These numbers are proposed now, before any of the five lanes exists, and are never changed once a lane has results (BUILD_PLAN "set before start"). The decision that adopts this note records them. Every one is an instruction-count ratio measured on the lane's own base and head on this laptop (median of at least 3 runs; times are judgement). Today's values are given as priors from section 3, not as baselines.

| Id | Measure (command) | Bar | Prior today | If it fails after one fix round |
|---|---|---|---|---|
| RN-1 | Front end on `gen.py --lines 100000 --c-subset` (`--emit-mono-stats`): head over base | at most 1.03x | 3,194 M at f35a5a22 | P6b-1 does not merge; effect variables cost code that does not use them; design reopened (71.3 trigger) |
| RN-2 | Effect fixpoint: P2 chain, N = 2000, caller-first inferred over callee-first inferred | at most 1.5x | 7.56x (fixed by P6b-1). **Measured by lane 449 (DECISIONS 117.449, callgrind Ir, three rounds): 7.48x on its base (commit 1b1d6f38), 1.00x on its head: met** | P6b-1 does not merge |
| RN-3 | Front end per instance of a 9-line higher-order function called with K = 800 distinct functions, over the per-instance cost of `gen_mono.py 800 generic` on the same build | at most 2.0x | generic instance 0.33 M | higher-order calls share one E2 instance per function type beyond a per-function cap, by a new decision (see C1 in section 12) |
| RN-4 | gcc -O2 per instance, same programs | at most 1.5x | 29.9 M per generic instance | as RN-3 |
| RN-5 | `kernel_fnvalue.cm` (named functions through a function-typed parameter) over `kernel_loop.cm` | at most 1.02x (the K6-1 value) | lifted form 1.000x (P1) | reported as failed, a lowering lane follows; no bar is loosened |
| RN-6 | Escaping closure called per element (P1 `defun` shape) over the loop | at most 1.20x | 1.118x with 2 variants | reported as failed; a dispatch lowering lane (jump table, or E1 for that type) follows |
| RN-7 | E2 limits per function type, over std, broker and corpus | at most 64 variants and a payload of at most 64 bytes; no function value across a separately compiled package | none yet | that type uses E1 (new decision) |
| RN-8 | Unconsumed chains needed (stored or returned) in the K6 kernels, the std and the broker rewrite | fewer than 3 sites | none | reopen I2 (lazy adaptor types) for the owner |
| RN-9 | 71.4 P-dev: code lines of each pipeline kernel against its loop kernel | strictly fewer | not built | the 71.4 claim is reported failed to the owner |
| RN-10 | Complexity ratchet after all five lanes | keywords 30, contextual words 13, error codes at most 102 | 30, 13, 99 | any growth goes to the owner before merge |

K6-1 (116.207) and its reversal rule (a non-fusing closure semantics makes K6-1 report-only by a new decision) stand unchanged; I3 is a fusing semantics, so the rule does not fire.

## 11. Lane 208: what it would decide (not run)

Lane 208 (lanes/queue/208-kernel-suite-dispatch-k6-loop-k7-k8.md, coverage row A20) needs a quiet laptop window and has not run. For P6b it decides:

1. **The K6 files.** It creates `bench/kernels/k6/kernel_loop.cm`, the Rust, Go and Java twins and the runner that P6b-5 reuses. Hard dependency of P6b-5 only.
2. **K6-2** (the hand-written Caiman loop at most 3.0x the Rust iterator chain). If it fails, the Go/Rust-cost claim of 103.24 fails at the loop, before any closure: P6b-5's K6-1 still measures fusion, but the claim to the owner needs a loop-codegen lane first. Value: open (unverified).
3. **The dispatch prior for E2.** KD-1 (registry at most 1.25x the enum match) measures the same lowering as an E2 call. If its rerun is near 1.25x, RN-6's 1.20x is tight. RN-6 is not changed by it; the number is open (unverified). This note's P1 prior is 4 instructions per call with two variants.
4. **The absolute per-element cost** of the Rust chain (the twin), which states how far the fused loop is from Rust. Open (unverified).

None of the numbers in section 10 waits for lane 208; only P6b-5 does.

## 12. Contradictions and findings (for the orchestrator; not added to BACKLOG.md by this note)

- **C1. The 71.3 reversal trigger does not match the risk.** 71.3: "effect variables or monomorphized closures blow the compile budget ... then closures ship as non-escaping-only first". Non-escaping closures are the monomorphized ones, so shipping them alone does not reduce instance cost; the fix for instance blow-up is to share one instance per function type (an E2 value). Proposed reading: RN-3 and RN-4 as the trigger, sharing as the fallback. Left standing until the owner or a decision confirms.
- **C2. E2 and the wording of 71.3.** "An escaping closure allocates and the allocation is visible": with E2 it normally does not allocate; size is the visible cost (section 7). Recorded, not resolved.
- **C3. SYNTAX.md S12 and item 7** say closures are not in v1; stale since 71.1 (proposed row: mark S12 superseded by 71.1).
- **F1. The effect fixpoint is quadratic in call depth** (P2: 8,528 M against 1,128 M at depth 2000). Fixed on the checker side by lane 449 (B-1040, DECISIONS 117.449): the loop is a worklist over the reverse call edges; caller-first over callee-first inferred is 1.00x at N = 2000 and at N = 1000 (base 7.48x and 6.33x), and the figure of callee-first order is unchanged within 1 percent. P6b-1 keeps the worklist when effect variables add call edges.
- **F2. A front-end phase other than the checks grows faster than linearly on deep call chains** (P2 declared chains: 28x for 8x; `--time-front` 249 M against 1,132 M for the whole front end at 2000). Cause not located (unverified).
- **F3. Trait method call sites cost sites times impls** in the checks (P3 hand copies: 0.46 M to 1.29 M per copy from K = 100 to 800; B-1042). Pre-fix baseline (`741187d4b`, `aarch64-macos`): on the 4-impl `K = 100..800` shape (`fourimpl_K`), `check_ns` (`--time-front`, median of 5 interleaved runs) is `1.72, 3.27, 6.00, 13.20 ms` (`per_copy` `8.89 us` -> `6.42 us`, `0.72x` linear because impl count is 4), with `/usr/bin/sample` (`fourimpl_8000`, `--emit-mono-stats`, 134 samples in `real_main`) at `98/134` (`73.1%`) in `types::check_infer_facts` -> `types::check_pass` (`74` in `Ck::check_fn`/`Ck::block`/`Ck::expr`); on the `K`-impl `K = 100..800` shape (`hand_K` from section 3.4), `check_ns` is `2.94, 6.24, 15.41, 43.93 ms` (`per_copy` `21.13 us` -> `44.83 us`, `2.12x` quadratic), and `/usr/bin/sample` (`hand_3200`, `--emit-mono-stats`, 223 samples in `real_main`) puts `201/223` (`90.1%`) in `types::check_pass_ck` (`check_recursion` inlined): `105` (`47.1%`) in `types::calls_in_expr` (`String::clone` + `RawVecInner::finish_grow` for `K*K` method-call edges) and `94` (`42.2%`) in `hashbrown::raw::RawTable::drop` (alongside `checker::check_with` 48.3% and `types::check_infer` 31.5% in the Linux `callgrind` profile in `docs/measurements/FRONT_PHASE_PROFILE.md`). Fixed (`da1e3ad00`) in `checker::check_with` (O(1) concrete impl lookup via `concrete_impl_fns` + shared `$method:` aggregator nodes) and `types::check_recursion` (concrete `Method`/`StaticCall` fast path + shared `$method::` aggregator nodes): paired `aarch64-macos` `--time-front` median of 5 interleaved runs gives `hand_K` `check_ns` `2.64, 5.17, 10.82, 23.59 ms` (`hand_800` post/pre `0.54x`, wall `84.46 ms` -> `65.62 ms` `0.78x`, `per_copy` `17.13 us` -> `19.89 us` `1.16x`; `hand_3200` `--emit-mono-stats` wall `553.59 ms` -> `256.40 ms` `0.46x`), `fourimpl_800` `13.20 ms` -> `13.03 ms` (`0.99x`), and `generic_800` `10.95 ms` -> `10.39 ms` (`0.95x`). Linux `callgrind` rerun pending (unverified).

## 13. Open questions for the owner

1. **Iterators that cannot be stored (I3).** In v1 a chain must end in a consumer; storing or returning a lazy iterator waits for I2 (RN-8). Accept, or require I2 in v1 (it needs generic structs, impls and associated types first, several more lanes)?
2. **For-comprehension form.** FC-b (`for x in xs, y in ys(x) if p => e`, no new word) or FC-a (no extra form: chains, loops and `try`/`?`, which may read as dropping the feature)? And should a comprehension used as a value collect into a `Vec` without `.collect()` (a hidden allocation; recommendation: no)?
3. **MIR inliner before closures.** 71.1 lists it as a prerequisite; P1 shows the closure routes do not need it on the C path. Keep the order (recommended: it does not change "closures last"), or let P6b-2 start without B-344 if B-344 slips?
