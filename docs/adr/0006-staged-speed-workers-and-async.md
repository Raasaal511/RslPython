# ADR 0006: Staged speed, explicit workers, copy-on-message, and async I/O

**Status:** Accepted, steps 1, 2, and 5 amended by ADR 0007
**Date:** 2026-12-19

## Context

RslPython is a teaching runtime aimed at local backend programs. After the typed-cast foundation, the VM is still single-threaded and several times slower than CPython 3.12 on the fixed microbenchmarks. Shared mutable heaps would bring back a GIL. Hidden parallelism would make ordinary sequential code unsafe to reason about.

## Decision

Speed and concurrency move in layers. The next layer does not start until the current layer meets its tests and, where specified, its speed gate.

1. Tighten the current VM until ordinary `loop`, `fib`, and `calls` benches are no slower than CPython 3.12.
2. Add an unboxed path for proven `int`/`float` code until the typed versions of those benches are at least 2x faster than CPython.
3. If the unboxed path misses 2x, a native backend for fully typed scalar functions becomes mandatory. Workspace `unsafe_code = forbid` stays in force; any JIT lives in a narrow module with its own ADR.
4. Parallel CPU work is explicit: `task.run`, `task.map`, and `task.together`. Each worker is one OS thread, one VM, and one heap. Only immutable bytecode is shared through `Arc`. Arguments and results are copied. Class instances, modules, HTTP clients, and closures cannot cross workers.
5. Outgoing HTTP batches use `client.all` with a process-wide pool cap. Incoming HTTP uses `http.serve`. Server handlers are written with `async def` and `await`. A simple script keeps ordinary blocking `http.get`.
6. Programs that do not use `task`, `client.all`, `http.serve`, or `await` stay single-threaded. Workers and async I/O do not replace the single-thread speed gates.

## Consequences

- Single-thread benches remain the speed contract.
- There is no GIL because there is no shared mutable interpreter heap.
- Backend handlers can wait on the network without stopping other requests.
- Native codegen stays a fallback, not the first speed step.
