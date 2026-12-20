# Changelog

## 0.3.0 - 2026-12-20

- Types `list[int]`, `set[int]`, `dict[str, int]`, `tuple[int, str]`, `tuple[int, ...]`, `str | None`, and `Any`. Errors inside collections name the place, such as `["items"][2]`.
- The checker knows that `x` is not `None` after `if x is None: return` and similar checks, and reports uses of values that may be `None` (`E0207`).
- **!** Class fields with types are checked on every write: `x: int` in the class body and `self.x: int = 1` in methods.
- Module `dataclasses`: `dataclass` (`init`, `repr`, `eq`, `order`, `frozen`), `field`, `fields`, `asdict`, `replace`, `is_dataclass`.
- `json.loads(text, User)` reads JSON into a data class, and into types such as `list[User]` and `User | None`. A wrong value raises `ValueError` with its place: ``items[2].price: expected `int`, found `str` ``. `res.json(User)` of the HTTP client does the same.
- `json.dumps`, web handlers, and HTTP requests accept objects of data classes.
- Types such as `list[int]` and `int | None` are values, and `isinstance(x, int | None)` works.
- Packages: `import app.users`, `app/__init__.rspy`, and relative imports such as `from .db import connect`.
- **!** `import app.users` binds `app`, as in Python. It used to bind `users`.
- `rslpython test` runs tests and shows the values of a failed `assert`. The module `testing` has `raises`.
- Module `postgres`: a pool shared by all workers, parameters, transactions with savepoints, `execute_many`, rows as dicts or data classes, TLS, and `PostgresError` with the code of the server.
- `bytes`: literals such as `b"\x00a"`, operators, methods, `str.encode`, `fs.read_bytes`, and the module `base64`.
- Modules `datetime` and `zoneinfo`. The checker knows their types, fields, and methods.
- Data classes read `datetime`, `date`, and `time` from JSON, and `json.dumps` writes them as ISO 8601 text.
- Web handlers get the exact body in `req["content"]` and may return `bytes`. The HTTP client sends `bytes` and has `res.content`.
- Postgres columns `timestamptz`, `timestamp`, `date`, `time`, `interval`, and `bytea` are read as `datetime`, `date`, `time`, `timedelta`, and `bytes`.
- Module `sewn`, the first part of the framework SewnAPI: annotations of a handler describe its path, query, body, and answer. The API is described at `/openapi.json` and shown with Swagger UI at `/docs`.
- Module `logging`: levels, loggers, formats, files, and JSON lines. The server logs requests and failures when logging is configured.
- **!** `SIGTERM` and Ctrl-C stop the server gracefully: started requests are answered within `grace` seconds, and `app.run` returns. The process used to end at once.
- Errors that are raised again show the whole path, from the place where they appeared first.
- **!** A request body that is not UTF-8 reaches the handler. It used to be refused with status 400.
- `open` with `with`: text and bytes, reading by lines, encodings. `print(file=...)`, and file objects `sys.stdin`, `sys.stdout`, `sys.stderr`.
- Module `fs`: `append`, `remove`, `remove_dir`, `rename`, `copy`, `make_dir`, `list_dir`, `walk`, `is_file`, `is_dir`, `size`, `modified`, `temp_dir`, and parts of paths. `os` has the usual functions for files and the module `os.path`.
- **!** A missing file raises `FileNotFoundError`, with the text of Python. `FileExistsError`, `IsADirectoryError`, `NotADirectoryError`, and `PermissionError` exist too. All of them are `OSError`.
- Module `sys`: `argv`, `exit`, `platform`, and others. Arguments after the file reach the program. `exit()` and `SystemExit` set the exit code.
- `os.environ`, and the module `dotenv` for `.env` files.
- Modules `re`, `random`, `secrets`, `hashlib`, `hmac`, and `uuid`. `random` gives the same numbers as Python after the same seed.
- `Client`, `Request`, and `Response` of `http`, `Pool` and `Transaction` of `postgres`, and `Pattern` and `Match` of `re` work in annotations and in `isinstance`.
- `a, *rest = xs`, `[*a, *b]`, `{*a, *b}`, `{**a, **b}`, and `else` after `for` and `while`.
- `import a, b`, and `%` for strings: `"%s: %05.2f" % (name, price)`.
- Builtins `ascii`, `bin`, `format`, `hex`, `oct`.
- The missing methods of `str`, `bytes`, `list`, `dict`, `set`, `int`, and `float`, such as `rpartition`, `translate`, `dict.fromkeys`, and `int.from_bytes`. `str.format` understands `{0.name}`, `{key[1]}`, and nested specifications.
- `int(text, base)` follows Python: prefixes, base 0, and digits of any script. `"1__2"` is refused. `repr` escapes invisible characters.
- `async with`.
- **!** A call that needs `await`, such as `time.sleep(1)` in `async def`, raises `TypeError` when its result is unused. It used to do nothing silently.
- `rslpython --check` accepts a directory. `__name__` is defined.
- Fixed: a module that was imported again while it ran, through a circular import, did not show its names yet.
- **!** Results of methods such as `"a".split()` and of literals such as `[1, "a"]` have known types now, so `--check` finds mistakes that used to appear only during the run.
- **!** The checker finds unknown fields and methods (`E0208`), and missing, extra, or unknown arguments of functions, methods, and constructors (`E0209`). Arguments of inherited methods are checked too. Classes and functions from other files of the project are checked after `from app.users import User`, also when the files import each other.
- Faster floats (2.4 times), lists (1.9), dicts (1.7), methods (1.7), and strings (1.5), compared with 0.2.0 on an Apple M4.
- `sum` of floats does not lose small parts, like Python since 3.12: `sum([0.1] * 10)` is `1.0`. `sum` of strings raises `TypeError`.
- Fixed: `def f(x): x = abs(x)` called the argument instead of `abs`.
- Fixed: a field that hides a method of the same name was ignored after the method had been called on another object.

## 0.1.0 - 2026-12-18

- Initial educational interpreter slice.
- Python-like syntax with optional strict annotations.
- Bytecode VM, CLI (`run`, `repl`, `check`, `disasm`), diagnostics, and tests.

## 0.2.0 - 2026-12-19

Breaking changes are marked with **!**.

- New register VM. The shortcuts that recognized benchmarks are gone, and the programs they broke work: `break` and float counters in `while`, calls inside such loops, two-argument calls with strings.
- Functions that only use integers run on plain 64-bit registers.
- Integers of any size. `//` and `%` round like Python, and large values keep every digit.
- `finally` always runs, recursion raises `RecursionError`, unset variables raise `NameError`.
- Dicts use a hash table. Attribute access is cached.
- Language: `+=`, f-strings, tuples, sets, slices, unpacking, defaults, keyword arguments, `*args`, `**kwargs`, closures, `lambda`, decorators, comprehensions, conditional expressions, chained comparisons, `is`, `not in`, `**`, bit operators, `with`, `assert`, `del`, `global`, `nonlocal`, `try`/`else`, custom exceptions, properties, operator methods.
- About 40 builtins, methods of `str`, `list`, `dict`, `set`, and `tuple`, and the modules `json`, `time`, `os`, `fs`, and `web`.
- Server on `tokio` and `hyper`: keep-alive, timeouts, body limit, JSON responses, response headers. `await` works with `time.sleep` and `task.run`.
- Workers and handlers can use classes, closures, and global objects.
- Type checker: subclasses fit their base, missing `return` is checked, default values are checked.
- Error positions are right in files with non-ASCII text, and uncaught errors list the calls that led to them.
- Windows is supported: releases contain an `.exe`, `scripts/install.ps1` installs it, and tests run on Windows, macOS, and Linux.
- Files with a byte order mark run, and `\r\n` line endings inside multi-line strings become `\n`.
- `print` writes immediately in a terminal and inside a server.
- **!** Text of values matches Python: `1.0`, `['a']`, and exceptions print only their message.
- **!** `type(x)` returns the type itself. Use `type(x).__name__` for the name.
- **!** A missing attribute raises `AttributeError`, a missing key raises `KeyError`, and invalid JSON raises `ValueError`.
- **!** `raise` accepts only exceptions.
- **!** `req["path"]` has no query string; it is in `req["query"]`. Header names are lowercase.
- **!** Clients no longer see the text of an uncaught error, only status 500. The server prints it.

## Earlier in development

- Python-like launch: `rslpython file.rspy`, `rslpython -c`, bare `rslpython` REPL.
- Classes, inheritance, methods, `self`, `__init__`, and `super()`.
- Dicts, attribute/index assignment, `break`/`continue`, and `in`.
- `const` bindings, exceptions, modules, dict methods, and a REPL that keeps state.
- Install script, GitHub release workflow, and README install instructions.
- `http` client with sessions, request builder, JSON, and `HttpError`.
