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
2. Check annotations. The result is a typed module: expression types and the places where a value is not proven.
3. Compile to register bytecode. `Cast` appears only where an unproven value enters a typed name.
4. Link: global names become slots. Linked code is immutable and shared between threads.
5. Run.

## The VM

`crates/rsl_vm/src`:

| File | Content |
| --- | --- |
| `interp.rs` | linking, the instruction loop, calls, exception handling |
| `unboxed.rs` | integer-only functions on plain `i64` registers |
| `value.rs` | values, classes, functions |
| `ops.rs` | operators, attributes, indexing, iteration, text conversion |
| `number.rs`, `format.rs`, `dict.rs` | arithmetic, formatting, the hash map |
| `builtins.rs`, `methods.rs`, `modules.rs` | native functions, `import` |
| `wire.rs` | copies of values and code for other interpreters |
| `task.rs`, `serve.rs`, `http.rs`, `json.rs` | workers, server, client, JSON |
| `web.rspy` | routing, written in the language itself |

- A `Value` is sixteen bytes. An instruction is eight.
- A call reuses the registers that already hold its arguments, so arguments are not copied.
- A fiber is one call stack. Frames live on the heap, so recursion raises `RecursionError` instead of crashing.
- Attribute names are interned. Every use of a name remembers the class it saw last.
- A `Native` describes a function written in Rust: name, parameters, and implementation. Builtins, methods, and modules all use it.

### Integer functions

`unboxed.rs` analyzes a function on its first call. If every register provably holds an integer and nothing has a side effect, the function runs on `i64` registers. When a result does not fit 64 bits, or anything else is unexpected, the call starts again in the general loop. That is safe because there were no side effects.

## Concurrency

Interpreters never share objects, so there is no GIL.

- `task.run`, `task.map`, and `task.together` run functions in other threads. `wire.rs` copies the function, the globals and classes it uses, and its arguments.
- `http.serve` starts one interpreter and one event loop (`tokio` and `hyper`) for each worker thread. A request is a fiber. `await` parks the fiber, and the worker continues with another request.
- `time.sleep`, `http` requests, and `task.run` can be awaited. Outside `async def` they simply block.

## Adding a native function

Add an entry to a `natives!` table. A new builtin also needs its name in `rsl_types::BUILTINS`; a test checks that both lists agree.
