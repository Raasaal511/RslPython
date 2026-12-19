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
- annotated code is checked by `rslpython --check` and again at runtime

The main target is backend code: an HTTP server, `async` handlers, JSON, and parallel workers are part of the runtime.

Speed is measured against CPython on the same files, see [`benches/`](benches/README.md). Functions that only use integers run two to four times faster. Dynamic code is about as fast as CPython.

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

- integers of any size, floats, strings, f-strings, lists, tuples, dicts, sets, slices
- functions with defaults, keyword arguments, `*args`, `**kwargs`, closures, decorators, `lambda`
- classes with multiple inheritance, `super()`, `property`, and operator methods
- comprehensions, unpacking, chained comparisons, conditional expressions
- `try` / `except` / `else` / `finally`, custom exceptions, `with`, `assert`
- strict annotations and `const`
- modules: `math`, `json`, `time`, `os`, `fs`, `http`, `task`, `web`, and your own files

A web service:

```python
import web

app = web.App()

@app.get("/users/{id}")
async def get_user(req):
    return {"id": int(req["params"]["id"])}

app.run(8080)
```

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
  -> register bytecode
  -> VM: general loop, or plain integers when a function is proven to need nothing else
```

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

- `list[int]` and other element types, `str | None`
- generators (`yield`)
- database access (Postgres), logging, TLS
- native code for fully typed functions
- `gpu` module on top of `wgpu`

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
python3 scripts/compat.py   # same behavior as CPython
python3 benches/run.py       # speed
```

Snapshot tests use `insta`:

```bash
cargo insta test
cargo insta review
```

## Current limits

- CPython packages and the C API are not available, and most of the standard library is missing.
- There are no generators; `(x for x in xs)` builds a list at once.
- Objects that refer to each other in a cycle are not freed.
- Global variables of a server live in each worker separately.

## License

MIT
