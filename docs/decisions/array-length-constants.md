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

Status: decided, not implemented yet. Implementation notes: array types are
needed when struct layouts and signatures are declared (before function
bodies are checked), so the evaluation of the length constants and of the
functions they call has to run before declaration processing, with the
D-032 rules (effects, budgets, identical runtime semantics) and a clear
error for cycles through types.
