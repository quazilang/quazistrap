# Generic inference over `[T]` parameters

Date: 2026-12-14 (plan item C28). Kind: bug fix.

A generic parameter `xs: [T]` was matched as if it were variadic: passing a
slice `[i64]` inferred `T = [i64]` ("expected [[i64]], got [i64]"), and
lending a fixed array (`n(&a)` with `a: [i64; 3]`) failed with S08. Now a
slice argument `[X]` and a lent `&[X; N]` bind `T = X`; individual variadic
arguments (`...xs: T`) are matched as before.

Regression: `scripts/check_array_slicing.py` (`generic_slice_inference`).
