# Fixed arrays of plain `Copy` words are `Copy` (D-045, stage 1)

Date: 2026-12-14 (plan item C17, stage 1).

`[T; N]` whose elements are plain `Copy` words (numbers, `bool`, `rune`,
`str`, shared references, raw pointers, nested such arrays) is now `Copy`:
`const b = a`, `f(a)`, a by-value capture and a `T: Copy` generic argument
copy the array and leave `a` usable; the copies change independently. Before,
such an array moved, and indexing a row out of a nested array (`g[1]`) or
slicing a nested array was rejected.

`@derive(Copy)` structs may now have such array fields. Arrays of owning
elements and of exclusive references still move; arrays of `@derive(Copy)`
structs and enums still move until stage 2.

Iterating such an array by value (`for x : a`) walks a snapshot: the body may
change `a` (it stays usable) without affecting the elements the loop sees,
as already for an array field.

No QZI format change (see D-045). Regression: `scripts/check_copy_arrays.py`.
