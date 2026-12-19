# ADR 0004: Prefer heap isolation over a GIL

**Status:** Accepted
**Date:** 2026-12-18

## Context

CPython's GIL exists mainly to protect reference counts on a shared heap. RslPython is aimed at backend-style workloads and does not need shared mutable Python objects in the first design.

## Decision

Do not introduce a GIL. The first slice is single-threaded. Later concurrency will use isolated workers, each with its own heap, communicating by messages.

## Consequences

- The VM can keep simple ownership of values.
- Shared-memory threads are out of scope until a dedicated design exists.
