# ADR 0005: Gradual typing with explicit casts

**Status:** Accepted
**Date:** 2026-12-19

## Context

Annotations are strict contracts, but the first checker treated `Any` as silently compatible with every type. The VM then re-checked some stores and skipped others. Typed globals paid a cost on every assignment, while typed locals could lose their contract after the first store.

A durable runtime needs one type invariant: if a slot is proven to hold `T`, later reads and writes do not re-check that slot.

## Decision

Use gradual typing with explicit casts.

- Unannotated names stay dynamic.
- Annotated names, parameters, and returns stay strict.
- `T` and `Any` may meet only through a cast.
- Distinct concrete types, such as `int` and `str`, are static errors.
- The checker emits a typed module: expression types, signatures, globals, and cast sites.
- The compiler inserts `CAST` only where a typed flow receives an unproven value.
- JSON, HTTP payloads, container indexes, untyped attributes, and `except as err` produce `Any`.

## Consequences

- `--check` can accept a program that still needs a runtime cast.
- Proven typed regions compile without repeated tag checks.
- Session and module exports must keep global types, or the REPL would break the invariant.
- Unboxed typed slots and a typed calling convention can reuse the same typed module later.
