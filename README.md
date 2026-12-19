# RslPython

RslPython is an educational Python-like language and bytecode interpreter written in Rust.

It keeps ordinary Python-style dynamic bindings, and treats annotations as real runtime contracts:

```python
x = 1              # dynamic: the type may change
n: int = 1         # strict: n stays an int

def add(a: int, b: int) -> int:
    return a + b
```

The project is a teaching runtime, not a CPython replacement. The first release focuses on a readable pipeline, precise diagnostics, and a small but complete language slice.

## Why this exists

CPython annotations are documentation. RslPython makes them enforceable without inventing a new keyword. That gives the language two modes in one syntax:

- unannotated code stays flexible
- annotated code is checked by `rslpython check` and again by the VM

Ordinary single-thread benches are meant to be at least as fast as CPython 3.12. Typed versions of those benches are meant to be at least twice as fast. Parallel work is explicit and stays off unless the program asks for it.

## Install

The fastest path is the install script. It downloads a release binary when one exists, and otherwise builds from source with Cargo.

```bash
curl -fsSL https://raw.githubusercontent.com/Raasaal511/RslPython/main/scripts/install.sh | bash
```

The binary lands in `~/.local/bin/rslpython`. Put that directory on `PATH`, then run:

```bash
rslpython examples/hello.rspy
rslpython -c "print(1 + 2)"
rslpython
```

Other install options:

```bash
# from a clone
cargo install --path crates/rslpython

# from GitHub
cargo install --git https://github.com/Raasaal511/RslPython.git --locked rslpython
```

`RSLPYTHONPATH` adds extra module search directories, separated like `PATH`.

## Quick start

From a clone, without installing:

```bash
cargo run -p rslpython -- examples/hello.rspy
cargo run -p rslpython -- --check examples/typed_add.rspy
cargo run -p rslpython -- --disasm examples/typed_add.rspy
cargo run -p rslpython
```

## Language snapshot

```python
def fact(n: int) -> int:
    if n <= 1:
        return 1
    return n * fact(n - 1)

print(fact(6))

xs = [1, 2]
xs.append(3)
for item in xs:
    print(item)
```

Supported today:

- literals: `int`, `float`, `str`, `bool`, `None`, lists, dicts
- dynamic and annotated bindings
- arithmetic, comparisons, `in`, `and` / `or` / `not`
- `if` / `elif` / `else`, `while`, `for`, `break`, `continue`
- functions, recursion, `return`, `-> T`
- classes, inheritance, `self`, `__init__`, `super()`
- `const` bindings that cannot be reassigned
- `try` / `except` / `finally` / `raise`
- `import` and `from ... import ...`
- `http` client for API requests and JSON
- `print`, `len`, `range`, `type`, `isinstance`, `str`, `int`
- Python-style indentation and `#` comments

See [`docs/language.md`](docs/language.md) for the current reference.

## CLI

| Command | Purpose |
| --- | --- |
| `rslpython` | interactive prompt with persistent state |
| `rslpython <file>` | compile and execute |
| `rslpython -c "print(1)"` | execute a string |
| `rslpython --check <file>` | parse and type-check only |
| `rslpython --disasm <file>` | print bytecode |

Source files use the `.rspy` extension.

## Architecture

```text
source
  -> lexer
  -> parser / AST
  -> type checker
  -> bytecode compiler
  -> stack VM
```

Each stage is a crate:

| Crate | Role |
| --- | --- |
| `rsl_diagnostics` | spans and ariadne diagnostics |
| `rsl_lexer` | tokens and indentation |
| `rsl_ast` | spanned syntax tree |
| `rsl_parser` | recursive descent + Pratt expressions |
| `rsl_types` | annotation checker |
| `rsl_bytecode` | opcodes and disassembler |
| `rsl_compiler` | AST to bytecode |
| `rsl_vm` | execution |
| `rslpython` | CLI |

Details live in [`docs/architecture.md`](docs/architecture.md). Design decisions are recorded in [`docs/adr/`](docs/adr/).

## Type model

- No annotation: the name is dynamic.
- `name: T = value`: `T` is fixed for the lifetime of the name.
- A proven typed assignment needs no runtime cast.
- An `Any` value may flow into `T` through one runtime cast.
- Distinct concrete types are a static error.
- Annotated parameters and `-> T` are checked at the boundary when the value is not already proven.
- `rslpython check` reports static mismatches and still accepts programs that need a later cast.

```python
n: int = 1
n = 2        # ok
n = "hi"     # error
```

## Diagnostics

Errors include a stable code, source span, and caret display.

```text
error[E0204]: expected return type `int`, found `str`
```

The current code list is in [`docs/errors.md`](docs/errors.md).

## Roadmap

- isolated workers through `task.run`, `task.map`, and `task.together`
- `client.all`, `http.serve`, and `async def` / `await` for backend HTTP
- unboxed execution for proven integer code
- optional native backend if a later typed workload misses the 2x gate

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
```

Snapshot tests use `insta`:

```bash
cargo insta test
cargo insta review
```

## Current limits

This release does not run CPython packages, expose a C API, or include a full standard library. It is a complete educational interpreter for the language slice above.

## License

MIT
