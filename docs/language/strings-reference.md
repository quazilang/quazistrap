# String literals and string types

Audience: Quazi users. See also [types](types.md) and [lexical rules](lexical.md).

## Escapes

Ordinary double-quoted strings support C- and Rust-style escapes:

| Escape | Value |
|--------|-------|
| `\0` | Null (`U+0000`) |
| `\a`, `\b`, `\e`, `\f`, `\v` | Bell, backspace, escape, form feed, vertical tab |
| `\n`, `\r`, `\t` | Newline, carriage return, tab |
| `\\`, `\"`, `\'`, `\?` | Literal punctuation |
| `\xNN` | Exactly two hexadecimal digits; ASCII range `00`–`7F` |
| `\ooo` | One to three octal digits |
| `\uNNNN`, `\UNNNNNNNN` | C-style 4- or 8-digit Unicode scalar |
| `\u{H...}` | Rust-style Unicode scalar with one to six hex digits; `_` separators allowed |
| Backslash + newline | Continue the string, ignoring following whitespace |

Malformed and unknown escapes are compile errors. Backtick raw strings preserve
all characters exactly, never decode escapes, and may span lines:

```quazi
const escaped = `\n\e\x41\u{41}`;
const message = `first line
second line`;
```

An unterminated raw string is a compile error.

## String types

- `str` is an immutable borrowed UTF-8 view. String literals have this type.
  It does not own or free its bytes. A `str` is a pointer and a byte length
  ([D-030](../decisions/fat-str.md)): `bytes_len()` is O(1), an embedded
  `\0` is ordinary text, and no terminating NUL is guaranteed (use
  `std.ffi.CString` for C).
- `&str` currently has the same representation and accepted operations as
  `str`; it makes borrowing explicit for readers and future lifetime checking.
- `String` owns a UTF-8 allocation and stores data, byte length, and capacity.
  Local `String` values are automatically freed; use `.as_str()` to borrow one
  without transferring ownership.
