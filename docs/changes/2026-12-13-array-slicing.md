# `Array[T]` range slicing copies (D-043, stage A)

Date: 2026-12-13 (plan item C15, stage A)

`a[i:j]` (also `a[i:]`, `a[:j]`, `a[:]`) on an `Array[T]` now compiles: it
yields a new owned `Array[T]` with copies of the elements `i..j`
(prelude `Array.__view`). The copy does not borrow `a`. Bounds are checked
(`0 <= i <= j <= len`, else a panic); elements must be `Copy` (S10
otherwise) and a step is S04. Before, every array slice was S04 "cannot be
sliced".

Fixed arrays and `[T]` keep that error until stage B: their elements live
in register-slot blocks, so they need their own lowering.

Stage B1 (same day): `&a` of a fixed array `[T; N]` is accepted for a `[T]`
parameter (it was "not yet supported"); the slice borrows `a` for as long as
a returned slice lives. Passing `a` by value is S08 with a hint. Only local
arrays (and their rows `&g[i]`) qualify: arrays in struct fields, behind
references or in `Array` elements may be stored packed, so review found the
slice reading garbage there; those forms are S08.

Regression: `scripts/check_array_slicing.py` (libc allocator, valgrind).
