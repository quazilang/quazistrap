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

Regression: `scripts/check_array_slicing.py` (libc allocator, valgrind).
