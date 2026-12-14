# Zero-length fixed arrays

Date: 2026-12-14 (plan item C32). Kind: bug fix.

`[T; 0]` values (`const a: [i64; 0] = [];`, `[P; 0]` arguments, an
`[i64; 0]` struct field, `[[i64; 0]; 3]`, `Option[[i64; 0]]`) failed with
"code generation failed: cannot resolve the value layout" (the element type
of `[]` is unresolved), and loops or slices over them with "QZI v7 requires
explicit register-block metadata on every `Lea`" (a zero-length block wrote
0, which means "no metadata").

A zero-length array has no slots whatever its element type, an array
literal's width is the sum of its elements', and a block `Lea` records at
least one register. Indexing a zero-length array panics as out of range.

Regression: `scripts/check_fixed_arrays.py` (`empty`, native, QZI and
valgrind).
