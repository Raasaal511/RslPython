# Architecture

RslPython is a Cargo workspace. Each stage is a crate.

| Crate | Role |
| --- | --- |
| `rsl_diagnostics` | spans, error codes, ariadne rendering |
| `rsl_lexer` | tokens, comments, indentation, f-string pieces |
| `rsl_ast` | spanned syntax tree |
| `rsl_parser` | recursive descent with precedence climbing |
| `rsl_types` | gradual type checker, names of builtins |
| `rsl_bytecode` | register instructions, disassembler |
| `rsl_compiler` | typed AST to bytecode |
| `rsl_vm` | execution, builtins, native modules, HTTP |
| `rslpython` | CLI |

## Pipeline

1. Lex and parse the source into a spanned AST.
2. Check annotations. The result is a typed module: expression types and the places where a value is not proven. `project.rs` reads the files that this one imports, to learn their classes and functions. Values from them are never proven.
3. Compile to register bytecode. `Cast` appears only where an unproven value enters a typed name.
4. Link: global names become slots. Linked code is immutable and shared between threads.
5. Run.

## The VM

`crates/rsl_vm/src`:

| File | Content |
| --- | --- |
| `quick.rs` | the fast lane: frequent instructions on common types, calls, returns |
| `step.rs` | instructions that only touch registers, for every type |
| `interp.rs` | linking, frames, the remaining calls, `await`, exception handling |
| `unboxed.rs` | integer-only functions on plain `i64` registers |
| `value.rs` | values, classes, functions |
| `ops.rs` | operators, attributes, indexing, iteration, text conversion |
| `number.rs`, `format.rs`, `dict.rs` | arithmetic, formatting, the hash map |
| `builtins.rs`, `methods.rs`, `modules.rs` | native functions, `import` |
| `bytes.rs` | methods of `bytes`, `base64` |
| `datetime.rs`, `datetime/` | `datetime` and `zoneinfo`: types and methods, the calendar and time zones, ISO 8601 and formats |
| `wire.rs` | copies of values and code for other interpreters |
| `task.rs`, `serve.rs`, `http.rs`, `json.rs` | workers, server, client, JSON |
| `files.rs`, `stream.rs` | `fs`; `open`, file objects, and the standard streams |
| `system.rs`, `os.rspy`, `os_path.rspy`, `dotenv.rspy` | `sys`, `os`, `os.path`, the environment, `.env` files |
| `regex.rs`, `regex/` | `re` |
| `random.rs`, `random.rspy` | the generator of Python in Rust, distributions in the language |
| `crypto.rs`, `secrets.rspy`, `uuid.rspy` | `hashlib`, `hmac`, `secrets`, `uuid` |
| `stop.rs` | signals that stop the server |
| `logging.rspy`, `logging.rs` | `logging`: settings and loggers in the language, writing and `%` formats in Rust |
| `postgres.rs`, `postgres/` | Postgres: calls and transactions, the pool and TLS, conversion of types |
| `shape.rs` | decoded JSON and rows into data classes and other declared types |
| `testing.rs` | finds and runs the tests of a file |
| `sewn.rs`, `sewn.rspy` | SewnAPI: signatures of handlers, JSON Schema, routing, OpenAPI |
| `web.rspy`, `dataclasses.rspy`, `testing.rspy` | modules written in the language itself |

- A `Value` is sixteen bytes. An instruction is eight.
- A call reuses the registers that already hold its arguments, so arguments are not copied.
- A fiber is one call stack. Frames live on the heap, so recursion raises `RecursionError` instead of crashing.
- Attribute names are interned. Every use of a name remembers the class it saw last.
- A `Native` describes a function written in Rust: name, parameters, and implementation. Builtins, methods, and modules all use it.

### Three layers

`quick.rs` runs a function until it meets something rare. It is small on purpose: the whole state of the loop then fits into processor registers. An instruction that only touches registers but has uncommon operands goes to `step.rs`, and the fast lane continues. A rare call, `await`, or an exception handler goes to `interp.rs`, which runs that one instruction and returns to the fast lane.

- An instruction leaves the fast lane before it changes anything, so the next layer runs it from the start.
- A number is written straight into its register. A `Value` that is first assembled in memory and then copied makes the processor wait, and that costs more than the instruction itself. `put` and `place!` in `interp.rs` exist for this.
- Text of up to 24 bytes is stored inside the string object, without a second allocation. A string remembers its hash.

### Integer functions

`unboxed.rs` analyzes a function on its first call. If every register provably holds an integer and nothing has a side effect, the function runs on `i64` registers. When a result does not fit 64 bits, or anything else is unexpected, the call starts again in the fast lane. That is safe because there were no side effects.

## Concurrency

Interpreters never share objects, so there is no GIL.

- `task.run`, `task.map`, and `task.together` run functions in other threads. `wire.rs` copies the function, the globals and classes it uses, and its arguments.
- `http.serve` starts one interpreter and one event loop (`tokio` and `hyper`) for each worker thread. A request is a fiber. `await` parks the fiber, and the worker continues with another request.
- `time.sleep`, `http` requests, and `task.run` can be awaited. Outside `async def` they simply block.

## Adding a native function

Add an entry to a `natives!` table. A new builtin also needs its name in `rsl_types::BUILTINS`; a test checks that both lists agree. Methods of builtin types and names such as `datetime.now` are listed for the checker in `rsl_types` (`ty.rs`, `native.rs`), and tests compare these lists as well.
