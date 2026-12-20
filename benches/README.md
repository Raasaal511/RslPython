# Benchmarks

Every `.rspy` file here is also valid Python. `run.py` runs the same file in both interpreters,
compares the output, and prints the median of seven runs, including startup.

```bash
cargo build -p rslpython --release
python3 benches/run.py
```

Rules:

- The interpreter must not recognize a benchmark. An optimization has to work for every program
  with the same properties, and `fib(n - 1) + fib(n - 3)` has to stay correct.
- A wrong result fails the run, however fast it was.

Measured on an Apple M4 under macOS with CPython 3.12.4, median of 21 runs. `0.2.0` is the previous release
on the same machine. Other processors give other ratios, so run it on yours.

| bench | CPython ms | 0.2.0 ms | RslPython ms | speedup over CPython |
| --- | ---: | ---: | ---: | ---: |
| calls | 40.1 | 9.8 | 8.5 | 4.73x |
| calls_typed | 39.7 | 9.7 | 8.5 | 4.67x |
| dicts | 35.7 | 15.6 | 9.2 | 3.87x |
| fib | 34.0 | 10.9 | 11.0 | 3.08x |
| fib_typed | 34.0 | 10.9 | 11.1 | 3.07x |
| floats | 62.4 | 18.6 | 7.9 | 7.91x |
| lists | 37.3 | 21.5 | 11.3 | 3.30x |
| loop | 118.2 | 14.2 | 11.1 | 10.65x |
| loop_typed | 116.7 | 14.3 | 11.1 | 10.51x |
| methods | 37.4 | 20.9 | 12.7 | 2.94x |
| primes | 48.4 | 12.9 | 12.4 | 3.91x |
| strings | 39.5 | 23.2 | 14.8 | 2.67x |

## HTTP

`http/app.rspy` and `http/app.py` answer the same JSON with two workers. Run one of them, then load it
with [`oha`](https://github.com/hatoo/oha):

```bash
rslpython benches/http/app.rspy
# or, from benches/http:
uvicorn app:app --port 8096 --workers 2 --log-level error --no-access-log

oha --no-tui -n 100000 -c 32 http://127.0.0.1:8096/json
```

| server | requests per second, median of 3 | 99% within |
| --- | ---: | ---: |
| RslPython `web` | 45,458 | 2.2 ms |
| FastAPI 0.168, uvicorn 0.54, uvloop | 14,036 | 6.3 ms |
