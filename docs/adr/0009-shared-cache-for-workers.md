# ADR 0009: Workers share a cache, not objects

**Status:** Proposed
**Date:** 2026-12-20

Adds the dedicated design that ADR 0004 requires for shared memory. Isolation of workers stays.

## Context

Every server worker has its own copy of the global variables (ADR 0007). A service that keeps data in a `dict` is therefore correct only with `workers=1`. With 10 workers, 100 requests that each did `last_id += 1` and returned it produced 80 different ids.

Data that must survive belongs in a database. Nothing fits counters, rate limits, and answers that are expensive to compute but may be lost. The alternatives are:

- **CPU caches (L1, L2).** The processor manages them, and a program cannot place data there. L1 belongs to one core. Data in ordinary memory that is used often ends up in them anyway.
- **A shared `dict`.** Its objects would need locks or a GIL, which ADR 0004 rejects.
- **Redis.** It works across machines, but it is another service to run and costs a network call for every access. Workers are threads of one process and do not need it.

## Decision

1. SewnAPI gets `Cache`: one store in the memory of the process, written in Rust. A program cannot build it itself, because a worker cannot see the memory of another.
2. A cache created at the top level of a module is shared by all workers, like `postgres.Pool`. Workers receive a handle and not a copy.
3. Values are copied when they enter and when they leave. Changing a value that was read does not change the cache. The first version holds plain data only, as messages between workers do (ADR 0006).
4. The first version has `get`, `set` with an optional lifetime, `add` (writes only when the key is missing), `incr`, and `delete`. Each is atomic. `get` followed by `set` is not, so counters use `incr`.
5. A cache always has a memory limit. When it is full, entries that were not used for long are removed.
6. Keys are split over several locks. A lock is never held while RslPython code runs, so a handler cannot cause a deadlock.

## Consequences

- Counters and cached answers are correct with any number of workers.
- The cache is not a database. A restart empties it, an entry may disappear at any time, and a second machine does not see it. Ids of stored records still come from the database.
- Copying costs time in proportion to the size of a value. Many small entries are better than one large list.
- Data classes have to be converted to a dict first. Storing them directly is left for later.
- Before this is accepted, a prototype has to be compared with a Postgres query and with a global `dict` at `workers=1`.
