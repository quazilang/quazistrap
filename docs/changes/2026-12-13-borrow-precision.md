# Borrow precision: element views and copies through references

Date: 2026-12-13 (plan item C12)

- A view returned by a method of a constant-index element of a local fixed
  array (`const v = names[0].as_str();`) borrows only that element: writing
  `names[1]` or calling `names[1].push_str(..)` is accepted while `v` lives.
  Writing `names[0]`, a computed index (`names[i] = ..`), the whole array or
  moving it are still rejected.
- `const c = *r;` of a `Copy` value holding views or references holds what
  the referent holds, not a loan of the referent: `w = W { .. }` is accepted
  while `c` lives once `r` is dead. Writing the owner `c` points into is
  still rejected. This applies to copies of structs, enums and fixed arrays;
  a `str` or reference copied out of a reference keeps the previous rule
  (review 2026-12-13 found `const c = *r` with `r = &s`, `s: str`, would
  otherwise dangle after `w = ..`).
- QZI: an `&T!` result keeps only the exclusive arguments its certificate
  retains (`pick(&a!, &b!)` returning `a` leaves `b` free), and an `&s!`
  argument that stores nothing does not hold the other arguments' loans.
  Both were already precise; regressions now pin them. A call without
  retention facts stays conservative (every exclusive argument).

Regressions: `scripts/check_indirect_borrows.py` (`*_elem_*`, `*_deref_copy_*`),
`scripts/check_qzi_borrows.py` (`*_pick_*`, `ok_touch_stores_nothing`).
