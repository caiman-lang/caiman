# What can leave a Caiman arena, and what can reach a log?

Status: current
Area: runtime and data handling
Covers: prototype/src/cgen_mir.rs, runtime/rt_arena.h, runtime/rt_alloc.h, runtime/rt_pool.h, std/classified.cm, std/audit.cm

2027-01-01 · First edition · Supersedes nothing

Caiman v0.1.0-alpha.1 is pre-alpha and has yet to undergo an external security audit.

A parser can return a packet's length after releasing its scratch buffer. Can it
also print a sensitive field while that buffer is still alive? Caiman checks
these questions separately. An arena limits **when** data is valid.
`Classified[T]` limits **where** a wrapped value can go.

## Take the length out of the block

```cm
pub fn main() {
    let n = arena a {
        let packet = bytes_new_in(a, 32);
        bytes_len(packet)
    };
    print(n);
}
```

This prints `32`. The integer carries no pointer into `a`. Now move just the
length calculation outside the arena.

```cm compile_fail E0202
pub fn main() {
    let packet = arena a { bytes_new_in(a, 32) };
    print(bytes_len(packet));
}
```

The checker reports `E0202` at the escaping block result. The buffer would have
to live past the end of its region. To keep the bytes, create the buffer in the
caller and let a helper fill it. Extending the lifetime of a local variable
alone cannot extend the arena.

## Follow the allocation into C11

Caiman can run without a tracing garbage collector. To inspect one compilation
path, use `caiman-proto --emit-c --from-mir` with a supported program. MIR, the
middle intermediate representation, splits a function into blocks with explicit
branches and returns. The verifier checks that representation before the emitter
translates the function bodies. The checked syntax tree still supplies declarations
and type layouts. The prototype's ordinary `--emit-c` path uses the syntax tree
directly. A refusal from the MIR emitter identifies a coverage gap.

For a C host, `caiman-proto --emit-c-lib out kernel.cm` emits freestanding C11
and a header rooted at the library's `@export` functions. The host owns `main`.
The `--from-mir` option also selects MIR for library bodies. The header describes
the interface the host must call, including initialization and shutdown.
`bench/repro/run_clib_footprint.sh --quick` goes on to build the archive and
link a host. The archive size and the linked executable size answer different
questions because the linker can discard unused code.

Look inside `runtime/rt_arena.h` before budgeting for cleanup. The raw allocator
aligns a cursor and advances it through a 4 KiB inline slab. A fixed slab alone
allows an O(1) reset. Overflow slabs, individually tracked blocks and registered
destructors change that calculation. In fact, `bytes_new_in` above links a block
into the arena. `rt_arena_free` runs registered drops while sibling blocks are
still valid, then releases blocks and slabs. Counting one lexical exit as one
unit of work would hide all of those visits.

There is a second distinction between requested bytes and resident memory.
`rt_calloc_zeroed` checks the size product and header for overflow before asking
`rt_blk_get` for zeroed storage. A fresh allocation can use `calloc`, allowing an
operating system to back pages on demand. Reusing a pooled block can require
an explicit clear. For a sparse graph, examine peak resident set size (RSS)
alongside which pages were touched. A zero `alloc_grow` count alone says
nothing about physical pages or the initial allocation.

## Keep personal data out of a trace

A string containing personally identifiable information (PII) has the same
storage needs as any other string. Wrapping it changes the checks on its use.

```cm compile_fail E0406
pub fn main() {
    let tag = classify("example");
    print(tag);
}
```

`E0406` rejects the trace sink. The checker also examines types containing a
wrapper, so putting the tag in a record cannot make it printable. For a display
that reveals neither text nor length, choose a fixed mask.

```cm
import std.classified;

pub fn main() {
    let tag = classify("example");
    print(cls_mask_full(tag));
}
```

This prints `****`. The wrapper itself is erased during compilation. The
underlying string retains its usual lifetime and allocation costs. Masking,
comparison and recording an event are separate operations. Package opacity
provides another boundary. `E0706` can reject construction or field access on
an opaque type outside its defining package. Direct use of the restricted
unwrap intrinsic has its own diagnostic, `E1501`.

## What an accepted reveal proves

```cm
import std.classified;

pub fn main() with Suspend {
    let audit = channel(1, DropNewest);
    let tag = classify("example");
    for i in 1..3 {
        match cls_reveal_str(tag, audit, 1, 2, i, 4) {
            Ok(s) => { print("accepted"); },
            Err(e) => { print("refused"); },
        }
    }
}
```

The first call queues a `RevealEntry` containing principal, kind, object and
reason codes. The payload stays out of the event. With no consumer, the second
entry would be dropped. The reveal helper refuses to release the second value,
so the output is `accepted` followed by `refused`. With a blocking channel a
full queue can instead suspend the caller.

Queue acceptance leaves a durability gap. A consumer can crash before writing
the event. A writer must map those codes into a record, assign sequence and time,
and persist it. `std/audit.cm` provides the `CAIMAUD1` segment format and
verification routines. The codec itself performs no disk I/O. If a policy
requires durable evidence before disclosure, the application needs an
acknowledgment from storage. The example deliberately stops at the queue.
