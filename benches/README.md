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

Measured on a 2-core Intel Xeon 2.1 GHz under Linux with CPython 3.13. Timings on a shared machine
vary by about 20 percent, so run it on yours.

| bench | CPython ms | RslPython ms | speedup |
| --- | ---: | ---: | ---: |
| calls | 95.2 | 23.9 | 3.98x |
| calls_typed | 59.2 | 22.5 | 2.63x |
| dicts | 51.0 | 41.4 | 1.23x |
| fib | 51.5 | 22.5 | 2.28x |
| fib_typed | 51.6 | 22.0 | 2.34x |
| floats | 73.9 | 64.0 | 1.15x |
| lists | 73.3 | 90.3 | 0.81x |
| loop | 197.6 | 56.1 | 3.52x |
| loop_typed | 205.7 | 54.4 | 3.78x |
| methods | 63.5 | 61.4 | 1.03x |
| primes | 104.7 | 28.5 | 3.68x |
| strings | 72.7 | 60.9 | 1.20x |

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
