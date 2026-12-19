# ADR 0003: Treat annotations as strict types

**Status:** Superseded by ADR 0005
**Date:** 2026-12-18

## Context

Python annotations are optional and unenforced. RslPython wants optional strict typing without a new keyword such as `strict`.

## Decision

- Unannotated names stay dynamic.
- Annotated names, parameters, and `->` returns are strict contracts.
- `rslpython check` reports mismatches when types are known statically.
- The VM still checks annotated boundaries at runtime.

## Consequences

- Code looks like ordinary Python.
- Typed regions become the future optimization surface.

ADR 0005 keeps the strict-annotation language rule and replaces silent `Any` compatibility plus VM re-checks with explicit casts.
