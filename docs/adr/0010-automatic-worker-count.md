# ADR 0010: The number of workers is automatic and fixed

**Status:** Proposed
**Date:** 2026-12-20

Refines the worker model of ADR 0007.

## Context

When `workers` is omitted, the server starts one worker per available CPU core. `RSLPYTHON_WORKERS` overrides this. The proposal was to accept `workers=None`, to add `auto=True`, and to start and stop workers depending on the load.

Requests per second on an Apple M4 (4 performance and 6 efficiency cores), `ab -k -c 64` on the same machine, median of three runs:

| Workers | Computes for about 1 ms | Waits 20 ms | Memory, idle |
| ---: | ---: | ---: | ---: |
| 1 | 828 | 2771 | 7.2 MB |
| 2 | 1576 | 2777 | 7.7 MB |
| 4 | 2857 | 2811 | 8.7 MB |
| 8 | 3830 | 2813 | 11.0 MB |
| 10 | 4238 | 2818 | 11.8 MB |

- Workers multiply computation, up to the number of cores. Efficiency cores add less.
- Workers do not speed up waiting. One worker already serves all 64 waiting requests at once, and the client sets the limit here.
- An idle worker of this small program costs about 0.5 MB and no computation. Programs with large global data pay more, because every worker copies it.

A connection stays on the worker that accepted it. In one run with 10 workers, 20 open connections landed on three of them: 16, 3, and 1. Four heavy requests on one worker finished after 12, 23, 35, and 47 ms. On different workers each took 12 ms. The other workers were idle, so starting more would not have helped.

## Decision

1. `workers=None` is the default and means automatic: one worker per available core. Today `None` raises `TypeError`.
2. `workers=4` means exactly four. Zero and negative numbers raise `ValueError`. Today they silently mean automatic.
3. There is no `auto` parameter. `workers=4, auto=True` would contradict itself.
4. The number does not change while the server runs. Stopping idle workers saves little memory, and a worker started under load is late: it has to restore the program first. More workers than cores do not add computing power.
5. New connections go to the worker with the fewest unfinished requests, and among equals to the one with the fewest connections. This replaces adjusting the number of workers to the load.

## Consequences

- `app.run(8000)` uses the whole machine without settings.
- Because several workers are the default, a service that keeps data in global variables is wrong by default. The documentation has to say so next to `app.run`, and ADR 0009 offers a replacement for data that may be lost.
- `workers=0` stops working. The defaults of `web` and `sewn` change from `0` to `None`.
- Better distribution does not move connections that are already open. Two heavy requests can still meet on one worker. Long computation belongs in `await task.run(...)`.
- Load beyond one machine is handled by running more copies of the service behind a proxy.
- Decision 5 needs its own measurement, because handing a connection to another thread has a cost.
