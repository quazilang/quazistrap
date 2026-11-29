# `qz fmt` formats Quazi source

Date: 2026-11-29

Audience: Quazi users and editor integrators.

- `qz fmt` was a whitespace trimmer; it now lays out source canonically:
  indentation, spacing around operators and punctuation, blank lines. The
  rules are in [the formatter guide](../tooling/formatter.md).
- Statements, match arms and declaration members are put on their own
  lines and blocks are expanded (`import std.io; fn main() { ... }` on one
  line becomes the usual multi-line layout); top-level items are separated
  by blank lines.
- `qz fmt FILE...` formats the given files; `qz fmt --check` lists files
  whose layout differs and exits 1 without writing.
- The formatter works on tokens and comments and verifies that both are
  unchanged before writing; a file with a lexical error is reported and
  left as is. The LSP `textDocument/formatting` uses the same layout.

Regressions: `scripts/check_formatter.py` (layout, `--check`, errors, the
prelude and every example idempotent with unchanged `qz check` results),
unit tests in `src/formatter.rs`. Also verified by hand: the formatted std
and prelude pass the 111 std tests, and the formatted quazifetch builds and
runs.
