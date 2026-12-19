# Language reference

RslPython looks and behaves like Python, with enforced annotations. Files use the `.rspy` extension. This page lists what differs from Python and what is supported.

## Bindings and types

```python
x = 1          # dynamic
n: int = 1     # strict: n stays an int
const LIMIT = 10
```

Type names: `int`, `float`, `str`, `bool`, `None`, `list`, `tuple`, `dict`, `set`, and class names, including imported ones. `list` means a list of unknown values.

An annotation holds for the lifetime of the name. Two different concrete types are a static error. A value of unknown type is checked once, when it enters a typed name.

```python
n = n + 1      # proven, no check
n = x          # one runtime check
n = "hi"       # static error
```

Annotated parameters are checked on every call, and `-> T` when the function returns, also when it ends without `return`. A subclass fits where its base is expected. `int` does not fit `float`.

```python
def add(a: int, b: int = 0) -> int:
    return a + b
```

A default must fit its annotation, so `a: int = None` is an error.

`const` names cannot be assigned again, also not through `global`.

## Syntax

Supported as in Python:

- literals with `_`, hex, octal, binary, and exponents; raw and triple-quoted strings; f-strings with `!r` and format specifications
- `+ - * / // % **`, `& | ^ ~ << >>`, all augmented assignments, chained comparisons, `in`, `is`, `and`, `or`, `not`
- `a if c else b`, `lambda`, comprehensions, slices, unpacking
- `if`, `while`, `for`, `break`, `continue`, `pass`, `del` of items and attributes, `assert`
- `try` / `except` / `else` / `finally`, `raise`, `with`
- functions with defaults, `*args`, keyword-only parameters, `**kwargs`, decorators, closures, `global`, `nonlocal`
- classes with several bases, class attributes, `super()`, `property`, `staticmethod`, `classmethod`

Not supported yet: `yield`, `match`, `:=`, `*` in assignments, `else` after loops, `async for`, `async with`, complex numbers, `bytes`, `%` formatting of strings.

`(x for x in xs)` is accepted and builds a list at once.

## Classes

Operator methods: `__add__` and the other arithmetic ones with their reflected forms, `__eq__`, `__ne__`, `__lt__`, `__le__`, `__gt__`, `__ge__`, `__neg__`, `__len__`, `__bool__`, `__contains__`, `__getitem__`, `__setitem__`, `__delitem__`, `__iter__`, `__next__`, `__call__`, `__str__`, `__repr__`, `__format__`, `__getattr__`, `__enter__`, `__exit__`.

An instance with `__eq__` cannot be a dict key.

## Builtins

`abs all any bool callable chr classmethod dict divmod enumerate filter float getattr hasattr hash id input int isinstance issubclass iter len list map max min next object ord pow print property range repr reversed round set setattr sorted staticmethod str sum super tuple type zip`

`dict.keys()`, `values()`, and `items()` return lists.

## Exceptions

`BaseException`, `Exception`, `ArithmeticError`, `ZeroDivisionError`, `OverflowError`, `AssertionError`, `AttributeError`, `ImportError`, `LookupError`, `IndexError`, `KeyError`, `NameError`, `UnboundLocalError`, `OSError`, `HttpError`, `TimeoutError`, `RuntimeError`, `RecursionError`, `NotImplementedError`, `StopIteration`, `TypeError`, `ValueError`.

## Modules

`import greet` looks for `greet.rspy` next to the program, then in the current directory and in `RSLPYTHONPATH`.

| Module | Content |
| --- | --- |
| `math` | `pi e tau inf nan`, `sqrt floor ceil trunc exp log log2 log10 sin cos tan asin acos atan atan2 hypot gcd fabs degrees radians isnan isinf` |
| `json` | `dumps(value, indent=None)`, `loads(text)`; text keeps non-ASCII letters |
| `time` | `time()`, `perf_counter()`, `sleep(seconds)` |
| `os` | `getenv(name, default=None)` |
| `fs` | `read(path)`, `write(path, text)`, `exists(path)` |
| `http` | client and `serve` |
| `web` | routing |
| `task` | parallel work |

## Web services

```python
import web

app = web.App()

@app.get("/users/{id}")
async def get_user(req):
    user_id = int(req["params"]["id"])
    if user_id == 0:
        raise web.HttpException(404, "no such user")
    return {"id": user_id}

@app.post("/users")
async def create(req):
    return {"status": 201, "body": req["json"], "headers": {"X-Trace": "1"}}

app.run(8080, host="127.0.0.1", workers=4)
```

`req` is a dict with `method`, `path`, `query`, `headers` (lowercase names), `body`, `params`, and `json` when the request has a JSON body. A handler returns a string, a list or dict (sent as JSON), or a dict with `status`, `body`, and `headers`.

`http.serve(handler, port, host, workers)` is the same server without routing. The number of workers defaults to the number of CPUs, or `RSLPYTHON_WORKERS`.

- Every worker has its own copy of the global variables. Keep shared state in a database.
- A request body may have 8 MB. A client has 15 seconds to send it.
- The server speaks plain HTTP/1.1. Put it behind a proxy for TLS.

## Waiting

`await` is allowed inside `async def`. It waits for `time.sleep`, `http` requests, and `task.run`, while the worker handles other requests. The same calls block outside `async def`.

Calling an `async def` function runs it immediately; `await` in front of such a call changes nothing.

## HTTP client

```python
import http

client = http.Client("https://api.example.com")
client.header("Accept", "application/json")
client.timeout(10)
res = client.get("/users", {"page": 1})
print(res.status, res.ok, res.json())
client.post("/users", {"name": "Ada"}).raise_for_status()
pages = client.all(["/users/1", "/users/2"])
```

A client keeps connections and cookies, also between awaited calls. `http.Request` builds a request step by step, `http.get` and `http.post` are shortcuts, `http.encode` and `http.decode` convert JSON. Network failures raise `HttpError`. `client.all` runs 8 requests at a time, or `RSLPYTHON_HTTP_POOL`.

## Workers

```python
import task

def work(n):
    return n + 1

print(task.run(work, 41))
print(task.map(work, [1, 2, 3, 4]))
print(task.together(lambda: 1, lambda: 2))
```

A worker receives copies of the function, everything it uses, and its arguments. Arguments and results must be plain data: numbers, strings, and containers of them.
