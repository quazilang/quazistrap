# Explicit receiver borrows and bounded `&Self!` receivers

Date: 2026-12-13

- `(&w!).n_mut()` and `(&w).get()` are checked like `w.n_mut()` and
  `w.get()`: the explicit borrow is the receiver borrow. Before, the first
  form was rejected with a misleading "must be initialized directly" and a
  conflict of the receiver with its own loan.
- A method taking `self` by value called through `&T!` now says "through a
  reference" (it said "shared reference").
- Soundness fix (pre-existing): a call on a bounded `T` through a trait
  method taking `self: &Self!` did not check live borrows of the receiver,
  so `const r = &t; t.bump(); r.peek()`, `const a = t.get(); t.bump(); *a`
  and `t.put(&t)` were accepted. The receiver is now checked after the
  arguments, like the two-phase borrow of a resolved method.

Regressions: `scripts/check_exclusive_reborrows.py` (`*explicit_receiver*`,
`*bounded_receiver*`), unit test
`by_value_method_through_exclusive_reference_names_the_reference_kind`.
