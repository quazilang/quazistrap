# 2026-12-16: Moving fixed-array elements by literal index (D-048)

An element of a local fixed array, or of a by-value array parameter, may move
out by an integer literal index (`const a = names[0];`, `take(names[1])`),
like a field ([D-048](../decisions/array-element-moves.md), plan C9).

- The element gets a moved bit in the array's drop guard; scope cleanup,
  early returns and panic pads destroy only the live elements, also when
  the move happened on some paths only (an `if`, a `match` arm).
- Assigning the element (`names[0] = ...`) makes it owned again, without
  destroying the moved-out value; reassigning the whole array destroys the
  remaining elements first.
- Reading or moving the moved element, using the whole array, or indexing
  it with a runtime index is S10; so are moving a borrowed element, a move
  inside a loop that is not undone before the iteration ends, and a move
  through a reference to an array.
- A `match` on an element (`match a[0] { Some(t): .. }`) and `a[0]?`
  consume the element like a field.
- Fixed independently: an `if`/`match` expression whose arms end in
  `place?` (`if c { s.a? } else { s.b? }`) cleared the guard of every arm's
  place at the join, so the place of the arm not taken leaked; `?` already
  consumes its operand where it runs.
- A named constant index (`names[K]`) is not yet a place and keeps the
  error.

Regressions: `scripts/check_element_moves.py` (valid programs exact under
valgrind, misuse rejected) and the unit test
`rejects_unsupported_partial_moves_of_owned_places`.
