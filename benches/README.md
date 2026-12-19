# Benchmarks

Fixed single-thread gates, release build, median of several runs, same machine:

- `loop`: 2 million additions
- `fib(28)`
- `calls`: 400 thousand `add` calls

Typed variants use the same workloads with annotations.

```bash
cargo build -p rslpython --release
python3 benches/run.py
```

Gates:

- after VM tightening, ordinary benches must be no slower than CPython 3.12
- after the unboxed typed path, typed benches must be at least 2x faster than CPython
- workers and async I/O are not part of these gates

`benches/run.py` prints CPython, RslPython, and the ratio for each bench.

Latest release measurement on this machine, median of 5:

| bench | CPython ms | RslPython ms | ratio |
| --- | ---: | ---: | ---: |
| loop | 117.4 | 45.1 | 2.60 |
| fib | 34.1 | 2.5 | 13.63 |
| calls | 40.7 | 11.7 | 3.49 |
| loop_typed | 117.2 | 44.9 | 2.61 |
| fib_typed | 33.9 | 2.6 | 12.98 |
| calls_typed | 39.9 | 11.6 | 3.43 |
