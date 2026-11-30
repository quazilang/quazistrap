# Fixes from the 2026-11-30 bug hunt

Date: 2026-11-30

Audience: Quazi users.

- A view a function stores through a field, `*ref` or an index of a reference
  parameter (`h.v = o.as_str()` with `o: &String`) is tracked like `push`:
  callers passing a local owner get "cannot store a view of `o` through `h`".
  Before, the program compiled and read freed memory.
- `[T; N]` with a constant `N` at or above 2^63 keeps its length (it became
  1); a length that cannot be evaluated is an error, and the reason a
  constant it reads failed (a panic, the call depth limit) is reported.
- Constant patterns: a private constant of another module is rejected
  (`limits.HIDDEN =>`); an integer constant must be a value of the
  scrutinee's type (`BIG: i64 = 5000000000` cannot match an `i32`); an
  upper-case local name shadows a constant of that name and binds, as
  documented.
- `String` keeps embedded NUL bytes: `String.from("a\0b").len()` is 3,
  `as_str()` covers every byte, and `==`/hashing compare them (the
  concatenation helper measured its result up to the first NUL).

Regressions: `scripts/check_effect_loans.py`, `scripts/check_const_evaluation.py`,
`scripts/check_str_views.py`.
