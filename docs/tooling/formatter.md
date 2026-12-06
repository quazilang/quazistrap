# `qz fmt`

Audience: Quazi users and editor integrators.

```text
qz fmt                 # format every .qz file of the project's source directory
qz fmt src/a.qz b.qz   # format the given files
qz fmt --check         # list files whose layout differs; exit 1 if any
```

The formatter (`src/formatter.rs`) lays out the lexer's tokens and the `//`
comments between them. It never changes a program: after formatting, the
tokens and comments are compared with the input, and a difference is
reported as an internal error instead of being written. A file with a
lexical error (for example an unterminated string) is reported and left
unchanged. Formatting is idempotent.

Layout rules:

- Four spaces per indentation level: one level per open `{`, one per `(` or
  `[` left open at the end of a line, and one more for a line that continues
  an expression (it starts with a binary operator, `.` or `?`, or the
  previous line ended with a binary operator).
- Blank lines you write are kept, at most one in a row; none at the start
  or end of the file, right after `{` or right before `}`. One final newline; no trailing
  whitespace.
- One space around binary operators (`=`, `==`, `+`, `&&`, `:`, `+=`, `as`
  and the rest), after `,`, `;` and `:` (and on both sides of the `:` of a
  `for` header), between words, before `{` and inside a one-line `{ ... }`.
- No space inside `(...)` and `[...]`, before `,` `;` `)` `]` `.` `?` and a
  postfix `++`/`--`, around `..`/`..=`, after `@`, after prefix operators
  (`-x`, `!x`, `&x`, `*p`, `**p`), before the exclusive marker `!` (`&x!`,
  `*T!`), between a callee or generic name and its `(`/`[` (`f(x)`,
  `id[T](x)`, `v[0]`), and inside closure bars (`|x| x + 1`, `|| 2`).
- Every statement, `match` arm and declaration member (`struct`/`enum`
  field, `trait`/`impl` item) gets its own line; a non-empty block body
  goes between a `{` line and a `}` line (`fn f() {}` stays empty on one
  line); `} else {` stays together. Top-level items, and the import block
  before them, are separated by one blank line (placed above the comments
  that introduce an item). Struct literals, import lists and expressions
  keep the line breaks you wrote; the formatter does not wrap long lines.
- String literals (including raw backtick strings) and comment text are
  kept byte for byte, apart from trailing whitespace of a comment.

## Choosing what to format

Every rule above is on by default. The `[fmt]` section of `quazi.toml`
turns rules off or changes the indentation unit for the project, and
`qz fmt` flags override it for one run (files outside a project use the
defaults plus the flags):

| `[fmt]` key | flag | default | effect |
| --- | --- | --- | --- |
| `indent_width = N` | `--indent-width N` | `4` | spaces per level (1-16) |
| `use_tabs = true` | `--tabs` | `false` | one tab per level |
| `spacing = false` | `--no-spacing` | `true` | keep your spacing between tokens: one space where you had whitespace, none where tokens touched |
| `max_blank_lines = N` | `--max-blank-lines N` | `1` | blank lines kept in a row (0-8) |
| `break_blocks = false` | `--no-break-blocks` | `true` | keep one-line blocks, members and match arms (`fn f() i32 { ret 1; }`) |
| `separate_items = false` | `--no-separate-items` | `true` | do not add blank lines between top-level items |

```toml
[fmt]
indent_width = 2
break_blocks = false
```

An unknown `[fmt]` key or an out-of-range value is a manifest error. Line
breaks between statements and the indentation of every line are always
formatted.

The contained LSP answers `textDocument/formatting` with the same layout;
a document with a lexical error gets no edits.
