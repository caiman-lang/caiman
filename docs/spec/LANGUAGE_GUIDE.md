# Caiman language guide (for program authors)

Status: current
Area: language guide
Covers: examples/guide, std/, tools/guide_check.sh, prototype/src

This guide describes the language as the prototype compiler `caiman-proto` accepts it today. Every claim was checked by running the compiler. Every example below is a real file in `examples/guide/`, quoted verbatim, run by `tools/guide_check.sh` (interpreter and C backend, same output).

Build and run, from the repository root:

```
prototype/target/release/caiman-proto [--seed N] file.cm [args...]     # interpreter
prototype/target/release/caiman-proto --run-c file.cm [args...]        # compile through C + cc, then run
CAIMAN_SEED=N ./compiled-program                                       # a compiled program in the seeded model (same trace as --seed N)
prototype/target/release/caiman-proto --emit-c file.cm                 # print the C
```

This guide is ordered by feature. To start from a task (for example reading a file line by line), see `docs/recipes/INDEX.md`.

## 0. Facts that surprise newcomers

- **Output.** `print(...)` writes its arguments, joined by single spaces, as one plain line on stdout; `raw_line(Bytes)` writes the bytes plus a newline; `eprint(...)` writes its arguments the same way as one plain line on stderr, in every trace mode (it is not a trace step, takes no step number and never reaches stdout; with `CAIMAN_TRACE=stderr` its lines are interleaved with the trace lines in program order, and no order is promised between stdout and stderr). A successful compile and run writes nothing else, in the interpreter and in a C binary. The `.expected` files in `examples/guide/` hold exactly that output. `CAIMAN_TRACE=on` brings back the scheduler trace (`step N: riverflow K runs`, `step N: riverflow K prints: text`, `finishes`) and the compile notes; With the trace on, every `print` line appears only in the form `step N: riverflow K prints: text`; to get the plain lines back, filter stdout: `CAIMAN_TRACE=on caiman-proto prog.cm 2>/dev/null | sed -n 's/^step [0-9]*: riverflow [0-9]* prints: //p'` (the same filter works on `--seed` output, which also ends with a `trace-hash:` line). `CAIMAN_TRACE=stderr` sends the trace to stderr; `CAIMAN_TRACE=off` removes every `print` and `log` line, and only `raw_line` is visible. `log(...)` appears only in the trace. The seeded simulator (`--seed`) always prints the whole trace.
- **Diagnostics** (errors) go to stderr, in plain words with no internal rule ids; `--diagnostics=json` prints them as JSON documents, one line each (the warnings before the run, a stop after it), with code, span, rule, reason and fix (docs/spec/DIAGNOSTICS_JSON.md). Compile errors exit with status 1; a missing import exits 2; a run-time failure prints `error: runtime error in `main`: message` (a spawned riverflow K says `in riverflow K (`f`)`) and exits 1; `exit(n)` exits n. The compiler adds nothing on success; the notes it used to print (`note: inferred effects of private ...`) appear only with `CAIMAN_TRACE=on`.
- **The interpreter has a simulated disk.** It can read only files the program wrote itself. Programs that read a real file (such as one named by `arg(0)`) must run with `--run-c`.
- **Small language.** Generics with trait bounds (`fn f[T: Ord + Eq](...)`, called with explicit type arguments `f[T](...)`), `Option[T]`, and `Vec[T]` are built in; no closures, hex literals, block comments, or string indexing; no tuples (except a channel pair); return two values as a struct (section 4). Comments are `//`. `std/data.cm` also provides fixed-capacity and growable `Bytes`-backed containers (`vi_`, `vb_`, `mi_`, `hk_`).

## 1. Program structure, `main`, arguments, printing

A program is a list of functions, structs, enums, statics and `import` lines. `fn main()` is the entry point; `pub` is optional. A private function's effects are inferred, not checked, and that includes a private `main`: a `pub` function that calls it must declare what it infers (`E0301`); `pub fn main` has its effects checked against what you declare. `print` takes any number of arguments of any printable type, separated by one space in the output. `arg(n)` is the n-th command-line argument as `Str`, and is `""` when there is no such argument. `parse_int(Str)` returns `Result[ConvertError, Int]`; `int_str(Int)` returns `Str`. The last expression of a block (no semicolon) is its value.

`examples/guide/01_hello_args.cm`

```
// Program structure: functions, `main`, `arg(n)`, `print`, `parse_int`, `match`.
// Run: caiman-proto examples/guide/01_hello_args.cm Ada 3
fn repeat_count(text: Str): Int {
    match parse_int(text) {
        Ok(n) => n,
        Err(e) => 1,
    }
}

fn square(n: Int): Int {
    n * n
}

pub fn main() {
    let name = arg(0);
    let times = repeat_count(arg(1));
    print("hello,", name);
    var i = 0;
    while i < times {
        print("round", i, "square", square(i));
        i = i + 1;
    }
    print("missing argument is empty text:", arg(5) == "");
    print("done");
}
```

Run: `prototype/target/release/caiman-proto examples/guide/01_hello_args.cm Ada 3`. Its output:

```
hello, Ada
round 0 square 0
round 1 square 1
round 2 square 4
missing argument is empty text: true
done
```

If a run prints lines that start with `step N:`, the scheduler trace is on (`CAIMAN_TRACE=on`, or `--seed`): see section 0 for the `sed` filter that keeps only your own output. `print("")` writes an empty line. Section 20 collects small verified idioms (no-op arm, errors out of `main`, `cap`, cancel and wait, and more).

Escapes in string literals: `\n \r \t \0 \\ \" \'`, `\xHH` (two hex digits, value at most 0x7F, because a `Str` is valid UTF-8) and `\u{...}` (one to six hex digits, a Unicode scalar value, written in UTF-8). `"\0"` is one NUL byte (`len("a\0b")` is 3). Any other escape is an error. A bare `return;` is not accepted; write `return expr;` or restructure with `if`/`else`.

## 2. Types, numbers and widths

`Int` is 64-bit signed. `Int8 Int16 Int32 Int64 UInt8 UInt16 UInt32 UInt64` have fixed ranges. `Float` (64-bit IEEE decimal numbers, section 2b), `Bool`, `Str`, `Bytes` and your own structs and enums complete the set. Rules:

- `+ - * / %`, comparisons and bit operators need two operands of **one** type: `Int8 + Int` is `E1401`. `/` and `%` truncate toward zero. Precedence, lowest first: `||`, `&&`, comparisons (not chainable), `|`, `^`, `&`, `<< >>`, `+ -`, `* / %`.
- Overflow never wraps. `250 + 6` in `UInt8` stops the program with `integer overflow`; `/` or `%` by zero says `division by zero or overflow`; shifts outside the width say `shift out of range`. An expression of number literals alone that overflows is a compile error (`E0505`: `integer overflow: 256 does not fit in UInt8`); through a name (`let x = 1000; ... x * x * x * x * x * x * x`) the program prints what it printed before, then stops with `integer overflow` (decision 103.61).
- A literal takes the type the context wants. `let x = 5;` stays flexible until first use; after `let y: UInt8 = x;` it is a `UInt8`.
- There is **no cast** from `Int` to a narrower type. `widen(x)` turns any fixed-width value into `Int`. To go the other way use `cv_to_u8(n)` and friends (return `Option[Int]`: `None` if it does not fit; `opt_or(o, d)` unwraps), `cv_clamp`, or write the bytes with `bytes_put_be` and read them back (truncation).
- `bytes_get` returns a `UInt8`; `bytes_set(b, i, v)` needs a `UInt8` value (a literal or a `UInt8`). `bytes_put_be(b, off, width, v)` takes an `Int`.

`examples/guide/02_numbers.cm`

```
// Types and widths: Int is 64-bit; Int8..Int64 and UInt8..UInt64 have fixed ranges and never mix with Int.
import std.data;

fn mean(a: Int, b: Int): Int {
    (a + b) / 2
}

pub fn main() {
    print(7 / 2, -7 / 2, 7 % 3, -7 % 3);
    print(mean(10, 15), 1 + 2 * 3, 1 << 4, 255 & 15, 5 ^ 1);

    // Fixed-width values come from typed lets, parameters and Bytes reads.
    let small: UInt8 = 250;
    let wide: Int = widen(small) + 10;
    print(small, wide);

    // bytes_get gives a UInt8; widen turns it into an Int.
    let b = bytes_from_str("AZ");
    print(bytes_get(b, 0), widen(bytes_get(b, 1)) - widen(bytes_get(b, 0)));

    // Int to a narrower range: cv_to_* answer None when the value does not fit.
    print(cv_to_u8(200), cv_to_u8(300), cv_to_i8(-129));
    print(opt_or(cv_to_u16(70000), -1), cv_clamp(70000, 0, 65535));

    // Narrowing by truncation goes through Bytes: write 8 bytes big-endian, read the last one.
    var scratch = bytes_new(8);
    bytes_put_be(scratch, 0, 8, 300);
    print(bytes_get(scratch, 7), bytes_get_be(scratch, 6, 2));

    // Same-width arithmetic is checked: 255 is the last value that fits a UInt8; 250 + 6 would stop the program.
    let s: UInt8 = 250;
    let t: UInt8 = 5;
    print(s + t);
    print(parse_int("123"), parse_int("12a"), int_str(-45));
}
```

### 2b. Float, and Str with `+` and `len`

Child sentence: *a Float is a number with a point in it: `3.14`; `2.5 * 4.0` is `10.0`.* A decimal literal needs a digit on both sides of the point (`3.14`, `0.5`; `1e21` and `2.5e-3` also work). Arithmetic is `+ - * /` and unary `-`; comparisons are `== != < <= > >=`. `%`, the bit operators and shifts are for whole numbers only (`E1401`).

- **Explicit conversions, no mixing.** `Int` and `Float` never mix by themselves: `n + 2.5` with `let n = 3;` is `E1401`, with the help `write float(n)`. `float(n)` turns an `Int` into a `Float` (exact up to 2^53, rounded to nearest after that). `to_int(x)` cuts a Float toward zero (`to_int(-3.99)` is `-3`) and stops the program with `float out of range for Int` for NaN, an infinity or a value outside `Int`. `floor(x)`, `ceil(x)` and `round(x)` (halves away from zero) give a Float; `to_int(round(x))` rounds to a whole number. A whole-number literal takes the Float type from its context: `7.0 / 2` is `3.5`, `let x: Float = 3;` is `3.0`, but `7 / 2` is `3` (whole numbers divide to whole numbers; the rest is `%`).
- **No overflow, no division error.** Float arithmetic follows IEEE 754: `1.0 / 0.0` is `inf`, `-1.0 / 0.0` is `-inf`, `0.0 / 0.0` is `NaN`, and nothing stops the program. `NaN` is not equal to anything, itself included, and every `<`, `<=`, `>` or `>=` with a NaN is false. `-0.0 == 0.0` is true and prints `-0.0`.
- **Printing.** The shortest digits that read back as the same number, always with a `.0` or an exponent so a Float never looks like an `Int`: `0.1 + 0.2` prints `0.30000000000000004` (not `0.3`: floats are binary, and `0.1 + 0.2 == 0.3` is false), `100.0`, `0.00001`, then `1e-6` and `1e21` outside the exponents -5 to 15, `NaN`, `inf`, `-inf`. Interpreter and C binary print the same text.
- **Text to Float, square root, absolute value, bit conversions.** `parse_float(s)` reads a JSON number (`-2.5`, `1e3`; no `+`, no `.5`, no spaces) and gives `Ok(x)` or `Err(ConvertError::Format)`; `bytes_parse_float(b, off, n)` does the same over bytes and gives an `Option`. `sqrt(x)` and `abs(x)` take a Float (an `Int` is `E1401`: write `float(n)`); C links `-lm` for `sqrt`. `float_bits(x)` and `float_from_bits(b)` convert between `Float` and its 64-bit IEEE-754 `Int` bit pattern (with canonical NaN `0x7ff8000000000000`). A text that is too large reads as `inf`, one too small as `0.0` or a tiny number, as in C and Rust. `static RATE: Float = -2.5;` and a Float field of a `decode` target work too (docs/spec/STD_BUILTINS.md R-FLT-6 to R-FLT-11). When two shortest texts tie, the last digit rounds to even, in both engines.
- **No `match` on a Float** (compare with `==` or `<`), and no Float as a key of a map (`Float` has no hash or total order; docs/design/DATA_MODEL.md).

Child sentence for text: *`+` glues two pieces of text together; `len` counts how long the text is.* `"hi " + name + "!"` is a new Str; `"a" + 1` is `E1401` (write `"a" + int_str(1)`).

`examples/guide/19_float_text.cm`

```
// Float and Str: Float literals and arithmetic, explicit conversions, Str + and len. `main` needs no `pub`.
fn area(r: Float) = 3.14159 * r * r;

fn average(a: Float, b: Float): Float {
    (a + b) / 2
}

fn label(n: Int): Str {
    "item " + int_str(n)
}

fn main() {
    print(area(2.0), average(3.0, 4.0), 7.0 / 2, 7 / 2);
    print(0.1 + 0.2, 0.1 + 0.2 == 0.3, 1.0 / 0.0, -1.0 / 0.0);
    let n = 7;
    print(float(n) / 2.0, to_int(3.99), to_int(-3.99), round(2.5), floor(-0.5));
    let g = "hello, " + "world";
    print(g, len(g), label(3), len(label(3)));
}
```

Its output:

```
12.56636 3.5 3.5 3
0.30000000000000004 false inf -inf
3.5 3 -3 3.0 -1.0
hello, world 12 item 3 6
```

## 3. Str, Bytes and slices

`Str` is immutable text: literals, arguments, messages. It supports `==`, `print`, `bytes_from_str`, `+` (joins two Strs into a new one: `"hello, " + name`) and `len(s)` (the number of bytes, UTF-8: `len("abc")` is 3, and an accented letter counts 2). It has no indexing, slicing or comparison with `<`. `Bytes` is the working buffer: `bytes_new(n)` (length n, zeroed), `bytes_with_cap(n)` (empty, growable up to 2^28), `bytes_len`, `bytes_get`, `bytes_set`, `bytes_copy(dst, doff, src, soff, n)`. `==` on two Bytes compares contents. `print` of a Bytes shows only `Bytes(n)`; write the text with `raw_line(b)`. `slice(b, off, n)` is a read-only borrowed view of a *named* buffer (not a temporary). `std/io.cm` writers (`io_w_new`, `io_w_text`, `io_w_int`, `io_w_bytes`, `io_w_line`) append to a growable `var Bytes`, and `std/data.cm` has searches (`bd_find`, `bd_sub`, `bd_cat`, `tx_*` ASCII helpers).

`examples/guide/03_text_bytes.cm`

```
// Str is immutable text for literals, arguments and messages. Bytes is the working buffer: build, search and
// slice it, and write it out with raw_line. A Slice is a read-only view made by slice(b, off, n).
import std.io;
import std.data;

fn count_vowels(b: borrow Bytes): Int {
    var n = 0;
    var i = 0;
    while i < bytes_len(b) {
        let c = bytes_get(b, i);
        if c == 97 || c == 101 || c == 105 || c == 111 || c == 117 {
            n = n + 1;
        }
        i = i + 1;
    }
    n
}

pub fn main() {
    let text = bytes_from_str("the quick brown fox");
    print("length", bytes_len(text), "vowels", count_vowels(text));

    // A slice borrows part of a named buffer; no copy is made.
    let word = slice(text, 4, 5);
    print("slice", bytes_len(word), count_vowels(word));
    raw_line(word);

    // Search, copy a range, compare contents.
    let at = bd_find(text, bytes_from_str("brown"), 0);
    let copy = bd_sub(text, at, 5);
    print("found at", at, copy == bytes_from_str("brown"), bd_find(text, bytes_from_str("zzz"), 0));

    // A growable writer: io_w_new makes it, io_w_* append. It must be a `var`.
    var out = io_w_new(16);
    io_w_text(out, "n=");
    io_w_int(out, count_vowels(text));
    io_w_text(out, ";");
    io_w_bytes(out, copy);
    raw_line(out);

    // Str values compare with == and print; there is no Str length or indexing.
    let who = "world";
    print(who == "world", who == "World");
    raw_line(bd_reverse(copy));
    raw_line(tx_to_lower(bytes_from_str("MiXeD")));
}
```

## 4. Structs, enums and `match`

`struct` values are immutable and shared; their fields can hold only shareable types (a `Bytes` field is `E0109`). A value you will change in place is `unique`: `let p: unique Point = Point { ... };` then `p.x = 5;`, and a function takes and returns `unique Point`. `unique type Name { buf: Bytes, ... }` declares a type that may hold Bytes. A `var` cannot hold a unique record (`E0111`), so use `let` with the `unique` annotation. Enum variants carry positional payloads. `match` must cover every variant or end with `_` (`E1407`). `static NAME: T = literal;` is an immutable global. `==` works on structs and enums of plain data.

**Two results travel as one struct.** There are no tuples (except a channel pair, section 11): a function with two or more results returns a struct, and the caller destructures it, naming every field (`..` skips the rest), or reads its fields (R-TYP-4):

```
struct Span { lo: Int, hi: Int }
fn bounds(n: Int): Span { Span { lo: n, hi: n + 2 } }
let Span { lo, hi } = bounds(1);   // lo is 1, hi is 3
let s = bounds(7);                 // s.lo is 7, s.hi is 9
```

`examples/guide/04_structs_enums.cm`

```
// struct (immutable, shareable), enum with payloads, exhaustive match, and a unique value that can be changed.
struct Point { x: Int, y: Int }

enum Shape { Circle(Int), Rect(Point, Point), Empty }

enum Found { Nothing, At(Int) }

static LIMIT: Int = 100;

fn width(s: Shape): Int {
    match s {
        Circle(r) => 2 * r,
        Rect(a, b) => b.x - a.x,
        Empty => 0,
    }
}

fn find(v: Int, target: Int): Found {
    if v > LIMIT { Found::Nothing } else { Found::At(v + target) }
}

// A `struct` field cannot be assigned; a `unique` value can be changed in place.
fn bump(p: unique Point, by: Int): unique Point {
    p.x = p.x + by;
    p
}

pub fn main() {
    let a = Point { x: 1, y: 2 };
    let r = Shape::Rect(a, Point { x: 7, y: 9 });
    print(width(r), width(Shape::Circle(4)), width(Shape::Empty));
    print(a, a.x + a.y);
    print(r);
    match find(5, 10) {
        At(n) => print("at", n),
        Nothing => print("nothing"),
    }
    match find(500, 10) {
        At(n) => print("at", n),
        _ => print("nothing"),
    }
    let p: unique Point = Point { x: 1, y: 1 };
    let q = bump(p, 41);
    print(q.x, q.y);
}
```

### 4b. Variants without the enum name, and `is`

In a pattern, a variant may be written without its enum: `Login(id)`, `Tick`. The scrutinee's type says which enum is meant, so both spellings are valid everywhere in a pattern. A capitalised name is never a binding: a name that is no variant of the scrutinee's enum is `E1413`, and when the scrutinee's type is not a known enum it is `E1412` (write `Event::Login`). A lowercase name is always a binding, so `tick => 0` is a catch-all (when `tick` spells a variant of the enum it is `E1416`, because it would match anything). Building a value still needs the qualified form: `Event::Login(7)`.

`x is pattern` is a `Bool`; `x is not pattern` is its negation. It binds exactly as the arm `pattern =>` of `match x` would. The bindings are in scope: in the then-block of `if x is P(a)` and of `while x is P(a)`; to the right of `x is P(a) &&`; in the `else` block of `if x is not P(a)`; and after `if x is not P(a) { ... }` when that block ends in `return`, `break` or `continue` (a `?` does not count). Anywhere else a binder is `E1414`: `if x is P(a) || y` and `if !(x is P(a))` bind nothing, so write `_`. A test with no binder (`r is Ok(_)`) moves nothing and works on any value, and `r` stays usable. A binder on a `Result` that holds a `Bytes` or a resource moves the payload exactly as the `match` arm does: `if io_file_read_path(p, 64) is Ok(b) { ... }` owns `b` in the block, and the name tested is consumed. `if let`, `while let` and `let ... else` do not exist and will not: `is` is the one form.

`examples/guide/18_patterns_is.cm`

```
// Patterns without the enum name, and `x is pattern` (R-MAT-5 to R-MAT-7).
enum Event { Login(Int), Logout(Int), Tick }

impl Error for String { code: "E_STR", retryable: false, personal: false }

// Both spellings mean the same: the scrutinee's type says which enum `Login` belongs to.
fn weight(e: Event): Int {
    match e {
        Login(id) => id,
        Logout(id) => 0 - id,
        Tick => 0,
    }
}

// `e is Login(id)` binds `id` in the then-block and to the right of `&&`.
fn vip(e: Event): Bool {
    e is Login(id) && id < 100
}

// `is not` plus a block that leaves the function: `id` is in scope after the `if`.
fn who(e: Event): Int {
    if e is not Login(id) {
        return 0 - 1;
    }
    id
}

// A tag test with no binder works on any value, even a Result that holds a Bytes (a `match` cannot).
fn loaded(r: Result[String, Bytes]): Bool {
    r is Ok(_)
}

fn read(ok: Bool): Result[String, Bytes] {
    if ok { Ok(bytes_new(8)) } else { Err("missing") }
}

pub fn main() {
    print(weight(Event::Login(7)), weight(Event::Logout(3)), weight(Event::Tick));
    print(vip(Event::Login(7)), vip(Event::Login(700)), vip(Event::Tick));
    print(who(Event::Login(42)), who(Event::Tick));
    print(loaded(read(true)), loaded(read(false)));
    var events = Event::Login(1);
    var n = 0;
    while events is Login(k) && n < 3 {
        n = n + k;
        events = Event::Login(k + 1);
    }
    print(n);
}
```

### 4b-2. Or-patterns, nested patterns, and `Ok`/`Err` on your own enum

In a `match` arm, `|` joins alternatives: `Outer::W(Why::NoUnit | Why::Gone) => 1`. Every alternative binds the same names (`Shape::Circle(r) | Shape::Square(r) => r`), else `E1406`, and where the alternatives are variants of one enum written with its name the name must stand for slots of one declared type (an `Int` slot and a `Str` slot under one name is `E1406` too; an unqualified variant, `Ok(x) | Err(x)` and an alternative that binds inside a nested slot are not compared there); `x is A | B` is also `E1406`, so write `x is A || x is B`. A payload slot holds a full pattern, to any depth: `Err(Why::Bad(k))`, `Outer::W(Bad(k))`. A nested pattern after `is` binds the payload, so it consumes an owning value (`r is Err(Why::NoUnit)` on a `Result` that holds `Bytes` moves `r`, and a later use is `E0102`); test the tag without consuming by `r is Err(_)` or by a `match`. A binder of the last `is` of a chain in a value position (`let t = r is Err(Why::Bad(k));`) is `E1414`: nothing to its right can read it (a binder followed by a later test of a nested slot, `p is P::Two(k, 5)`, is not yet reported). An uppercase name in a slot is a variant of the slot's type, never a binding (a name that is no variant is `E1413`), and a match that misses a nested variant is `E1407`. `x is Err(Why::Bad(k)) && k < 0` binds `k` to the right of `&&`; `x is not` takes a nested pattern only without binders (`E1414`). The compiler turns these forms into nested flat matches before the checks, so an arm body that an or-pattern or a catch-all slot reaches by two paths is compiled twice.

`Ok` and `Err` in a pattern name the variants of the scrutinee's enum when it declares them (`enum Step { Ok, Err(Int), Wait }`), and `Result`'s when the scrutinee is a `Result` or its type is not yet known. Building a value of your own `Ok` still needs `Step::Ok`.

Where only a later line gives a scrutinee its type (`var o = None;` filled by a later `o = Some(Color::Green);`, or a channel whose element type comes from a later `send`), an unqualified pattern is `E1412`: annotate the binding (`var o: Option[Color] = None;`, `let ch: Channel[Color] = channel(4, Block);`).

`examples/guide/22_patterns_nested.cm`

```
// Or-patterns and nested patterns (R-MAT-1, R-MAT-5, R-MAT-6), and a user enum that declares `Ok` and `Err`.
enum Why { NoUnit, Bad(Int), Gone }
enum Outer { W(Why), N(Int) }
enum Step { Ok, Err(Int), Wait }

impl Error for Why { code: "E_WHY", retryable: false, personal: false }

// `|` joins alternatives in a `match` arm, also inside a payload slot. Every alternative binds the same names.
fn score(o: Outer): Int {
    match o {
        W(NoUnit | Gone) => 1,
        W(Bad(k)) => k,
        N(n) => n,
    }
}

fn run(n: Int): Result[Why, Int] {
    if n > 0 { Ok(n) } else if n == 0 { Err(Why::NoUnit) } else { Err(Why::Bad(n)) }
}

// A nested pattern also follows `is`; a binder inside it flows to the right through `&&`.
fn bad_below(r: Result[Why, Int], limit: Int): Bool {
    r is Err(Bad(k)) && k < limit
}

// `Ok` and `Err` in a pattern mean the variants of the scrutinee's enum when it declares them.
fn code(s: Step): Int {
    match s {
        Ok => 0,
        Err(c) => c,
        Wait => 0 - 1,
    }
}

pub fn main() {
    print(score(Outer::W(Why::NoUnit)), score(Outer::W(Why::Gone)), score(Outer::W(Why::Bad(8))), score(Outer::N(20)));
    print(run(0) is Err(NoUnit), run(-3) is Err(NoUnit), bad_below(run(-3), 0), bad_below(run(5), 0));
    print(code(Step::Ok), code(Step::Err(4)), code(Step::Wait));
}
```

### 4c. `match` on numbers, text and Bool

Child sentence: *`match` is a definition in pieces, one line per case, and the compiler checks you forgot none.* A `match` may list literals: `match n { 0 => "zero", 1 => "one", k => "many: " + int_str(k) }`. Numbers (also negative ones: `-1 =>`), `Str` literals and `true`/`false` are patterns; a Float is not (`E1401`). A last arm `_` (or a name that binds the value, as `k` above) is required for numbers and text, because they cannot all be listed (`E1407`); a `Bool` match with both `true` and `false` needs none. Repeating a literal, or an arm after `_`, is `E1408`. A literal must fit the scrutinee's type (`match x { 300 => ... }` with `x: UInt8` is `E0505`). Enum variants and literals do not mix in one `match` (`E1406`).

## 5. Control flow

`if`/`else` is an expression; `while`, `for i in a..b` (half open, empty when a >= b), `break`, `continue`, `return`, recursion, `&&`, `||` (short-circuit), `!`. A recursion that goes too deep stops with the error `recursion too deep in `f``; `CAIMAN_STACK_MB` raises the limit, and so does `stack_mb = N` (MiB) in the `caiman.toml` of the entry package, with the variable winning; in a container whose memory limit is below the stack the program touches, the kernel kills it with SIGKILL before this error can appear, so keep `stack_mb` at or below the limit (docs/design/RUNTIME_DESIGN.md 5.1) (compiled programs stop where the stack runs out, the interpreter after about a million plain calls at the default 128; tail calls do not count).

Child sentence for functions: *a function takes something in and gives something out; calling it is replacing `x` with what you gave.* A function that is one expression is written as an equation: `fn double(x: Int) = x * 2;` (a `;` ends it). The return type may be left out when the body is that one expression: the compiler uses the type of the expression, and `fn area(r: Float) = 3.14159 * r * r;` returns a `Float`. Parameter types are never left out. Write the type (`fn double(x: Int): Int = x * 2;`) for a recursive function that has nothing to start from (`E1415`), or for a `borrow` or `unique` result. A block statement (`if c { return 1; }`) ends where its `}` ends, so a `-` on the next line starts a new statement: `if c { return 1; } -1` returns `-1`. To subtract from an `if` or `match` value, put it in a `let` or in parentheses.

`examples/guide/20_equations_choices.cm`

```
// The equation form `fn f(x: Int) = expr;`, literal patterns in `match`, and a `-` after a block statement.
fn double(x: Int) = x * 2;

fn word(n: Int): Str {
    match n {
        0 => "zero",
        1 => "one",
        k => "many: " + int_str(k),
    }
}

fn command(s: Str): Int {
    match s {
        "go" => 1,
        "stop" => 2,
        _ => 0,
    }
}

fn flip(c: Bool): Int {
    if c { return 1; }
    -1
}

fn main() {
    print(double(4), double(double(3)));
    print(word(0), word(1), word(5));
    print(command("go"), command("stop"), command("jump"));
    print(flip(true), flip(false));
}
```

Its output:

```
8 12
zero one many: 5
1 2 0
1 -1
```

`examples/guide/16_control_flow.cm`

```
// Control flow: if/else as expressions, while, for over a range, break, continue, return, recursion, && and ||.
fn fib(n: Int): Int {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}

fn first_multiple(of: Int, above: Int): Int {
    var n = above + 1;
    while true {
        if n % of == 0 {
            return n;
        }
        n = n + 1;
    }
    0
}

pub fn main() {
    var odd_sum = 0;
    for i in 0..10 {
        if i % 2 == 0 { continue; }
        if i > 7 { break; }
        odd_sum = odd_sum + i;
    }
    print("odd sum", odd_sum);
    print("fib", fib(10), "next multiple of 7 after 50:", first_multiple(7, 50));
    let size = if odd_sum > 10 { "big" } else { "small" };
    print(size, 3 > 2 && 2 > 3, 3 > 2 || 2 > 3, !(1 == 1));
    for i in 5..2 { print("never printed", i); }
    print("ranges are half open: 0..3 gives", 0, 1, 2);
}
```

## 6. Result, `?` and errors

`Result[E, T]` is built with `Ok(v)` and `Err(e)`. The error type `E` must be declared `impl Error for E { code: "X", retryable: false, personal: false }` (an `E0501` otherwise, for example for `Str`). `expr?` returns early with the `Err` and is allowed only in a function that returns `Result`. When the two error types differ, provide `impl Convert[From, To] for From { fn convert(self): To { ... } }`. `try { ... }` makes `?` leave the block with a `Result` value. An unused `Result` is `E0504`: write `discard expr;`. `ConvertError` (from `parse_int`) has variants `Range`, `Format`, `Short`. `Result` values can be compared and printed.

What stops a riverflow (runtime error, message on stderr and in the trace): `integer overflow`, `division by zero or overflow`, `shift out of range`, `bytes index out of range`, `arena budget exceeded (...)`, `riverflow N was cancelled and has no result to join`, `riverflow N failed and has no result to join`. The failing riverflow unwinds as if cancelled (the `on_unwind` of its resources runs; one that fails is skipped like one past its deadline), then finishes; the others go on, and a join of it fails. A runtime error in `main`, or `deadlock: every unfinished riverflow is blocked`, stops the program with exit status 1. Nothing is an exception you can catch; model recoverable failure as `Result`. `exit(n)` ends the program with status n.

`examples/guide/05_result.cm`

```
// Result[E, T], `?`, `impl Error`, Convert between error types, `try` blocks and `discard`.
enum ParseError { Empty, BadDigit(Int) }
impl Error for ParseError { code: "E_PARSE", retryable: false, personal: false }

enum AppError { Parse(ParseError), TooBig(Int) }
impl Error for AppError { code: "E_APP", retryable: false, personal: false }

// `?` on a ParseError inside a function that returns AppError needs this conversion.
impl Convert[ParseError, AppError] for ParseError {
    fn convert(self): AppError { AppError::Parse(self) }
}

fn digit(c: Int): Result[ParseError, Int] {
    if c >= 48 && c <= 57 { Ok(c - 48) } else { Err(ParseError::BadDigit(c)) }
}

fn parse(b: borrow Bytes): Result[ParseError, Int] {
    if bytes_len(b) == 0 { return Err(ParseError::Empty); }
    var n = 0;
    var i = 0;
    while i < bytes_len(b) {
        let d = digit(widen(bytes_get(b, i)))?;
        n = n * 10 + d;
        i = i + 1;
    }
    Ok(n)
}

fn checked(text: Str): Result[AppError, Int] {
    let n = parse(bytes_from_str(text))?;
    if n > 1000 { return Err(AppError::TooBig(n)); }
    Ok(n * 2)
}

pub fn main() {
    print(checked("21"));
    print(checked(""));
    print(checked("4x"));
    print(checked("5000"));
    match checked("7") {
        Ok(v) => print("value", v),
        Err(e) => print("failed", e),
    }
    // try { } turns `?` into a value instead of leaving the function.
    let both = try {
        let a = checked("10")?;
        let b = checked("oops")?;
        Ok(a + b)
    };
    print(both);
    // A Result you do not want must be discarded explicitly.
    discard checked("1");
}
```

A `Result` that holds a `Bytes`, a unique record or a resource (such as `io_file_read_path` or `file_open_read`) is matched like any other: the payload **moves** into the arm's binding, which owns it (`Ok(b) => ...` frees `b` at the end of the arm, a `File` must be closed there). A matched name is dead afterwards (`E0102`); a payload bound to `_` is dropped (a resource cannot be, `E0107`); a `Result` inside a `Result` is `E0120`. `?` still works where the function returns `Result`, as in section 11.

Reporting an error from `main`: `main` cannot use `?` (it returns nothing), so match the `Result` in `main` itself, print the error and leave with `exit(n)`: `match io_file_read_path(p, 100) { Ok(b) => ..., Err(e) => { print("failed:", e); exit(2); } }`. This works for a `Result[IoErr, Bytes]` (the `Bytes` is the payload, and the arm owns it); a helper function that uses `?` is only needed to chain several fallible calls. The error type is never `Bytes`: it must have `impl Error` (`E0501`). Example in section 20.

## 7. Ownership: move, borrow, var, unique, freeing

Buffers (`Bytes`) have one owner and are freed when it ends (or at once at the end of an `arena` block).

| Parameter | Meaning | Caller passes |
|---|---|---|
| `b: Bytes` | takes ownership; the caller loses `b` | any owned name |
| `b: borrow Bytes` | read only; may be passed again | any name, or a `slice` |
| `b: var Bytes` | callee may change it in place | a bare `var` binding or `var` parameter |
| `b: unique Bytes` | callee changes it and gives it back (`: unique Bytes`) | a fresh or moved value |

- `bytes_set`, `bytes_put_*`, `bytes_copy` (destination), `bytes_clear` and the `io_w_*` writers change a buffer in place, so the buffer must be a `var`, a `var` parameter or a `unique` parameter. A `let` buffer is `E0113`.
- A call may not change a buffer and also read it in another argument: `bytes_set(w, bytes_len(w) - 1, 33)` is `E0118`; compute the index into a `let` first.
- A borrow cannot be returned unless the signature names its source: `borrow[p] T`.
- `send` moves the value, so use after `send` is `E0102`. Channel ends are shared handles: `ch.clone()` is allowed on channel ends only (not on structs or Bytes).
- `arena name budget N { ... }` allocates with `bytes_new_in(name, n)` and `T.new_in(name, ...)`; the arena is released at the block's end and nothing allocated in it may leave. A buffer in an arena never grows.

`examples/guide/06_ownership.cm`

```
// Ownership modes for Bytes: a plain parameter takes ownership (a move), `borrow` reads, `var` changes in place
// through a caller's `var`, `unique` takes and gives back an owned buffer. Buffers are freed when their owner ends.
fn total(b: borrow Bytes): Int {
    var sum = 0;
    var i = 0;
    while i < bytes_len(b) {
        sum = sum + widen(bytes_get(b, i));
        i = i + 1;
    }
    sum
}

// bytes_set wants a UInt8 value; bytes_put_be takes an Int and writes its low byte.
fn fill(b: var Bytes, v: Int) {
    var i = 0;
    while i < bytes_len(b) {
        bytes_put_be(b, i, 1, v + i);
        i = i + 1;
    }
}

fn stamp(b: unique Bytes): unique Bytes {
    bytes_set(b, 0, 99);
    b
}

fn consume(b: Bytes): Int {
    bytes_len(b)
}

pub fn main() {
    var buf = bytes_new(4);
    fill(buf, 10);
    print(total(buf), total(buf));

    let stamped = stamp(bytes_new(2));
    print(bytes_get(stamped, 0), bytes_get(stamped, 1));

    // Reading through borrows never moves. `consume` takes ownership: `kept` cannot be used afterwards.
    let kept = bytes_from_str("abc");
    print(total(kept), consume(kept));

    // An arena is freed all at once at the end of its block; a budget caps its size.
    arena scratch budget 64 {
        var tmp = bytes_new_in(scratch, 16);
        bytes_set(tmp, 0, 7);
        print("in arena", bytes_get(tmp, 0), bytes_len(tmp));
    }
    print("after arena");
}
```

## 8. Vectors, generics and maps (`Vec[T]`, `std/data.cm`)

Caiman has built-in `Vec[T]` (`vec_new()`, `vec_push(v, x)`, `vec_len(v)`, `v[i]`) for growable typed lists of plain elements, `Option[T]` (`Some(x)`, `None`), and generic functions with explicit type arguments (`f[T](...)`) bounded by traits such as `Eq`, `Ord` (`fn lt(self, other: Self): Bool`), `Hash` (`fn hash(borrow self): Int`), and `Encode` (`fn encode(borrow self, w: var Bytes)`). `std/data.cm` also provides `Bytes`-backed containers stored in one `Bytes`, with a **fixed capacity** chosen at creation (or explicit growth via `mi_grown` / `hk_grown`); `push`/`put` answer `false` when full. `vi_` is a vector of Int, `vb_` a vector of Bytes (capacity in bytes), `mi_` a map from Int to Int in insertion order (`mi_remove` moves the last entry into the hole), and `hk_` a map from any `Hash + Eq + Encode` key type (`Bytes`, `Int`, `Bool`, fixed-width integers, or user structs implementing `Hash + Eq + Encode` with `key_width > 0`, or `key_width = 0` for variable-length `Bytes` keys) to `Int`. Create it into a `var`, mutate through `var` parameters, read through `borrow`. `Option[Int]` is `None | Some(Int)`; use `opt_or`, `opt_is_some`, `match`. Out-of-range reads are run-time errors, not undefined behaviour.

`examples/guide/07_vec_map.cm`

```
// Vec[T], generic bounds (Ord, Eq, Hash, Encode), Option[T], and std/data.cm containers (vi_, mi_, vb_, hk_).
import std.data;

struct Score { id: Int, pts: Int }

impl Eq for Score {}
impl Ord for Score {
    fn lt(self, other: Self): Bool {
        if self.pts != other.pts { self.pts < other.pts } else { self.id < other.id }
    }
}
impl Hash for Score {
    fn hash(borrow self): Int { hash_mix(hash_mix(17, self.id), self.pts) }
}
impl Encode for Score {
    fn encode(borrow self, w: var Bytes) {
        bytes_push_be(w, 8, self.id);
        bytes_push_be(w, 8, self.pts);
    }
}

fn strictly_better[T: Ord + Eq](a: T, b: T): Option[T] {
    if a == b { None } else { if a.lt(b) { Some(b) } else { Some(a) } }
}

fn encoded_len[K: Hash + Encode](k: borrow K): Int {
    var b = bytes_with_cap(16);
    k.encode(b);
    bytes_len(b)
}

fn word_count(words: borrow Bytes, counts: var Bytes) {
    // `words` holds one number per entry; count how many times each appears.
    var i = 0;
    while i < vi_len(words) {
        discard mi_add(counts, vi_get(words, i), 1);
        i = i + 1;
    }
}

pub fn main() {
    var v = vi_new(4);
    discard vi_push(v, 30);
    discard vi_push(v, 10);
    discard vi_push(v, 20);
    discard vi_push(v, 10);
    print("full push:", vi_push(v, 99), "len", vi_len(v), "sum", vi_sum(v));
    vi_sort(v);
    print(vi_get(v, 0), vi_get(v, 3), vi_min(v), vi_max(v), vi_index_of(v, 20));

    var counts = mi_new(8);
    word_count(v, counts);
    print("keys", mi_len(counts), "ten:", mi_get_or(counts, 10, 0), "missing:", mi_get(counts, 5));
    var i = 0;
    while i < mi_len(counts) {
        print(" key", mi_key_at(counts, i), "count", mi_value_at(counts, i));
        i = i + 1;
    }
    print("removed", mi_remove(counts, 10), mi_has(counts, 10));

    // A vector of Bytes values: capacity is in bytes. vb_get copies an item out.
    var names = vb_new(64);
    discard vb_push(names, bytes_from_str("alpha"));
    discard vb_push(names, bytes_from_str("be"));
    print("items", vb_len(names), "second length", vb_item_len(names, 1));
    raw_line(vb_get(names, 0));

    // Growable Vec[T] and generic functions bounded by Ord + Eq and Hash + Encode.
    var scores: Vec[Score] = vec_new();
    vec_push(scores, Score { id: 1, pts: 10 });
    vec_push(scores, Score { id: 2, pts: 30 });
    vec_push(scores, Score { id: 3, pts: 20 });
    var best = scores[0];
    var j = 1;
    while j < vec_len(scores) {
        match strictly_better[Score](best, scores[j]) {
            Some(s) => { best = s; },
            None => {},
        }
        j = j + 1;
    }
    print("vec", vec_len(scores), "best", best.id, best.pts, "enc", encoded_len[Score](best));

    // hk_: user-keyed (fixed key_width) and Bytes-keyed (key_width = 0) hash tables.
    var tbl = hk_new(2, 16);
    discard hk_put[Score](tbl, scores[0], 100);
    discard hk_put[Score](tbl, best, 300);
    if !hk_put[Score](tbl, scores[2], 200) && hk_capacity(tbl) < 8 {
        tbl = hk_grown(tbl, hk_next_cap(tbl, 8));
        discard hk_put[Score](tbl, scores[2], 200);
    }
    print("hk_score", hk_len(tbl), hk_capacity(tbl), hk_get[Score](tbl, best), hk_has[Score](tbl, scores[2]));

    var by_name = hk_new(2, 0);
    discard hk_put[Bytes](by_name, bytes_from_str("alpha"), 7);
    print("hk_bytes", hk_get[Bytes](by_name, bytes_from_str("alpha")), hk_get[Bytes](by_name, bytes_from_str("missing")));
}
```

## 9. Effects

What a function may do is part of its signature. Effects: `Disk` (files, `disk_write`), `Net` (sockets, `net_call`), `Clock` (`now`), `Suspend` (`send`, `recv`, `yield`, `join`, `race`), `Spawn` (`spawn`, `race`). Write `fn f(...): T with Disk, Suspend { ... }`. A function that calls one with an effect must declare it too, or the build fails:

```
error[E0301]: function `main` uses effect `Spawn` it did not declare (via `spawn`) at line 2
help: add `with Spawn` to `main` or move the call out of it
```

`pub` functions are checked against their declaration. Private functions have their effects inferred (shown as `note:` lines with `CAIMAN_TRACE=on`), but a *caller* still has to declare what its private callees do. Channels carry `Suspend`; so does anything that reads a socket.

## 10. Riverflows (`spawn`)

A riverflow is a lightweight task. `let h = spawn f(args);` starts it (needs `with Spawn`); `h.join()` waits for the result (needs `Suspend`); `yield()` lets others run; `cancel(h)` asks it to stop at its next checkpoint: when it next resumes after a suspension, or when it next calls a function from code that can suspend. Code that cannot suspend runs to its end. Joining a cancelled riverflow is a run-time error. The scheduler is deterministic round-robin, so output is the same on every run; `--seed N` picks a different reproducible order; a compiled program takes the same seed from the environment variable `CAIMAN_SEED=N` (a decimal u64, lane 077) and prints the same trace as `--seed N` (stdout, unless `CAIMAN_TRACE` is set). Seeded schedules in a compiled program cover the pick, the message delay (0 to 2 ticks), the clock skew of `now()` and the virtual clocks; **not ported** (interpreter only): `--loss`, `--max-delay`, `--max-skew`, `--torn`, and the simulated disk (a seeded compiled program that calls `disk_write` or `disk_sync` stops with a runtime error); a descriptor wait (a socket or file wait) stays real and untraced, so a program that waits on one has no reproducible trace. A `CAIMAN_SEED` that is not a decimal u64 prints `error: CAIMAN_SEED expects a number, got <text>` on stderr and exits with status 2 before `main` runs. Starting a riverflow performs the started function's effects except `Suspend`: a function that does `spawn f(args)` (or names `f` as a branch of `race`) must declare, or for a private function infers, every effect of `f` other than `Suspend` (`Clock`, `Disk`, `Net`, `Rand`, `Foreign[X]`), so a signature cannot hide them behind a riverflow; `Suspend` stays with the riverflow, and the starter holds it only where it waits, at `join` or `race`. When `main` returns, the program ends even if other riverflows are still running or blocked.

`examples/guide/09_riverflows.cm`

```
// Riverflows: `spawn f(args)` starts a lightweight task and returns a handle. `h.join()` waits for its result.
// A function that spawns declares `with Spawn`; one that waits, yields, sends or receives declares `with Suspend`.
fn sum_to(n: Int): Int with Suspend {
    var total = 0;
    var i = 1;
    while i <= n {
        total = total + i;
        if i % 2 == 0 {
            yield();
        }
        i = i + 1;
    }
    total
}

fn label(tag: Int, n: Int): Str with Suspend {
    yield();
    print("worker", tag, "sees", n);
    if tag == 1 { "one" } else { "other" }
}

pub fn main() with Spawn, Suspend {
    let a = spawn sum_to(10);
    let b = spawn sum_to(100);
    print("spawned both");
    print("results", b.join(), a.join());

    let x = spawn label(1, 5);
    let y = spawn label(2, 6);
    print(y.join(), x.join());
}
```

## 11. Channels, producer/consumer, cancellation

`channel(capacity, policy)` creates a bounded FIFO. Policies: `Block` (a full channel makes `send` wait), `Fail` (`send` returns `Err(Full::Full)`), `DropNewest`, `DropOldest`. `send(ch, v)` returns a `Result` (use `discard`); `recv(ch)` waits. `net_deadline(ms)` (with `Net`) bounds the next socket wait of the riverflow to `ms` milliseconds; a wait that passes it makes the retried call return `Err(IoError)` (0 clears it; real sockets only with `--run-c`, in the interpreter it only checks its argument). `try_recv(ch)` never waits: it returns `Option[T]`, `Some(v)` when a message is queued and `None` otherwise, and needs no `with Suspend`; a polling consumer loops on it and calls `yield()` when it gets `None`. `let (tx, rx) = channel(...)` gives typed ends `Sender[T]` and `Receiver[T]`. Channel types are `Channel[Int]`, `Channel[Bytes]`, `Channel[Str]`, and so on. There is **no close operation**: signal the end with a sentinel value, a count, or a reply channel, and stop a worker that never ends with `cancel(h)`. If every unfinished riverflow is blocked, the run stops with `deadlock: every unfinished riverflow is blocked`.

`examples/guide/10_channels_cancel.cm`

```
// A bounded producer/consumer. channel(capacity, policy): with Block a full channel makes `send` wait (backpressure).
// There is no channel close, so "no more data" is a sentinel value (-1) and "stop now" is cancel(handle).
fn producer(out: Channel[Int], count: Int) with Suspend {
    var i = 1;
    while i <= count {
        discard send(out, i * 10);
        i = i + 1;
    }
    discard send(out, -1);
    print("producer: sent sentinel");
}

struct Report { seen: Int, sum: Int }

fn consumer(input: Channel[Int], report: Channel[Report]) with Suspend {
    var sum = 0;
    var seen = 0;
    var running = true;
    while running {
        let v = recv(input);
        if v < 0 {
            running = false;
        } else {
            sum = sum + v;
            seen = seen + 1;
        }
    }
    discard send(report, Report { seen: seen, sum: sum });
}

// Never stops by itself: only cancel ends it.
fn endless(out: Channel[Int]) with Suspend {
    var n = 0;
    while true {
        discard send(out, n);
        n = n + 1;
    }
}

pub fn main() with Spawn, Suspend {
    let data = channel(2, Block);
    let report = channel(1, Block);
    spawn producer(data.clone(), 5);
    spawn consumer(data, report.clone());
    let r = recv(report);
    print("seen", r.seen, "sum", r.sum);

    let feed = channel(2, Block);
    let h = spawn endless(feed.clone());
    print("got", recv(feed), recv(feed), recv(feed));
    cancel(h);
    yield();
    print("cancelled the endless producer");
}
```

### std/sync.cm

Ready-made channels (`ch_int_new(cap)` blocks on full, `ch_int_try_new(cap)` fails on full, `ch_bytes_new(cap)`), helpers (`ch_send_range`, `ch_recv_sum`, `ch_send_vec`, `ch_recv_vec`, `ch_call_int`), and `mx_*` (mutex), `sem_*` (semaphore), `wg_*` (wait group), all built on `Channel[Int]`.

In v1, state that several riverflows use is kept by one owner riverflow: the others send it requests on a channel, and a request that needs an answer comes with a reply channel (`ch_call_int(req, rep, v)` below sends one request and waits for its reply). A `unique` value such as `Bytes` can instead be moved: after `send(ch, b)` the sender can no longer use `b`. The `mx_*` mutex is a token on a `Channel[Int]`: `mx_lock` takes the token and `mx_unlock` gives it back, so only one riverflow at a time runs the code between the two calls. The mutex orders sections of riverflows and protects no data, because riverflows share no mutable data. `Published[T]` and `Atomic[Int]` are not in v1: they wait until the runtime runs riverflows on more than one OS thread (shard stage S-A); see docs/design/DATA_MODEL.md section 8.

`examples/guide/11_sync.cm`

```
// std/sync.cm: ready-made channels for Int and Bytes, a mutex, a semaphore and a wait group (all Channel[Int]).
import std.sync;

fn worker(id: Int, lock: Channel[Int], out: Channel[Int], wg: Channel[Int]) with Suspend {
    mx_lock(lock);
    discard ch_send_range(out, id * 100, 3);
    mx_unlock(lock);
    wg_done(wg);
}

fn doubler(req: Channel[Int], rep: Channel[Int], n: Int) with Suspend {
    var i = 0;
    while i < n {
        discard send(rep, recv(req) * 2);
        i = i + 1;
    }
}

pub fn main() with Spawn, Suspend {
    let lock = mx_new();
    let out = ch_int_new(16);
    let wg = wg_new(2);
    spawn worker(1, lock.clone(), out.clone(), wg.clone());
    spawn worker(2, lock.clone(), out.clone(), wg.clone());
    wg_wait(wg, 2);
    print("sum of 6 values", ch_recv_sum(out, 6));

    // A request/reply pair.
    let req = ch_int_new(1);
    let rep = ch_int_new(1);
    spawn doubler(req.clone(), rep.clone(), 2);
    print(ch_call_int(req, rep, 21));
    print(ch_call_int(req, rep, 4));

    // A Fail channel answers false instead of blocking when it is full.
    let tiny = ch_int_try_new(1);
    print(ch_send_int(tiny, 1), ch_send_int(tiny, 2));
}
```

## 12. Framed records (std/frame.cm)

A frame is a size prefix and a body. `fr32_` (u32 size), `frv_` (varint size), `frs_` (u16), `frc_` (size + CRC-32C), and `frr_` (key/value records inside `frv_` frames). Writers take a `var Bytes` and append; readers are pure functions of a buffer and a position and answer `-1` for "not enough bytes yet" and `-2` for "can never be valid" (`frv_` malformed, `frc_` bad CRC). Walk a buffer by repeating `pos = frr_next(buf, pos)` until the length is negative. Copying a body out costs a copy (`frv_get`); `bytes_push_copy` appends a range without an intermediate buffer.

`examples/guide/12_frames.cm`

```
// std/frame.cm: length-prefixed frames. fr32_ (u32 size), frv_ (varint size), frs_ (u16), frc_ (size + CRC-32C),
// frr_ (key/value records inside frv_ frames). Readers take a buffer and a position and answer -1 for "incomplete".
import std.frame;
import std.data;
import std.io;

fn show_records(buf: borrow Bytes) {
    var pos = 0;
    while frr_key_len(buf, pos) >= 0 {
        var line = io_w_new(32);
        bytes_push_copy(line, buf, frr_key_pos(buf, pos), frr_key_len(buf, pos));
        io_w_text(line, " = ");
        bytes_push_copy(line, buf, frr_val_pos(buf, pos), frr_val_len(buf, pos));
        raw_line(line);
        pos = frr_next(buf, pos);
    }
    print("stopped at", pos, "of", bytes_len(buf), "next:", frv_next(buf, pos));
}

pub fn main() {
    var recs = io_w_new(16);
    frr_put(recs, bytes_from_str("name"), bytes_from_str("caiman"));
    frr_put(recs, bytes_from_str("kind"), bytes_from_str("language"));
    print("valid", frv_valid(recs), "frames", frv_count(recs), "bytes", bytes_len(recs));
    show_records(recs);

    // A stream cut in the middle: the last frame is incomplete (-1), not an error.
    let cut = bd_sub(recs, 0, bytes_len(recs) - 3);
    print("cut valid", frv_valid(cut), "complete frames", frv_count(cut));

    // Fixed 4-byte sizes, and a CRC frame that detects a damaged body.
    var w = io_w_new(16);
    discard fr32_put(w, bytes_from_str("hello"));
    frc_put(w, bytes_from_str("checked"));
    print("fr32 size", fr32_size(w, 0), "next", fr32_next(w, 0));
    let second = fr32_next(w, 0);
    print("crc ok", frc_size(w, second));
    let last = bytes_len(w) - 1;
    bytes_set(w, last, 33);
    print("crc after damage", frc_size(w, second));
}
```

## 13. JSON (std/json.cm)

The reader is a set of pure functions over a `borrow Bytes` and a **position** (no tree is built). A value is named by the position of its first byte: `js_skip_ws(doc, 0)` is the root; `js_arr_len/js_arr_item`, `js_obj_len/js_obj_get(doc, obj, key)` navigate (position `-1` = absent); `js_kind` returns 0 none, 1 null, 2 false, 3 true, 4 number, 5 string, 6 array, 7 object. `js_int_at` reads integers only (`Option[Int]`; `2.5` is valid JSON but `None`); `js_float_at(doc, pos)` reads a valid number as `Option[Float]` when it is the whole token (`0x10` is `None`); `js_str_get` copies and unescapes a string. Writers (`js_w_open_obj`, `js_w_key`, `js_w_str`, `js_w_member_int`, `js_w_close_obj`, ...) append to a `var Bytes` and insert commas for you. `js_w_str` copies well-formed UTF-8 and writes each byte of an ill-formed sequence as U+FFFD, so a document it writes is always valid; `js_w_str_checked(w, src): Bool` writes the same text and answers `true`, or leaves `w` unchanged and answers `false` when `src` is ill-formed. `js_canon(doc, pos, out)` copies a value in canonical form.

`examples/guide/13_json_etl.cm`

```
// JSON to framed records (an ETL step). Reads the JSON file named by arg(0) (needs --run-c: real files), turns each
// object that has an integer "id" into one frr_ record: key = id as text, value = {"name":...} in JSON. std/json.cm
// readers are positions in the input buffer, not a tree.
import std.json;
import std.frame;
import std.data;
import std.io;

fn load(path: Str): Result[IoErr, Bytes] with Disk {
    io_file_read_path(path, 65536)
}

fn transform(doc: borrow Bytes, out: var Bytes): Int {
    let root = js_skip_ws(doc, 0);
    let n = js_arr_len(doc, root);
    var kept = 0;
    var i = 0;
    while i < n {
        let obj = js_arr_item(doc, root, i);
        let idpos = js_obj_get(doc, obj, bytes_from_str("id"));
        let id = if idpos < 0 { opt_none() } else { js_int_at(doc, idpos) };
        if opt_is_some(id) {
            var key = io_w_new(8);
            io_w_int(key, opt_or(id, 0));
            var val = io_w_new(32);
            js_w_open_obj(val);
            js_w_key(val, bytes_from_str("name"));
            let np = js_obj_get(doc, obj, bytes_from_str("name"));
            js_w_str(val, js_str_get(doc, np));
            js_w_close_obj(val);
            frr_put(out, key, val);
            kept = kept + 1;
        }
        i = i + 1;
    }
    kept
}

fn run(path: Str): Result[IoErr, Int] with Disk {
    let doc = load(path)?;
    print("valid json", js_valid(doc));
    var frames = io_w_new(64);
    let kept = transform(doc, frames);
    var p = 0;
    while frr_key_len(frames, p) >= 0 {
        var line = io_w_new(32);
        bytes_push_copy(line, frames, frr_key_pos(frames, p), frr_key_len(frames, p));
        io_w_text(line, " -> ");
        bytes_push_copy(line, frames, frr_val_pos(frames, p), frr_val_len(frames, p));
        raw_line(line);
        p = frr_next(frames, p);
    }
    Ok(kept)
}

pub fn main() with Disk {
    match run(arg(0)) {
        Ok(n) => print("records kept", n),
        Err(e) => print("error", e),
    }
}
```

Input: `examples/guide/13_input.json`, an array of four objects (one has no `id`).

Run with `prototype/target/release/caiman-proto --run-c examples/guide/13_json_etl.cm examples/guide/13_input.json`:

```
valid json true
1 -> {"name":"ada"}
2 -> {"name":"alé"}
40 -> {"name":"q\"uote"}
records kept 3
```

## 14. Files and std/io.cm

File calls need `with Disk`. The raw builtins are `file_create(path)`, `file_open_read(path)`, `file_open_append(path)`, `file_append(f, bytes, off, n)`, `file_read_at(f, fileoff, buf, bufoff, n)`, `file_size(f)`, `file_sync(f)`, `file_truncate(f, n)`; each returns `Result[IoError, T]` (`IoError` has one value). Paths: `dir_create(path)` (with parents; an existing directory is `Ok`), `dir_sync(path)`, `dir_list(path)` (one `Bytes` of 2-byte length plus name per entry, sorted bytewise), `file_unlink(path)` (a missing file is `Ok`; an open reader keeps its bytes), `file_mtime(path)` (milliseconds) and the pure `path_from_bytes(b)` (`Result[ConvertError, Str]`, rejects non-UTF-8 and NUL); see R-IO-9 in docs/spec/STD_BUILTINS.md. A `File` is a resource: it must be closed (`discard f.close();`) on every path, so `?` between open and close is rejected (`E0107`, `help: call f.close() before this exit`). `with f = open? { .. }` closes `f` whichever way you leave the block (R-OWN-12): `with f = file_open_read(p)? { Ok(file_size(f)?) }`. Like `?`, it needs a function that returns `Result` or a `try` block, since a failing close leaves as `?` does. `std/io.cm` wraps this: `io_file_write_new(path, bytes)`, `io_file_append_path`, `io_file_read_path(path, cap)`, `io_file_size_path`, returning `Result[IoErr, ...]` (`IoErr::Failed` for a missing file, `Closed`, `Short`, `Full`). Line and word helpers: `io_count_lines`, `io_count_words`, streaming `io_line_next`/`io_line_copy`, and whole-buffer `io_line_next_eof`/`io_line_copy_eof`. `io_count_lines` counts terminated lines (trailing bytes without a newline are not counted), while `*_eof` visits an unterminated final line as well.

`examples/guide/08_files_effects.cm`

```
// Effects: a function that touches the disk says `with Disk`; callers must say it too (main included, when pub).
// std/io.cm wraps the file builtins in functions that return Result[IoErr, ...] and close the file for you.
import std.io;

fn write_notes(path: Str): Result[IoErr, Int] with Disk {
    var w = io_w_new(32);
    io_w_line(w, bytes_from_str("first line"));
    io_w_line(w, bytes_from_str("second line"));
    io_w_text(w, "third, no newline");
    io_file_write_new(path, w)
}

// The low-level calls: a File must be closed on every path, so keep `?` away from the open file.
fn read_middle(path: Str): Result[IoError, Int] with Disk {
    let f = file_open_read(path)?;
    var buf = bytes_new(11);
    let r = file_read_at(f, 11, buf, 0, 11);
    discard f.close();
    raw_line(buf);
    r
}

fn run(path: Str): Result[IoErr, Int] with Disk {
    discard write_notes(path)?;
    discard io_file_append_path(path, bytes_from_str("\nappended\n"))?;
    let b = io_file_read_path(path, 4096)?;
    print("bytes", bytes_len(b), "lines", io_count_lines(b));
    let second = io_line_copy_eof(b, io_line_next_eof(b, 0));
    raw_line(second);
    io_file_size_path(path)
}

pub fn main() with Disk {
    match run("guide_08_notes.txt") {
        Ok(size) => print("size", size),
        Err(e) => print("error", e),
    }
    match read_middle("guide_08_notes.txt") {
        Ok(n) => print("read_at", n),
        Err(e) => print("error", e),
    }
    match io_file_size_path("guide_08_missing.txt") {
        Ok(n) => print("unexpected", n),
        Err(e) => print("missing file:", e),
    }
}
```

Reading a file named on the command line (real file, so `--run-c`):

`examples/guide/17_read_file.cm`

```
// Read a file named on the command line (arg(0)) and report on it. Real files need --run-c; the interpreter
// has a simulated disk that only sees files the program wrote itself.
import std.io;

// Prints the numbered lines of a buffer (including an unterminated final line) and returns how many it printed.
fn report(b: borrow Bytes): Int {
    print("bytes", bytes_len(b), "lines", io_count_lines(b), "words", io_count_words(b));
    var pos = 0;
    var n = 1;
    while io_line_next_eof(b, pos) >= 0 {
        var out = io_w_new(32);
        io_w_int(out, n);
        io_w_text(out, ": ");
        io_w_bytes(out, io_line_copy_eof(b, pos));
        raw_line(out);
        pos = io_line_next_eof(b, pos);
        n = n + 1;
    }
    n - 1
}

// `match` moves the Bytes out of the Result into `b`: no helper that uses `?` is needed to look inside it.
pub fn main() with Disk {
    if arg(0) == "" {
        print("usage: caiman-proto --run-c examples/guide/17_read_file.cm FILE");
    } else {
        match io_file_read_path(arg(0), 1048576) {
            Ok(b) => print("lines printed", report(b)),
            Err(e) => print("cannot read:", e),
        }
    }
}
```

Input is `examples/guide/17_input.txt` (four lines, no final newline); run `prototype/target/release/caiman-proto --run-c examples/guide/17_read_file.cm examples/guide/17_input.txt`:

```
bytes 42 lines 3 words 8
1: alpha beta
2: 
3: gamma
4: last line has no newline
lines printed 4
```

A small key-value log with an index: records appended as frames, an in-memory map from key hash to file offset, the newest record wins.

`examples/guide/14_kv_log.cm`

```
// A small key-value log: records are appended to a file as key/value frames (std/frame.cm); an in-memory index
// (std/data.cm map) maps a hash of the key to the record's offset. Later records for a key win.
import std.frame;
import std.data;
import std.io;

fn kv_put(path: Str, key: Str, val: Str): Result[IoErr, Int] with Disk {
    var rec = io_w_new(32);
    frr_put(rec, bytes_from_str(key), bytes_from_str(val));
    io_file_append_path(path, rec)
}

fn key_hash(b: borrow Bytes, pos: Int, n: Int): Int {
    widen(crc32c(b, pos, n))
}

// Scan the whole log once; the index holds hash -> offset of the newest record.
fn build_index(log: borrow Bytes, index: var Bytes): Int {
    var pos = 0;
    var n = 0;
    while frr_key_len(log, pos) >= 0 {
        discard mi_put(index, key_hash(log, frr_key_pos(log, pos), frr_key_len(log, pos)), pos);
        n = n + 1;
        pos = frr_next(log, pos);
    }
    n
}

fn show(log: borrow Bytes, index: borrow Bytes, key: Str) {
    let k = bytes_from_str(key);
    let pos = mi_get_or(index, key_hash(k, 0, bytes_len(k)), -1);
    var line = io_w_new(32);
    io_w_text(line, key);
    if pos < 0 || !bytes_eq(k, 0, log, frr_key_pos(log, pos), bytes_len(k)) {
        io_w_text(line, ": not found");
    } else {
        io_w_text(line, " = ");
        bytes_push_copy(line, log, frr_val_pos(log, pos), frr_val_len(log, pos));
    }
    raw_line(line);
}

fn session(path: Str): Result[IoErr, Int] with Disk {
    discard io_file_write_new(path, bytes_new(0))?;
    discard kv_put(path, "color", "red")?;
    discard kv_put(path, "size", "large")?;
    discard kv_put(path, "color", "blue")?;
    let log = io_file_read_path(path, 4096)?;
    var index = mi_new(16);
    let n = build_index(log, index);
    show(log, index, "color");
    show(log, index, "size");
    show(log, index, "weight");
    Ok(n)
}

pub fn main() with Disk {
    match session("guide_14.log") {
        Ok(n) => print("records", n),
        Err(e) => print("error", e),
    }
}
```

### Sockets with an address, and standard input (C backend)

`tcp_listen(port)` and `tcp_connect(port)` reach 127.0.0.1 only. Two more calls take an IPv4 address as dotted-quad text: `tcp_listen_at(host: Str, port: Int)` (with `Net`) and `tcp_connect_to(host: Str, port: Int)` (with `Net, Suspend`). They return the same `Listener` and `Conn` and work like the old calls otherwise. `host` must be four decimal parts and nothing else: there is no name lookup, so `"localhost"` is an `Err(IoError)`, and so are `""`, `"::1"`, `"127.0.0.1:80"` and a port outside 0 to 65535. `"0.0.0.0"` is accepted and listens on every interface of the machine, so use it on purpose. `prototype/tests/host/addr_echo.cm` serves and calls `"127.0.0.1"` and echoes 1,000 bytes; `prototype/tests/host/addr_bad.cm` shows the rejected hosts.

Two calls read the name of a socket (with `Net`, no `Suspend`, C backend only). `tcp_peer_ip4(c)` returns the IPv4 address of the peer of a `Conn` as an `Int` (`a * 16777216 + b * 65536 + c * 256 + d`, so 127.0.0.1 is 2130706433), which keys a map or a rate-limit table and compares with `==`; `io_ip4_str(a)` from `std.io` renders it as `"127.0.0.1"`. `tcp_listener_port(l)` returns the port a `Listener` is bound to, so `tcp_listen(0)` can ask the system for a free port and the program can read it back instead of having it written into the text. Both return `Result[IoError, Int]`. `prototype/tests/host/peer_port.cm` opens every listener on port 0, connects to the port it read, and prints the peer on both ends.

`stdin_read(buf, off, n)` (with `Disk, Suspend`) reads standard input into a `var Bytes` like `tcp_read` does: it returns the count read, and `Ok(0)` at the end of input, every time it is asked. A riverflow that waits for input lets the others run; `net_deadline(ms)` also bounds that wait. Only one riverflow can wait for standard input at a time: a second read that would have to wait is an `Err(IoError)`. A read that runs past the buffer stops the program, as `tcp_read` does. There is no line reader: read bytes and use the `io_line_*` readers of `std/io.cm` on them. The interpreter has no standard input, so a program that reads it runs only with `--run-c`; the interpreter returns `Err(IoError)` and prints the trace line `host I/O needs the C backend`. This program, `prototype/tests/host/stdin_sum.cm`, which the tests run with empty input, 10 bytes, 1 MiB through a pipe, a file and `/dev/null`, counts the bytes and checksums them:

```
// Lane 303 (DECISIONS 117.303): stdin_read with a 4096-byte buffer reads standard input to its end. Prints the byte count
// and a checksum of the bytes (sum = (sum * 31 + byte) mod 1000000007), then asks once more: end of input is Ok(0)
// every time. C backend only: the interpreter stops host input with Err(IoError).
fn run(): Result[IoError, Int] with Disk, Suspend {
    var buf = bytes_new(4096);
    var total = 0;
    var sum = 0;
    while true {
        let n = stdin_read(buf, 0, 4096)?;
        if n == 0 {
            break;
        }
        var i = 0;
        while i < n {
            sum = (sum * 31 + widen(bytes_get(buf, i))) % 1000000007;
            i = i + 1;
        }
        total = total + n;
    }
    let again = stdin_read(buf, 0, 4096)?;
    print("bytes", total, "sum", sum, "again", again);
    Ok(total)
}
pub fn main() with Disk, Suspend {
    print(run());
}
```

Try it with `printf 'hello' | caiman-proto --run-c prototype/tests/host/stdin_sum.cm`.

## 14b. Phase 2 stdlib: text, CSV, math, streaming JSON, regex, and growable maps

Pure-Caiman Phase 2 modules (`std/text`, `std/csv`, `std/num`, `std/jsonstream`, `std/regex`, and bounded-growth helpers in `std/data`) run identically on both engines with bounded memory (`W1505` may warn when importing several together):

- `std/text` (`docs/spec/STD_TEXT.md`): byte-indexed search, trim, split, replace, ASCII case compare, radix parse, fixed-decimal float format, and UTF-8 scalar helpers (`text_str_chars`, `text_eq_ignore_case`).
- `std/csv` (`docs/spec/STD_CSV.md`): fixed-window pull parser (`csv_new`, `csv_feed`, `csv_end`, `csv_next`, `csv_field_into`) and RFC 4180 writer.
- `std/num` (`docs/spec/STD_NUM.md`): pure-IEEE scalar math (`num_exp`, `num_ln`, `num_pow`, `num_tanh`, `num_sigmoid`, `num_clamp`) and `Vec[Float]` helpers (`nv_sum`, `nv_sum_kahan`, `nv_mean`, `nv_var`).
- `std/jsonstream` (`docs/spec/STD_JSON_STREAM.md`): bounded-memory chunked JSON pull reader (`jsr_new`, `jsr_feed`, `jsr_end`, `jsr_next`, `jsr_int`, `jsr_float`, `jsr_str_into`).
- `std/regex` (`docs/spec/STD_REGEX.md`): linear-time Pike VM with `(?i)`/`(?m)` (`rx_compile`, `rx_scratch_new`, `rx_is_match`, `rx_find`, `rx_stream_new`/`rx_stream_feed`).
- Growable maps (`docs/spec/STD_MAP.md`): caller-side bounded doubling and cutoff eviction for `mi_` and `hk_` (`mi_next_cap`/`mi_grown`, `hk_next_cap`/`hk_grown`, `mi_retain_ge`/`hk_retain_ge`).

`examples/guide/24_phase2_std.cm`

```
// Phase 2 std libraries: std/text, std/csv, std/num, std/jsonstream, std/regex, and growable maps (std/data).
import std.text;
import std.csv;
import std.num;
import std.jsonstream;
import std.regex;
import std.data;

pub fn main() {
    // std/text: UTF-8 scalar count on Str and case-insensitive byte compare
    print("text", text_str_chars("héllo"), text_eq_ignore_case(bytes_from_str("Hi"), bytes_from_str("hi")));

    // std/csv: streaming pull parser over chunks
    var cs = csv_new(44, 64, 32, 8, 0);
    discard csv_feed(cs, bytes_from_str("a,b\n"), 0, 4);
    csv_end(cs);
    let ev = csv_next(cs);
    var field = bytes_with_cap(16);
    discard csv_field_into(cs, field);
    print("csv", ev, bytes_len(field));

    // std/num: pure-Caiman IEEE Float math
    print("num", num_sigmoid(0.0), num_clamp(1.5, 0.0, 1.0));

    // std/jsonstream: bounded-memory streaming JSON events
    var js = jsr_new(64, 32, false);
    discard jsr_feed(js, bytes_from_str("[7]"), 0, 3);
    jsr_end(js);
    discard jsr_next(js);
    print("jsonstream", jsr_next(js), jsr_int(js));

    // std/regex: linear-time Pike VM matching
    let prog = rx_compile(bytes_from_str("[a-z]+"));
    var sc = rx_scratch_new(prog);
    print("regex", rx_is_match(prog, sc, bytes_from_str("12abc34")));

    // std/data: bounded-growth map (mi_next_cap / mi_grown)
    var m = mi_new(2);
    discard mi_put(m, 1, 10);
    discard mi_put(m, 2, 20);
    if !mi_put(m, 3, 30) && mi_capacity(m) < 8 {
        m = mi_grown(m, mi_next_cap(m, 8));
        discard mi_put(m, 3, 30);
    }
    print("map", mi_len(m), mi_capacity(m), mi_get(m, 3));
}
```

Its output:

```
text 5 true
csv 1 1
num 0.5 1.0
jsonstream 7 Some(7)
regex true
map 3 4 Some(30)
```

## 15. Packages (caiman.toml)

A package is a directory with a `caiman.toml`; a file belongs to the nearest manifest above it. Files with none belong to the default package `main`, which is unchecked. Keys: `package = "name"`, `layer = N`, `depends = [...]`, `exposes = [...]` (`"*"` = everything), `shared = [...]` (packages whose types may appear in exposed signatures). `std/` is itself a package named `std` (layer 1, exposes everything), so a package that imports `std.*` modules lists `"std"` in `depends`. Rules: use of an item not in `exposes` is `E1501`; use of a package not in `depends` is `E1502`; cycles `E1503`; a package may depend only on a strictly lower layer `E1504`; a foreign type, or a non-exposed type of the package, in an exposed signature `E1505` (list the package in `shared` for a foreign one); exposing an unknown item `E1506`; depending on an unknown package `E1507`. Names are resolved per module, so two packages may define the same name. An exposed function may name only the exposed types of its package and the types of `shared` packages: without `std` in `shared`, an exposed `fn` cannot return std types such as `IoErr` (`E1505`), so translate at the boundary or return `Int` (or built-in `Option[Int]`) instead. Inside a package with a manifest, a direct `match` over an error enum (`impl Error for E`) defined in another package must end with a trailing `_` arm even when every variant is listed (`E0506`, `R-RES-6`, because that package may add a variant; the default package without a manifest is not checked).

`import a.b;` is a line by itself, before the first item, and loads the module `a/b.cm`. The file is looked up in the directory of the file that contains the import, then in each parent directory up to the filesystem root, so `import std.data;` finds `std/data.cm` at the repository root from anywhere beneath it, and `import shapes.shapes;` finds a sibling package. Imports are not transitive: a file sees its own items and those of the modules it imports directly. A bare name that two imported modules define is `E1402`; write `m.name`, where `m` is the last segment of the import path. Each file is parsed on its own, so an error line counts in its own file. Layout of the demo (`examples/guide/pkg_demo/`): `app/` (layer 3, entry `main.cm`), `shapes/` and `stats/` (layer 2). Run `prototype/target/release/caiman-proto examples/guide/pkg_demo/app/main.cm`.

`examples/guide/pkg_demo/shapes/caiman.toml`

```
# A library package: lowest layer above std, exposes two functions and a type.
package = "shapes"
layer = 2
depends = ["std"]
exposes = ["Shape", "ShapeErr", "area", "checked_area", "describe"]
```
`examples/guide/pkg_demo/shapes/shapes.cm`

```
// Package `shapes`: only the items in `exposes` can be used from other packages.
import std.data;

enum Shape { Circle(Int), Rect(Int, Int) }
enum ShapeErr { Zero, Negative }
impl Error for ShapeErr { code: "E_SHAPE", retryable: false, personal: false }

pub fn area(s: Shape): Int {
    match s {
        Circle(r) => _scale(3 * r * r),
        Rect(w, h) => _scale(w * h),
    }
}

pub fn checked_area(s: Shape, scale: Int): Result[ShapeErr, Int] {
    if scale < 0 {
        Err(ShapeErr::Negative)
    } else {
        if scale == 0 { Err(ShapeErr::Zero) } else { Ok(area(s) * scale) }
    }
}

// Not exposed: other packages cannot call it.
fn _scale(n: Int): Int { n * 10 }

pub fn describe(s: Shape): Str {
    match s {
        Circle(r) => "circle",
        Rect(w, h) => "rect",
    }
}
```
`examples/guide/pkg_demo/stats/caiman.toml`

```
# `std` is a dependency; `shared` would let std types appear in exposed signatures.
package = "stats"
layer = 2
depends = ["std"]
exposes = ["total", "largest_or"]
```
`examples/guide/pkg_demo/stats/stats.cm`

```
// Package `stats`: works on std/data.cm vectors (a vector is a Bytes).
import std.data;

pub fn total(v: borrow Bytes): Int { vi_sum(v) }

pub fn largest_or(v: borrow Bytes, d: Int): Int { opt_or(vi_max(v), d) }
```
`examples/guide/pkg_demo/app/caiman.toml`

```
package = "app"
layer = 3
depends = ["std", "shapes", "stats"]
exposes = ["main"]
shared = ["std"]
```
`examples/guide/pkg_demo/app/main.cm`

```
// Package `app` uses `shapes` and `stats` through their exposed items.
import std.data;
import shapes.shapes;
import stats.stats;

pub fn main() {
    var areas = vi_new(4);
    discard vi_push(areas, area(Shape::Circle(2)));
    discard vi_push(areas, area(Shape::Rect(3, 5)));
    print(describe(Shape::Circle(1)), describe(Shape::Rect(1, 1)));
    print("areas", vi_get(areas, 0), vi_get(areas, 1));
    print("total", total(areas));
    print("largest", largest_or(areas, -1));
    // Matching a foreign Error enum requires a trailing `_` arm even when every variant is listed (E0506).
    match checked_area(Shape::Circle(2), -1) {
        Ok(n) => print("checked", n),
        Err(e) => match e {
            ShapeErr::Zero => print("err", "zero"),
            ShapeErr::Negative => print("err", "negative"),
            _ => {},
        },
    }
}
```

It prints five lines (`examples/guide/pkg_demo/expected.txt`).

Real diagnostics (each found by breaking the demo):

```
error[E1501]: `_scale` is not exposed by package `shapes` (used from package `app`) at line 12 of .../app/main.cm
error[E1502]: package `app` uses `total` from package `stats`, which is not in its `depends` at line 12 of .../app/main.cm
error[E1504]: package `app` (layer 2) depends on `shapes` (layer 2); a package may depend only on a lower layer
error[E0506]: non-exhaustive `match` on the error enum `ShapeErr` of package `shapes`: end it with `_`, since that package may add a variant (R-RES-6) at line 17 of .../app/main.cm
error[E1506]: package `stats` exposes `nope`, which it does not define
error[E1503]: dependency cycle between packages: app -> stats -> app
error[E1507]: package `stats` depends on `ghost`, which is not a declared package
error[E1505]: exposed item `shape_area` of package `stats` has the type `Shape` of package `shapes` in its signature; translate at the boundary or list `shapes` in `shared`
```

`prototype/target/release/caiman-proto --emit-contexts [--dot] file.cm` prints the package graph.

## 15b. Foreign functions (`@foreign`)

Child sentence: *a foreign function is a C function that your program calls; you write down its shape and what it promises, and the compiler checks the shape against the library's own header.* Use it for a library Caiman does not have yet (libm's `exp`, zlib). The boundary is small on purpose: this section is stage F1 (docs/design/FFI_DESIGN.md), which has scalar and buffer parameters and scalar results; section 15c adds stage F2 (handles, `@repr(c)` structs, `Str` results).

**The declaration.** `@foreign(lib: X, reason: "...", symbol: "...")` goes before an ordinary `fn`. `lib:` (one name) and `reason:` (a string saying what C reads or writes and that it keeps nothing) are required; `symbol:` (the C name, default the function's name) is optional, and the example uses it for `ln`, so that the name does not shadow the logging builtin `log` (a plain `fn log` also built and ran under `--run-c`). Any other key is `E0707`. The function performs the effect `Foreign[X]`, so it writes `with Foreign[X]` and every caller declares it too (`E0301` otherwise; a private caller gets it inferred).

**The manifest.** Only a package whose `caiman.toml` has a `[foreign.X]` section may write `lib: X` (`E1502` otherwise, also for the default package `main`). The section takes `header` (required: `#include <header>` comes before the generated prototypes, so `cc` rejects a declaration that differs from the library's), `link` (a library name or a list of names, each `-l<name>`) and `c_sources` (C files of the package compiled into the same `cc` command, for a small shim when a C signature has no stable form).

**Stable types.** A parameter is `Int`, `Int8`..`Int64`, `UInt8`..`UInt64`, `Float` or `Bool` by value, `borrow Str`, `borrow Bytes` or `var Bytes` (a pointer and a length); a result is one of the scalars or `Unit`. A default-layout struct, an enum, a `Bytes` result or a pointer is `E1505`; section 15c shows what stage F2 adds (a handle, a `@repr(c)` struct by value, a `Str` result copied out of C). A C function that takes `void *` or returns `ssize_t` (glibc's `getrandom`) does not fit directly: call it through a `c_sources` shim.

**The stand-in rule.** The interpreter does not call C. A foreign function either has a Caiman body, its stand-in, which the interpreter and `caiman test` run, or ends in `;` and then runs only under `--run-c`. Give every function whose result you test a stand-in, and state the range in which it is exact; the C engine of `caiman test` checks the stand-in against the real library.

The example is a package (`examples/ffi_libm/`) that binds `exp` and `log` for a logistic score; `sqrt` is already a builtin.

`examples/ffi_libm/caiman.toml`

```
# One foreign library: libm, linked with -lm; math.h is the header the generated prototypes are checked against.
package = "ffi_libm"
layer = 2
[foreign.Libm]
link = "m"
header = "math.h"
```
`examples/ffi_libm/main.cm`

```
// Package `ffi_libm`: two libm functions that Caiman does not have, bound with `@foreign`. Each has a stand-in body, so the
// interpreter runs the same program as `--run-c`, where the C compiler calls libm itself.
// Run: caiman-proto --run-c examples/ffi_libm/main.cm   (libm)   or   caiman-proto examples/ffi_libm/main.cm   (stand-ins)

@foreign(lib: Libm, reason: "pure; reads only its argument")
fn exp(x: Float): Float with Foreign[Libm] {
    // Stand-in: the Taylor series, within 1e-12 of libm for |x| <= 4 (a negative x is 1 / exp(-x), so no terms cancel).
    if x < 0.0 {
        return 1.0 / exp(0.0 - x);
    }
    var sum = 1.0;
    var term = 1.0;
    var n = 1;
    while n < 40 {
        term = term * x / float(n);
        sum = sum + term;
        n = n + 1;
    }
    sum
}

@foreign(lib: Libm, reason: "pure; reads only its argument; the C name is log, which Caiman keeps for logging", symbol: "log")
fn ln(x: Float): Float with Foreign[Libm] {
    // Stand-in: 2 * atanh(z) with z = (x - 1) / (x + 1), within 1e-12 of libm for 0.25 <= x <= 4.
    let z = (x - 1.0) / (x + 1.0);
    var sum = 0.0;
    var power = z;
    var k = 0;
    while k < 40 {
        sum = sum + power / float(2 * k + 1);
        power = power * z * z;
        k = k + 1;
    }
    2.0 * sum
}

// The logistic score of a model, and its log loss, both in millionths so the output is whole numbers.
fn score_ppm(x: Float): Int with Foreign[Libm] {
    to_int(round(1000000.0 / (1.0 + exp(0.0 - x))))
}

fn loss_ppm(p: Float): Int with Foreign[Libm] {
    to_int(round(0.0 - ln(p) * 1000000.0))
}

fn near(a: Float, b: Float, tol: Float): Bool {
    abs(a - b) <= tol
}

examples score_ppm {
    (0.0) => 500000;
    (2.0) => 880797;
    (-2.0) => 119203;
}

examples loss_ppm {
    (0.5) => 693147;
    (0.8807970779778823) => 126928;
}

test "exp at 0 and 1" {
    check near(exp(0.0), 1.0, 0.000000000001);
    check near(exp(1.0), 2.718281828459045, 0.000000000001);
}

test "ln undoes exp" {
    check near(ln(exp(1.5)), 1.5, 0.000000000001);
    check near(ln(1.0), 0.0, 0.000000000001);
}

fn main() with Foreign[Libm] {
    print(score_ppm(0.0));
    print(score_ppm(2.0));
    print(loss_ppm(0.8807970779778823));
    if near(exp(1.0), 2.718281828459045, 0.000000000001) && near(ln(exp(1.0)), 1.0, 0.000000000001) {
        print("libm ok");
    }
}
```

Run it with the stand-ins, with libm, and as tests (each was run; the output is as printed):

```
$ prototype/target/release/caiman-proto examples/ffi_libm/main.cm
500000
880797
126928
libm ok
$ prototype/target/release/caiman-proto --run-c examples/ffi_libm/main.cm
500000
880797
126928
libm ok
$ prototype/target/release/caiman-proto test examples/ffi_libm/main.cm
test result: ok. 7 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 7 units, engines interp+c (cc -O0), 0.50s
```

Both runs print the same bytes (`examples/ffi_libm/main.expected`):

`examples/ffi_libm/main.expected`

```
500000
880797
126928
libm ok
```

`caiman test` and `caiman bench` link the manifest's `c_sources` and `-l` flags exactly as `--run-c` does. If that link fails for a program that declares `@foreign` functions, the unit is an error that names the libraries, never `ok`. `prototype/target/release/caiman-proto --foreign-audit file.cm` lists every `@foreign` declaration of the program, one line each, sorted by package and function, then a summary:

```
foreign: ffi_libm exp lib=Libm symbol=exp header=math.h stand-in=yes reason="pure; reads only its argument"
foreign: ffi_libm ln lib=Libm symbol=log header=math.h stand-in=yes reason="pure; reads only its argument; the C name is log, which Caiman keeps for logging"
foreign: 2 declarations, 0 without stand-in
```

Real diagnostics (each found by breaking the example):

```
error[E0301]: function `score_ppm` uses effect `Foreign[Libm]` it did not declare (via call to `exp`) at line 39
error[E0707]: `@foreign` on `exp` needs `reason:`, a string stating the caller-side contract (what C reads or writes, and that it keeps nothing) at line 5
error[E1502]: package `ffi_libm` uses the foreign library `Libm`, which its manifest does not declare: add a `[foreign.Libm]` section to its `caiman.toml` (R-CTX-2) at line 5 of .../ffi_libm/main.cm
error[E1505]: the result `Bytes` of `@foreign` function `exp` is not stable across the C ABI: a `Bytes` result cannot come back from C (C memory is not a Caiman buffer); write into a `var Bytes` argument and return a length at line 6
```

The first came from `score_ppm` declared `with Net` instead of `with Foreign[Libm]`, the second from `@foreign(lib: Libm)` with no `reason:`, the third from a manifest without the `[foreign.Libm]` section, the fourth from `exp` returning `Bytes` (a `Str` result is allowed since stage F2, section 15c).

## 15c. Foreign handles, C structs and C strings (stage F2)

Child sentence: *a foreign handle is a C object you hold but never touch: a C function makes it, other C functions use it, and Caiman closes it exactly once.* Use it when a C library hands out an opaque object (a database connection, an OCR engine, a model, a line reader). Stage F2 (docs/design/FFI_DESIGN.md section 18) adds three things to section 15b and one rule for the C types that still do not fit. It adds no keyword and no error code.

**A handle.** `@foreign(lib: X, reason: "...", closes: c_name) resource type H closes E { }`. The braces stay empty and you write no `on_unwind`: the compiler gives `H` an `on_unwind` and a `close()` that both call the C function `c_name(void *)` once with the pointer C returned. The pointer is hidden: no Caiman code can read, copy, build or compare it, so a literal `H { .. }`, a pattern `let H { .. } = h` and `==` on a handle are `E1505`. `E` is any `Error` type the program declares (the resource syntax needs it). A `@foreign` function may take `borrow H` (C keeps nothing) and may return `H` (C never returns NULL; a NULL stops the program with a named run-time error) or `Option[H]` (C `NULL` is `None`). `H` by value, `unique H`, `var H` and a handle inside an `Option` parameter are `E1505`: a handle is consumed only by its closer. For the same reason a `@foreign` function whose C symbol (its `symbol:`, or its name) is the `closes:` name of a handle is `E1505`, and a handle is never a field of a `struct`, `unique type` or `resource type` nor an `enum` variant payload (`E1505`): a handle lives in a local, an `Option` or a `Result`, because closing a holder does not call the closer of the handles inside it.

**Closing.** Closing is at most once and on every path the checker sees: `h.close()` (it returns `Ok`), a `with h = ... { }` block, or the unwind of a cancelled riverflow that holds it. `close()` followed by a cancel of the holder does not call `c_name` again. A handle that is not closed on some path is `E0107`, as for every resource. A handle held by a riverflow that is still running when `main` returns is not closed, as for every resource: the program ends. A handle is never `Send`: moving it, or an `Option` or `Result` holding it, into `spawn` or a channel send is `E0403`. The interpreter has no representation of a handle, so a call of a function that names one stops with the stand-in message of section 15b; run such a package with `--run-c`.

**Out-parameters stay in C (the shim rule).** A library function whose C types are not in the stable set (a `FILE *`, a `char **` or `size_t *` out-parameter, a `void *`, a struct pointer) is never declared directly. The package lists a C file in `c_sources` whose `cm_*` function has only stable parameter types, or `void *` for a handle, and the Caiman declaration names it with `symbol:`. The shim returns the value (a scalar, a status, or a handle that is NULL on failure) and keeps any scratch pointer inside the handle. A shim symbol has no prototype in the library's header, so `cc` cannot check the generated prototype against it: the package's tests and `--foreign-audit` are the check.

**A C struct by value.** `@repr(c) struct S { a: Int32, b: Float }` (a counted `struct` of scalar fields) may be a parameter and a result. Without `ctype:` the compiler emits a `typedef struct` with the fields in order. `@repr(c, ctype: "ldiv_t")` uses the library's own type, writes no typedef, and emits `_Static_assert`s for the size, and for every field its `offsetof` and its width, so a layout that does not match is a `cc` error naming the struct. The field names must equal the C field names. A default-layout struct, an enum, a resource, or a field that is not a scalar is `E1505`; `@repr(d)` or an unknown key is `E0707`.

**A C string.** A `Str` or `Option[Str]` result is read from a C `const char *` that C owns: Caiman copies it before the call returns. Text that is not UTF-8 stops the program with a named run-time error (a `Str` holds UTF-8); NULL is `None` for `Option[Str]` and a named stop for a plain `Str`. The `reason:` must say how long the C text lives (static, or valid until the next call). A header that says `char *` (glibc's `strerror`) differs from the generated `const char *`: declare it through a shim.

The example is a package (`examples/ffi_handles/`): a line reader over a C `FILE *` and `getline`, bound as the handle `Lines`, with `lines_open` (a shim that returns NULL for a missing file) and `lines_next` (a `Str` copied out of C). `main` reads three lines, opens a missing file, and then shows the two riverflow paths: one cancelled while it holds a handle, one that closed its handle with `close()` before it was cancelled. The C file `cm_handles.c` (the shim and a counter of opened and closed handles) and `lines.txt` (three lines: alpha, beta, gamma) are in the same directory.

`examples/ffi_handles/caiman.toml`

```
# Foreign libraries: Handles (a C file in this package, the line-reader handle; stdio.h is its header), Libc (stdlib.h) and Zlib (-lz, zlib.h).
package = "ffi_handles"
layer = 2
[foreign.Handles]
link = "c"
header = "stdio.h"
c_sources = ["cm_handles.c"]
[foreign.Libc]
header = "stdlib.h"
[foreign.Zlib]
link = "z"
header = "zlib.h"
```

`examples/ffi_handles/main.cm`

```
// Package `ffi_handles`: a C object (a line reader over a FILE) bound as a foreign handle, with no raw pointer in Caiman.
// Only `--run-c` runs it: no Caiman code can build a handle, so the interpreter stops at the first call with the stand-in message.
// Run: caiman-proto --run-c main.cm   (from this directory, which holds lines.txt)

enum AppError { Closing }
impl Error for AppError { code: "E_CLOSE", retryable: false, personal: false }

// The handle: the attribute names the C function that closes it. The braces stay empty; Caiman closes it exactly once, with
// `close()`, in a `with` block, or when the riverflow that holds it is cancelled. A handle is never Send.
@foreign(lib: Handles, reason: "frees the reader and closes its file; takes the one pointer the open function returned", closes: cm_lines_close)
resource type Lines closes AppError { }

// The open function lives in a C file of this package (cm_handles.c) because `getline` takes a FILE * and out-parameters.
// NULL (a missing file) is None.
@foreign(lib: Handles, reason: "returns NULL when the file cannot be opened; reads path inside its length only", symbol: "cm_lines_open")
fn lines_open(path: borrow Str): Option[Lines] with Foreign[Handles];

// A C-owned string: the text lives in the handle until the next call, so Caiman copies it. NULL at the end is None.
@foreign(lib: Handles, reason: "returns NULL at the end of the file; the text is valid until the next call on this handle", symbol: "cm_lines_next")
fn lines_next(reader: borrow Lines): Option[Str] with Foreign[Handles];

@foreign(lib: Handles, reason: "reads two counters of the C file", symbol: "cm_handles_live")
fn handles_live(): Int with Foreign[Handles];

@foreign(lib: Handles, reason: "reads a counter of the C file", symbol: "cm_handles_closed")
fn handles_closed(): Int with Foreign[Handles];

fn read_all(reader: borrow Lines): Int with Foreign[Handles] {
    var count = 0;
    var more = true;
    while more {
        match lines_next(reader) {
            Some(line) => {
                count = count + 1;
                print("line", count, line, len(line));
            },
            None => {
                more = false;
            },
        }
    }
    count
}

// Holds a second handle across a yield; main cancels it there and the unwind closes the handle.
fn held(): Int with Foreign[Handles], Suspend {
    match lines_open("lines.txt") {
        Some(reader) => {
            yield();
            print("not reached");
            discard reader.close();
            1
        },
        None => 0,
    }
}

// Closes its handle itself, then waits to be cancelled: the unwind must not close it again.
fn closed_early(): Int with Foreign[Handles], Suspend {
    match lines_open("lines.txt") {
        Some(reader) => {
            discard reader.close();
            yield();
            print("not reached");
            1
        },
        None => 0,
    }
}

fn main() with Foreign[Handles], Spawn, Suspend {
    match lines_open("lines.txt") {
        Some(reader) => {
            print("lines read", read_all(reader));
            match reader.close() {
                Ok(_) => print("close returned Ok"),
                Err(_) => print("close returned Err"),
            }
        },
        None => print("lines.txt is None"),
    }
    match lines_open("missing.txt") {
        Some(reader) => {
            discard reader.close();
            print("missing.txt opened");
        },
        None => print("missing.txt is None"),
    }
    let before = handles_closed();
    let a = spawn held();
    yield();
    cancel(a);
    yield();
    print("closes by the unwind of a cancelled riverflow", handles_closed() - before);
    let before_early = handles_closed();
    let b = spawn closed_early();
    yield();
    cancel(b);
    yield();
    print("closes by close() then a cancel", handles_closed() - before_early);
    print("handles still open", handles_live())
}
```

Run it from the example's directory (`lines.txt` is read from there):

```
$ prototype/target/release/caiman-proto --run-c main.cm
line 1 alpha 5
line 2 beta 4
line 3 gamma 5
lines read 3
close returned Ok
missing.txt is None
closes by the unwind of a cancelled riverflow 1
closes by close() then a cancel 1
handles still open 0
$ prototype/target/release/caiman-proto main.cm
foreign function `lines_open` has no stand-in body; run it with --run-c
```

The first command prints exactly `main.expected` and exits 0; the second exits 1:

`examples/ffi_handles/main.expected`

```
line 1 alpha 5
line 2 beta 4
line 3 gamma 5
lines read 3
close returned Ok
missing.txt is None
closes by the unwind of a cancelled riverflow 1
closes by close() then a cancel 1
handles still open 0
```

The counters come from the shim: the last line says no handle is still open, and each riverflow path closed its handle exactly once. The same build under AddressSanitizer and UBSan with leak detection (`CAIMAN_CFLAGS="-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer" ASAN_OPTIONS=detect_leaks=1 prototype/target/release/caiman-proto --run-c main.cm`) prints the same bytes and an empty stderr.

`prototype/target/release/caiman-proto --foreign-audit main.cm` lists the handle and its functions. A line has a `kind=` field only when it is not a plain stage F1 function: `kind=handle` (with `closes=`), `kind=struct` (for a `@repr(c)` struct, with `ctype=` the library type or `typedef`), and `kind=fn` on a function whose signature names a handle, a `@repr(c)` struct or a `Str` result. A function that names a handle reports `stand-in=no` even if a body was written. The summary counts every line as a declaration and counts functions only as `without stand-in`:

```
foreign: ffi_handles Lines kind=handle lib=Handles closes=cm_lines_close header=stdio.h reason="frees the reader and closes its file; takes the one pointer the open function returned"
foreign: ffi_handles handles_closed lib=Handles symbol=cm_handles_closed header=stdio.h stand-in=no reason="reads a counter of the C file"
foreign: ffi_handles handles_live lib=Handles symbol=cm_handles_live header=stdio.h stand-in=no reason="reads two counters of the C file"
foreign: ffi_handles lines_next kind=fn lib=Handles symbol=cm_lines_next header=stdio.h stand-in=no reason="returns NULL at the end of the file; the text is valid until the next call on this handle"
foreign: ffi_handles lines_open kind=fn lib=Handles symbol=cm_lines_open header=stdio.h stand-in=no reason="returns NULL when the file cannot be opened; reads path inside its length only"
foreign: 5 declarations, 4 without stand-in
```

`caiman test` runs each unit on the interpreter and in C and reports a difference as an engine diff. A unit that reaches a `@foreign` function with no stand-in (the interpreter stops at it), directly or through the functions it calls, runs on the C engine alone and says so with a `c-only` note and count; `--engine c` is the explicit route and `--engine interp` is not rewritten. A call that the name walk cannot see (through a trait method) is still an engine diff. For a package with `fabs` bound without a stand-in and three tests, two of which reach it:

```
$ prototype/target/release/caiman-proto test main.cm
NOTE main.cm:12  direct call
    c-only: the unit reaches the foreign function `fabs`, which has no stand-in body, so it ran on the C engine alone
NOTE main.cm:16  call through a helper
    c-only: the unit reaches the foreign function `fabs`, which has no stand-in body, so it ran on the C engine alone
test result: ok. 3 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 2 c-only; 3 units, engines interp+c (cc -O0), 0.66s
```

Real diagnostics (each found by breaking the example; the line numbers are those of the broken file):

```
error[E0107]: resource `reader` goes out of scope without being closed at line 73
error[E0107]: resource `reader` is used after it was closed or moved (moved at line 75) at line 76
error[E1505]: parameter `reader` of `@foreign` function `lines_next` has type `Lines`, which is not stable across the C ABI: a handle `Lines` by value would move it to C; a handle is consumed only by its closer, so lend it as `borrow Lines` at line 20
error[E0403]: unique Lines is not Send, so it cannot be captured by spawn: a foreign handle `Lines` (it stays on the shard that made it) at line 92
error[E1505]: a literal of the handle type `Lines`: only a `@foreign` function makes a handle (the C pointer is hidden) at line 103
```

They came from removing the `close()` of the first reader in `main`, closing it twice, taking `reader: Lines` by value, moving a second handle into `spawn`, and writing `Lines { fd: 3 }`.

## 16. Testing

A test is a block in the same file: `test "name" { ... }`. Inside it, `check e;` records a failure when `e` is false and keeps going; `?` is allowed and an `Err` fails the test. Under a function, `examples f { in => out; }` is a table with no header: each line is its own test, named by its file and line, and also the function's documentation. `=> is Pattern` matches, `=> panics "text"` expects a stop (`=> panics "deadlock"` expects the run to end blocked on every riverflow), and a bare variant such as `Err(Empty)` resolves from the function's declared types. `fn f(x: Int): Int = todo;` type-checks and stops with "not implemented", so a test can fail before the code exists. `test`, `examples`, and `bench` items are parsed always; plain builds (`caiman-proto file.cm`, `--run-c`) drop those items before typechecking and lowering, whereas `caiman test` and `caiman bench` compile them and enforce rule violations inside `test` bodies, `examples` rows, and `bench` rows (`E1501`, `E1502`, `E1407`, `E0706`, and all typed rules) that plain runs ignore when `main` does not trigger them. Because `test` and `bench` replace `main` with their own dispatcher, they also re-run `E1501`, `E1502`, `E1407`, and `E0706` on the written `main` (in packages with a manifest) so rule violations in `main` are never hidden during `test` or `bench`.

`prototype/tests/testing/guide_tests.cm` (run by `cargo test --test test_runner`):

```
enum DurError { Empty, NoUnit }
impl Error for DurError { code: "E_DUR", retryable: false, personal: false }
fn parse_dur(n: Int, unit: Int): Result[DurError, Int] {
    if unit == 0 { Err(DurError::NoUnit) } else { Ok(n) }
}

test "a check shows its values" {
    check parse_dur(2, 115) == Ok(2);
    check parse_dur(2, 0) is Err(_);
}

examples parse_dur {
    (10, 115) => Ok(10);
    (1, 0)    => Err(NoUnit);
    (1, 115)  => is Ok(_);
}
```

```
caiman-proto test file.cm                 # every test of the file, on both engines (interpreter and C), one process each
caiman-proto test file.cm:12              # the one test or row at that line (the replay line of a failure)
caiman-proto test dir "name*" --failed    # name glob; the last run's failures; --changed, --fast, --shard 1/4, --profile smoke
caiman-proto test file.cm --json --wide   # JSON lines with the per-unit resource record; text with resource columns
```

A run that names a file and finds no `test`, `examples` or compile-fail unit in it ends `test result: NO UNITS.` with exit 1 and a `NOTE file  no test, check or example block in this file; nothing ran` line, because nothing ran: a whole program with a `main` is run with `--run-c`, not with `test`. A directory, or a run with a filter, that finds no unit stays `ok`.

A failed check prints the checked expression with the value of every operand, and the loop variable of an enclosing `for`:

```
FAIL file.cm:16  a check shows its values
    check double(2) == 5   (line 17)
      for i = 2
      double(2) = 4
  replay: caiman test file.cm:16
```

A compile-fail test is a whole file under a `compile/` directory whose first line is `// expect: compile E1413`; a caret line `//   ^ E1413 text` under a source line asserts that diagnostic (code, text and line) there. Reference: `docs/TESTING_RUNNER.md`. The older way, a program that prints `PASS` and `FAIL` lines and calls `exit(1)`, still works (`examples/guide/15_testing.cm`, checked by `tools/guide_check.sh`):

`examples/guide/15_testing.cm`

```
// There is no test runner: a test is a program that prints one line per check and ends with exit(1) on failure.
// Run it, and compare stdout with a recorded .expected file (diff). The checks below all pass.
import std.data;

fn clamp(n: Int, lo: Int, hi: Int): Int {
    if n < lo { lo } else { if n > hi { hi } else { n } }
}

fn check(ok: Bool, name: Str): Int {
    if ok {
        print("PASS", name);
        0
    } else {
        print("FAIL", name);
        1
    }
}

pub fn main() {
    var failed = 0;
    failed = failed + check(clamp(5, 0, 10) == 5, "inside");
    failed = failed + check(clamp(-5, 0, 10) == 0, "below");
    failed = failed + check(clamp(50, 0, 10) == 10, "above");
    failed = failed + check(opt_eq(cv_to_u8(256), opt_none()), "u8 overflow is None");
    failed = failed + check(parse_int("12") == Ok(12), "parse ok");
    failed = failed + check(int_str(-3) == "-3", "int_str");
    print("failed checks:", failed);
    if failed > 0 {
        exit(1);
    }
}
```

With a broken check the line reads `FAIL inside`, `failed checks: 1`, and the process exits 1 in both engines. To test:

```
prototype/target/release/caiman-proto test.cm > out.txt        # interpreter
diff out.txt test.expected
```

`tools/guide_check.sh` does this for all guide examples in both engines. For scheduler-dependent code, run the interpreter with several `--seed N` values and compare (or a compiled program with several `CAIMAN_SEED=N` values: the same traces).

To see what a package offers, `caiman-proto doc file.cm` runs the front end and then prints, in source order, each function the package of `file.cm` exposes (`exposes` in its `caiman.toml`; every top-level function for a file without a manifest): its signature, its `///` doc comment lines and the rows of its `examples` blocks. A function with no `exposes` entry is not printed. The rows of the `examples` blocks in `<name>_test.cm` next to a documented `<name>.cm` are shown under their functions after the rows of `<name>.cm` (the test file gets no H1607 hint; a test file that cannot be read gives one warning on stderr). An examples block longer than `max_examples_lines` adds the hint H1607 (move it to `<name>_test.cm`), printed once, under the block. When the front end's only complaint is E1506 for exposed names that other files in the entry's directory define, `doc` reads those files without the front end, documents the package from them and puts a `note:` line on stderr; a name defined in no file keeps the E1506 line and exit 1. A file that fails the front end prints the front end's own diagnostics and exits 1. Write the doc lines directly above the function, with no blank line between.

## 17. Common compile errors

The messages of a program that uses only the first four layers of the language (numbers, text, `if`, functions, `enum` and `match`, `var` and loops, `Bytes`) speak only those layers' words: no `unique`, `borrow`, `effect`, `riverflow` or internal rule id (docs/spec/DIAGNOSTICS_JSON.md, tools/layer_check.sh). The table below is the full list, including the messages that only a layer 4 and up program produces.

All lines are real compiler output.

| Message | Meaning and fix |
|---|---|
| `error[E1401]: type mismatch: expected Int, found UInt8 (R-TYP-1)` | Mixed widths. `widen(x)` for fixed-width to `Int`. |
| `error[E1401]: type mismatch: expected UInt8, found Int` | No cast from Int; use `cv_to_u8`, or keep the value `UInt8` from the start. |
| `error[E1402]: unknown function `foo`` / `unknown name `y`` | Typo, or a missing `import`. |
| `error[E1402]: `open` is defined by modules `acct.acct` and `geo.geo`` | Write the qualified name: `acct.open` or `geo.open`. |
| `error[E1403]: `f` takes 1 argument(s), found 2` | Wrong argument count. |
| `error[E1407]: non-exhaustive `match`: no arm for `C::B` and no `_`` | Add the arm or `_`. |
| `error[E1401]: type mismatch: expected integer, found Float` + `help: a whole number and a Float do not mix` | Write `float(n)` or `to_int(x)`. |
| `error[E1407]: non-exhaustive `match`: numbers and text cannot all be listed, so the last arm must be `_`` | End the `match` on a number or text with `_`. |
| `error[E1408]: this pattern is matched by an earlier arm` | A literal is listed twice, or an arm follows `_`. |
| `error[E1415]: cannot tell the return type of `f`` | Write the type: `fn f(x: Int): Int = ...;`. |
| `error[E1413]: no variant `Dott` in `Shape` ... did you mean `Dot`?` | A capitalised pattern name must be a variant of the scrutinee's enum. |
| `error[E1414]: `v` is bound by an `is` whose binding is not in scope here` | `is` binds in the then-block, after `&&`, in the `else` of `is not`, or after `is not` plus `return`/`break`/`continue`. |
| `error[E0102]: `b` is used after it was moved to a helper (moved at line 4)` + `help: declare the parameter as borrow` | The callee takes ownership. Change its parameter to `borrow Bytes`. |
| `error[E0102]: `b` is used after it was moved (moved at line 5)` + `help: move `b` last, or pass it as `borrow` where it is only read` | Sent or assigned away, then used. A Bytes has no `clone`. |
| `error[E0112]: `x` is a let or a parameter, not a var; only a `var` may be assigned` | Declare it `var`. |
| `error[E0113]: `bytes_set` changes its buffer in place, so the buffer must be a `var` name` | Use a `var` or a `var` parameter, not `let` or `borrow`. |
| `error[E0113]: `bump` takes a `var` parameter, so the argument must be a bare `var` binding` | Pass a `var` name (not a `let`, field or temporary). |
| `error[E0118]: `w` is changed by `bytes_set` and also passed in another argument of the same call` | Compute the other argument into a `let` first. |
| `error[E0101]: assignment to `r.n` through an immutable value` | `struct` fields are fixed; use a `unique` value. |
| `error[E0109]: field `data` of counted type `R` has a unique or resource type` | Use `unique type R { ... }` for records holding Bytes. |
| `error[E0111]: `var l` would hold a value of type `unique Log`, which a var may not hold` | Use `let l: unique Log = ...;` |
| `error[E0104]: `first` returns a borrow but does not name the parameter it borrows from` | Write `borrow[p] T` or return an owned value. |
| `error[E0107]: resource `f` ... is not closed before this exit` | Close a `File` on every path; no `?` while it is open. |
| `error[E0115]: `match` on a value of type `unique Bytes` ... only a `Result` that holds unique payloads can be matched` | Match the `Result` that holds the buffer, not the buffer. |
| `error[E0107]: this arm drops the resource payload of `Ok` without closing it` | Match `Ok(f)` first and close `f`; a `_` arm cannot drop a `File`. |
| `error[E0301]: function `f` uses effect `Disk` it did not declare (via `disk_write`)` + `help: add `with Disk` ...` | Declare the effect (also on every caller). |
| `error[E0501]: error type `String` of `Result` does not implement `Error`` | Add `impl Error for E { code: ..., retryable: false, personal: false }`. |
| `error[E0502]: `?` used in a function that does not return Result` | Make the function return `Result`. |
| `error[E0504]: unused Result; consume it with `?` or write `discard`` | Handle or `discard` it. |
| `error[E0505]: integer overflow: 200 does not fit in Int8` | The literal arithmetic does not fit. |
| `error[E0506]: non-exhaustive `match` on the error enum `ShapeErr` of package `shapes`: end it with `_`, since that package may add a variant` | End a direct `match` over a foreign error enum with `_ => ...` (even when all variants are listed). |
| `error[E1505]: exposed item `f` of package `app` has the type `IoErr` of package `std` in its signature` | Translate std types like `IoErr` at the boundary, or list `std` in `shared` (`Option[Int]` is built in). |
| `error[E1501]: `__unit` is reserved for the code the compiler writes: a source file may not use a name that starts with `__` at line 3 of main.cm` | A name that starts with two underscores belongs to the compiler, in a call, a `let`, a parameter, a field or a type. Rename it (`_x` and `a__b` are ordinary names). |
| `error: parse error at line 1: expected an expression, found `;`` | Syntax error. The line counts in its own file; a line of another file is shown as `at line L of path`. |
| `error: e.cm: import std.nothere not found` | Module not found in any parent directory (exit 2). |

## 18. Cheat sheet of signatures

### Layer 0–3 (beginner subset: values, functions, enums, loops, and `vi_*` lists)

`main` and any `Unit` function end by falling off the last line: a bare `return;` is a parse error (section 1), so restructure with `if`/`else`.
- Builtins: `print(...)`, `arg(Int): Str`, `exit(Int)`, `int_str(Int): Str`, `len(Str): Int`, `float(Int): Float`, `to_int(Float): Int`, `floor(Float): Float`, `ceil(Float): Float`, `round(Float): Float`
- **std/data.cm** (`import std.data;`, Layer 3 list and optional helpers): built-in `Option[T]` (`Some(T)`, `None`); `opt_or(Option[Int], Int): Int`, `opt_is_some`, `opt_some(Int): Option[Int]`, `opt_none(): Option[Int]`, `opt_eq`. Vector of Int: `vi_new(cap)`, `vi_len(list)`, `vi_push(list, x): Bool`, `vi_get(list, i): Int`, `vi_set(list, i, x): Bool`, `vi_pop(list): Option[Int]`, `vi_sum`, `vi_min/vi_max(list): Option[Int]`, `vi_index_of(list, x): Option[Int]`, `vi_sort(list)`, `vi_reverse(list)`, `vi_insert(list, i, x): Bool`, `vi_remove_at(list, i): Bool`, `vi_contains`, `vi_range(start, n)`.

### Layer 4+ (ownership, `Bytes` modes, `Result`, effects, arenas, concurrency, and full stdlib)

Builtins (always available). `B` = Bytes, `bB` = borrow Bytes, `vB` = var Bytes (a changeable buffer).
A `Bytes` parameter written without a mode is moved into the call and the caller loses the name; write `borrow Bytes` to read it and keep it, `var Bytes` to change it in place (section 7).
- `log(...)`, `raw_line(bB)`, `eprint(...)` (a plain line on stderr in every trace mode; not Idempotent)
- `parse_int(Str): Result[ConvertError, Int]`, `widen(fixed-width): Int`, `vec_new(): Vec[T]`, `vec_push(var Vec[T], T)`, `vec_len(borrow Vec[T]): Int`, `v[i]`
- `bytes_new(Int): B`, `bytes_with_cap(Int): B`, `bytes_from_str(Str): B`, `bytes_len(bB): Int`, `bytes_cap(B): Int`, `bytes_get(bB, Int): UInt8`, `bytes_set(vB, Int, UInt8)`, `bytes_copy(vB, doff, bB, soff, n)`, `bytes_clear(vB)`, `bytes_push_be(vB, width, v)`, `bytes_push_copy(vB, bB, soff, n)`, `bytes_get_be(bB, off, w): Int`, `bytes_put_be(vB, off, w, v)`, `bytes_get_i16/i32/i64(bB, off): Int16/Int32/Int64` (wrap in `widen(...)` to get an `Int`), `bytes_get_i8(bB, off): Int8`, `bytes_get_u16(bB, off): UInt16`, `bytes_get_u32(bB, off): UInt32`, `bytes_get_u64(bB, off): UInt64`, `bytes_put_i16/i32/i64(vB, off, v)`, `bytes_eq(bB, ao, bB, bo, n): Bool`, `bytes_put_text_int(vB, off, n): Int`, `bytes_new_in(arena, n)`, `slice(bB, off, n)`, `crc32c(bB, off, n): UInt32`, `crc32c_update(UInt32, bB, off, n): UInt32`
- Clocks and stats (with `Clock`, not Idempotent): `wall_clock_ms(): Int` (epoch milliseconds), `monotonic_ms(): Int`, apart from `now()` (the step count); under `--seed` (or `CAIMAN_SEED` in a compiled program) both are virtual (R-CLK-1, R-CLK-2); under `--test-clock` they move only by `test_clock_advance(ms)` (R-CLK-3). `runtime_stat(i: Int): Int with Clock` reads runtime counter `i` (`0..=33`, returns `-1` if out of range; `0` on the interpreter and `--run-mir`, live counters on C; `docs/spec/STATS_JSON.md` section 5).
- Concurrency: `channel(cap, Block|Fail|DropNewest|DropOldest)`, `send(ch, v): Result`, `recv(ch): T`, `yield()`, `spawn f(args)`, `h.join()`, `cancel(h)`, `race(f, g)`, `ch.clone()`
- Disk/Net: `file_create/file_open_read/file_open_append(Str)`, `file_append`, `file_read_at`, `file_size`, `file_sync`, `file_truncate`, `dir_create/dir_sync/dir_list/file_unlink/file_mtime(Str)`, `f.close()`, `disk_write(Int)`, `disk_sync()`, `tcp_listen/accept/connect/read/write/sendfile`, `tcp_listen_at/tcp_connect_to` (dotted-quad host), `stdin_read` (real sockets and stdin only with `--run-c`), `now(): Int`

**std/data.cm** (`import std.data;`, Layer 4+ containers, traits and helpers): Traits: `Eq` (`==`, `!=`), `Ord` (`fn lt(self, other: Self): Bool`), `Hash` (`fn hash(borrow self): Int`, `hash_mix(h, x)`), `Encode` (`fn encode(borrow self, w: var Bytes)`), `min[T: Ord]`, `max[T: Ord]`. Map (`Int` keys): `mi_new(max_entries): B`, `mi_len`, `mi_put(vB, k, v): Bool`, `mi_add(vB, k, d): Bool`, `mi_get(bB, k): Option[Int]`, `mi_get_or(bB, k, d): Int`, `mi_has`, `mi_remove(vB, k): Bool`, `mi_clear(vB)` (empties the map, keeps its capacity), `mi_capacity(bB): Int`, `mi_key_at(bB, i)`, `mi_value_at(bB, i)`, `mi_keys`, `mi_next_cap(bB, limit): Int`, `mi_grown(bB, new_max): B`, `mi_retain_ge(vB, min_value): Int`. Keyed table (`Bytes` or any `K: Hash + Eq + Encode`): `hk_new(max_entries, key_width): B` (`key_width = 0` for variable-length keys such as `Bytes`), `hk_len(bB): Int`, `hk_capacity(bB): Int`, `hk_put[K](vB, borrow K, Int): Bool`, `hk_get[K](bB, borrow K): Option[Int]`, `hk_has[K](bB, borrow K): Bool`, `hk_remove[K](vB, borrow K): Bool`, `hk_key_at(bB, i): B`, `hk_value_at(bB, i): Int`, `hk_set_at(vB, i, v)`, `hk_next_cap(bB, limit): Int`, `hk_grown(bB, new_max): B`, `hk_retain_ge(vB, min_value): Int`. Vector of Bytes: `vb_new(capacity_bytes)`, `vb_push(vB, bB): Bool`, `vb_len`, `vb_get(bB, i): B`, `vb_item_len`. Bytes tools: `bd_u8/bd_be16/bd_be32(bB, off): Int`, `bd_le(bB, off, w)`, `bd_put_le(vB, off, w, v)`, `bd_cat(bB, bB): B`, `bd_sub(bB, off, n): B`, `bd_find(bB, needle, from): Int`, `bd_find_byte(bB, from, x): Int` (index of the first byte equal to x at or after from, -1 when absent), `bd_starts_with/ends_with`, `bd_reverse`, `bd_eq_range`. Conversions: `cv_to_u8/i8/u16/i16/u32/i32(Int): Option[Int]`, `cv_clamp(n, lo, hi)`, `cv_sext/cv_zext(n, bits)`. Varint: `vr_put(vB, v): Bool`, `vr_len(bB, pos)`, `vr_get(bB, pos)`, `vr_zigzag/vr_unzigzag`. Text: `tx_parse_int(bB, off, n): Option[Int]` (strict: optional leading `-`, then digits only; `+3`, ` 5` and `1x` are `None`), `tx_is_digit/is_space/is_alpha(c: Int): Bool` (`c` is an `Int`, not a byte: write `tx_is_digit(widen(bytes_get(b, i)))`), `tx_to_lower(bB): B`, `tx_field_end(bB, pos, sep)`, `tx_hex_put`, `tx_hex_decode`.

**std/io.cm**: `enum IoErr { Closed, Short, Failed, Full }`. Writers (all `vB` first): `io_w_new(cap): B`, `io_w_byte`, `io_w_u16/u32/u64`, `io_w_text(w, Str)`, `io_w_int(w, Int)`, `io_w_bytes(w, bB)`, `io_w_line(w, bB)`, `io_w_int_zpad(w, n, width)`, `io_w_pad_left/right`, `io_w_kv_line`, `io_w_bool`. Readers: `io_line_end/io_line_next(bB, pos): Int` (-1 = no complete line), `io_line_copy(bB, pos): B`, `io_line_len`, `io_line_end_eof/io_line_next_eof/io_line_len_eof(bB, pos): Int` and `io_line_copy_eof(bB, pos): B` (the same four for a buffer that holds the whole input: the unterminated last line is a line, -1 only when no line starts at pos), `io_count_lines`, `io_count_words`, `io_longest_line`, `io_rd_u8/u16/u32/i64(bB, pos): Option[Int]`. Files by path: `io_file_write_new(Str, bB): Result[IoErr, Int]`, `io_file_append_path(Str, bB)`, `io_file_read_path(Str, cap): Result[IoErr, B]` (cap is the largest file accepted, `Err(Full)` above it, and the capacity allocated), `io_file_size_path(Str): Result[IoErr, Int]`, `io_flush_to_file(vB, bFile)`.

**std/frame.cm** (imports data and io): `fr32_put(vB, bB): Bool`, `fr32_size/fr32_next(bB, pos)`, `fr32_get(bB, pos): B` (copy of the body; empty when the frame is incomplete, so check `fr32_size`), `fr32_count`, `fr32_valid`; `frv_put(vB, bB)`, `frv_size/frv_body_pos/frv_next(bB, pos)`, `frv_get`, `frv_count`, `frv_valid`, `frv_state`; `frs_put/frs_size/frs_next`; `frc_put/frc_size/frc_next/frc_get`; `frr_put(vB, key, val)`, `frr_key_len/frr_key_pos/frr_val_pos/frr_val_len/frr_next(bB, pos)`.

**std/json.cm**: `js_valid(bB): Bool`, `js_skip_ws(bB, pos)`, `js_kind(bB, pos)`, `js_value_end`, `js_int_at(bB, pos): Option[Int]`, `js_float_at(bB, pos): Option[Float]`, `js_bool_at`, `js_is_null`, `js_str_get(bB, pos): B`, `js_str_eq(bB, pos, key)`, `js_arr_len/js_obj_len(bB, pos)`, `js_arr_item(bB, pos, i)`, `js_obj_key_at(bB, pos, i)`, `js_val_of_key(bB, keypos)`, `js_obj_get(bB, pos, key): Int`, `js_canon(bB, pos, vB): Bool`; writers `js_w_null/bool/int/str(vB, ...)`, `js_w_key`, `js_w_open_arr/close_arr/open_obj/close_obj`, `js_w_member_int/str`, `js_w_vec`.

**std/sync.cm**: `ch_int_new(cap)`, `ch_int_try_new(cap)`, `ch_int_drop_newest_new`, `ch_int_drop_oldest_new`, `ch_bytes_new(cap)`, `ch_bytes_try_new`, `ch_send_int(ch, v): Bool`, `ch_send_bytes`, `ch_send_text(ch, Str)`, `ch_send_vec`, `ch_send_range(ch, start, n): Int`, `ch_recv_vec(ch, vB, n)`, `ch_recv_sum(ch, n)`, `ch_recv_max`, `ch_recv_count`, `ch_recv_bytes_into`, `ch_call_int(req, rep, v)`, `ch_call_bytes`, `ch_forward_add`, `mx_new/mx_lock/mx_unlock`, `sem_new(n)/sem_acquire/sem_release`, `wg_new(n)/wg_done/wg_wait(w, n)`.

## 19. Known limits (findings)

Each was checked with the shown program.

1. **`Str` is joined with `+` and measured with `len` (bytes); that is all.** No indexing, slicing, `<` or per-character access; build larger text in a `Bytes` writer (`std/io.cm`) and `raw_line` it, and use `std/text.cm` / `std/regex.cm` (section 14b) for UTF-8 scalar counts, splitting, trimming and pattern matching over `Bytes`.
2. **No hex literals, block comments, bare `return;`, `()` or tuples.** `0xFF` is a parse error (`found `xFF``). The unit type `Unit` has one value written `{}` (not `()`).
3. **No Int to narrower-width cast.** Use `cv_to_*` (returns `Option[Int]`) or truncate through `bytes_put_be`/`bytes_get`.
4. **`bytes_set` rejects an `Int` value** (`expected UInt8, found Int`); `bytes_put_be(b, i, 1, n)` accepts one.
5. **`file_create(p)?.close()` passes the interpreter but fails the C backend:** `cgen: unsupported: close of a value that is not a variable`. Bind the file to a `let` first.
6. **The interpreter cannot read real files** (simulated disk): `io_file_read_path(arg(0), 100)` gives `Err(Failed)` there and works with `--run-c`. It reads back files the same program wrote (section 20).
7. **An exposed function cannot name a type defined by `std` such as `IoErr`** (`E1505`, unless `std` is in `shared`; `Option[Int]` is built in and allowed).
8. **A bare `Bytes`, unique record, handle or channel cannot be matched** (`E0115`); a `Result` that holds one can (the payload moves into the arm). An enum cannot hold a `Bytes` payload of its own (`E0109`).
9. **No channel close, no non-blocking receive, no way to join a cancelled riverflow; `race` is coarse.** `cancel(h)` then `h.join()` is the run-time error `riverflow N was cancelled and has no result to join`; wait for a worker with a stop message and a reply (section 20). `race(f, g)` picks the first *listed* branch among those finished by the time the caller runs again, not the first to finish: with `f` yielding twice and `g` once, `race(f, g)` returned `f`'s value.
10. **Line numbers count in each file.** An error in an imported file names it: `at line L of path`.
11. **Mutable records need `unique`**: `var r = R { n: 1 }; r.n = 2;` is `E0101`; a `var` cannot hold a `unique` record (`E0111`).
12. **`print` disappears with `CAIMAN_TRACE=off`**, a setting for benchmarks. Use `raw_line` for output that must survive it.
13. **Method syntax is limited** to `close`, `join`, `clone`, and a few others; `r.is_ok()` is `no method `is_ok` in this subset`.
14. **Noise on stderr:** `std` has its own `W1501` limit of 1000 (`std/caiman.toml`), so importing several std files does not trip that lint. The package-size lint `W1505` is separate and still applies to `std`: a program that loads enough std files (including combining Phase 2 libraries like `std/text`, `std/csv`, `std/num`, `std/jsonstream` and `std/regex`) prints `warning[W1505]: package `std` has N top-level items (limit 400)` on both engines (`io`, `text`, `num`, `data`, `json` and `time` together give 408, adding `http` gives 476, and `io`, `text`, `num`, `data` and `json` print nothing). A package over its own limit still prints `warning[W1501]: package `NAME` exposes N items (limit L)`.
15. **Names are global**; packages cannot reuse a function name, and there are no namespaces.
16. **No test framework** (section 16).
17. **No file-exists check, no Bytes to Str.** `io_file_size_path(p)` and `io_file_read_path(p, cap)` answer `Err(Failed)` for a missing file; `mi_` maps are Int-keyed (and `hk_new(cap, 0)` / `hk_new(cap, width)` provide `Bytes`-keyed and user-keyed tables; both support bounded growth via `mi_grown` / `hk_grown`). `Str` has `+` and `len` only (item 1).
18. **`io_line_next` does not return an unterminated last line:** for `"one\ntwo"` the lines are found at 0 and 4, `io_line_next(b, 4)` is -1 and `io_line_end(b, 4)` is -1. After the loop, take the rest yourself: `if pos < bytes_len(b) { raw_line(bd_sub(b, pos, bytes_len(b) - pos)); }`. When the buffer holds the whole input (a whole file, all of stdin), walk it with `io_line_next_eof` and its siblings `io_line_end_eof`, `io_line_len_eof` and `io_line_copy_eof` instead: they take the unterminated last line as a line (for `"one\ntwo"` the starts are 0 and 4 and `io_line_next_eof(b, 4)` is 7). Keep `io_line_next` for a buffer that is still being filled, where -1 means "read more".
19. **`print` of the unit value `{}` prints `()`**: `print({})` and `print(h.join())` for a riverflow that returns `Unit` both show `()`.
20. **Fixed since the first blind-author round (checked again):** a trailing `-1` after an `if {}` block is its own expression (`fn f(c: Bool): Int { if c { return 1; } -1 }` returns -1); a `Result[IoErr, Bytes]` can be matched (section 6); the `note: inferred effects` lines appear only with `CAIMAN_TRACE=on`.

## 20. Idioms and small answers

Each line below was run, in the interpreter and in the C backend, by the example that follows.

- **Unit value `{}` and no-op match arm:** the unit type `Unit` has a single value `{}` (an empty block), used for `let u: Unit = {};`, `fn f(): Unit { {} }`, `if c { } else { ... }`, and no-op arms `Ok(n) => {},`. `()` is a parse error (`expected an expression, found `)``).
- **Empty line:** `print("")`.
- **Unary minus:** `-5` and `3 - -2` work (5). After a statement that ends in `}` (`if`, `while`, `match`), a `-1` on its own starts a new expression, so it is the block's value. After an expression, `k -1` is a subtraction (`let k = 4; k -1` is 3): put a space on both sides of binary minus, and write `0 - 1` or `return -1;` when in doubt.
- **Negative numbers from text:** `parse_int("-12")` is `Ok(-12)`; `"-"` and `"1x"` and `" 5"` are `Err(Format)`, `""` is `Err(Short)`, a too-large number is `Err(Range)`. `parse_int("+3")` is `Ok(3)`. `tx_parse_int(bB, off, n)` over a Bytes is strict: `-42` is `Some(-42)`, `+3` is `None`.
- **`cap` of `io_file_read_path(path, cap)`:** the largest file accepted and the capacity of the returned buffer. An 11-byte file with cap 100 gives `bytes_cap` 100; with cap 11 gives 11; with cap 10 gives `Err(Full)`; a missing file gives `Err(Failed)`.
- **Errors from `main`:** match the `Result` in `main`, print, `exit(n)` (section 6).
- **`fr32_get`:** a copy of the body, empty for an incomplete frame; `fr32_size` answers -1 at a position with no complete frame (checked at position 5 of a 7-byte buffer), so use it to tell an incomplete frame from an empty body.
- **Helpers:** `bd_find_byte(b, from, x)` answers the index or -1; `bytes_clear(b)` sets the length to 0 (the buffer must be a `var`); `mi_clear(m)` empties a map and keeps its capacity.
- **Cancel:** `cancel(h)` stops the riverflow at its next checkpoint (its next resume, or its next function call from code that can suspend; code that cannot suspend runs to its end), also when it is blocked on a full channel or on `recv`; it runs nothing more (a blocked receiver did not wake up when a value arrived after the cancel). One `yield()` after `cancel` was enough in these runs, but `cancel` does not say when the flow has stopped and you cannot `join` it. To wait for a worker that must finish its work, give it a stop message and a reply channel, then `recv` the reply and `join` is safe.

`examples/guide/21_idioms.cm`

```
// Small idioms: a no-op arm, an empty line, errors out of main, cap of io_file_read_path, negative numbers,
// clearing helpers, a find that answers -1, and stopping a riverflow (cancel, or a stop message and a reply).
import std.data;
import std.io;
import std.frame;

// A reader that tells the caller what happened: a match on the Result inside main works, and exit(n) sets the status.
fn read_or_say(path: Str, cap: Int) with Disk {
    match io_file_read_path(path, cap) {
        Ok(b) => print("read", bytes_len(b), "bytes, capacity", bytes_cap(b)),
        Err(e) => print("read failed:", e),
    }
}

fn ticker(out: Channel[Int]) with Suspend {
    var n = 0;
    while true {
        n = n + 1;
        discard send(out, n);
        print("ticker sent", n);
    }
}

// Stops on a negative job and says so on `done`: the only way to wait for a worker to really finish.
fn worker(jobs: Channel[Int], done: Channel[Int]) with Suspend {
    var total = 0;
    var go = true;
    while go {
        let j = recv(jobs);
        if j < 0 { go = false; } else { total = total + j; }
    }
    discard send(done, total);
}

fn sign(c: Bool): Int {
    if c { return 1; }
    -1
}

pub fn main() with Disk, Spawn, Suspend {
    // No-op arm: an empty block. `()` is a parse error.
    match parse_int("7") {
        Ok(n) => {},
        Err(e) => print("bad"),
    }
    print("");
    print("line above is empty; sign", sign(true), sign(false));

    // Negative numbers from text.
    print(parse_int("-12"), parse_int("-"), parse_int("+3"));
    print(tx_parse_int(bytes_from_str("-42"), 0, 3), tx_parse_int(bytes_from_str("+3"), 0, 2));

    // cap is both the largest file accepted and the capacity allocated.
    discard io_file_write_new("idioms.tmp", bytes_from_str("hello world"));
    read_or_say("idioms.tmp", 100);
    read_or_say("idioms.tmp", 11);
    read_or_say("idioms.tmp", 10);
    read_or_say("no_such_file.tmp", 10);

    // Clearing and searching.
    var b = bytes_from_str("a,b");
    print(bd_find_byte(b, 0, 44), bd_find_byte(b, 0, 90), bd_find_byte(b, 2, 44));
    bytes_clear(b);
    print("cleared length", bytes_len(b));
    var m = mi_new(4);
    discard mi_put(m, 1, 10);
    discard mi_put(m, 2, 20);
    mi_clear(m);
    print("map length after mi_clear", mi_len(m), "capacity", mi_capacity(m));

    // fr32_get answers an empty Bytes for an incomplete frame; fr32_size tells it from an empty body.
    var fr = bytes_with_cap(16);
    discard fr32_put(fr, bytes_from_str("abc"));
    print(bytes_len(fr32_get(fr, 0)), fr32_size(fr, 0), bytes_len(fr32_get(fr, 5)), fr32_size(fr, 5));

    // Stop 1: cancel. It takes effect at the next checkpoint; the cancelled flow runs no further and cannot be joined.
    let c = channel(3, Block);
    let t = spawn ticker(c.clone());
    yield();
    cancel(t);
    yield();
    print("cancelled; nothing more is sent");

    // Stop 2: a stop message and a reply, to wait for a worker that really finished.
    let jobs = channel(4, Block);
    let done = channel(1, Block);
    let w = spawn worker(jobs.clone(), done.clone());
    discard send(jobs, 5);
    discard send(jobs, 6);
    discard send(jobs, -1);
    print("worker total", recv(done));
    w.join();
}
```

Its output (the first line is empty):

```

line above is empty; sign 1 -1
Ok(-12) Err(ConvertError::Format) Ok(3)
Some(-42) None
read 11 bytes, capacity 100
read 11 bytes, capacity 11
read failed: IoErr::Full
read failed: IoErr::Failed
1 -1 -1
cleared length 0
map length after mi_clear 0 capacity 4
3 3 0 -1
ticker sent 1
ticker sent 2
ticker sent 3
cancelled; nothing more is sent
worker total 11
```

`examples/guide/23_unit.cm`

```
// The unit type `Unit` has one value, written `{}` (empty block). `()` is a parse error.
fn log_only(x: Int): Unit {
    print("logged", x);
    {}
}

fn maybe_skip(flag: Bool): Unit {
    if flag { } else { print("not skipped"); }
}

fn main() {
    let u: Unit = {};
    let r: Result[ConvertError, Int] = parse_int("42");
    match r {
        Ok(_) => {},
        Err(e) => print("err", e),
    }
    maybe_skip(true);
    maybe_skip(false);
    print(u, log_only(7));
}
```

Its output:

```
not skipped
logged 7
() ()
```
