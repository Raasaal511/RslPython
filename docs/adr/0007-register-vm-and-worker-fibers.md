# ADR 0007: Register VM, proven integer functions, and one interpreter per worker

**Status:** Accepted
**Date:** 2026-12-19

Replaces the stack VM of ADR 0002 and the execution model of steps 1, 2, and 5 in ADR 0006.

## Context

The stack VM reached its speed gates with special cases: one recognized the bytecode of `fib`, one ran counted loops, and one assumed that every two-argument call was an integer function. They returned wrong results or hung on ordinary programs, for example on `break` inside `while i < 10`. Without them the VM was about as fast as CPython on integers and slower on everything else.

The server created an interpreter for every request and copied only plain data into it, so a handler could not use a class. A few silent connections stopped it.

## Decision

1. One instruction loop runs all code. Instructions name registers, and fused compare-and-jump instructions cover conditions.
2. The only second path is for functions that an analysis proves to use integers without side effects. It may give up at any point, because the general loop can repeat the call.
3. Integers have no size limit. Overflow is never silent.
4. Behavior that looks like Python is tested against CPython (`tests/compat`).
5. A server worker owns one interpreter and one event loop. Requests are fibers in it.
6. Workers receive a snapshot of everything a function can reach, including classes and closures.

## Consequences

- A benchmark cannot be made faster without making similar programs faster.
- Global state changed by a handler stays in its worker and is visible to later requests there. Other workers do not see it, so shared state belongs in a database.
- A handler that computes for a long time delays the other requests of its worker. Use `await task.run(...)`.
- The server depends on `tokio` and `hyper`.
