# Contributing

RslPython is an educational language runtime. Changes should stay small, tested, and documented.

## Setup

```bash
rustup show
cargo test --workspace
```

## Quality gates

Every change must pass:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
```

## Snapshots

Lexer, parser, diagnostics, and disassembly tests use `insta`.

```bash
cargo insta test
cargo insta review
```

Review snapshot diffs deliberately. Do not accept them blindly.

## Layout

- `crates/rsl_diagnostics` — spans and error rendering
- `crates/rsl_lexer` — tokens and indentation
- `crates/rsl_ast` — syntax tree
- `crates/rsl_parser` — source to AST
- `crates/rsl_types` — annotation checker
- `crates/rsl_bytecode` — opcodes and disassembler
- `crates/rsl_compiler` — AST to bytecode
- `crates/rsl_vm` — execution
- `crates/rslpython` — CLI

## Pull requests

- Keep one concern per change when possible.
- Add or update tests for language behavior and diagnostics.
- Update `docs/` and `README.md` when user-facing behavior changes.
