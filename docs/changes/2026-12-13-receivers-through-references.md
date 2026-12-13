# Exclusive methods through references; move diagnostics

Date: 2026-12-13

- Soundness fix (pre-existing): an exclusive method (`self: &Self!`) called
  on a field or element reached through a shared reference
  (`fn f(r: &O) { r.w.set(9); }`, `a[0].set(9)` with `a: &[W; 2]`) was
  accepted and wrote into a value the caller only lent; direct assignment
  (`r.w.n = 9`) was already rejected. It is now S07: "method `set` takes an
  exclusive receiver (`&Self!`), but `r` is a shared reference".
- Through an exclusive reference held by a `const` binding
  (`const r = &o!; r.w.set(1)`) the call is accepted (it was rejected as
  "requires a mutable local variable").
- Moving a field out of a reference names a remedy that exists: `bound it
  with Copy` only for a type parameter, otherwise borrow it or copy its
  contents. Moving an element out of a fixed array by index no longer
  suggests `remove`, which fixed arrays lack (asks В52 decides whether
  constant-index element moves become supported).

Regressions: unit tests
`exclusive_methods_need_an_exclusive_root_through_references`,
`rejects_unsupported_partial_moves_of_owned_places`; `scripts/check_fixed_arrays.py`.
