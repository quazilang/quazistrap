# Constants in fixed-array lengths

Date: 2026-11-30

Audience: Quazi users; implements [D-033](../decisions/array-length-constants.md).

- `[T; N]` accepts any constant expression of type `usize`: module-level
  constants (also from other modules), operators on them, and constants
  computed by function calls (D-032), for example
  `struct Grid { cells: [i32; SIDE * SIDE] }`.
- A length that cannot be evaluated, a negative value or a local constant
  is a compile error naming the reason.
- Lengths are evaluated before declarations are processed: struct layouts,
  signatures, QZI interfaces and code generation see the real values.

Regressions: `scripts/check_const_evaluation.py` (array lengths and their
errors).
