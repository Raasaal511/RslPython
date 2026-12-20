# Language reference

RslPython looks and behaves like Python, with enforced annotations. Files use the `.rspy` extension. This page lists what differs from Python and what is supported.

## Bindings and types

```python
x = 1          # dynamic
n: int = 1     # strict: n stays an int
const LIMIT = 10
```

Type names: `int`, `float`, `str`, `bytes`, `bool`, `None`, `list`, `tuple`, `dict`, `set`, `Any`, and class names, including imported ones. The types of `datetime` work after an import: `from datetime import date`, or `import datetime` and `datetime.date`. `list` means a list of unknown values.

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

A default must fit its annotation, so `a: int = None` is an error. Write `a: int | None = None`.

### Element types

```python
names: list[str] = []
prices: dict[str, int] = {"tea": 3}
pair: tuple[int, str] = (1, "a")
points: tuple[int, ...] = (1, 2, 3)
unique: set[int] = {1, 2}
```

- `names.append(1)` and `prices["tea"] = "3"` are static errors. A value of unknown type is checked when it is put into a typed collection.
- A collection of unknown type is checked completely when it enters a typed name, and the message names the place: ``expected `dict[str, list[int]]`, found `str` at `["ann"][2]` ``.
- Code without annotations can still change a shared collection. An element is therefore checked again when it enters a typed name.
- A parameter such as `xs: list[int]` is checked on every call, about one millisecond for a million elements. Write `xs: list` for a small function that is called often with a large list.
- In a `for` loop over a typed collection, the checker knows the type of the loop variable.

### Values that may be missing

`str | None` accepts a string or `None`, and `int | str` accepts either type. A value that may be `None` has to be checked before it is used:

```python
def greet(name: str | None) -> str:
    if name is None:
        return "hi"
    return "hi " + name    # name is a str here
```

The checker understands `is None`, `is not None`, `== None`, `if name`, `not`, `and`, `or`, `a if c else b`, `assert`, `isinstance(name, str)`, early exits, and loops. A function that writes the name through `global` or `nonlocal` limits this to checks right before the use. `prices.get("tea")` has the type `int | None`; `prices.get("tea", 0)` is an `int`.

`const` names cannot be assigned again, also not through `global`.

## Syntax

Supported as in Python:

- literals with `_`, hex, octal, binary, and exponents; raw and triple-quoted strings; `bytes` such as `b"\x00a"`; f-strings with `!r` and format specifications
- `+ - * / // % **`, `& | ^ ~ << >>`, all augmented assignments, chained comparisons, `in`, `is`, `and`, `or`, `not`
- `a if c else b`, `lambda`, comprehensions, slices, unpacking, also `a, *rest = xs`, `[*a, *b]`, and `{**a, **b}`
- `if`, `while`, `for` with `else`, `break`, `continue`, `pass`, `del` of items and attributes, `assert`
- `try` / `except` / `else` / `finally`, `raise`, `with`, `async with`
- functions with defaults, `*args`, keyword-only parameters, `**kwargs`, decorators, closures, `global`, `nonlocal`
- classes with several bases, class attributes, `super()`, `property`, `staticmethod`, `classmethod`

Not supported yet: `yield`, `match`, `async for`, complex numbers.

`:=` is left out on purpose. Assign on the line before.

`(x for x in xs)` is accepted and builds a list at once.

## Classes

Operator methods: `__add__` and the other arithmetic ones with their reflected forms, `__eq__`, `__ne__`, `__lt__`, `__le__`, `__gt__`, `__ge__`, `__neg__`, `__len__`, `__bool__`, `__contains__`, `__getitem__`, `__setitem__`, `__delitem__`, `__iter__`, `__next__`, `__call__`, `__str__`, `__repr__`, `__format__`, `__getattr__`, `__enter__`, `__exit__`, `__aenter__`, `__aexit__`.

An instance with `__eq__` cannot be a dict key.

### Typed fields

`x: int` or `x: int = 1` in a class body, and `self.x: int = v` in a method, declare a field. Every write to it is checked, also through `setattr` and in subclasses. Fields without annotations accept any value.

### Unknown fields, methods, and arguments

These mistakes are found before the run:

```python
def show(user: User):
    user.nmae            # `User` object has no attribute `nmae`
    user.greet(1, 2)     # `User.greet` takes 1 positional argument, got 2
    user.name.uper()     # `str` object has no attribute `uper`
```

- A name without annotation is checked too while it holds an object made by a known class: `user = User("Ada")`.
- Classes and functions of other files are known after `from app.users import User`. Through a module, as in `users.User(...)`, they are checked only during the run.
- A field exists when the file, or a file of the project that it imports, assigns it, so `user.extra = 1` is allowed and creates one. Names given to `hasattr` and `setattr` count as well.
- A base class may use what its subclasses define. `--check` of a single file does not see subclasses in files that it does not import: check the directory, declare the field in the base class, or define the method there.
- Nothing is reported for classes with `__getattr__`, with an unknown base, or with a decorator other than `dataclass`, for classes of built-in modules, and when one file meets two classes with the same name. They are checked during the run.
- Code inside `try` with `except AttributeError` or `except TypeError`, and inside `with raises(...)`, may make the mistake on purpose.

### Data classes

```python
from dataclasses import dataclass, field

@dataclass(frozen=True)
class User:
    name: str
    tags: list[str] = field(default_factory=list)
```

`dataclass` writes `__init__`, `__repr__`, and `__eq__` as Python does, and field types are enforced. Options are `init`, `repr`, `eq`, `order`, and `frozen`. Writing to a frozen object raises `FrozenInstanceError`. Instances cannot be dict keys yet, not even frozen ones.

### JSON and classes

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

The second argument of `json.loads` is a data class or a type made of them: `list[Order]`, `dict[str, Order]`, `Order | None`. `res.json(Order)` of the HTTP client works the same way, and `json.dumps` and web handlers write data classes.

- Data that does not fit raises `ValueError`, which names the place: ``items[0].price: expected `int`, found `str` ``. Errors raised by `__post_init__` pass through unchanged.
- A field without a default must be present. Unknown keys are ignored.
- An integer fits a `float` field and becomes a float. Nothing else is converted: `"3"` is not an `int`.
- `datetime`, `date`, and `time` are read from text such as `"2024-05-01T12:30:00Z"`, `"2024-05-01"`, and `"12:30:00"`. A `datetime` needs both the date and the time.
- `tuple` and `set` are read from arrays, and the keys of `dict[int, T]` from strings.
- In a union the first member that fits wins.
- Classes that fields name must be at the top level of a module.
- Python has no second argument here, so such a program runs only in RslPython.

## Builtins

`abs all any ascii bin bool bytes callable chr classmethod dict divmod enumerate exit filter float format getattr hasattr hash hex id input int isinstance issubclass iter len list map max min next object oct open ord pow print property quit range repr reversed round set setattr sorted staticmethod str sum super tuple type zip`

`dict.keys()`, `values()`, and `items()` return lists.

## Exceptions

`BaseException`, `SystemExit`, `Exception`, `ArithmeticError`, `ZeroDivisionError`, `OverflowError`, `AssertionError`, `AttributeError`, `FrozenInstanceError`, `ImportError`, `LookupError`, `IndexError`, `KeyError`, `NameError`, `UnboundLocalError`, `OSError`, `FileExistsError`, `FileNotFoundError`, `IsADirectoryError`, `NotADirectoryError`, `PermissionError`, `HttpError`, `PostgresError`, `TimeoutError`, `RuntimeError`, `RecursionError`, `NotImplementedError`, `StopIteration`, `TypeError`, `ValueError`, `PatternError`, `UnicodeError`, `UnicodeDecodeError`, `UnicodeEncodeError`.

## Modules

`import greet` looks for `greet.rspy` in `RSLPYTHONPATH`, next to the program, and in the current directory.

A directory is a package. `import app.users` runs `app/__init__.rspy` if there is one, then `app/users.rspy`, and binds `app`. `import app.users as users` binds the module itself. Inside a package `from . import users`, `from .db import connect`, and `from ..config import settings` work too. `from app import *` is not supported.

`__name__` is `"__main__"` in the program and the full name in a module.

| Module | Content |
| --- | --- |
| `math` | `pi e tau inf nan`, `sqrt floor ceil trunc exp log log2 log10 sin cos tan asin acos atan atan2 hypot gcd fabs degrees radians isnan isinf` |
| `json` | `dumps(value, indent=None)`, `loads(data, type=None)` of `str` or `bytes`; text keeps non-ASCII letters |
| `datetime` | `datetime date time timedelta timezone UTC` |
| `zoneinfo` | `ZoneInfo(key)` |
| `base64` | `b64encode b64decode urlsafe_b64encode urlsafe_b64decode` |
| `dataclasses` | `dataclass field fields asdict replace is_dataclass` |
| `time` | `time()`, `perf_counter()`, `sleep(seconds)` |
| `sys` | `argv exit stdin stdout stderr platform maxsize version` |
| `os` | `environ getenv getcwd getpid cpu_count name sep linesep`, `remove rename replace mkdir makedirs rmdir listdir`, `path` |
| `os.path` | `join split basename dirname splitext exists isfile isdir isabs abspath getsize getmtime` |
| `fs` | files in one call, see [Files](#files) |
| `dotenv` | `load_dotenv dotenv_values` |
| `re` | `compile search match fullmatch split findall finditer sub subn escape`, flags, `Pattern`, `Match`, `PatternError`, see [Regular expressions](#regular-expressions) |
| `random` | the functions of Python and `Random(seed)` |
| `secrets` | `token_bytes token_hex token_urlsafe randbelow choice compare_digest` |
| `hashlib` | `md5 sha1 sha224 sha256 sha384 sha512 new pbkdf2_hmac` |
| `hmac` | `new digest compare_digest` |
| `uuid` | `UUID uuid3 uuid4 uuid5 uuid7`, `NAMESPACE_DNS` and the others |
| `logging` | `basicConfig getLogger getLevelName debug info warning error exception critical log`, levels |
| `http` | client and `serve`, types `Client Request Response` |
| `web` | routing |
| `sewn` | the web framework SewnAPI, see [SewnAPI](#sewnapi) |
| `postgres` | `Pool(url, size=10, timeout=30)`, `PostgresError`, type `Transaction` |
| `task` | parallel work |
| `testing` | `raises(kind, text=None)` |

## Files

```python
with open("orders.csv", "a") as file:
    file.write("7,tea\n")

with open("orders.csv") as file:
    for line in file:
        print(line.rstrip())
```

`open(file, mode, buffering, encoding, errors, newline)` works as in Python: text or `"b"`, modes `r`, `w`, `a`, and `x`, reading by lines or in pieces, `print(..., file=file)`. Differences:

- Text is UTF-8 on every system when no `encoding` is given. ASCII and Latin-1 are the other encodings.
- On Windows `\n` is written as it is, not as `\r\n`.
- A file is read or written, never both: modes with `+` are refused. There is no `seek` and no `tell`.
- A file that the program did not close is written out at the end. Use `with`, so that another program sees the data at once.

`fs` does common work in one call:

| Function | Result |
| --- | --- |
| `read(path)`, `read_bytes(path)` | the whole file |
| `write(path, data)`, `append(path, data)` | writes `str` or `bytes` |
| `exists(path)`, `is_file(path)`, `is_dir(path)` | `bool` |
| `size(path)`, `modified(path)` | bytes, and `datetime` in UTC |
| `copy(source, target)`, `rename(source, target)`, `remove(path)` | one file |
| `make_dir(path, parents=True)` | nothing happens when the directory exists and `parents` is true |
| `remove_dir(path, recursive=False)` | removes an empty directory, or everything in it |
| `list_dir(path=".")`, `walk(path=".")` | sorted names, and sorted paths of all files below |
| `join(a, b, ...)`, `name(path)`, `stem(path)`, `suffix(path)`, `parent(path)` | parts of paths |
| `temp_dir()` | directory for temporary files |

These calls block the worker, also inside `async def`.

## Arguments and environment

`rslpython tool.rspy --fast in.txt` gives the program `sys.argv == ["tool.rspy", "--fast", "in.txt"]`. Options of `rslpython` itself go before the file. `sys.exit(2)` sets the exit code, and `sys.exit("text")` prints the text to standard error and ends with the code 1.

```python
import dotenv
import os

dotenv.load_dotenv()                       # reads .env
url = os.environ["DATABASE_URL"]
debug = os.getenv("DEBUG", "0") == "1"
```

`load_dotenv(path=".env", override=False)` keeps variables that are set already, so the settings of the system win. It returns `False` when there is no file. Lines may have `export`, quotes, comments, and `${NAME}`. Changes of `os.environ` are seen by all workers and stay inside the process.

## Random numbers and hashes

After `random.seed(42)` the numbers are the same as in Python 3.12. Every worker has its own generator, seeded by the system. These numbers can be predicted, so take passwords, tokens, and keys from `secrets`.

```python
import hashlib
import hmac
import secrets
import uuid

token = secrets.token_urlsafe()
salt = secrets.token_bytes(16)
key = hashlib.pbkdf2_hmac("sha256", "password".encode(), salt, 600_000)
sign = hmac.new(key, b"data", hashlib.sha256).hexdigest()
print(hmac.compare_digest(sign, sign), uuid.uuid7())
```

`uuid.uuid7()` starts with the time, so new rows stay together in the index of a database. `random.SystemRandom` and `random.binomialvariate` are missing, and `UUID` objects cannot be dict keys; use `str(id)`.

## Regular expressions

```python
import re
from re import Match

WORD = re.compile(r"(?P<first>\w)(\w*)")


def swap(found: Match) -> str:
    return found[2] + found["first"]


print(WORD.sub(swap, "hello world"))    # elloh orldw
```

Module `re` has the syntax, the flags, and the error texts of Python. Patterns without back-references and look-around take time proportional to the text, so `(a+)+$` cannot hang a program. Other patterns stop with `RuntimeError` when they try too many variants.

Differences:

- `bytes` patterns and `\N{name}` are not supported.
- Groups can be nested 60 deep, and a very large pattern such as `(a{1000}){100000}` raises `PatternError`.
- After a repeated group that can match nothing, such as `(x*a?)+`, Python may report an empty group. Here the group keeps its last text.

## Bytes

`bytes` is made by `b"..."`, `"text".encode()`, `bytes([1, 2])`, `bytes.fromhex("00ff")`, `fs.read_bytes`, and `base64.b64decode`. `data.decode()` gives the text back. Encodings are UTF-8, ASCII, and Latin-1. Wrong text raises `UnicodeDecodeError`, unless `errors="replace"` or `"ignore"` is given.

Indexing and loops give integers, slices give `bytes`, as in Python. Methods: `count decode endswith find hex index join lower lstrip partition removeprefix removesuffix replace rfind rstrip split startswith strip upper`. `base64.b64decode` raises `ValueError` for text with foreign characters, where Python skips them. `bytearray` and `memoryview` do not exist.

## Dates and times

```python
from datetime import UTC, date, datetime, timedelta
from zoneinfo import ZoneInfo

now = datetime.now(UTC)
print(now.astimezone(ZoneInfo("Europe/Berlin")).strftime("%d.%m.%Y %H:%M"))
print(f"{now:%H:%M}", now + timedelta(days=1) > now, (date(2024, 3, 1) - date(2024, 2, 1)).days)
print(datetime.fromisoformat("2024-05-01T12:30:00Z").isoformat())
```

The modules `datetime` and `zoneinfo` behave as in Python, including clock changes and `fold`. Differences:

- `--check` knows these types, so `event.start.yaer` and `day: date = datetime.now()` are errors before the run. A `datetime` does not fit a `date`; take `moment.date()`.
- `json.dumps` writes `datetime`, `date`, and `time` as ISO 8601 text. A `timedelta` has no such text in JSON; write `delta.total_seconds()`.
- `datetime.utcnow()` is missing, because its result looks like local time. Use `datetime.now(UTC)`.
- `strptime` with `%Z` sets the time zone. It reads only `UTC` and `GMT`.
- `time` has no time zone. A `timedelta` holds up to 292,000 years. Names of months and days are English. The types cannot have subclasses.
- Time zone rules come from the system, and from a copy inside the interpreter when the system has none.

## Tests

`rslpython test` looks for files `test_*.rspy` and `*_test.rspy` below the current directory. Files and directories can be given instead, and `-k text` selects tests by name. The names follow `pytest`:

- functions `test*`, also `async`, and methods `test*` of classes `Test*`; every method gets a new object
- `setup_module`, `teardown_module`, `setup_function`, `teardown_function`, `setup_method`, `teardown_method`

A failed `assert` shows the values of its operands and the first difference of two collections or data classes. What a test prints appears only when it fails. Every file runs in its own interpreter. The exit code is 1 when something fails or no tests are found.

```python
from testing import raises

def test_price():
    with raises(ValueError, "negative"):
        price(-1)
```

## Logging

```python
import logging

logging.basicConfig(level=logging.INFO, json=True)
log = logging.getLogger(__name__)

log.info("order %s is paid", 7, extra={"user": 5})
try:
    1 / 0
except ZeroDivisionError:
    log.exception("cannot charge")
```

Logs go to standard error, or to `filename`. The names, levels, and formats are those of Python: `%(asctime)s`, `%(levelname)s`, `%(name)s`, `%(message)s`, `%(funcName)s`, `%(filename)s`, `%(lineno)d`, and others. Differences:

- `json=True` writes one JSON object per line: `time` in UTC, `level`, `logger`, `message`, and the values of `extra`. An exception adds `error` and `trace`. Python has no such argument.
- A field that a message does not have is shown as `-`, so `%(user)s` in the format does not need `extra` in every call.
- A message that cannot be formatted is written as it is, with the reason. Logging never raises because of a message.
- An exception is shown with the places it passed through, innermost first.
- There are no handlers, filters, and formatters of one's own.

Settings apply to all workers, and lines of different workers do not mix. Once `basicConfig` was called before the server starts, the logger `http` reports every request at the level `INFO` and failed handlers at `ERROR`. `logging.getLogger("http").setLevel("ERROR")` keeps only the failures. Values of the query string are not logged.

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

`req` is a dict with `method`, `path`, `query`, `headers` (lowercase names), `body` as text, `content` as `bytes`, `params`, and `json` when the request has a JSON body. Bytes of `body` that are not UTF-8 become `\ufffd`. A handler returns a string, `bytes`, a list or dict (sent as JSON), or a dict with `status`, `body`, and `headers`.

`http.serve(handler, port, host, workers, grace)` is the same server without routing. The number of workers defaults to the number of CPUs, or `RSLPYTHON_WORKERS`.

`SIGTERM` and Ctrl-C stop the server: it refuses new connections, answers the requests that have started, and `app.run` returns, so code after it can clean up. Requests that take longer than `grace` seconds, 10 by default, are dropped. A handler that computes without `await` cannot be dropped, so then the process ends with the exit code 1. A second signal ends the process at once.

- Every worker has its own copy of the global variables. Keep shared state in a database.
- A request body may have 8 MB. A client has 15 seconds to send it.
- The server speaks plain HTTP/1.1. Put it behind a proxy for TLS.

## SewnAPI

`sewn` is the web framework on top of the server. The annotations of a handler are the contract of its route: requests that do not fit never reach it.

```python
import sewn
from dataclasses import dataclass

@dataclass
class NewUser:
    name: str

@dataclass
class User:
    id: int
    name: str

app = sewn.App(title="Users", version="1.0.0")

@app.get("/users/{id}")
async def get_user(id: int, full: bool = False) -> User:
    if id == 0:
        raise sewn.HTTPError(404, "no such user")
    return User(id, "Ada")

@app.post("/users", status=201, tags=["users"])
async def create_user(body: NewUser) -> User:
    return User(1, body.name)

app.run(8080)
```

- A parameter named in the path is read from it. `body` is the body of the request, such as a data class, `list[User]`, or `dict`. `req` is the whole request, as in `web`. All others come from the query, and those without a default are required.
- Values of the path and the query are `str`, `int`, `float`, `bool` (`true`, `false`, `1`, `0`), `datetime`, `date`, `time`, and unions of them such as `int | None`.
- A value that does not fit is answered with 422 and its place: ``body: name: expected `str`, found `int` ``. Other statuses are 400 for a body that is not valid JSON and 415 for a body that is not sent as JSON.
- The answer is checked by the annotation `-> User`, like every result in the language. `str` is sent as text, `bytes` as they are, and everything else as JSON. For other headers or another status return a dict with `status`, `body`, and `headers`.
- A handler that cannot work, for example one that does not take `{id}` of its path, raises `TypeError` when it is registered.
- Classes in annotations must be at the top level of a module.

`/openapi.json` describes the API as an OpenAPI 3.1 document, and `/docs` shows it with Swagger UI, where requests can be sent. `sewn.App(docs=False)` turns both off. The browser loads Swagger UI from `unpkg.com`, so `/docs` needs the internet, and `/openapi.json` does not.

`app.run(port, host, workers, grace)` is the same as in `web`.

## Waiting

`await` is allowed inside `async def`. It waits for `time.sleep`, `http` requests, `postgres` calls, and `task.run`, while the worker handles other requests. The same calls block outside `async def`.

Calling an `async def` function runs it immediately; `await` in front of such a call changes nothing.

Without `await` the work does not start. A statement such as `time.sleep(1)` inside `async def` therefore raises `TypeError` instead of doing nothing.

`async with` awaits `__aenter__` and `__aexit__`. It is allowed inside `async def`.

## Postgres

```python
import postgres
from dataclasses import dataclass

@dataclass
class User:
    id: int
    email: str
    age: int | None

db = postgres.Pool("postgres://user:password@localhost/app", size=10, timeout=30)

async def example():
    users = await db.query("select * from users where age > $1", [30], User)
    user = await db.one("select * from users where id = $1", [7], type=User)
    total = await db.value("select count(*) from users")
    changed = await db.execute("update users set age = age + 1 where id = $1", [7])
    await db.execute_many("insert into users (email) values ($1)", [["a@x.org"], ["b@x.org"]])

    async with db.transaction() as tx:
        await tx.execute("delete from posts where user_id = $1", [7])
        await tx.execute("delete from users where id = $1", [7])
```

| Method | Result |
| --- | --- |
| `query(sql, args=None, type=None)` | list of rows |
| `one(sql, args=None, type=None)` | first row or `None` |
| `value(sql, args=None, type=None)` | first column of the first row or `None` |
| `execute(sql, args=None)` | number of changed rows |
| `execute_many(sql, rows)` | the same for many sets of arguments, all or nothing |
| `transaction(isolation=None)` | transaction with the same methods |
| `close()` | closes the pool |

Outside `async def` the same calls block, and a transaction uses `with`.

- A pool is created once, at the top level. All workers share it, so `size` limits the connections of the whole process. The first query connects.
- `timeout` in seconds limits the wait for a connection and every query. A query that takes longer is cancelled and raises `TimeoutError`.
- Values go into `$1`, `$2`, never into the text of the query: an f-string with data from a request is an SQL injection.
- `execute` without `args` takes several statements separated by `;`, for example a schema.
- A row is a dict, or an object of the data class given as `type`. Types are checked as with JSON, and extra columns are ignored.

### Transactions

The end of the block commits, an exception rolls back. `tx.transaction()` inside a transaction is a savepoint: an error in it can be caught without losing the rest. When a query fails and the program catches the error without a savepoint, the server has already dropped the changes, so the end of the block raises `PostgresError`. `isolation` is `"read committed"`, `"repeatable read"`, or `"serializable"`.

A transaction holds a connection until it ends. Use `tx`, not `db`, inside the block: `db` takes another connection and does not see the changes.

### Types

| Postgres | Value |
| --- | --- |
| `smallint`, `integer`, `bigint` | `int` |
| `real`, `double precision` | `float` |
| `text`, `varchar`, `char`, `citext`, enums, `uuid` | `str` |
| `boolean` | `bool` |
| `json`, `jsonb` | decoded JSON |
| arrays | `list` |
| `numeric` | `str` with all digits; write `price::float8` for a `float` |
| `timestamptz` | `datetime` in UTC |
| `timestamp` | `datetime` without a time zone |
| `date`, `time` | `date`, `time` |
| `interval` | `timedelta` |
| `bytea` | `bytes` |

Parameters use the same types, and any other Postgres type takes a `str`. Nothing is converted silently: `"5"` is not accepted for `integer`. For `jsonb` a dict, a list, or a data class is encoded, and a `str` is JSON text. Add `::text` to columns of other types.

Dates can be given as a `str` too. A `timestamptz` parameter needs a `datetime` with a time zone, and `timestamp` one without it, so that hours are never shifted by accident. `infinity`, dates before our era, and intervals with months do not fit the types of `datetime`: they raise `PostgresError`, and `::text` reads them.

### Errors

`PostgresError` has `code`, `detail`, `hint`, `table`, `column`, and `constraint`, each `None` when unknown. `code` is the [SQLSTATE](https://www.postgresql.org/docs/current/errcodes-appendix.html):

```python
try:
    await db.execute("insert into users (email) values ($1)", [email])
except postgres.PostgresError as err:
    if err.code == "23505":
        raise web.HttpException(409, "this email is taken")
    raise
```

### Connection

By default the connection is encrypted when the server can do it, without checking its certificate. `sslmode=require` and `verify-full` check the certificate. If it is not signed by a public authority, add `sslrootcert=/path/to/ca.pem`.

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

A client keeps connections and cookies, also between awaited calls. `http.Request` builds a request step by step, `http.get` and `http.post` are shortcuts, `http.encode` and `http.decode` convert JSON. A body may be `bytes`, and `res.content` is the exact body of a response, while `res.text` is its text. Network failures raise `HttpError`. `client.all` runs 8 requests at a time, or `RSLPYTHON_HTTP_POOL`.

## Workers

```python
import task

def work(n):
    return n + 1

print(task.run(work, 41))
print(task.map(work, [1, 2, 3, 4]))
print(task.together(lambda: 1, lambda: 2))
```

A worker receives copies of the function, everything it uses, and its arguments. Arguments and results must be plain data: numbers, strings, `bytes`, dates and times, and containers of them.
