# Elements of a fixed array reached through a reference

Date: 2026-12-14 (plan item C29). Kind: miscompile and soundness fix.

Indexing a fixed array through a reference `r: &[T; N]` / `&[T; N]!` was
wrong in several forms:

- `(*r)[i] = v`, `(*r)[i] += v`, `(*r)[i]++` and nested `r[i][j] = v`
  wrote a register copy of the array; the referent kept its value.
- Nested reads `r[i][j]` read the wrong slots (`r[1][0]` of
  `[[1, 2], [3, 4]]` gave 2), and `(*r)[i][j]` of a mutable reference
  failed with an internal code generation error.
- Elements wider than one word (`str`, rows of a nested array) were read
  and written one word at a time at the wrong place: `c[1] = "zz"` through
  `&[str; 2]!` corrupted the array (a crash), `r[1]` of a nested array
  returned a wrong row, and reading `c[1]` of `&[str; 2]` failed to compile.

Every index chain rooted at a reference (or at `*r`) now addresses the
referent: a flat slot index, bounds-checked at every level, scaled by the
reference's stride; a multi-word element is a block that follows the same
stride.

The chain stops at the first level whose value is itself a reference
(`r[1][0]` of `&[&[i32; 2]; 2]` dereferences the stored reference), and the
whole chain is checked before any code is emitted, so the root is evaluated
once (review fixes).

Regression: `scripts/check_fixed_arrays.py` (`referenced`, native, QZI and
valgrind).
