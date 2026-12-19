# CPython compatibility

Every program here is valid Python, and its `.stdout` file was written by CPython.
`cargo test` compares the interpreter with these files.

```bash
python3 scripts/compat.py            # compare with the installed Python right now
python3 scripts/compat.py --update   # write the `.stdout` files again
```

Behavior that differs from Python on purpose belongs to `tests/ui`.
