# Language reference

RslPython is a Python-like educational language. Files use the `.rspy` extension.

## Bindings

```python
x = 1          # dynamic
n: int = 1     # strict int
```

Unannotated names may change type. Annotated names keep the declared type for their lifetime.

`const` creates a binding that cannot be reassigned:

```python
const PI = 3
const NAME: str = "RslPython"
```

## Types

Supported type names: `int`, `float`, `str`, `bool`, `None`, `list`, `dict`, and class names.

`list` means a list of unknown values. `dict` means a dict of unknown keys and values. A class name means an instance of that class.

Unannotated names have type `Any`. A typed name may receive an `Any` value, and the runtime then checks that value once at the boundary. Two different concrete types, such as `int` and `str`, are a static error.

```python
x = 1          # Any
n: int = 1     # proven int
n = n + 1      # no runtime cast
n = x          # one runtime cast
n = "hi"       # static error
```

`-> T` on a function is a strict return contract.

```python
def add(a: int, b: int) -> int:
    return a + b
```

A call with proven argument types needs no extra cast. A call that passes `Any` checks the annotated parameter once. JSON, HTTP payloads, container indexes, untyped attributes, and `except as err` produce `Any`.

## Literals

- integers: `0`, `42`
- floats: `1.5`
- strings: `"hello"`
- booleans: `True`, `False`
- none: `None`
- lists: `[1, 2, 3]`
- dicts: `{"a": 1}`

## Operators

- arithmetic: `+ - * / // %`
- comparison: `== != < <= > >=`
- membership: `in`
- boolean: `and or not`
- unary: `+ -`

## Control flow

```python
if n > 0:
    print(n)
elif n == 0:
    print(0)
else:
    print(-n)

while n > 0:
    n = n - 1

for i in range(3):
    if i == 1:
        continue
    print(i)
```

Blocks use indentation. `pass` is a no-op. `break` and `continue` work in loops.

## Exceptions

```python
try:
    raise ValueError("bad input")
except ValueError as err:
    print(err)
finally:
    print("done")
```

Builtin exception types: `Exception`, `TypeError`, `ValueError`, `NameError`, `RuntimeError`, `ImportError`, `ZeroDivisionError`, `IndexError`.

Runtime failures are catchable. An uncaught exception stops the program.

## Modules

```python
import math
from math import sqrt

print(math.pi)
print(sqrt(9))
```

User modules are `.rspy` files. `import greet` looks for `greet.rspy` next to the running file, in the current directory, and on `RSLPYTHONPATH`.

## HTTP

`http` is the API client. A `Client` keeps default headers, a timeout, a base URL, cookies, and a connection pool.

```python
import http

client = http.Client("https://api.example.com")
client.header("Accept", "application/json")
client.timeout(10)

res = client.get("/users", {"page": 1})
print(res.status)
print(res.ok)
print(res.json())

created = client.post("/users", {"name": "Ada"})
created.raise_for_status()
```

A request can also be built explicitly:

```python
req = http.Request("PUT", "/users/1")
req.query("notify", True)
req.header("X-Trace", "1")
req.json({"name": "Ada"})
res = client.send(req)
```

`http.get` and `http.post` are one-shot helpers. `http.encode` and `http.decode` convert between values and JSON text. Failures raise `HttpError`. Only `http` and `https` URLs are allowed.

`client.get()` waits in the current worker. A batch uses the process HTTP pool, capped at 8 requests unless `RSLPYTHON_HTTP_POOL` says otherwise:

```python
pages = client.all(["/users/1", "/users/2", "/users/3"])
print(pages[0].status)
```

A local server takes an `async def` handler. The request is a dict with `method`, `path`, `headers`, and `body`. The handler returns a string or a dict with `status` and `body`.

```python
import http

async def handle(req):
    client = http.Client("https://api.example.com")
    user = await client.get("/users/1")
    pages = await client.all(["/a", "/b"])
    return {"status": 200, "body": user.text}

http.serve(handle, 8080)
```

`await` is allowed only inside `async def`. It waits for `client.get`, `client.post`, `client.send`, or `client.all` and lets the worker run another ready request. A plain script keeps ordinary blocking `http.get()`.

## Workers

`task` runs explicit parallel work. Each worker has its own memory. Arguments and results are copied. `int`, `float`, `str`, `bool`, `None`, lists, and dicts of those values can cross the boundary. Class instances, modules, HTTP clients, and functions cannot.

```python
import task

def work(n: int) -> int:
    return n + 1

print(task.run(work, 41))
print(task.map(work, [1, 2, 3, 4]))
print(task.together(work, work))
```

`task.run` waits for one task. `task.map` and `task.together` start the work before waiting and return results in order. A program that never calls `task`, `client.all`, `http.serve`, or `await` stays on one thread.

## Functions

```python
def fact(n: int) -> int:
    if n <= 1:
        return 1
    return n * fact(n - 1)
```

## Classes

```python
class Point:
    def __init__(self, x: int, y: int):
        self.x = x
        self.y = y

    def sum(self) -> int:
        return self.x + self.y

class NamedPoint(Point):
    def __init__(self, x: int, y: int, name: str):
        super().__init__(x, y)
        self.name = name
```

Supported OOP features:

- classes and single or multiple bases
- instance attributes
- methods with `self`
- `__init__`
- inheritance and method override
- `super().method(...)`
- `isinstance(obj, Class)`

## Builtins

- `print(...)`
- `len(value)`
- `range(...)`
- `type(value)`
- `isinstance(value, class_or_name)`
- `str(value)`
- `int(value)`
- `super()`

## Lists and dicts

```python
xs = [1, 2]
xs.append(3)
xs[0] = 9

user = {"name": "Ada"}
user["ok"] = True
print(user.get("name"))
print(user.keys())
```

Dict methods: `keys`, `values`, `items`, `get`, `pop`, `update`, `clear`.

## Comments

`#` starts a comment that runs to the end of the line.
