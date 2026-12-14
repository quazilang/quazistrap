# Fixed arrays of `Box[String]` release their elements fully

Date: 2026-12-14 (plan item C24). Kind: leak fix.

A fixed array whose elements are destroyed by a generic `free` hook
(`[Box[String]; 2]` locals, inline `[Box[String]; 2]` struct fields,
nested arrays, by-value parameters) leaked every element's contents: the
destructor roots collected for monomorphization did not descend into
fixed-array element types, so the elements were released with the
unspecialized `Box.free` template, which does not destroy the `String`.
Fixed-array types now contribute their element's destructor roots.

Regression: `scripts/check_fixed_arrays.py --valgrind` (`boxes`).
