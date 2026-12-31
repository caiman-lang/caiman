# Std builtins: API listings moved from docs/spec/CORE_CALCULUS.md

Status: current
Area: spec
Covers: docs/spec/CORE_CALCULUS.md, prototype/src/interp.rs, prototype/src/lower.rs, prototype/src/types.rs, runtime

**Status:** moved under DECISIONS.md 33.10 (round 107, for the word cap of docs/spec/CORE_CALCULUS.md and docs/spec/CONCEPTS.md). Each rule keeps
its id and text. The checker and the runtime enforce these listings as before. Rules that are checks (R-BYT-1, -3, -4,
-5, -6, the R-IO effect and resource rules) stay in docs/spec/CORE_CALCULUS.md.

## Language rules added by lane 044 (quiet output, layer 0 and 1 gaps)

**R-FLT-1** `Float` is a 64-bit IEEE 754 number. A literal has a digit on both sides of the point (`3.14`) or an exponent (`1e21`, `2.5e-3`). `+ - *` `/`, unary `-` and the comparisons take two Floats and give a Float (a Bool for comparisons). A whole-number literal takes the Float type from its context (`7.0 / 2`, `let x: Float = 3`); a name bound without a type (`let n = 3`) is a whole number, so it never mixes with a Float (E1401). `float(n: Int): Float`, `to_int(x: Float): Int` (truncates toward zero), `floor`, `ceil` and `round` (half away from zero) `(Float): Float`, plus the bit pair `float_bits(x: Float): Int` and `float_from_bits(b: Int): Float` (R-FLT-11), are the conversions.
```
ok:   let n = 3; print(float(n) / 2.0, 7.0 / 2)
fail: let n = 3; print(n + 2.5)             // E1401 a whole number and a Float do not mix
```

**R-FLT-2** `%`, `&`, `|`, `^`, `<<`, `>>`, `~` and a number pattern in `match` take whole numbers only: on a Float they are E1401. A Float literal is not a pattern (parse error).
```
ok:   print(7 % 2, 7 & 3)
fail: print(7.5 % 2.0)                      // E1401 `%` works on whole numbers, not on Float
```

**R-FLT-3** (run time) Float arithmetic never stops the program: `x / 0.0` is `inf`, `-inf` or `NaN`; a comparison with NaN is false except `!=`. `to_int(x)` stops with `float out of range for Int` when `x` is NaN, an infinity, or outside `Int`. A Float prints as the shortest digits that read back as the same number, positional for decimal exponents -5 to 15 with `.0` added to a whole value (`100.0`, `0.00001`, `0.30000000000000004`), scientific outside (`1e-6`, `1.5e-7`, `1e21`); `NaN`, `inf`, `-inf`, `-0.0`. At an exact tie of the shortest digits the last digit rounds half to even (`print(82.999053955078125)` prints `82.99905395507812`). The interpreter (`float_text`) and the C runtime (`rt_b_float`) print the same text. `Float` has no hash and no total order: it is not a map key (docs/design/DATA_MODEL.md).
```
ok:   print(1.0 / 0.0, 0.0 / 0.0 == 0.0 / 0.0)      // inf false
fail: print(to_int(0.0 / 0.0))                      // runtime error: float out of range for Int
```

**R-FLT-6** `parse_float(s: Str): Result[ConvertError, Float]` reads the whole text as a JSON number, `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`. Any other text (a leading `+`, `01`, `1.`, `.5`, `1e`, hex, `inf`, `NaN`, a space, empty text) is `Format`; `Range` is never produced. A valid text that overflows gives `inf` or `-inf`, one that underflows gives zero or a subnormal (as `strtod` and Rust do), and `-0` gives `-0.0`. The interpreter and the C runtime (`rt_parse_float`) give the same bits.
```
ok:   match parse_float("1e23") { Ok(x) => x, Err(_) => 0.0 }
fail: parse_float(5)                        // E1401 a Str is expected
```

**R-FLT-7** `sqrt(x: Float): Float` (IEEE square root; the C backend calls libm `sqrt`, so the default link adds `-lm`) and `abs(x: Float): Float` are the Float math builtins (with `float_bits` / `float_from_bits` in R-FLT-11). An Int argument is E1401: a whole-number literal takes Float from its context, a name does not.
```
ok:   print(sqrt(2.0), abs(-0.0))           // 1.4142135623730951 0.0
fail: let n = 4; print(sqrt(n))             // E1401 an Int is not a Float
```

**R-FLT-8** `bytes_parse_float(b: borrow Bytes, off: Int, n: Int): Option[Float]` reads the bytes `[off, off+n)` with the R-FLT-6 grammar and gives `Some` of the value, or `None` for a bad token, `n < 1`, `off < 0`, or a range outside the buffer. It never stops the program.
```
ok:   match bytes_parse_float(b, 1, 6) { Some(x) => x, None => -1.0 }
```

**R-FLT-9** `static NAME: Float = 2.5;` and `static NAME: Float = -2.5;` are accepted: a Float literal, optionally after `-`, is one double with the same bits in every engine. A string or a whole-number literal given to a Float static is E1401, and a Float static used where an Int is needed is E1401. (R-SND-7 states the static rule.)
```
ok:   static RATE: Float = -2.5; print(RATE * 2.0)     // -5.0
fail: static RATE: Float = "x"                         // E1401 a Str is not a Float
```

**R-FLT-10** `decode[T](raw)` reads a `Float` field of `T` through the R-FLT-6 number grammar. Text that is not a JSON number is `Err(DecodeError::Malformed)`, the program goes on, as for an `Int` field. (R-DER-2, R-DER-7.)
```
ok:   decode[P](raw_input("x=2.5;"))                   // Ok(P { x: 2.5 })
fail: decode[P](raw_input("x=abc;"))                   // Err(DecodeError::Malformed)
```

**R-FLT-11** `float_bits(x: Float): Int` reads the 64 IEEE-754 bits of `x` as a signed two's-complement `Int` (canonical NaN `9221120237041090560`, `0x7ff8000000000000`, for any NaN); `float_from_bits(b: Int): Float` returns the `Float` whose 64 bits are `b` (canonical NaN for any pattern with biased exponent 2047 and non-zero fraction). Both are pure, idempotent prelude builtins (a user function of the same name wins); an `Int` to `float_bits` or `Float` to `float_from_bits` is E1401 (a whole-number literal takes `Float` in `float_bits(1)`).
```
ok:   print(float_bits(-0.0), float_from_bits(4607182418800017408))   // -9223372036854775808 1.0
fail: let n = 1; print(float_bits(n), float_from_bits(1.0))           // E1401
```

**R-TXT-1** `+` on two `Str` gives a new `Str` (the text joined); `len(s: Str): Int` is the number of bytes (UTF-8). Nothing else is defined on `Str` (no `-`, no `<`, no indexing); `"a" + 1` is E1401.
```
ok:   print("hello, " + "world", len("abc"))
fail: print("a" + 1)                        // E1401 expected String, found integer
```

**R-MAT-8** A `match` arm may be a literal pattern: a whole number (also negative), a `Str` literal, `true` or `false`; it has the scrutinee's type (E1401, a number out of its width E0505, an enum scrutinee E1406). Numbers and text cannot all be listed, so the last arm must be `_` or a name that binds the value (E1407); a Bool match with both `true` and `false` needs none. A `match` with literal arms runs as nested `if` and `==` (`lower.rs`), so the scrutinee is evaluated once and the interpreter, MIR and C agree by construction.
```
ok:   match n { 0 => "zero", k => "many" }
fail: match n { 0 => "zero", 1 => "one" }   // E1407 numbers and text need a last arm `_`
```

**R-MAT-9** A literal repeated by a later arm, or any arm after a catch-all, is E1408.
```
ok:   match n { 0 => 1, 1 => 2, _ => 3 }
fail: match n { 0 => 1, 0 => 2, _ => 3 }    // E1408 matched by an earlier arm
```

**R-FNX-1** `fn f(x: T) = expr;` is `fn f(x: T) { expr }` (the equation form; a `;` ends it). With no return type the compiler uses the type of the expression, which must be findable from the parameter types and the functions it calls: an open type (`fn f() = f();`) is E1415. Functions with an inferred return type are checked first, so a caller sees the type wherever it is written. A result that is a `borrow`, a `unique` or a handle is written out.
```
ok:   fn double(x: Int) = x * 2;
fail: fn f() = f();                         // E1415 cannot tell the return type of `f`
```

**R-STM-1** A block statement (`if`, `match`, `{ }`, `arena`) ends at its `}`, and a `-` right after it starts the next statement: `if c { return 1; } -1` returns `-1` for a false `c`. In any other position `-` is a subtraction (`let a = if c { 5 } else { 6 } - 1;`).
```
ok:   fn f(c: Bool): Int { if c { return 1; } -1 }
fail: (none: a parse that used to read this as `if ... - 1` and failed with E1401)
```

**R-OUT-3** (quiet output) A successful compile writes nothing, and a run writes only what the program prints: `print(...)` is one plain stdout line (its arguments joined by single spaces), `raw_line` a bare line, `log` appears only in the trace. `CAIMAN_TRACE=on` (or `stdout`) restores the scheduler trace (`step N: riverflow K ...`) and the compile notes, `stderr` sends the trace to stderr, `off` drops every `print` and `log` line (R-OUT-2). The seeded simulator (`--seed`) always prints the whole trace. Both the interpreter and the C runtime read `CAIMAN_TRACE`.
```
ok:   print("a", 1)                          // stdout: a 1
fail: (none)
```

## Moved in lane 153 (DECISIONS 117.153; text verbatim from R-MAT-1)

**R-MAT-1 (Option)** `Option[T]` is a builtin beside `Result`, of the mode of `T`, `Send` iff `T` is, with no `?`; `Some(x)` and `None` are its patterns.


**Examples moved from docs/spec/CORE_CALCULUS.md (lane 153, word cap).** Verbatim ok and fail lines of five rules:

**R-OWN-10**
```
ok:   unique type Batch = { buf: unique Buf, n: Int }
      resource type Conn closes IoError { file: unique File, n: Int, on_unwind(self) deadline 1s { let Conn{file, ..} = self; discard file.close() } }
fail: type Row = { file: unique File }                   // E0109 (also `type H = { c: Cell[Bytes] }`, or a `unique type` with a resource field)
```

**R-TCE-1**
```
ok:   fn f(n: Int, acc: Int): Int { if n == 0 { acc } else { f(n - 1, acc + n) } }
fail: fn f(n: Int): Int { let m = n - 1; if n == 0 { 0 } else { f(m) } }
```

**R-REG-8**
```
ok:   arena a budget 80 { let n = Node.new_in(a, x: 1, label: "abc"); print(bytes_len(bytes_new_in(a, 10))) }   // 48 + 32
fail: arena a budget 79 { let n = Node.new_in(a, x: 1, label: "abc"); print(bytes_len(bytes_new_in(a, 10))) }   // run time: used 48, attempted 32
```

**R-DER-4**
```
ok:   @schema(2) wire type Msg = { id: Int }; derive Encode, Decode for Msg
fail: wire type Msg = { id: Int }; derive Encode for Msg   // E1004 missing schema version
```

**R-DER-2**
```
ok:   type P = { id: Int, tag: Bytes }; derive Eq for P
fail: type Q = { f: fn(Int): Int }; derive Eq for Q    // E1002 field f: no Eq
```

## Moved rules

**R-BYT-2** The Bytes builtins are typed, and their arguments follow R-TYP-1 and R-TYP-3: `bytes_new(Int)` and `bytes_from_str(Str)` return `Bytes`; `bytes_len(borrow Bytes): Int`; `bytes_get(borrow Bytes, Int): UInt8`; `bytes_get_i16/i32/i64` read big-endian `Int16/Int32/Int64`; `bytes_get_i8(borrow Bytes, Int): Int8`, `bytes_get_u16(..): UInt16`, `bytes_get_u32(..): UInt32` and `bytes_get_u64(..): UInt64` read the same way at the width of their name (big-endian; `Int8` signed, the others unsigned; a read past the end or at a negative offset stops with `bytes index out of range`, as for `bytes_get_i16`; lane 435, DECISIONS 117.435; in C each is a cast of the `bytes_get_be` reader, so the runtime text is unchanged); `bytes_eq(borrow Bytes, Int, borrow Bytes, Int, Int): Bool`; `str_from_bytes(borrow Bytes): Result[IoError, Str]` copies the bytes into a new Str when they are valid UTF-8, else `Err(IoError)`; `bytes_eq_str(borrow Bytes, Str): Bool` compares in place, with no allocation (DECISIONS 106.123); `crc32c(borrow Bytes, Int, Int): UInt32` is CRC-32C, whose check value for "123456789" is 0xE3069283; `crc32c_update(crc: UInt32, borrow Bytes, Int, Int): UInt32` continues it over the next chunk (`crc` is the value an earlier `crc32c` or `crc32c_update` returned, 0 for the empty prefix, so `crc32c_update(0, b, off, n)` equals `crc32c(b, off, n)`, and `crc32c_update(crc32c(a, 0, la), b, 0, lb)` is the `crc32c` of `a` followed by `b`; the range rule and the run-time error `bytes index out of range` are those of `crc32c`; lane 076). All are pure. `==` on two whole Bytes values compares their contents (27.4); against any other type it is E1401.
```
ok:   bytes_len(bytes_from_str("ab")); bytes_from_str("a") == bytes_from_str("a")
ok:   bytes_eq_str(bytes_from_str("a"), "a"); str_from_bytes(bytes_from_str("a"))
fail: bytes_get(b)                              // E1403 wrong argument count
```

**R-BYT-7** (30.3) `bytes_get_be(borrow Bytes, off, w): Int` reads `w` bytes at `off` as an unsigned big-endian number; `bytes_put_be(unique Bytes, off, w, v: Int)` writes the low `w` bytes of `v` in place (R-BYT-1). A width outside 1 to 8 is E1410 at run time.
```
ok:   fn put(b: unique Bytes): unique Bytes { bytes_put_be(b, 0, 2, 258); b }
fail: bytes_get_be(bytes_new(4), 0)         // E1403 wrong argument count
```

**R-BYT-8** (30.3) `widen(x)` takes any fixed-width integer and returns it as `Int`, keeping every value.
```
ok:   widen(bytes_get(bytes_from_str("A"), 0))   // 65
fail: widen(5)                              // E1401 an Int is not fixed-width
```

**R-INT-W1** (B-2392) `wrapping_add(a: Int, b: Int): Int`, `wrapping_sub(a: Int, b: Int): Int` and `wrapping_mul(a: Int, b: Int): Int` are pure builtins that compute the signed 64-bit two's-complement wrap of `+`, `-` and `*` without stopping on overflow (`(int64_t)((uint64_t)a op (uint64_t)b)` in C). Wrong argument types report E1401 and wrong argument count reports E1403.
```
ok:   wrapping_add(9223372036854775807, 1)  // -9223372036854775808
ok:   wrapping_sub(-9223372036854775808, 1) // 9223372036854775807
fail: wrapping_add(1, true)                 // E1401 expected Int
fail: wrapping_add(1)                       // E1403 wrong argument count
```

**R-HASH-1** (B-2392) `bytes_hash64(b: borrow Bytes, off: Int, len: Int): Int` and `str_hash64(s: borrow Str): Int` are pure, zero-allocation builtins returning the 64-bit signed CH64 hash (big-endian 8-byte word steps with Murmur3 fmix64 finalizer). `bytes_hash64` checks `0 <= off`, `0 <= len`, `off + len <= bytes_len(b)` and stops with `bytes index out of range` on a bad range.
```
ok:   str_hash64("Hamburg") == bytes_hash64(bytes_from_str("Hamburg"), 0, 7)
fail: bytes_hash64(bytes_from_str("a"), -1, 1)   // runtime error: bytes index out of range
fail: str_hash64(1)                              // E1401 expected Str
```

**R-OUT-1** (30.5) `raw_line(b: Bytes)` writes the bytes of `b` (read, not moved) and a newline to stdout, with no trace step. Its line keeps program order relative to the trace lines (the interpreter and the C backend agree; DECISIONS 96.3).
```
ok:   pub fn main() { raw_line(bytes_from_str("READY")) }
fail: pub fn main() { raw_line(1) }         // E1401 raw_line takes Bytes
```

**R-OUT-4** (lane 076, DECISIONS 117.76) `eprint(...)` writes its arguments, joined by single spaces and formatted as `print` formats them, as one plain line on file descriptor 2. It takes any number of values, like `print`. Unlike `print` it is not a trace step and it ignores `CAIMAN_TRACE`: it writes in every mode, `off` included (like `raw_line` on stdout), and it never reaches stdout. It has no effect row and is not Idempotent (an `idempotent fn` that calls it gets E0408, like `raw_line`). `crc32c_update` is pure and has no effect row either. No new error code. Output rule: `eprint` lines keep program order among themselves; when the trace goes to stderr (`CAIMAN_TRACE=stderr`) they are interleaved with the trace lines in program order, in the interpreter and in the C backend alike; no order is promised between stdout and stderr; an `eprint` line takes no step number, so the step numbers and the seeded `trace-hash:` are the same with or without `eprint` calls. Under `--seed` the interpreter writes the `eprint` lines to stderr and leaves them out of the hash.

| Builtin | Type | Effect row | Idempotent | Output or result |
|---|---|---|---|---|
| `crc32c_update` | `(UInt32, borrow Bytes, Int, Int): UInt32` | none | yes (pure) | the CRC-32C of the earlier prefix continued over `b[off, off + n)`; `bytes index out of range` for a bad range |
| `eprint` | `(...): ()` | none | no | one plain line on fd 2, in every `CAIMAN_TRACE` mode, no step number |

```
ok:   pub fn main() { let b = bytes_from_str("abc"); eprint("crc", crc32c_update(crc32c(b, 0, 1), b, 1, 2)) }   // stderr: crc 910901175
fail: idempotent fn f(): Int { eprint("x"); 1 }   // E0408 eprint is not Idempotent
fail: pub fn main() { let s: Int = 0; print(crc32c_update(s, bytes_from_str("a"), 0, 1)) }   // E1401 the seed is a UInt32
```

**R-OUT-2** (30.5) The C backend sends trace lines to stdout by default, to stderr with `CAIMAN_TRACE=stderr`, and nowhere with `CAIMAN_TRACE=off`. Step numbers do not change.

**R-IO-6** `arg(i: Int): Str` is pure and is `""` when there is no such argument. `exit(code: Int)` ends the program with that status after one trace line.
```
ok:   pub fn main() { print(arg(0)); exit(0) }
fail: pub fn main() { exit("0") }           // E1401 exit takes Int
```

## Moved in round 67 (DECISIONS.md 67.1 to 67.3; ids kept in docs/spec/CORE_CALCULUS.md)

**R-IO-1 (listing)** `file_open_read(path: Str)` returns `Err(IoError)` when the file is missing and creates nothing. `file_create(path: Str)` creates the file, or empties an existing one. `file_open_append(path: Str)` creates a missing file and keeps the contents of one that exists. `file_open(path: Str)` is an alias of `file_open_append`; the checker gives a `note:` line for it, since it creates a missing file (67.3). All four return `Result[IoError, File]` and perform Disk. A `File` from `file_open_read` is read-only (70.13): `file_append` and `file_truncate` on it return `Err(IoError)` and change nothing (the C backend opens it with `O_RDONLY`). A path with an embedded NUL byte, a path over 4,095 bytes or a name over 255 bytes in a folder that exists is `Err(Failed)` in all four (a name looked up below a folder nobody made, or below a file, is `Err(NotFound)`: the walk has already stopped), and `file_create`, `file_open` and `file_open_append` on a relative path whose parent directory was never made is `Err(NotFound)`, in both engines (R-IO-9, DECISIONS 117.370).

**R-IO-2 (listing)** `tcp_listen(port: Int)` and `tcp_connect(port: Int)` return `Result[IoError, Listener]` and `Result[IoError, Conn]`, on 127.0.0.1 only (the calls with an address are R-IO-8), and perform Net. `tcp_accept`, `tcp_read` and `tcp_write` are listed in the calculus with their effects. `tcp_sendfile(c: borrow Conn, f: borrow File, off: Int, n: Int): Result[IoError, Int]` (lane 012) sends up to `n` bytes of `f` from `off` to `c` without a program buffer, performs Net and Suspend, and returns the count sent (the caller loops, as for `tcp_write`). `net_deadline(ms)` (lane 135) sets the deadline of the next socket wait; a wait that ends by it fails with `IoError::TimedOut` (R-IO-4); `ms` of 0 or less clears it, and `ms` above 10^12 (about 31 years) is 10^12 (lane 369, B-1133: the nanosecond sum `clock + ms * 10^6` then fits 64 bits).

**R-IO-8 (listing, lane 303, DECISIONS 117.303)** `tcp_listen_at(host: Str, port: Int): Result[IoError, Listener]` performs Net; `tcp_connect_to(host: Str, port: Int): Result[IoError, Conn]` performs Net and Suspend; `stdin_read(buf: var Bytes, off: Int, n: Int): Result[IoError, Int]` performs Disk and Suspend. None is Idempotent (R-IO-7). `host` is IPv4 text of four decimal parts, parsed with `inet_pton` and nothing else: dotted-quad only, no name lookup (`"localhost"` is an error), no IPv6, no port in the text. A host that does not parse, a port outside 0 to 65535 or a failed socket call is `Err(IoError)`, with no descriptor kept; `"0.0.0.0"` binds every interface. A listener has the options of `tcp_listen` (SO_REUSEADDR, backlog 128, non-blocking). `stdin_read` is shaped like `tcp_read`: it returns the count read and `Ok(0)` at end of input, every time; a pending `net_deadline(ms)` also bounds a wait for input; descriptor 0 is never made non-blocking (the runtime polls it first); only one riverflow can wait for standard input at a time, and a read that would have to wait while another riverflow already waits is `Err(IoError)`; a descriptor 0 open for writing only is `Err(IoError)` at once. It is C backend only: the interpreter returns `Err(IoError)` with the trace line `host I/O needs the C backend`. There is no stdin line reader (use `io_line_*` on the bytes read). With `CAIMAN_EPOLL=1`, a descriptor that the reactor refuses (`epoll_ctl` fails, as EPERM for some device kinds) is waited on by `poll(2)` instead of stopping the program (lane 371, B-1003).

**R-IO-9 (listing, lane 074, DECISIONS 117.74)** The directory and path builtins. Each takes a `path: Str`, returns `Result[IoError, T]`, performs Disk and is not Idempotent (R-IO-7); none ends the process, the caller decides to exit. `dir_create(path): Result[IoError, Unit]` makes the directory and any missing parents (`mkdir -p`); a directory that already exists is `Ok`; a path that is a file is `Err(Failed)`, an ancestor that is a file is `Err(NotFound)`. `dir_sync(path): Result[IoError, Unit]` flushes the directory entry itself to stable storage (`fsync` of the directory); a missing directory or a file is `Err(NotFound)`. On macOS it is `F_FULLFSYNC` on the directory, which drains the device cache, not a plain `fsync`; the `file_sync` data sync is an ordering barrier there (`F_BARRIERFSYNC`), and `CAIMAN_SYNC=full` makes every `file_sync` a full flush (DECISIONS 118.68). `dir_list(path): Result[IoError, Bytes]` returns one fresh `Bytes`: for each entry, files and subdirectories, never `.` or `..`, a 2-byte big-endian name length and then the name bytes; entries are sorted bytewise (`memcmp` order, a shorter prefix first, so `B` < `a` < `a.log` < `ab` < `b`); an empty directory gives an empty `Bytes`; a name that holds a NUL byte or is longer than 65535 bytes makes the whole call `Err(Failed)`; a missing directory or a file is `Err(NotFound)`. `file_unlink(path): Result[IoError, Unit]` removes the name; a missing file is `Ok` (defined success, as is a missing parent); a directory is `Err`; a parent that is a file, or a trailing `/` after a file's name, is `Err(NotFound)`; a `File` already open on the path keeps reading its bytes (the interpreter detaches the content to keep this). `file_mtime(path): Result[IoError, Int]` is the modification time in milliseconds since the Unix epoch (the interpreter reads its own clock when the file was last created, emptied, appended or truncated); a missing file is `Err(NotFound)`; a directory has a time too. A path with an embedded NUL byte is `Err(Failed)` in all five and in the four open calls of R-IO-1 (lane 370: the C backend used to cut the path at the NUL), checked first and before any effect. A path over 4,095 bytes (PATH_MAX less its final NUL; counted on the string as given) is `Err(Failed)` in all nine path calls before the path is walked, and a name over 255 bytes (NAME_MAX) is `Err(Failed)` when the folder it is looked up in exists, as the kernel's ENAMETOOLONG (below a folder nobody made the walk has stopped with ENOENT, below a file with ENOTDIR: `Err(NotFound)`, and `file_unlink` gives `Ok` for the first); `dir_create` makes each level from the top and stops at the first one over a limit, so the levels before it exist in both engines. Other systems and the portable layer have other limits; the interpreter models Linux. Interpreter model: files are an in-memory map, so a directory exists if `dir_create` made it or if a file lies below it, and the nine calls walk a relative path folder by folder as the kernel does (lane 370, B-720, fix round 370b): `.` and repeated `/` are dropped, `..` leaves the folder the walk is in (out of a folder nobody made, or out of a file, it is `Err(NotFound)`), a name below a folder nobody made is `Err(NotFound)` as ENOENT whatever its length (`file_unlink` gives `Ok`), and the folders are the working directory, those `dir_create` made and those that hold a file or directory; `dir_create("a/x/../y")` makes `a`, `a/x` and `a/y`, as C does. A path is kept by its resolved key, so `./d`, `d/` and `a//b` are the directories and files that `d` and `a/b` name. An absolute path walks from `/` checking both virtual directories and existing host directories (`Path::is_dir`), so creating or opening a file under an absolute path with a missing parent directory returns `Err(NotFound)` in both engines (B-1390); `dir_list` on an external directory and paths below `..` outside the working directory remain virtual-only (`dir_list("..")` and `dir_list("/tmp")` see only entries created there in the run, and paths below `..` outside the working directory still assume parent folders exist). An empty path `""` (ENOENT: `NotFound`, or `Ok` for `file_unlink`), `.`, `..`, and paths that walk back to them (`a/..`) are modeled in both engines (B-1391): `.` and `..` are directories, `file_create` / `file_open*` / `file_unlink` on them give `Err(Failed)`, `dir_create("missing/..")` creates `missing`, and `dir_list(".")` lists the working directory's entries. A trailing `/` after a name is `Err(Failed)` for a create or an open for writing (EISDIR) and `Err(NotFound)` for `file_open_read` of a file (ENOTDIR), while `file_open_read` of a directory (with or without a trailing `/`, including `.` and `..`) returns `Ok(File)` in both engines (`file_read_at` on it gives `Err(Failed)` as EISDIR and writes give `Err(Denied)`); after a file's name a trailing `/` is `Err(NotFound)` for the other calls, as the kernel gives ENOTDIR; creating a file over a directory is `Err(Failed)` and below a file `Err(NotFound)`, in both engines; an unlinked file's content is kept only while a handle is open. The C backend uses the real file system, and the two engines give the same bytes for a program that creates a directory before the files below it. `path_from_bytes(b: borrow Bytes): Result[ConvertError, Str]` is pure and Idempotent: it copies the bytes into a new `Str` for use as a path; empty bytes are `Short`, bytes that are not valid UTF-8 or that hold a NUL byte are `Format`; it never gives `Range` and adds no variant (`str_from_bytes` of R-BYT-2 does not reject NUL and gives `IoError`). No new E-code. A function without `with Disk` that calls any of the five Disk builtins is E0301, as for `file_open_read`.
```
ok:   pub fn main() with Disk { match dir_create("d/e") { Ok(_) => print("ok"), Err(_) => print("no") } }
fail: pub fn main() { discard dir_create("d"); }          // E0301 dir_create needs Disk
```

**R-IO-10 (listing, lane 075, DECISIONS 103.76 AD5, 117.75)** The directory lock, the atomic rename and the atomic small-file replace. Each takes `Str` paths, returns `Result[IoError, T]` with the existing four causes (no new E-code, no new cause, no new host resource), performs Disk and is not Idempotent (R-IO-7); none ends the process, the caller decides to exit. A path with an embedded NUL byte is `Err(Failed)`. A function without `with Disk` that calls one is E0301; an `idempotent fn` that calls one is E0408.

| Builtin | Signature | Effect row | Idempotent | Interpreter | C |
|---|---|---|---|---|---|
| `dir_lock` | `dir_lock(path: Str): Result[IoError, File]` | Disk | no | a lock table of the run, keyed by the walked path (`.`, `..`, `./`, trailing `/` resolved, and `NAME_MAX`/`PATH_MAX` enforced as R-IO-9); a second holder while the File is open is `Err(Failed)`; host symlinks are not recognised | opens the directory read-only and takes `flock(LOCK_EX \| LOCK_NB)`; the kernel refuses a second open description (this process or another) and frees the lock when the descriptor closes or the process dies |
| `file_rename` | `file_rename(from: Str, to: Str): Result[IoError, Unit]` | Disk | no | moves the in-memory file after walking both paths (enforcing `NAME_MAX`/`PATH_MAX` and `.`/`..` resolution); open handles on `from` follow it, open handles on a replaced `to` keep its old bytes | `rename(2)`, then the directory sync of lane 074 (`open`, `fsync`, `close`) |
| `file_replace` | `file_replace(path: Str, data: Bytes, off: Int, n: Int): Result[IoError, Unit]` | Disk | no | writes walked `<path>.tmp` in place (so 252–255 byte names fail `NAME_MAX` on `.tmp`, matching C), then renames it onto walked `path` as `file_rename` does | `<path>.tmp` created or emptied, all `n` bytes written, `fdatasync`, `close`, `rename` onto `path`, directory sync |

`dir_lock` returns the held resource of AD5: a `File`, read-only, owned by the caller. `f.close()`, the end of its scope or an unwind releases the lock, and the kernel releases it when the process dies. A second holder is `Err(Failed)`, a missing directory (or a file) `Err(NotFound)`. `file_append` and `file_truncate` on that File are `Err(Denied)`, as on a `file_open_read` File; `file_read_at` on it is `Err(Failed)` in both engines (B-1268), while `file_size` gives `Ok(0)` in the interpreter and the directory's size in C. The lock is not a lease: a holder that hangs holds it. A lock on a network file system is unverified.

`file_rename` renames inside one directory and replaces `to` if it exists. The parent text of a path is everything before its last `/` (`/` when that is empty and there is a slash, the current directory when there is no slash); `from` and `to` must have the same parent text, else the call is `Err(Failed)` before any system call (the rename is atomic or refused, never copied). `from` missing is `Err(NotFound)`. In the interpreter a directory as `from` is `Err(Failed)`. If the rename succeeded and the directory sync failed, the call is `Err(IoError)` and **the rename has happened**.

`file_replace` makes `path` hold exactly `data[off .. off+n]` or, on any failure before the rename, its old bytes. The bounds rule is that of `file_append` (R-IO-1). A stale `<path>.tmp` left by a failure or a kill is never read and is overwritten by the next replace; a replace that fails after the temporary file was made leaves it. The temporary name is fixed (`<path>.tmp`), so there is one replacer per path at a time: two concurrent replacers of one path share the temporary file and can leave a torn `path` (observed once in 20 trials with two writers), so they must coordinate, for example by holding `dir_lock` on the directory. A leftover `<path>.tmp` is truncated and reused by the next replace. A missing directory is `Err(NotFound)`. The new file has the mode 0644 (less the umask) and the owner of the process, not those of the file it replaced. An open reader keeps the bytes it was opened on, in both engines. Claim (run by lane 075's kill test C2): a `kill -9` at any point leaves `path` holding a whole old or a whole new generation. Not claimed: durability across power loss (`fdatasync` of the temporary file is assumed enough for a new file's size; unverified on every file system); the order of calls is checked with `strace` (`openat(tmp) write fdatasync close rename openat(dir) fsync close`). Every Disk call blocks the whole process while it waits (study section 9).

```
ok:   pub fn main() with Disk { match file_replace("snap", bytes_from_str("v2"), 0, 2) { Ok(_) => print("ok"), Err(_) => print("no") } }
fail: pub fn main() { discard dir_lock("d") }                   // E0301 dir_lock needs Disk
fail: idempotent fn f() with Disk { discard file_rename("a", "b") }   // E0408 not Idempotent
```

**R-IO-11 (listing, lane 372, DECISIONS 117.372)** Two reads of a socket's name. `tcp_peer_ip4(c: borrow Conn): Result[IoError, Int]` is the IPv4 address of the peer as an unsigned 32-bit value (`a.b.c.d` is `a * 16777216 + b * 65536 + c * 256 + d`, so 127.0.0.1 is 2130706433); `tcp_listener_port(l: borrow Listener): Result[IoError, Int]` is the port the listener is bound to (1 to 65535 for a bound listener; the answer for a listener opened on port 0 is the port the system chose). Each performs Net only, makes one system call (`getpeername` or `getsockname`, counted in `sys_other`), never waits (so neither takes a deadline and neither is a suspend point), and is not Idempotent (R-IO-7). A failing call is `Err(IoError)` with the cause the system gives (a socket that is not connected, ENOTCONN, is `Closed`; a closed handle is `Failed`, as in the interpreter: lane 487, DECISIONS 117.487); a peer that is not IPv4 cannot occur (the runtime opens IPv4 sockets only) and answers `Err(Failed)`. `io_ip4_str(a: Int): Str` (std/io.cm, pure) is the four decimal parts of `a` joined by dots, and `""` for an `a` outside 0 to 4294967295. A function without `with Net` that calls either builtin is E0301; a wrong argument count is E1403 and a wrong argument type E1401. C backend only: the interpreter has no sockets (B-366), so no `Conn` or `Listener` exists there and the two arms answer `Err(IoError)` with the trace line `host I/O needs the C backend`. IPv6 and the peer port of a `Conn` are not part of this rule.

**R-IO-4 (value)** `IoError` is field-less, with code `"io"`, not retryable, and five values, its cause (lane 192, DECISIONS 117.192; `TimedOut` lane 369, DECISIONS 117.369): `Failed` (any other cause; the value nothing sets, so a failure with no named cause is `Failed`), `NotFound` (the path or a directory of it does not exist: ENOENT, ENOTDIR), `Denied` (the OS refused: EACCES, EPERM, EROFS, a write on a handle opened read-only, including `file_truncate` and an empty `file_append`) and `Closed` (the peer is gone: EPIPE, ECONNRESET, ENOTCONN) and `TimedOut` (tag 4: a `tcp_accept`, `tcp_connect`, `tcp_connect_to`, `tcp_read`, `tcp_write`, `tcp_sendfile` or `stdin_read` whose wait ended by its `net_deadline`; the runtime sets ETIMEDOUT, which a connect that the kernel itself timed out also leaves). A value is matchable like any enum (`IoError::NotFound`). The C backend reads the OS error the failed host call left (`errno`, zeroed before the call) and maps it; the interpreter, which keeps files in memory and has no sockets, sets `NotFound` for `file_open_read` of a missing file or of a path below a file, `Ok` for `file_open_read` of an existing directory (B-1391, matching C's `open(2)` with `O_RDONLY`; `file_read_at` on that handle gives `Failed` as EISDIR and writes give `Denied`), `Denied` for a write or truncate on a read-only handle, and, for `file_create`, `file_open_append` and `file_open` (lane 074), `Failed` when a directory lies at the path and `NotFound` when an ancestor of the path is a file, as C does; the five directory and path calls give the causes of R-IO-9 in both engines; the interpreter returns `Failed` for a socket call and for every other failure. `std/io.cm` has `enum IoCause { NotFound, Denied, Closed, Failed, TimedOut }` and `impl Convert[IoError, IoCause] for IoError`, so `?` in a function that returns `Result[IoCause, ..]` reads the cause. `Convert[IoError, IoErr]` is unchanged: it answers `IoErr::Failed` for every cause. `io_tcp_write_all`, `io_tcp_read_exact`, and `io_tcp_read_frame` distinguish `IoError::Closed` (returning `Err(IoErr::Closed)` before the first byte, or `Err(IoErr::Short)` mid-read / mid-frame) from `IoError::TimedOut` and every other error (mapped to `Err(IoErr::Failed)`, B-917, B-1377).

**R-CNV-1 (listing)** `parse_int(s: Str): Result[ConvertError, Int]` reads an optional `+` or `-` and then decimal digits, and gives `Ok(n)` when `n` fits `Int`. Empty text is `Short`; any other character that is not a digit, or a sign with no digits, is `Format`; a value outside 64 bits is `Range`. The variants are declared in that order. `parse_int` and `int_str` are shadowed by a program's own functions of the same name (the broker defines `parse_int(Str): Int`).

**R-CNV-2 (listing)** `int_str(n: Int): Str` is the decimal form of `n`, with `-` when negative, and never fails.

**R-BYT-9 (listing)** `bytes_put_text_int(b, off, n): Int` takes `b` as a `var`, a `var` parameter or a `unique` parameter, writes the digits of `n` (a 20-digit maximum with its sign) at `off`, and returns `off` plus the number of bytes written. Range failures use the message `bytes index out of range`, as R-BYT-4.

**R-BYT-10 (listing)** `bytes_with_cap(n: Int): Bytes` (len 0, cap n, not zeroed; `n` above 2^28 is E1410); `bytes_cap(b): Int` where `b` is an owned name (a `var`, a `let` of an owned Bytes or a `unique` parameter; a borrow or slice is E0113); `bytes_clear(b)`, `bytes_push_be(b, w: Int, v: Int)` and `bytes_push_copy(b, borrow src, soff: Int, n: Int)`, where `b` is a bare mutable name as in R-BYT-1 and the pushes append at `len`. `bytes_len` is the filled length. An arena buffer (`bytes_new_in`) never grows. `bytes_new(n)` is `len=cap=n`, zeroed; `bytes_clear` sets `len 0` and keeps `cap`; `[0,len)` is initialised. `file_read_at` and `tcp_read` set `len=max(len,off+r)` for the `r` bytes read, and an error leaves `len`.
ok:   var b = bytes_with_cap(2); bytes_push_be(b, 2, 258); bytes_len(b)
fail: let b = bytes_with_cap(2); bytes_push_be(b, 1, 1)   // E0113 a let binding does not change in place
**R-VAR-3 (listing)** `fn fill(out: var Bytes, v: Int)`: the call passes a bare `var` binding or `var` parameter as `out`, which the callee may change in place, pass on as `var` or `borrow`, but never store, return, send, spawn, `let`-bind or assign (E0103, E0112). A `fill` call with any other argument (a field path, a temporary, a `let` name) is E0113.
ok:   var b = bytes_new(4); fill(b, 7)
fail: let b = bytes_new(4); fill(b, 7)     // E0113 not a var binding

**Diagnostic (67.2, no rule change)** Passing a Bytes buffer to a helper whose parameter is not `borrow` moves it (R-OWN-2). A later use is E0102 with the help line `declare the parameter as borrow`.

**Lint (67.3)** `file_open` gives a `note:` line in the checker output; it does not fail the check.

## Moved in lane 011 (DECISIONS 33.10; text verbatim from docs/spec/CORE_CALCULUS.md 14e)

**R-OPS-1** `%`, `<=` and `>=` take two integers of one type, as `/`, `<` and `>` do (R-TYP-1). `a % b` fails exactly when `a / b` does (R-RES-5 also checks constants).
```
ok:   print(-7 % 3, 7 <= 3)
fail: print(true % 2)                       // E1401 Bool is not an integer
```

**R-OPS-2** `&&`, `||` and `!` take Bool operands. The right operand of `&&` or `||` runs only when the left one does not decide the result.
```
ok:   let z = 0; print(false && 1 / z == 1)
fail: print(1 && 2)                         // E1401 integer, not Bool
```

**R-OPS-3** `&`, `|`, `^` take two integers of one type and `~` takes one; the result has that type. `~` is the complement within the width.
```
ok:   let a: UInt8 = 240; print(a & 60, ~a)
fail: let a: Int8 = 3; let b: UInt8 = 1; print(a & b)   // E1401 two widths
```

**R-OPS-4** `<<` and `>>` give the left operand's type and take any integer count. A count outside 0 to the width minus one is a run-time error, `shift out of range`. Shifts are not constant-folded.
```
ok:   fn f(x: UInt8, c: Int): UInt8 { x << c }   // c = 8 is a run-time error
fail: print(1 << true)                      // E1401 the count is not an integer
```

**R-OPS-5** Precedence, lowest first: `||`, `&&`, the comparisons `== != < <= > >=`, `|`, `^`, `&`, `<< >>`, `+ -`, `* / %`. Unary `! ~ -` bind tighter than all of them. Binary operators of one level associate to the left, except that comparisons do not chain: `a < b < c` is a parse error whose help line suggests parentheses. Bit operators bind tighter than comparisons, so `x & 1 == 1` is `(x & 1) == 1`.
```
ok:   let x: Int = 5; print(x & 1 == 1, 1 + 2 * 3 << 1)
fail: print(1 < 2 < 3)                      // parse error: comparison operators cannot be chained
```

**R-CNV-1** `parse_int(s: Str): Result[ConvertError, Int]` gives the value, or `Range`, `Format` or `Short`. `ConvertError` is built in (E0116 if declared) and matches like an enum.
```
ok:   match parse_int(s) { Ok(n) => n, Err(_) => 0 }
fail: parse_int(5)                          // E1401 a Str is expected
```

**R-CNV-2** `int_str(n: Int): Str` gives the decimal digits of `n`, with `-` when negative.
```
ok:   print(int_str(-4))                    // prints -4
fail: int_str("x")                          // E1401 an Int is expected
```


## Clocks (lane 078, DECISIONS 103.76 AD1 and AD3; test clock lane 081)

**R-CLK-1** `wall_clock_ms(): Int` and `monotonic_ms(): Int` take no argument, return an `Int` of milliseconds and perform Clock. Neither is Idempotent (two calls differ), so an `idempotent fn` that calls one gets E0408 (R-SND-8), and a function without Clock in its `with` list that calls one gets E0301 (R-EFF-1). No new error code. `now()` is unchanged: it stays the scheduler step count (a logical stand-in, seeded: the tick plus the riverflow's skew). The builtins shadow like any other (70.13).

| Builtin | Type | Effect row | Idempotent | Unseeded | Seeded (`--seed N` in the interpreter, `CAIMAN_SEED=N` in a compiled program) |
|---|---|---|---|---|---|
| `wall_clock_ms` | `Int` | Clock | no | milliseconds since the Unix epoch, read from the host | a start between 2023-11 and 2033 derived from the seed, plus one millisecond per logical tick |
| `monotonic_ms` | `Int` | Clock | no | milliseconds of the host's monotonic clock; never decreases, its zero is arbitrary (the interpreter counts from its first read) | a start below 10^9 derived from the seed, plus one millisecond per logical tick |

**R-CLK-2** Under `--seed` both clocks are virtual: the start is a hash of the seed (it draws nothing from the run's generator, so existing seeded schedules keep their bytes), the value advances only with the logical tick, and no real time is read, so a seeded program that reads them has the same trace on every run (checks C2). Real time is read only in unseeded runs. A compiled program is seeded by the environment variable `CAIMAN_SEED=N` (lane 077; a decimal u64): it runs the interpreter's seeded model (pick, message delay and clock skew with the default knobs) and reads the same virtual clocks, start from `virtual_clock_start` (`rt_sim_clock_start`) plus one millisecond per tick, so a seeded interpreter run and a seeded compiled run print the same clock values. A seeded compiled program does not read the host. The test clock (a runtime override, lane 081) must say which of the two wins: the seeded clock is the one `rt_wall_clock_ms` and `rt_monotonic_ms` return while `CAIMAN_SEED` is set. Both clocks are the same for every riverflow of a run (the skew of `now()` does not apply).

**R-CLK-3** (lane 081, DECISIONS 103.76 AD3) The test clock is a runtime override of the two clocks, not an effect handler and not syntax. It exists only in a build or run made with the flag `--test-clock` (the interpreter: `caiman-proto --test-clock [--seed N] file.cm`; the C backend: `caiman-proto --emit-c --test-clock file.cm` or `--run-c --test-clock file.cm`, the flag right after the mode flag) or with `CAIMAN_TEST_CLOCK=1` in the environment of the compiler (the interpreter reads it at the first clock read). A compiled program without the flag has none of the code and no symbol of it (`nm`), so a binary cannot be told to override its clocks at run time and `CAIMAN_TEST_CLOCK` set when it runs does nothing.

`test_clock_advance(ms: Int)` returns `Unit`, performs Clock, is not Idempotent and is the only thing that moves the test clock. In a build or run without the flag it stops the program: the C backend refuses to compile it ("needs a build made with --test-clock or CAIMAN_TEST_CLOCK=1"), the interpreter stops at the call. Under the flag both clocks read the same offset: `wall_clock_ms()` is the wall start plus the total advance, `monotonic_ms()` the monotonic start plus the total advance, so after `test_clock_advance(n)` each reads exactly `n` more than before. The start is the start the seed gives (`--seed N`, `CAIMAN_SEED=N`; the same hash as R-CLK-2) and the start of seed 0 without one. The clocks do not follow the scheduler tick or the host: the test clock wins over the seeded clock of R-CLK-2, and a `yield` or a delayed message moves neither clock. They never go backward: `ms` below 0, or a total advance above 4503599627370496 (2^52, about 142,000 years), stops the program with `test_clock_advance: ms must be at least 0 and the total at most 4503599627370496`. The same program prints the same clock values on every run and in both engines (unseeded and for each seed). `now()` is not part of the test clock. A split C build (`--emit-c-split`) does not support it. Nothing else of the language changes: no new syntax, no new error code.

```
ok:   pub fn main() with Clock { let a = monotonic_ms(); test_clock_advance(1500); print(monotonic_ms() - a) }   // --test-clock: 1500
fail: pub fn main() with Clock { test_clock_advance(5) }          // no --test-clock: the C backend refuses, the interpreter stops
```

```
ok:   pub fn main() with Clock { print(wall_clock_ms() > 1600000000000, monotonic_ms() >= 0) }   // true true
fail: pub fn main() { print(wall_clock_ms()) }                                                    // E0301 Clock is not declared
fail: idempotent fn stamp(): Int with Clock { wall_clock_ms() }                                   // E0408 a clock read is not Idempotent
```

## Runtime counters (lane 373, DECISIONS 117.373)

**R-STAT-1** `runtime_stat(i: Int): Int` returns counter number `i` of the `caiman-stats/1` record as it stands at the call (the index table is docs/spec/STATS_JSON.md section 5, the order of `rt_stats_names`), or `-1` when `i` is outside 0 to 33. It performs Clock, so a function without Clock in its `with` list that calls it gets E0301 (R-EFF-1), and it is not Idempotent, so an `idempotent fn` that calls it gets E0408 (R-SND-8). A wrong argument count is E1403 and a non-`Int` argument is a type error (E1401), as for the other builtins. No new error code, keyword or effect. A value above 9223372036854775807 is clamped to it. It allocates nothing, makes no system call and moves no counter. The interpreter and `--run-mir` keep no counters, so every index from 0 to 33 reads `0` there; the C engine reads the live value. Counters are not part of the determinism contract: a program that prints one differs between engines and between runs. The builtin shadows like any other (70.13).

```
ok:   pub fn main() with Clock { print(runtime_stat(100)) }                                       // -1 on every engine
fail: pub fn main() { print(runtime_stat(0)) }                                                    // E0301 Clock is not declared
fail: idempotent fn peek(): Int with Clock { runtime_stat(0) }                                    // E0408 a counter read is not Idempotent
```

## Std traits Eq, Ord and Hash (lane 130, DECISIONS 107.2)

`std/data.cm` declares three traits and impls them for `Int`, `Bool`, `Str`, `Bytes` and the eight fixed widths (`Float` has none). The checker treats them as user traits: no new keyword, code or word. A user type adds `impl Eq for T {}`, `impl Ord for T { fn lt(self, other: Self): Bool { ... } }` and `impl Hash for T { fn hash(borrow self): Int { ... } }` by hand (no derive).

- `trait Eq {}` is a marker. In `fn f[T: Eq](a: T, b: T)`, `a == b` and `a != b` are allowed; any other operation on `T` is E0605. After monomorphization `==` is the structural equality of the concrete type.
- `trait Ord { fn lt(self, other: Self): Bool; }`. `<` stays integers only; on a type parameter it is E0605, so generic code calls `a.lt(b)`. `max[T: Ord](a, b)` and `min[T: Ord](a, b)` return the first argument on a tie.
- `trait Hash { fn hash(borrow self): Int; }` and `hash_mix(h: Int, x: Int): Int`, which folds `x` into a running hash and keeps the result below 2^31.
- A missing impl or a unique type argument (`Bytes` passed by value) is E0601. Hash a `Bytes` through a borrow: `fn h[K: Hash](k: borrow K): Int { k.hash() }`. The method form on a value held in an arena is E0202; copy the key out first.

```
ok:   fn same[T: Eq](a: T, b: T): Bool { a == b }      // same(4, 4) is true
fail: fn same[T](a: T, b: T): Bool { a == b }          // E0605 an unbounded T takes no operation
fail: fn lt2[T: Ord](a: T, b: T): Bool { a < b }       // E0605 use a.lt(b)
fail: max(bytes_new(1), bytes_new(1))                  // E0601 a unique type argument has no impl
```


## Std Encode and the table keyed by a user type (lane 282, DECISIONS 114.282)

`std/data.cm` adds `trait Encode { fn encode(borrow self, w: var Bytes); }` with impls for `Int` (8 bytes), `Bool` (1) and the eight fixed widths (their width), big-endian, appended to `w`, and for `Bytes` (its bytes as they are, any length; lane 241, DECISIONS 117.241). A user type writes `impl Encode for T` by hand. `std/io.cm` adds `put[T: Encode](w: var Bytes, v: borrow T)`, which writes the bytes of `io_w_u16`, `io_w_u32` and `io_w_u64` for `UInt16`, `UInt32` and `UInt64` (the old names stay).

- `hk_new(max_entries: Int, key_width: Int): Bytes`, `hk_put[K](m: var Bytes, k: borrow K, v: Int): Bool`, `hk_get(m, k): Option[Int]`, `hk_has(m, k): Bool`, `hk_remove(m: var Bytes, k): Bool`, `hk_len(m): Int`, with `K: Hash + Eq + Encode`. SwissTable v2 (`tag = 2`) stores control bytes + 8-byte wrap mirror at `[48..56+S)`, 4-byte slot indices at `[56+S..56+5*S)`, and dense entries after `56+5*S`, using `& (S - 1)` probing and backward-shift deletion. Zero-allocation entry points: `hk_clear(m: var Bytes)`, `hk_find_slice(m: borrow Bytes, src: borrow Bytes, off: Int, len: Int): Int`, `hk_find_int(m: borrow Bytes, k: Int): Int`, `hk_upsert_slice(m: var Bytes, src: borrow Bytes, off: Int, len: Int, v: Int): Int`, `hk_upsert_int(m: var Bytes, k: Int, v: Int): Int`, plus `hash_partition(h: Int, bits: Int, level: Int): Int`, `u64_shr(x: Int, k: Int): Int`, and `u64_rotl(x: Int, r: Int): Int`. `key_width` above 0 is the byte length of every encoded key; a key of another width is absent and `hk_put` answers false. `key_width` 0 makes a variable-width table: keys of any length, for example Bytes topic names (each entry holds the offset and the length of its key in a key area after the entries; the bytes of removed keys are reclaimed by a compaction when they pass half of that area). A full table answers false for a new key (`-1` from `hk_upsert_*`).
- A missing impl or a unique type without an impl is E0601. The method form on a value held in an arena is E0202; copy the key out first.

```
ok:   impl Encode for P { fn encode(borrow self, w: var Bytes) { put(w, self.x); put(w, self.y); } }   // width 16
ok:   var t = hk_new(100, 16); hk_put(t, P{x: 1, y: 2}, 7)       // true; hk_get(t, P{x: 1, y: 2}) is Some(7)
ok:   var line = bytes_from_str("Hamburg;12.0\n"); let e = hk_upsert_slice(t, line, 0, 7, 0)   // 0 allocs in fixed mode
ok:   var n = hk_new(1000, 0); hk_put(n, bytes_from_str("orders"), 1)   // true; hk_get(n, bytes_from_str("order")) is None
ok:   var f = hk_new(10, 4); hk_put(f, bytes_from_str("abc"), 2)          // false: a 3-byte key in a width-4 table is absent
fail: hk_put(t, Q{a: 1}, 1)                                        // E0601 when Q has Eq and Encode but no Hash impl
```

## Std Decode and static trait calls (lane 283, DECISIONS 117.283)

`std/data.cm` adds `trait Decode { fn decode(r: borrow Bytes, at: Int): Self; }` with impls for `Int` (8 bytes), `Bool` (1) and the eight fixed widths: the value that `Encode` wrote, big-endian, read at offset `at`. All ten impls are one reader call (`bytes_get_be`, `bytes_get`, `bytes_get_i8`, `bytes_get_i16`, `bytes_get_i32`, `bytes_get_i64`, `bytes_get_u16`, `bytes_get_u32` and `bytes_get_u64`; lane 283 assembled `Int8`, `UInt16`, `UInt32` and `UInt64` bit by bit before lane 435 added the readers). A read past the end of `r` stops the program like `bytes_get`.

A method with no receiver is called as `T::decode(r, at)` where `T` is a type parameter of the enclosing function and one of its bounds declares `decode`. After monomorphization the call is the impl of the concrete type. An unbounded `T`, or a bound that does not declare the method, is E0605; a unique type argument is E0601 (no impl key); an arena value as an argument is E0202. A name that is not a type parameter stays an enum variant (`Q::decode(..)` is E1402).

```
ok:   fn get[T: Decode](r: borrow Bytes, at: Int): T { T::decode(r, at) }   // let x: Int16 = get(w, 8)
fail: fn bad[T](r: borrow Bytes): T { T::decode(r, 0) }                     // E0605 T has no bound
fail: let x: Bytes = get(b, 0)                                              // E0601 Bytes has no Decode impl
```

**R-SND-6 (listing, lane 342, DECISIONS 117.342)** `classify(x: T): Classified[T]` wraps an `Int` or a `Str` (any other payload is E1401); `__cls_unwrap(c: Classified[T]): T` is the raw unwrap and is E1501 in every file except `classified.cm` of package `std`. Both are pure, take one argument (E1403 otherwise) and are the identity at run time in the interpreter, the MIR and the C backend (the wrapper is erased, so `--emit-c` and `--emit-mir` hold no call for either). The checker keeps `Classified[T]` distinct from `T`: `print`, `log`, `__unit`, `__bench`, `==`, `!=`, the orderings, a field read, a literal pattern and a use where `T` is expected are compile errors. Masked display, comparison without a reveal and the audited reveal are in `std/classified.cm` (docs/spec/STD_CLASSIFIED.md). Lane 351 (DECISIONS 117.351 D2) adds `__cls_audit_send(ch: Channel[T], v: T): Result[Full, Unit] with Suspend`, typed and given effects as `send` is and E1501 outside `classified.cm` of the toolchain's std like `__cls_unwrap` (the two names are `RESTRICTED_INTRINSICS` in `prototype/src/pkg.rs`). It answers `Ok(())` only when the value was queued on a live channel (at once, or after the task waited on a full `Block` channel); on a full `DropNewest`, `DropOldest` or `Fail` channel, and on a channel the C runtime has freed, it answers `Err(Full)` and queues and drops nothing. A user `send` keeps its policies.

## Std zero-copy cursors and line slices (B-099)

`std/data.cm` adds an O(1) position cursor API for `vb_` (`Bytes` vectors), and `std/io.cm` adds zero-copy, zero-allocation slice-returning line readers. Existing `vb_get`, `vb_offset`, `vb_item_len`, `io_line_copy`, and `io_line_copy_eof` keep their existing signatures and copying/scanning behavior.

### `vb_` cursor helpers (`std/data.cm`)

A cursor `pos: Int` is the byte offset of an item's 4-byte length prefix (starting at `8`), or `-1` when empty, exhausted, invalid, or truncated. Every cursor helper is pure, checks bounds, makes zero allocations, and runs in O(1) time per step (so a sequential loop over N items is O(N)):

| Function | Signature | Result |
|---|---|---|
| `vb_first` | `(v: borrow Bytes): Int` | `8` for item 0, or `-1` when `v` is empty or truncated |
| `vb_next` | `(v: borrow Bytes, pos: Int): Int` | cursor position of the next item after `pos`, or `-1` at the end or when `pos` is invalid |
| `vb_cursor_len` | `(v: borrow Bytes, pos: Int): Int` | payload byte length of the item at `pos`, or `-1` when `pos` is invalid or truncated |
| `vb_cursor_offset` | `(v: borrow Bytes, pos: Int): Int` | payload byte offset (`pos + 4`) of the item at `pos`, or `-1` when `pos` is invalid or truncated |
| `vb_cursor_slice` | `(v: borrow Bytes, pos: Int): borrow[v] Slice` | zero-copy `borrow[v] Slice` of the item at `pos`, or an empty slice `slice(v, 0, 0)` when `pos` is invalid |

### Framed TCP reader (`std/io.cm`)

`io_tcp_read_frame(c: borrow Conn, buf: var Bytes): Result[IoErr, Int] with Net, Suspend` clears `buf`, reads a 4-byte big-endian size `n`, and then reads the `n`-byte body (`Err(IoErr::Closed)` before the first byte, `Err(IoErr::Short)` on EOF inside header or body). `Err(IoErr::Full)` is returned in two cases (DECISIONS 117.355, B-919; lane 475, B-1301):
- `bytes_cap(buf) < 4`: nothing is read and `buf` is empty, so the connection remains on a frame boundary.
- `4 + n > bytes_cap(buf)`: the 4 header bytes are consumed and stay in `buf`, while the body is left unread; the connection is no longer on a frame boundary, so the caller must close it.

### Slice-returning line readers (`std/io.cm`)

`io_line_slice` and `io_line_slice_eof` are the zero-copy, zero-allocation twins of `io_line_copy` and `io_line_copy_eof`. Both return `borrow[b] Slice` (`slice(b, pos, e - pos)` without the trailing `\n`, or `slice(b, 0, 0)` when no complete line starts at `pos`). Callers walk lines with `io_line_next(b, pos)` / `io_line_next_eof(b, pos)` and test `io_line_end(b, pos) >= 0` (or `io_line_next(b, pos) >= 0`) to distinguish an empty line from an incomplete tail, with flat allocation count (zero allocations per line). Because the returned `Slice` borrows `b` (`R-SLC-1`, `R-OWN-4`), mutating `b` while the slice is live is rejected with E0118. Interpreter and C agree on all outputs.

| Function | Signature | Result |
|---|---|---|
| `io_line_slice` | `(b: borrow Bytes, pos: Int): borrow[b] Slice` | zero-copy slice of the complete line at `pos` (without `\n`), or empty slice when incomplete |
| `io_line_slice_eof` | `(b: borrow Bytes, pos: Int): borrow[b] Slice` | whole-input twin (accepts an unterminated last line when `0 <= pos < bytes_len(b)`), or empty slice |

```
ok:   var p = vb_first(v); while p >= 0 { let s = vb_cursor_slice(v, p); sum = sum + bytes_len(s); p = vb_next(v, p); }
ok:   var p = 0; while io_line_next(buf, p) >= 0 { let line = io_line_slice(buf, p); n = n + bytes_len(line); p = io_line_next(buf, p); }
fail: var b = bytes_from_str("a\n"); let s = io_line_slice(b, 0); bytes_clear(b); print(bytes_len(s))   // E0118 `b` is lent
```
