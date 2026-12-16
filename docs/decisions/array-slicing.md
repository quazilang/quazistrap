# D-043: range slicing copies (arrays and strings)

Decided 2026-12-13 by the maintainer (question В47). The first answer (А, a
zero-copy `[T]` view) was revised the same day: "slices of strings and
arrays copy".

- `a[i:j]` (and the open forms `a[i:]`, `a[:j]`) on a fixed array `[T; N]`,
  an `Array[T]` or a slice `[T]` yields a new owned `Array[T]` holding copies
  of the elements `i..j`, with bounds checks (`i <= j <= len`, otherwise a
  panic; known constant bounds outside a fixed array are compile errors).
- The result does not borrow the container: the container may be changed,
  moved or freed afterwards, and the copy may be returned from a function
  (this also closes [D-038](borrow-checker-completion.md) item 25: no view of
  a local array or variadic buffer can escape).
- Elements are copied as values, so `T` must be `Copy`; slicing an array of
  owning elements (`Array[String]`) is a compile error that points to an
  explicit loop/`clone`; [D-046](zero-copy-views.md) adds a zero-copy `view` method.
- A step (`a[i:j:k]`) is a compile error for arrays.
- Strings follow the same rule: `text[a:b]` copies, see
  [D-034](zero-copy-slices.md) (superseded part).

Status: implemented 2026-12-13 for `Array[T]` (C15 stage A), local fixed
arrays and `[T]` slices (C15 stage B, prelude `__slice_copy[E]`), all in
`scripts/check_array_slicing.py`; strings (C26 stage A) implemented 2026-12-16. A fixed array in a
struct field, behind a reference or in an `Array` element may be stored
packed, so only local arrays (and their rows `g[i]`) are sliced or lent as
`[T]`; the others are S04/S08 with a hint to copy them into a local first.
