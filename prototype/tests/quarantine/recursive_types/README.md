# Quarantined programs: recursive types (lane 065d)

Status: current
Area: test
Covers: prototype/tests/quarantine/recursive_types, bench/kernels/quarantine

Recursive types are not supported in v1 (DECISIONS 103.68-update4; the checker refuses them with E0108). These programs were written for lane 065 / 065b / 065c, when the C backend had counted boxes; they are kept, not deleted. Since lane 427 the `mir_diff` walk runs every program here three ways (the AST interpreter, `--run-mir` and `--run-mir` with `CAIMAN_MIR_OPT=1`) and compares them, and each passes `--mir-stats` (DECISIONS 103.68-update9, BACKLOG B-883); `rtype_list_chain.cm` also runs under the 3 GiB cap in `prototype/tests/interp_deep_value_699.rs`. Recursive types are still not a stable v1 feature. They are the starting corpus of the future recursive-types lane (backlog B-547) and its acceptance tests.

- `rtype_*.cm`, `rec_borrowret_consumers.cm`, `rec_frames_stress.cm`, `rec_leak_*.cm`: trees, lists and borrow or temporary shapes; leak tests ran each at 1, 10 and 30 rounds in the interpreter and in C at -O2, -O0 and ASan (live blocks flat).
- `accept_unique_tree_bytes_move.cm`: reviewer reproducer, round 4 item 2 (double free of a moved unique holder of a tree and Bytes). Acceptance test of B-547.
- The runnable form of that reproducer, written with the lane 120 node (an `Option` recursion the checker accepts), is `prototype/tests/programs/c445_unique_tree_bytes_move.cm` (lane 445, B-697): it prints 3 and is checked in all three engines under ASan and UBSan. It is not the acceptance test of B-547.
- `bench/kernels/quarantine/trees.*`: the binary-trees K0 kernel and its C, Go and Rust twins.
- Reviewer reproducer for the depth budget (B-548), round 4 item 1, a 32-field frame that overflows the C stack before an 8 KiB-per-level limit: `python3 -I -c 'k=32; F=", ".join("a%d: Int"%i for i in range(k)); U=", ".join("a%d: p.a%d + 1"%(i,i) for i in range(k)); I=", ".join("a%d: %d"%(i,i) for i in range(k)); print("fn argi(i: Int, d: Int): Int { match parse_int(arg(i)) { Ok(v) => v, Err(_) => d } }\nstruct St { %s }\nfn step(p: St, n: Int): Int { if n == 0 { p.a0 } else { step(St { %s }, n - 1) + p.a1 } }\npub fn main() { print(\"r\", step(St { %s }, argi(0, 10))); }" % (F, U, I))' > sv32.cm`, then run it with 230000 levels at -O0, -O2 and ASan and with `CAIMAN_STACK_MB=8`: it must end with the explicit error, never a signal.
