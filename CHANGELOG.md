# Changelog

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
