# Error codes

| Code | Stage | Meaning |
| --- | --- | --- |
| `E0001` | lexer | unexpected character |
| `E0002` | lexer | unterminated string |
| `E0003` | lexer | invalid indentation |
| `E0004` | lexer | inconsistent dedent |
| `E0101` | parser | unexpected token |
| `E0102` | parser | expected token |
| `E0103` | parser | invalid assignment target |
| `E0201` | types | unknown type name |
| `E0202` | types | annotated assignment mismatch |
| `E0203` | types | argument type mismatch |
| `E0204` | types | return type mismatch |
| `E0205` | types | annotated name rebound with another type |
| `E0206` | types | constant reassigned |
| `E0207` | types | value that may be `None` used without a check |
| `E0208` | types | unknown field or method |
| `E0209` | types | missing, extra, or unknown argument |
| `E0301` | runtime | undefined name |
| `E0302` | runtime | type error |
| `E0303` | runtime | division by zero |
| `E0304` | runtime | index out of range |
| `E0305` | runtime | arity mismatch |
| `E0306` | runtime | annotated runtime mismatch |
| `E0307` | runtime | import failure |
| `E0308` | runtime | uncaught exception |
| `E0309` | runtime | HTTP client failure |

A program catches errors by exception class, such as `except ZeroDivisionError`. Codes appear only
in the message about an uncaught error.
