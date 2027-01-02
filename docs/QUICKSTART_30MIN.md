# Build and test a small Caiman service in under 30 minutes

Status: current
Area: guide
Covers: prototype/src/sdk_new.rs, prototype/src/recipes_cli.rs, prototype/src/mcp.rs

2027-01-01 · First edition

You will check a request, mask a reference before it crosses a service boundary
and inspect the effects of the resulting program. Start with the Caiman SDK on
your path, a C11 compiler and an empty working directory. All examples run locally.

## Minutes 0–5 · Check the installation

```sh
caiman --version
caiman doctor
```

Follow the printed repair command if a required check fails. A sanitizer warning
alone allows you to continue. Use `caiman doctor --verbose` for editor setup.

### Translate a familiar idea

| Go | Rust | TypeScript | Caiman |
|---|---|---|---|
| Value parameter | Copy type | Primitive value | Passing an `Int` or plain record leaves the original usable. |
| Read a slice | Shared reference | Readonly view | In files with `// modes: new`, `b: Bytes` reads. In default mode write `b: borrow Bytes`. |
| Mutate through a pointer | Mutable reference | Mutate an object | In new mode `var b: Bytes` needs a mutable caller binding. |
| Transfer by convention | Move | Transfer a buffer | In new mode `own b: Bytes` consumes the buffer. In default mode `b: Bytes` consumes it. |
| Value and error | Result | Tagged union | `Result[Err, Val]` puts the error first. Use `?` to propagate it. |
| Scratch buffer | Region allocator | Temporary storage | `arena a budget 256 { ... }` bounds scratch space. Only independent values may leave. |
| Deferred close | Drop guard | using | `with r = open()? { ... }` closes a linear resource on each exit. |
| Context and select | Cancellation token | Abort signal | Pass a borrowed `Context` and use `select` to wait for data or cancellation. |

### What Do You Want to Build?

Use `caiman new NAME --template TEMPLATE` with the third column. The last column
gives recipe numbers in the expanded catalog. Run `caiman recipe list` to see
which are installed. The exercises below use the base catalog.

| Goal | Standard library | Template | Recipe |
|---|---|---|---|
| Sum filtered readings | `std/iter.cm` | `cli` | 022 |
| Split work across cores | `std/par` | `cli` | 025 |
| Bound a request by a deadline | `std/ctx` | `grpc-service` | 026 |
| Coalesce duplicate requests | `std/syncx` | `ddd-service` | 028 |
| Report a structured error | `std/err` | `ddd-service` | 030 |
| Mask a sensitive field | `std/classified.cm` | `grpc-service` | 031 |
| Reject excess traffic | `std/middleware` | `ddd-service` | 032 |
| Round decimal amounts | `std/decimal` | `c-lib` | 034 |
| Replay domain events | `std/cqrs` | `ddd-service` | 036 |
| Serve an HTTP/2 stream | `std/h2_server` | `grpc-service` | 038 |
| Stream RPC messages | `std/grpc_net` | `grpc-service` | 039 |
| Score a decision tree | `std/mltrees` | `c-lib` | 045 |

## Minutes 5–12 · Check a request

```sh
caiman recipe search result
caiman recipe show 003
```

Compare the working program with the wrong attempt and the fix. A caller
must account for both outcomes. Save this smaller example as `request.cm`.

```cm
enum RequestErr { InvalidId }
impl Error for RequestErr { code: "E_REQUEST", retryable: false, personal: false }

fn checked_id(id: Int): Result[RequestErr, Int] {
    if id <= 0 { Err(RequestErr::InvalidId) } else { Ok(id) }
}

test "only positive ids pass" {
    check checked_id(-1) is Err(InvalidId);
    check checked_id(0) is Err(InvalidId);
    check checked_id(1) == Ok(1);
}

pub fn main() {
    match checked_id(42) {
        Ok(id) => print(id),
        Err(_) => print("invalid id"),
    }
}
```

```sh
caiman check request.cm
caiman test request.cm --engine both
caiman run request.cm
```

Expect `42`. Change the argument in `main` to zero and run again to see
`invalid id`. The test checks the boundary in the interpreter and compiled C.

## Minutes 12–22 · Edit a service

```sh
caiman new my-service --template grpc-service
cd my-service
caiman proto check proto/service.proto
caiman check app/main.cm
caiman sim --seed 42 app/main.cm
```

The example encodes and decodes a local gRPC frame. Look for `grpc ok ****9876`.
Open `app/main.cm` with your editor's language server set to `caiman lsp`.
Follow `handle_rpc` into `app/firewall.cm` to find where the reference is masked.
In `main`, change the sample suffix from `9876` to `4321`. Repeat the simulation.
The four visible digits should change and the prefix should stay hidden.

## Minutes 22–28 · Test, inspect and build

```sh
caiman test --seed 42
caiman audit --json app/main.cm
caiman build --release -o build/service app/main.cm
./build/service
```

Find `Clock` in the audit. The handler uses a timeout. The native program should
print the same masked value as the simulation. To explore cleanup on early
return, try `caiman recipe show 018`.

## First two minutes with a coding assistant

Open the generated project and read `AGENTS.md`. Review `.mcp.json` before
enabling the local `caiman mcp` server in your editor. Ask the assistant to read
`caiman://skill/author`, scan `caiman://recipes/index` and call
`caiman_search_recipes` with `{"query":"result"}`. Have it add a failing
boundary test first, then check the change with the commands above. A shell-only
assistant can use `caiman recipe search result --json` and `caiman recipe show 003 --json`.
