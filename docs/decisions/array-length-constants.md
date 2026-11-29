# D-033: constants in fixed-array lengths

Decided 2026-11-29 (asks В39, answer Б).

A fixed-array length `[T; N]` may be any constant expression, not only an
integer literal:

- a constant name (`[u8; SIZE]`, `[u8; limits.SIZE]`) or an expression of
  constants and operators (`[u8; SIZE * 2]`);
- constants whose values need compile-time evaluation of function calls
  (D-032, `const SIZE: usize = round_up(100);`) are allowed too: they are
  evaluated before the declarations that use them in array lengths.

The length is a context that requires a constant (D-032): a value that
cannot be evaluated, a negative value, or a value that does not fit `usize`
is a compile error naming the reason.

Rejected: А (constants without calls only), В (literals only for now).

Status: implemented 2026-11-30. The parser turns a non-literal length into
a hidden module constant; `semantic::resolve_array_lengths` evaluates those
constants with the D-032 rules in a first analysis and substitutes the
values before the real one. Lengths may use module-level constants, not
local `const` bindings (they are not in scope at module level).
