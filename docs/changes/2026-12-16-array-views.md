# 2026-12-16: `a.view(i, j)` for fixed arrays and slices; slices are read-only

Plan C26 stage B ([D-046](../decisions/zero-copy-views.md)).

- `a.view(i, j)` of a local fixed array `[T; N]` (or a row `g[k]`) or of a
  `[T]` slice is the `[T]` of the elements `i..j`, without copying. It checks
  `i <= j <= len` at run time and panics with "view range out of bounds"
  otherwise. A view of an array borrows the array like `&a`; a view of a
  slice holds what that slice holds. As with `&a`, an array in a struct
  field, behind a reference or in an `Array` element has no view (S04).
- Breaking: a `[T]` slice is read-only. `xs[i] = v`, `xs[i] += v` and
  writes to fields of elements are S07 ("cannot assign through a shared
  reference"). Before, a callee could change a `const` array lent as `&a`.
- A `[T]` slice is copied like a `str`: using it after passing it to a call
  is no longer "use of moved value".
- A slice owns nothing: it has no destructor and is `Copy` in every
  position, so `Array[[T]]`, `Option[[String]]` (matched more than once)
  and structs with a `[T]` field work; a struct with a `[T]` field leaked
  16 bytes per value before.
- `Array[T]` has no `view`: its heap layout differs from the slice layout;
  the choice is with the maintainer.

Regressions: `scripts/check_array_views.py`.
