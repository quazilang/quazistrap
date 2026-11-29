# Crash-hunt fixes

Date: 2026-11-29

Audience: Quazi users.

- `len()` on a fixed array (`[T; N]`) returns `N`; it failed in code
  generation.
- A raw pointer to a local fixed array or other multi-slot local
  (`const q: *[i32; 4] = &z;`) is error S06: such locals live in register
  blocks that are not laid out like memory, and reading through the
  pointer returned wrong values.
- Format specs other than `x`, `X`, `o`, `b` (optionally with `#`) for
  integers and `.N` (N from 0 to 9) for floats are error S01; `{:>5}` and
  similar were silently ignored.
- An executable without `main` is reported before linking ("the program
  has no `main` function") instead of as an unresolved linker symbol.
- A user type named like a prelude generic parameter (`struct T`) used as
  an `Array` element now fails with "type `T` has the same name as a
  generic parameter ...; rename the type" instead of an internal layout
  message. Generic parameters are still identified by name; this is a
  known limitation.
- Deeply nested expressions (1000 parentheses, a 3000-term `a + b + ...`)
  crashed the compiler with a stack overflow. The compiler now runs on a
  thread with a 256 MiB stack, and an expression tree deeper than 4000
  levels is error E06 ("expression nested too deeply").
- The incremental cache identifies the compiler build by its executable,
  so a rebuilt compiler of the same version no longer reuses results of
  another build.

Regressions: `scripts/check_fixed_arrays.py`, `scripts/check_entry_point.py`,
semantic unit test `unsupported_format_specs_are_rejected`.
