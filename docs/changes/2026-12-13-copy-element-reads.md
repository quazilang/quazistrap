# Copy aggregates read out of containers get their own storage

Date: 2026-12-13. Kind: soundness fix.

A `Copy` struct or enum that spans more than one word (`@derive(Copy) struct
P { a: i64, b: i64 }`, `Option[i32]`) lives in its own storage shell. Copying
such an element out of a container shared the element's shell, so it was
freed twice:

- `const p = a[i]` of a fixed array or a `[P]` slice, `v[i]` of an
  `Array[P]`, and passing `a[i]` as an argument;
- `v.get(i)` and `v.index(i)`, and `Array[P]` range slicing (`v[i:j]`).

Fix:

- An indexed element is a place like a variable or a field: when it is
  consumed, a `Copy` aggregate is copied into a new shell (D-025).
- `Array.get` reads through the new prelude intrinsic `__ptr_read`, after which
  the compiler gives a `Copy` aggregate its own storage; `remove` still moves
  the element out with `__ptr_load`.
- `Array.index` loads the element in place for `a[i]`; called as a method,
  its result is copied like `get`. `for x : v` and `for x : &v` load elements
  through `index`.
- `Array.__view` builds the slice with `get`.
- A closure whose expression body yields a `Copy` aggregate (`|i| v[i]`,
  `|| p`, `|| q.field`) returned the captured shell itself; the body is now
  consumed like a `ret` value.

Regression: `scripts/check_array_slicing.py` (`copy_struct_elements`,
`copy_option_elements`, `copy_closure_results`, valgrind).
