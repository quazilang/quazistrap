# D-035: `+` on text returns an owned `String`; operator traits

Decided 2026-11-30 (asks В41, option А, plus the maintainer's additions).

- `str + str` allocates a new buffer and returns an owned `String`, freed
  automatically like any `String`. Before, the result was an unowned `str`
  that leaked. Code that needs a `str` calls `.as_str()`.
- `String` takes part in `+` as well: `String + str`, `String + String`,
  `str + String` all give a new `String`; an owned `String` operand is
  consumed (its buffer is reused or freed), a `str` operand is copied.
- User types overload operators through the prelude traits `Add`, `Sub`,
  `Mul`, `Div` and `Rem`: with `impl Add[V] for V { fn add(self: V, rhs: V) V }`
  the expression `a + b` calls `a.add(b)`. Built-in numeric and text
  operators keep their meaning; a trait implementation is used only for
  operand types without a built-in operator.
