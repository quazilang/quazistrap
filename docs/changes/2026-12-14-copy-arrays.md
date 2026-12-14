# Fixed arrays of `Copy` elements are `Copy` (D-045)

Date: 2026-12-14 (plan item C17, stages 1 and 2).

`[T; N]` whose elements are plain `Copy` words (numbers, `bool`, `rune`,
`str`, shared references, raw pointers, nested such arrays) is now `Copy`:
`const b = a`, `f(a)`, a by-value capture and a `T: Copy` generic argument
copy the array and leave `a` usable; the copies change independently. Before,
such an array moved, and indexing a row out of a nested array (`g[1]`) or
slicing a nested array was rejected.

`@derive(Copy)` structs may now have such array fields. Stage 2 (same day): arrays of `@derive(Copy)` structs and enums
(`[P; 2]`, `[Option[i32]; 3]`) are `Copy` too; a copy gives every element
its own storage, also inside inline array fields and enum payloads. Arrays
of owning elements and of exclusive references still move.

Iterating such an array by value (`for x : a`) walks a snapshot: the body may
change `a` (it stays usable) without affecting the elements the loop sees,
as already for an array field.

Review fix: dropping an enum whose payload is an inline fixed array of
owners (`E.A([P; 3])`, `F.A(n, [String; 2])`) freed only the first element;
the whole payload is now loaded and dropped.

No QZI format change (see D-045). Regression: `scripts/check_copy_arrays.py`.
