# 2026-12-20: Calls through bounds check arguments; `c[i]` uses `Index`

- `c[i]` with `c: C` and `C: Index[I, E]` is the bound's `index`: each
  specialization compiles and calls its concrete implementation. Before,
  `c[i]` on a bounded parameter typed silently as unknown, and when nothing
  else called the implementation the specialization read the value as an
  array (a wrong result, plan C20ce).
- Arguments of calls through a bound (`x.get(i)`, `c[i]`) are checked against
  the bound's signature (`S08`); a mismatched argument (`c.get("x")` where
  `get` takes `usize`) compiled and reached the implementation with the wrong
  representation.
- `c[i]` on an unbounded type parameter is `S04` (add a bound declaring
  `index`); `c[i] = v` on a type parameter is `S04`.

Regression: `scripts/check_trait_bounds.py` (`at[Grid]` prints `8`; four
invalid uses rejected).
