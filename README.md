# RslPython

[![CI](https://github.com/Raasaal511/RslPython/actions/workflows/ci.yml/badge.svg)](https://github.com/Raasaal511/RslPython/actions/workflows/ci.yml)
[![Version](https://img.shields.io/badge/version-0.3.0-blue)](CHANGELOG.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

**English** | [Русский](README.ru.md)

**RslPython** is a language with Python syntax where type annotations are enforced, and where an HTTP server, `async`, and parallel workers are built in. The interpreter is written in Rust and does not depend on CPython.

```python
import web

app = web.App()

@app.get("/hello/{name}")
async def hello(req):
    return {"message": f"Hello, {req['params']['name']}!"}

app.run(8080)
```

That is the whole program: no packages, no virtual environment, no separate server.

> **Version 0.3.0.** RslPython is made for HTTP APIs, internal services, and command-line tools. Every change is tested on Linux, macOS, and Windows, and its behavior is compared with CPython. Until version 1.0, releases may contain incompatible changes, and the [changelog](CHANGELOG.md) marks each of them. Read the [limits](#limits) before you use it in production.

## Contents

- [Problems it solves](#problems-it-solves)
- [What it is for](#what-it-is-for)
- [Install](#install)
- [First steps](#first-steps)
- [Examples](#examples)
- [Dynamic and strict typing](#dynamic-and-strict-typing)
- [Speed](#speed)
- [How it works](#how-it-works)
- [Limits](#limits)
- [Roadmap](#roadmap)
- [Development](#development)

## Problems it solves

| Problem in Python | In RslPython |
| --- | --- |
| Annotations are only hints: `n: int = "text"` runs | Annotations are enforced. The error appears before the program starts, or when a wrong value enters a typed name |
| Type checking needs a separate tool, which does not see data from JSON | Checking is built in: `rslpython --check` before the run, and a check of incoming data during it |
| An API needs a framework, an ASGI server, and an environment | `import web`: server, routing, and JSON are inside one executable |
| In the usual CPython build, threads do not speed up computation because of the GIL | `task.map` uses every core. Each worker has its own memory, so no GIL is needed |
| Number loops in pure Python are slow | Functions on integers run 2 to 4 times faster than in CPython, with no changes to the code |

## What it is for

- HTTP APIs and small services that return JSON and call other services
- scripts that have to check their input
- computation on several cores
- learning how languages work: the lexer, parser, type checker, bytecode, and virtual machine are small separate crates

It is **not** a fit yet when you need PyPI libraries (Django, NumPy, SQLAlchemy), a database other than Postgres, or years of proven stability. Use CPython there.

## Install

### Windows

Open PowerShell and run:

```powershell
irm https://raw.githubusercontent.com/Raasaal511/RslPython/main/scripts/install.ps1 | iex
```

The script downloads `rslpython.exe` to `%LOCALAPPDATA%\Programs\rslpython` and adds this folder to the `PATH` of your user. Administrator rights are not needed. Open a new terminal, and the `rslpython` command works.

### macOS and Linux

```bash
curl -fsSL https://raw.githubusercontent.com/Raasaal511/RslPython/main/scripts/install.sh | bash
```

The script downloads an executable to `~/.local/bin/rslpython`. When there is none for your system, it builds the project with Cargo. If the command is not found, add the folder to `PATH`:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

### Executable

You can also download the file by hand from [Releases](https://github.com/Raasaal511/RslPython/releases):

| System | File |
| --- | --- |
| macOS, Apple Silicon | `rslpython-aarch64-apple-darwin` |
| macOS, Intel | `rslpython-x86_64-apple-darwin` |
| Linux, x86-64 | `rslpython-x86_64-unknown-linux-gnu` |
| Linux, ARM64 | `rslpython-aarch64-unknown-linux-gnu` |
| Windows, x86-64 | `rslpython-x86_64-pc-windows-msvc.exe` |

Checksums are next to them in `SHA256SUMS`. On Windows, rename the file to `rslpython.exe` and put it into a folder from `PATH`. On macOS and Linux:

```bash
mkdir -p ~/.local/bin
chmod +x rslpython-*
mv rslpython-* ~/.local/bin/rslpython
```

The files are not signed, so the system may warn about one that a browser downloaded. On macOS run `xattr -d com.apple.quarantine ~/.local/bin/rslpython`, on Windows run `Unblock-File rslpython.exe`.

### From source

You need [Rust](https://rustup.rs) and a C compiler (on Windows, Visual Studio Build Tools with the C++ component).

```bash
git clone https://github.com/Raasaal511/RslPython.git
cd RslPython
cargo install --path crates/rslpython --locked
```

### VS Code

The extension in [`editors/vscode`](editors/vscode) highlights `.rspy` files, shows type errors in the editor, and runs programs and tests. Its README explains how to build and install it.

### Check and uninstall

```bash
rslpython --version      # rslpython 0.3.0
rm ~/.local/bin/rslpython # uninstall on macOS and Linux
```

Uninstall on Windows:

```powershell
Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\rslpython"
```

## First steps

Create `hello.rspy`:

```python
name = "world"
print(f"Hello, {name}!")
```

```bash
rslpython hello.rspy
```

| Command | Purpose |
| --- | --- |
| `rslpython` | interactive prompt |
| `rslpython file.rspy` | run a program |
| `rslpython -c "print(2 ** 100)"` | run a string |
| `rslpython --check file.rspy` | check types without running; a directory works too |
| `rslpython test` | run the tests of a project |
| `rslpython --disasm file.rspy` | print bytecode |

## Examples

### Classes and types

```python
class Order:
    def __init__(self, name: str, price: float, count: int = 1):
        self.name = name
        self.price = price
        self.count = count

    def total(self) -> float:
        return self.price * self.count

orders = [Order("tea", 2.5, 4), Order("cup", 12.0)]
for order in orders:
    print(f"{order.name:<5} {order.total():>8.2f}")
print("sum:", sum(order.total() for order in orders))
```

```text
tea      10.00
cup      12.00
sum: 22.0
```

### Web service

```python
import time
import web

app = web.App()
users = {7: "Ada"}

@app.get("/users/{id}")
async def get_user(req):
    user_id = int(req["params"]["id"])
    if user_id not in users:
        raise web.HttpException(404, f"no user {user_id}")
    return {"id": user_id, "name": users[user_id]}

@app.post("/users")
async def create_user(req):
    body = req["json"]
    return {"status": 201, "body": {"name": body["name"].title()}}

@app.get("/slow")
async def slow(req):
    await time.sleep(1)  # other requests keep running
    return "done"

app.run(8080)
```

```bash
curl http://127.0.0.1:8080/users/7
# {"id":7,"name":"Ada"}
curl -X POST -H "Content-Type: application/json" -d '{"name": "rasul"}' http://127.0.0.1:8080/users
# {"name":"Rasul"}
```

### Project and tests

A directory is a package: `import app.users`, `from app.users import User`, and inside the package `from .db import connect`. Tests live in files named `test_*.rspy`:

```python
from app.prices import total
from testing import raises

def test_total():
    prices = [1, 2]
    assert total(prices) == 4

def test_wrong_type():
    with raises(TypeError):
        total(5)
```

`rslpython test` finds them and shows the values under a failed `assert`: `total(prices) is 3`. Exit code 1 stops a CI build.

### Computation on every core

```python
import task

def count_primes(limit: int) -> int:
    found = 0
    for n in range(2, limit):
        prime = True
        i = 2
        while i * i <= n:
            if n % i == 0:
                prime = False
                break
            i += 1
        if prime:
            found += 1
    return found

# Work is spread over the cores, and results keep their order.
print(task.map(count_primes, [50000, 60000, 70000, 80000]))
```

```text
[5133, 6057, 6935, 7837]
```

### Postgres

```python
import os
import postgres
from dataclasses import dataclass

@dataclass
class User:
    id: int
    email: str

db = postgres.Pool(os.getenv("DATABASE_URL"), size=10)

@app.get("/users/{id}")
async def get_user(req):
    sql = "select id, email from users where id = $1"
    return await db.one(sql, [int(req["params"]["id"])], User)

@app.post("/pay")
async def pay(req):
    async with db.transaction() as tx:  # an exception undoes everything
        await tx.execute("update accounts set sum = sum - $1 where id = $2", [5, 1])
        await tx.execute("update accounts set sum = sum + $1 where id = $2", [5, 2])
    return "paid"
```

The driver is built in. All workers take connections from one pool, and `await` does not hold up other requests. Rows are read straight into a class, with a check of their types. A complete service is in [`examples/postgres.rspy`](examples/postgres.rspy).

### HTTP client

```python
import http

client = http.Client("https://api.example.com")
client.timeout(10)

res = client.get("/users", {"page": 1})
res.raise_for_status()
print(res.json())

pages = client.all(["/users/1", "/users/2", "/users/3"])  # sent in parallel
```

More examples are in [`examples/`](examples), and the [language reference](docs/language.md) covers the rest.

## Dynamic and strict typing

RslPython has two modes in one syntax. Neither a file nor a setting selects the mode, but **each name** does: with an annotation it is strict, without one it is dynamic.

### Dynamic

Without annotations everything works as in Python. A name may change its type:

```python
x = 1
x = "now a string"
x = [1, 2, 3]
```

This suits quick scripts and data whose shape is not known in advance.

### Strict

An annotation is a contract for the whole life of the name:

```python
n: int = 1
n = n + 1      # fine
n = "text"     # an error before the program starts
```

The contract covers variables, parameters, and results:

```python
def price_with_tax(price: float, rate: float) -> float:
    return price * (1 + rate)

print("start")
price_with_tax("100", 0.2)
```

```text
[E0203] Error: argument 1 of `price_with_tax` expects `float`, found `str`
   ╭─[ static.rspy:5:16 ]
   │
 5 │ price_with_tax("100", 0.2)
   │                ──┬──
   │                  ╰──── argument 1 of `price_with_tax` expects `float`, found `str`
───╯
```

`start` was not printed: the error was found before the program ran.

### Where the modes meet

The most annoying errors arrive with data: from JSON, a request, or a file. Its type is unknown before the run, so a value is checked once, when it enters the strict part:

```python
import json

def age_next_year(age: int) -> int:
    return age + 1

user = json.loads('{"name": "Ada", "age": "36"}')
print(age_next_year(user["age"]))
```

The age arrived as a string. Python would fail inside the function at `age + 1`, and in a longer program much further from the cause. RslPython stops at the border:

```text
[E0306] Error: expected `int`, found `str`
   ╭─[ user.rspy:7:7 ]
   │
 7 │ print(age_next_year(user["age"]))
   │       ─────────────┬────────────
   │                    ╰────────────── expected `int`, found `str`
───╯
```

It is an ordinary `TypeError`, so `except` can catch it.

### JSON straight into a class

```python
import json
from dataclasses import dataclass

@dataclass
class Item:
    title: str
    price: int

@dataclass
class Order:
    id: int
    items: list[Item]
    note: str | None = None

order = json.loads('{"id": 7, "items": [{"title": "tea", "price": 3}]}', Order)
print(order.items[0].title)

try:
    json.loads('{"id": 8, "items": [{"title": "tea", "price": "3"}]}', Order)
except ValueError as error:
    print(error)
```

```text
tea
items[0].price: expected `int`, found `str`
```

The HTTP client takes a class too, `res.json(Order)`, and a type such as `list[Order]` works in place of a class. A `web` handler may return an object of a data class, which is sent as JSON.

### When things are checked

| Situation | When the error appears |
| --- | --- |
| `n: int = "text"` | before the run |
| the call `f("text")` for `f(n: int)` | before the run |
| an unknown field or method, a missing or extra argument, also for classes from other files of the project | before the run |
| a dynamic value enters a typed name or parameter | during the run, on entry |
| a function with `-> int` returns something else | before the run when the type is known, otherwise on return |
| a function with `-> int` ends without `return` | on return |
| a variable receives a value whose type is already proven | no check is needed, and none runs |
| code without annotations | as in Python |

Available types: `int`, `float`, `str`, `bool`, `None`, `list`, `tuple`, `dict`, `set`, and classes, also with element types such as `list[int]` and `dict[str, int]`, and with alternatives such as `str | None`. A subclass fits where its base class is expected. A value that may be `None` has to be checked before it is used.

`const` forbids another assignment:

```python
const LIMIT = 100
LIMIT = 200    # an error before the run
```

### Where to start

Write without annotations while you look for a solution. Once the shape of the data is clear, add types at the borders: parameters, results, fields from JSON. The rest does not need to change.

## Speed

The same file runs in CPython 3.12 and in RslPython, and the results have to match. Times include the start of the interpreter: about 2 ms for RslPython and 12 ms for CPython.

| Test | CPython | RslPython | Speedup |
| --- | ---: | ---: | ---: |
| loop with addition | 118.2 ms | 11.1 ms | **10.7×** |
| floats | 62.4 ms | 7.9 ms | **7.9×** |
| function calls | 40.1 ms | 8.5 ms | **4.7×** |
| dicts | 35.7 ms | 9.2 ms | **3.9×** |
| prime search | 48.4 ms | 12.4 ms | **3.9×** |
| lists | 37.3 ms | 11.3 ms | **3.3×** |
| recursion, `fib(28)` | 34.0 ms | 11.0 ms | **3.1×** |
| class methods | 37.4 ms | 12.7 ms | **2.9×** |
| strings | 39.5 ms | 14.8 ms | **2.7×** |

Measured on an Apple M4 under macOS. The ratio depends on the processor and the CPython version, and is usually lower on older server processors, so run [`benches/`](benches/README.md) on yours.

A small JSON response, 32 connections, 2 workers each:

| Server | Requests per second | 99% of responses within |
| --- | ---: | ---: |
| RslPython `web` | **45,000** | 2.2 ms |
| FastAPI + uvicorn (uvloop) | 14,000 | 6.3 ms |

A real service spends most of its time on the database and the network, so the difference will be smaller.

Measured on 2 cores of an Intel Xeon at 2.1 GHz under Linux. The load generator ran on the same machine, and runs vary noticeably. Try it on yours with the commands in [`benches/`](benches/README.md).

## How it works

```text
source → lexer → parser → type checker → register bytecode → virtual machine
```

- The type checker marks which values are proven. Variables of a proven type are not checked again during the run.
- A function that only uses integers and changes nothing outside runs on plain 64-bit registers. When a number stops fitting, the call starts again in the general mode, so the result is always exact.
- Interpreters do not share memory. Workers receive copies of data, and there is no GIL.
- The server is built on `tokio` and `hyper`. `await` pauses one request while the worker handles others.
- Behavior is compared with CPython: Python itself wrote the expected results in [`tests/compat`](tests/compat).

Details: [architecture](docs/architecture.md), [decisions](docs/adr), [error codes](docs/errors.md).

## Limits

- PyPI packages and C extensions do not work, and the standard library is small: `math`, `json`, `re`, `dataclasses`, `datetime`, `zoneinfo`, `time`, `random`, `secrets`, `hashlib`, `hmac`, `uuid`, `base64`, `sys`, `os`, `fs`, `dotenv`, `http`, `web`, `postgres`, `logging`, `task`, `testing`.
- There is no `yield`, `match`, or `:=`.
- Postgres is the only supported database. There is no `decimal` yet, so `numeric` arrives as a string.
- The server speaks HTTP/1.1 without TLS. Put nginx or Caddy in front of it for HTTPS.
- Every server worker has its own copy of global variables. Keep shared state outside the process, for example in Postgres.
- Objects that refer to each other in a cycle are not freed.

## Roadmap

The order and the reasons are in [docs/roadmap.md](docs/roadmap.md) (in Russian).

- [x] Postgres
- [x] `list[int]`, `str | None`
- [x] checked class fields and data classes
- [x] JSON straight into a class
- [x] packages and `rslpython test`
- [x] `bytes`, dates, and time zones
- [x] logging, and a server that stops without losing requests
- [x] files, `sys.argv`, `.env`, `re`, `random`, `hashlib`, `uuid`
- [ ] generators (`yield`)
- [ ] TLS
- [ ] native code for typed functions
- [ ] a `gpu` module

While the version starts with zero (`0.x`), an update may change the language. The [changelog](CHANGELOG.md) marks such changes with an exclamation mark.

## Development

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p rslpython
python3 scripts/compat.py    # same behavior as CPython
python3 benches/run.py       # speed
```

Found a bug? [Open an issue](https://github.com/Raasaal511/RslPython/issues) with a program that shows it. See [CONTRIBUTING.md](CONTRIBUTING.md) for the rules of changes.

## License

[MIT](LICENSE)
