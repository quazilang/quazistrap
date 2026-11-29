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
- At most one blank line in a row; none at the start or end of the file,
  right after `{` or right before `}`. One final newline; no trailing
  whitespace.
- One space around binary operators (`=`, `==`, `+`, `&&`, `=>`, `+=`, `as`
  and the rest), after `,`, `;` and `:` (and on both sides of the `:` of a
  `for` header), between words, before `{` and inside a one-line `{ ... }`.
- No space inside `(...)` and `[...]`, before `,` `;` `)` `]` `.` `?` and a
  postfix `++`/`--`, around `..`/`..=`, after `@`, after prefix operators
  (`-x`, `!x`, `&x`, `*p`, `**p`), before the exclusive marker `!` (`&x!`,
  `*T!`), between a callee or generic name and its `(`/`[` (`f(x)`,
  `id[T](x)`, `v[0]`), and inside closure bars (`|x| x + 1`, `|| 2`).
- Line breaks you write are kept: the formatter does not join or split lines.
  String literals (including raw backtick strings) and comment text are
  kept byte for byte, apart from trailing whitespace of a comment.

The contained LSP answers `textDocument/formatting` with the same layout;
a document with a lexical error gets no edits.
