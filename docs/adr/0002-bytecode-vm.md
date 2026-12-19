# ADR 0002: Execute bytecode on a stack VM

**Status:** Superseded by ADR 0007
**Date:** 2026-12-18

## Context

A tree-walking interpreter is simpler, but it hides the compilation step that later optimizations need. Native codegen is too large for the first educational slice.

## Decision

Compile AST to bytecode and execute it on a stack virtual machine.

## Consequences

- The pipeline is visible: lex, parse, type-check, compile, run.
- `rslpython disasm` can show the compiled form.
- A later typed backend can reuse the same frontend.
