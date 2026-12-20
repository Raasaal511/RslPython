# ADR 0008: Element types are checked on entry and again on use

**Status:** Accepted
**Date:** 2026-12-19

Extends ADR 0005 to `list[T]`, `set[T]`, `dict[K, V]`, `tuple[...]`, and `A | B`.

## Context

A typed name with a scalar is easy to protect: every store is checked. A collection is shared. Code without annotations can hold the same list under another name and append anything to it, so "this name holds a `list[int]`" cannot stay proven.

## Decision

- A collection of unknown type is checked completely when it enters a typed name.
- A write through a typed name checks the new element, before the run when its type is known.
- An element read from a typed collection has a known type but is not proven. It gets a runtime check when it enters a typed name.
- Knowledge from conditions, such as "`x` is not `None` here", only decides which errors the checker reports. It is never a proof either.
- A use of a value that may be `None` is an error, also in code where it could work by luck.

## Consequences

- A name annotated with a scalar type always holds that type, whatever happens to shared collections.
- A mistake made by code without annotations is reported where the wrong element is used, not where it was added.
- Passing a large list to a `list[T]` parameter costs time on every call. Remembering that a list was already checked is left for later.
- Variance needs no rules: a `list[int]` fits `list[int | None]`, because reads are checked.
