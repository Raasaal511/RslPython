# Architecture

RslPython is a Cargo workspace. Each compiler stage is a crate.

```text
source
  -> rsl_lexer
  -> rsl_parser / rsl_ast
  -> rsl_types
  -> rsl_compiler / rsl_bytecode
  -> rsl_vm
```

`rsl_diagnostics` is shared by every stage.

## Crates

| Crate | Role |
| --- | --- |
| `rsl_diagnostics` | spans, error codes, ariadne rendering |
| `rsl_lexer` | tokens, comments, indentation |
| `rsl_ast` | spanned syntax tree |
| `rsl_parser` | recursive descent + Pratt expressions |
| `rsl_types` | annotation checking |
| `rsl_bytecode` | opcodes, chunks, disassembler |
| `rsl_compiler` | AST to bytecode |
| `rsl_vm` | stack VM and builtins |
| `rslpython` | CLI and pipeline |

## Pipeline

1. Lex source into tokens, including `INDENT` / `DEDENT`.
2. Parse tokens into a spanned AST.
3. Check annotations and emit a typed module with expression types and cast sites.
4. Compile the typed module to bytecode, inserting `CAST` only at dynamic-to-typed boundaries.
5. Execute the module on the VM.

## Memory and concurrency

Values are owned by one VM. A GIL is unnecessary because there is no shared heap. Explicit workers each get their own VM and copy values across the boundary. See ADR 0006.

Proven `int` code can run on an unboxed path: locals stay `i64`, and recursive integer functions do not box each step. `task.run`, `task.map`, and `task.together` start worker VMs. `client.all` sends prepared request data to a capped HTTP pool. `http.serve` gives each request its own VM. `await` parks only that request, so the worker can continue another ready handler.

The REPL keeps one VM session, so names, functions, and classes survive across inputs. Imported `.rspy` modules run in that same VM and export their public globals.

## CLI

- `rslpython`
- `rslpython <file>`
- `rslpython -c "..."`
- `rslpython --check <file>`
- `rslpython --disasm <file>`
