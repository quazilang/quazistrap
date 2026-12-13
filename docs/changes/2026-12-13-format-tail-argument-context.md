# A formatting tail is not a type context for its values

Date: 2026-12-13

`println("{}", match o { Some(v): v, None: 0 })` was rejected with
`match arm type mismatch: expected str, got i32`: call-argument checking gave
every variadic argument the tail's element type as its expected type, and a
`match` takes its expected type as the type of its arms. A formatting tail
(`...args: Display`, `str_variadic`) formats each value as it is, so its
values are now checked without an expected type; the parameters before the
tail keep theirs. Plain variadics are unchanged.

Regression: `scripts/check_string_interpolation.py` (module `io.println` and a
bare imported `println`, with `match` and `if` values).
